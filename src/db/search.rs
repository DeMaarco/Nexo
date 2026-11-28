//! Búsqueda en las conversaciones: sin distinguir mayúsculas ni tildes, todas
//! las palabras de la consulta deben aparecer (en el título o en los mensajes).

use std::ops::Range;

use super::models::Conversation;

/// Máximo de resultados que se devuelven.
pub const MAX_RESULTS: usize = 60;
/// Longitud aproximada (en caracteres) del fragmento de un resultado.
const SNIPPET_CHARS: usize = 110;
/// Caracteres de contexto antes de la coincidencia en el fragmento.
const SNIPPET_LEAD: usize = 28;

/// Conversación encontrada, con el mensaje donde aparece la búsqueda.
#[derive(Clone, Debug)]
pub struct SearchHit {
    pub conversation: Conversation,
    /// Mensaje que mejor coincide (`None` si sólo coincide el título).
    pub message_id: Option<String>,
    /// Fragmento del mensaje alrededor de la coincidencia.
    pub snippet: String,
}

/// Texto plegado (minúsculas, sin tildes) con la posición original de cada byte.
struct Folded {
    text: String,
    /// `map[i]` = byte del texto original que produjo el byte `i` plegado.
    map: Vec<usize>,
}

fn fold_char(c: char) -> char {
    match c {
        'á' | 'à' | 'ä' | 'â' | 'ã' | 'å' => 'a',
        'é' | 'è' | 'ë' | 'ê' => 'e',
        'í' | 'ì' | 'ï' | 'î' => 'i',
        'ó' | 'ò' | 'ö' | 'ô' | 'õ' => 'o',
        'ú' | 'ù' | 'ü' | 'û' => 'u',
        'ñ' => 'n',
        'ç' => 'c',
        other => other,
    }
}

fn fold(text: &str) -> Folded {
    let mut folded = Folded {
        text: String::with_capacity(text.len()),
        map: Vec::with_capacity(text.len() + 1),
    };
    for (i, c) in text.char_indices() {
        for lower in c.to_lowercase() {
            let f = fold_char(lower);
            folded.text.push(f);
            folded.map.extend(std::iter::repeat_n(i, f.len_utf8()));
        }
    }
    folded.map.push(text.len());
    folded
}

/// Palabras de la consulta, ya plegadas.
pub fn terms(query: &str) -> Vec<String> {
    let mut terms: Vec<String> = query
        .split_whitespace()
        .map(|t| fold(t).text)
        .filter(|t| !t.is_empty())
        .collect();
    terms.sort();
    terms.dedup();
    terms
}

/// Tramos (bytes del texto original) donde aparece alguna palabra.
pub fn highlights(text: &str, terms: &[String]) -> Vec<Range<usize>> {
    let folded = fold(text);
    let mut ranges: Vec<Range<usize>> = Vec::new();
    for term in terms {
        let mut from = 0;
        while let Some(pos) = folded.text[from..].find(term.as_str()) {
            let start = from + pos;
            let end = start + term.len();
            ranges.push(folded.map[start]..original_end(&folded, text, end));
            from = end;
        }
    }
    ranges.sort_by_key(|r| r.start);
    // Une los tramos que se solapan.
    let mut merged: Vec<Range<usize>> = Vec::new();
    for range in ranges {
        match merged.last_mut() {
            Some(last) if range.start <= last.end => last.end = last.end.max(range.end),
            _ => merged.push(range),
        }
    }
    merged
}

/// Byte original donde termina la coincidencia que acaba en `end` (plegado).
fn original_end(folded: &Folded, text: &str, end: usize) -> usize {
    if end >= folded.text.len() {
        return text.len();
    }
    // El byte siguiente pertenece al carácter siguiente (o al mismo, si un
    // carácter se plegó en varios: entonces se incluye entero).
    let next = folded.map[end];
    let last = folded.map[end - 1];
    if next == last {
        last + text[last..].chars().next().map_or(0, char::len_utf8)
    } else {
        next
    }
}

fn contains_all(folded: &str, terms: &[String]) -> bool {
    terms.iter().all(|t| folded.contains(t.as_str()))
}

/// Fragmento de `text` alrededor de la primera coincidencia, en una línea.
pub fn snippet(text: &str, terms: &[String]) -> String {
    let flat: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let folded = fold(&flat);
    let first = terms
        .iter()
        .filter_map(|t| folded.text.find(t.as_str()))
        .min()
        .map(|i| folded.map[i])
        .unwrap_or(0);
    let lead_start = flat[..first]
        .char_indices()
        .rev()
        .nth(SNIPPET_LEAD.saturating_sub(1))
        .map_or(0, |(i, _)| i);
    // Empieza en un límite de palabra si lo hay cerca.
    let start = if lead_start == 0 {
        0
    } else {
        flat[lead_start..first]
            .find(' ')
            .map_or(lead_start, |i| lead_start + i + 1)
    };
    let end = flat[start..]
        .char_indices()
        .nth(SNIPPET_CHARS)
        .map_or(flat.len(), |(i, _)| start + i);
    let mut out = String::new();
    if start > 0 {
        out.push('…');
    }
    out.push_str(&flat[start..end]);
    if end < flat.len() {
        out.push('…');
    }
    out
}

/// Conversación candidata con sus mensajes (id, texto) en orden.
pub struct Candidate {
    pub conversation: Conversation,
    pub messages: Vec<(String, String)>,
}

/// Filtra y ordena: primero las que coinciden en el título, luego las más recientes.
pub fn rank(candidates: Vec<Candidate>, terms: &[String]) -> Vec<SearchHit> {
    if terms.is_empty() {
        return Vec::new();
    }
    let mut hits: Vec<(bool, SearchHit)> = Vec::new();
    for candidate in candidates {
        let title = fold(&candidate.conversation.title).text;
        let folded: Vec<String> = candidate
            .messages
            .iter()
            .map(|(_, text)| fold(text).text)
            .collect();
        // Todas las palabras tienen que estar en algún sitio de la conversación.
        let everywhere = terms
            .iter()
            .all(|t| title.contains(t.as_str()) || folded.iter().any(|m| m.contains(t.as_str())));
        if !everywhere {
            continue;
        }
        // El mensaje con más palabras de la consulta (el primero si empatan).
        let best = folded
            .iter()
            .enumerate()
            .map(|(i, m)| (terms.iter().filter(|t| m.contains(t.as_str())).count(), i))
            .filter(|(n, _)| *n > 0)
            .max_by(|a, b| a.0.cmp(&b.0).then(b.1.cmp(&a.1)));
        let (message_id, snippet) = match best {
            Some((_, i)) => {
                let (id, text) = &candidate.messages[i];
                (Some(id.clone()), self::snippet(text, terms))
            }
            None => (
                None,
                candidate
                    .messages
                    .first()
                    .map(|(_, text)| self::snippet(text, &[]))
                    .unwrap_or_default(),
            ),
        };
        hits.push((
            contains_all(&title, terms),
            SearchHit {
                conversation: candidate.conversation,
                message_id,
                snippet,
            },
        ));
    }
    hits.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| b.1.conversation.created_at.cmp(&a.1.conversation.created_at))
    });
    hits.into_iter()
        .take(MAX_RESULTS)
        .map(|(_, hit)| hit)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::models::ConversationMode;

    fn conv(id: &str, title: &str, date: &str) -> Conversation {
        Conversation {
            id: id.into(),
            mode: ConversationMode::Chat,
            title: title.into(),
            workspace_path: None,
            created_at: date.into(),
        }
    }

    #[test]
    fn folds_case_and_accents() {
        let terms = terms("  CANCIÓN  cancion Nino ");
        assert_eq!(terms, vec!["cancion".to_string(), "nino".to_string()]);
        let text = "Una Canción para el niño";
        let ranges = highlights(text, &terms);
        let found: Vec<&str> = ranges.iter().map(|r| &text[r.clone()]).collect();
        assert_eq!(found, vec!["Canción", "niño"]);
    }

    #[test]
    fn snippet_centres_on_the_match() {
        let text = format!("{} la palabra clave aparece aquí\n\ny sigue", "relleno ".repeat(30));
        let s = snippet(&text, &terms("clave"));
        assert!(s.starts_with('…'));
        assert!(s.contains("palabra clave aparece aquí y sigue"));
        assert!(!s.contains('\n'));
        assert_eq!(snippet("corto", &terms("nada")), "corto");
    }

    #[test]
    fn ranks_title_matches_first_and_needs_every_word() {
        let candidates = vec![
            Candidate {
                conversation: conv("a", "Notas", "2026-11-28"),
                messages: vec![
                    ("m1".into(), "hablamos de rust".into()),
                    ("m2".into(), "rust y gpui juntos".into()),
                ],
            },
            Candidate {
                conversation: conv("b", "Rust en GPUI", "2026-01-01"),
                messages: vec![("m3".into(), "hola".into())],
            },
            Candidate {
                conversation: conv("c", "Otra", "2026-11-27"),
                messages: vec![("m4".into(), "sólo rust".into())],
            },
        ];
        let hits = rank(candidates, &terms("gpui rust"));
        let ids: Vec<&str> = hits.iter().map(|h| h.conversation.id.as_str()).collect();
        assert_eq!(ids, vec!["b", "a"]);
        assert_eq!(hits[0].message_id, None);
        assert_eq!(hits[1].message_id.as_deref(), Some("m2"));
    }
}
