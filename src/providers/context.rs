//! Uso de la ventana de contexto y autocompactado (Modo Código).
//!
//! Los tokens se estiman (≈ 4 caracteres por token): ningún proveedor ofrece
//! un contador común y barato. Al pasar de [`COMPACT_AT`], la parte antigua de
//! la conversación se resume con el propio modelo y se guarda en SQLite; a
//! partir de ahí se envía el resumen seguido de los mensajes recientes.

use futures::StreamExt;

use super::{
    ChatMessage, ChatRequest, ContentPart, ModelInfo, StreamEvent, TokenUsage, ToolSpec, codex,
    create_provider, message_to_chat,
};
use crate::db::Db;
use crate::db::models::{ProviderKind, Role};

/// Fracción de la ventana a partir de la cual se compacta.
pub const COMPACT_AT: f32 = 0.75;
/// Tras compactar, los mensajes recientes que se conservan ocupan como mucho esto.
const KEEP_RATIO: f32 = 0.25;
/// El texto que se resume no pasa de esta fracción de la ventana.
const SUMMARY_INPUT_RATIO: f32 = 0.5;
const IMAGE_TOKENS: usize = 1_000;
const MESSAGE_OVERHEAD: usize = 4;
const TOOL_RESULT_CHARS: usize = 1_500;
const TOOL_ARGS_CHARS: usize = 300;

/// Encabezado con el que el resumen entra en el historial.
pub const SUMMARY_HEADER: &str =
    "[Resumen de la conversación anterior, compactada automáticamente por Nexo]";

const SUMMARY_INSTRUCTIONS: &str = "Resume esta conversación de programación para que otro \
asistente pueda continuar el trabajo sin ver el historial completo. Incluye, en este orden: \
el objetivo del usuario y lo que sigue pendiente; las decisiones tomadas; los archivos \
creados o modificados (con su ruta) y qué se cambió; los comandos relevantes y su resultado; \
los errores sin resolver; y los próximos pasos. Conserva los datos exactos que hagan falta \
(rutas, nombres, valores, mensajes de error). Si hay un resumen previo, intégralo. Sé conciso, \
escribe en el idioma de la conversación y responde sólo con el resumen.";

pub fn estimate_text(text: &str) -> usize {
    text.chars().count().div_ceil(4)
}

pub fn estimate_message(message: &ChatMessage) -> usize {
    let parts: usize = message
        .parts
        .iter()
        .map(|part| match part {
            ContentPart::Text(text) => estimate_text(text),
            ContentPart::Image { .. } => IMAGE_TOKENS,
        })
        .sum();
    let calls: usize = message
        .tool_calls
        .iter()
        .map(|call| estimate_text(&call.name) + estimate_text(&call.arguments.to_string()))
        .sum();
    parts + calls + MESSAGE_OVERHEAD
}

pub fn estimate_tools(tools: &[ToolSpec]) -> usize {
    tools
        .iter()
        .map(|t| {
            estimate_text(t.name)
                + estimate_text(t.description)
                + estimate_text(&t.parameters.to_string())
        })
        .sum()
}

/// Ventana de contexto del modelo: el dato que publica el proveedor (Anthropic,
/// Gemini, OpenRouter) o los metadatos de OpenAI que guarda Codex. Sólo si no
/// hay ninguno se usa el límite documentado de la familia.
pub fn context_window(provider: ProviderKind, model: &str, info: Option<&ModelInfo>) -> usize {
    if let Some(window) = info.and_then(|i| i.context_window).filter(|w| *w > 0) {
        return window;
    }
    if matches!(provider, ProviderKind::ChatGpt | ProviderKind::OpenAi)
        && let Some(window) = codex::model_total_window(model)
    {
        return window;
    }
    let model = model.to_ascii_lowercase();
    match provider {
        ProviderKind::Anthropic => 200_000,
        ProviderKind::Gemini => 1_048_576,
        ProviderKind::ChatGpt => 400_000,
        ProviderKind::GoogleAccount => 1_048_576,
        ProviderKind::OpenAi | ProviderKind::OpenRouter => {
            if model.contains("gpt-4.1") {
                1_047_576
            } else if model.contains("gpt-5") || model.contains("gpt-6") || model.contains("codex") {
                400_000
            } else if model.contains("claude") {
                200_000
            } else if model.contains("gemini") {
                1_048_576
            } else if model.starts_with('o') || model.contains("/o") {
                200_000
            } else {
                128_000
            }
        }
    }
}

/// Reparto estimado de la ventana de contexto.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ContextUsage {
    /// Instrucciones del sistema y definiciones de herramientas.
    pub system: usize,
    /// Resumen de la parte compactada.
    pub summary: usize,
    /// Mensajes que se envían tal cual.
    pub messages: usize,
    pub window: usize,
    /// Mensajes que cubre el resumen.
    pub summarized: usize,
}

impl ContextUsage {
    pub fn used(&self) -> usize {
        self.system + self.summary + self.messages
    }

    pub fn ratio(&self) -> f32 {
        if self.window == 0 {
            0.
        } else {
            self.used() as f32 / self.window as f32
        }
    }

    pub fn needs_compaction(&self) -> bool {
        self.ratio() > COMPACT_AT
    }
}

/// Mide el contexto que ocuparía el siguiente envío de una conversación.
pub fn measure(
    db: &Db,
    conversation_id: &str,
    system: &str,
    tools: &[ToolSpec],
    window: usize,
) -> ContextUsage {
    let history = super::build_history(db, conversation_id, true).unwrap_or_default();
    let summary = db.summary(conversation_id);
    let summary_tokens = summary
        .as_ref()
        .map_or(0, |s| estimate_text(&s.summary) + estimate_text(SUMMARY_HEADER));
    let total: usize = history.iter().map(estimate_message).sum();
    ContextUsage {
        system: estimate_text(system) + estimate_tools(tools),
        summary: summary_tokens,
        messages: total.saturating_sub(summary_tokens),
        window,
        summarized: summary.map_or(0, |s| s.summarized),
    }
}

/// Texto de un mensaje para el resumen, recortando resultados largos.
fn transcript_line(message: &ChatMessage) -> Option<String> {
    let speaker = match message.role {
        Role::User => "Usuario",
        Role::Assistant => "Asistente",
        Role::Tool => "Resultado de herramienta",
        Role::System => "Sistema",
    };
    let mut text = message.text();
    if message.role == Role::Tool && text.chars().count() > TOOL_RESULT_CHARS {
        text = text.chars().take(TOOL_RESULT_CHARS).collect::<String>() + " […]";
    }
    for call in &message.tool_calls {
        let args: String = call.arguments.to_string().chars().take(TOOL_ARGS_CHARS).collect();
        text.push_str(&format!("\n→ {}({args})", call.name));
    }
    let images = message
        .parts
        .iter()
        .filter(|p| matches!(p, ContentPart::Image { .. }))
        .count();
    if images > 0 {
        text.push_str(&format!("\n[{images} imagen(es) adjunta(s)]"));
    }
    (!text.trim().is_empty()).then(|| format!("{speaker}:\n{}", text.trim()))
}

/// Recorta el texto a resumir conservando el principio y, sobre todo, el final.
fn fit(text: String, max_chars: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= max_chars {
        return text;
    }
    let head = max_chars / 4;
    let tail = max_chars - head;
    let mut out: String = chars[..head].iter().collect();
    out.push_str("\n\n[… parte intermedia omitida …]\n\n");
    out.extend(&chars[chars.len() - tail..]);
    out
}

/// Pide el resumen al modelo; devuelve el texto y los tokens que costó.
async fn summarize(
    provider: ProviderKind,
    api_key: &str,
    model: &str,
    prompt: String,
) -> Result<(String, TokenUsage), String> {
    let (text, usage) =
        one_shot(provider, api_key, model, None, SUMMARY_INSTRUCTIONS, prompt).await?;
    if text.is_empty() {
        Err("El modelo no devolvió el resumen".into())
    } else {
        Ok((text, usage))
    }
}

/// Una petición de texto suelta, sin herramientas ni historial: devuelve la
/// respuesta (recortada) y los tokens que costó.
pub async fn one_shot(
    provider: ProviderKind,
    api_key: &str,
    model: &str,
    effort: Option<&str>,
    instructions: &str,
    prompt: String,
) -> Result<(String, TokenUsage), String> {
    if provider == ProviderKind::ChatGpt {
        return codex::complete_text_with_effort(model, effort, instructions, &prompt).await;
    }
    if provider == ProviderKind::GoogleAccount {
        return super::antigravity::complete_text_with_effort(model, effort, instructions, &prompt)
            .await;
    }
    let llm = create_provider(provider, api_key);
    llm.prepare().await;
    let mut stream = llm.chat_stream(ChatRequest {
        model: model.to_string(),
        system: Some(instructions.to_string()),
        messages: vec![ChatMessage {
            role: Role::User,
            parts: vec![ContentPart::Text(prompt)],
            tool_calls: Vec::new(),
            tool_call_id: None,
            tool_name: None,
        }],
        tools: Vec::new(),
        effort: None,
    });
    let mut text = String::new();
    let mut usage = TokenUsage::default();
    while let Some(event) = stream.next().await {
        match event {
            StreamEvent::TextDelta(delta) => text.push_str(&delta),
            StreamEvent::Usage(spent) => usage.add(&spent),
            StreamEvent::Error(error) => return Err(error),
            StreamEvent::Done => break,
            StreamEvent::ToolCall(_) => {}
        }
    }
    Ok((text.trim().to_string(), usage))
}

const TITLE_INSTRUCTIONS: &str = "Escribe un título breve (de 2 a 6 palabras) para esta \
    conversación, en el mismo idioma que el usuario. Responde sólo con el título: sin \
    comillas, sin punto final y sin explicaciones.";

/// Título corto para una conversación a partir de su primer intercambio.
pub async fn suggest_title(
    provider: ProviderKind,
    api_key: &str,
    model: &str,
    question: &str,
    answer: &str,
) -> Result<(String, TokenUsage), String> {
    let cut = |text: &str, max: usize| text.chars().take(max).collect::<String>();
    let prompt = format!(
        "Usuario:\n{}\n\nAsistente:\n{}",
        cut(question, 1200),
        cut(answer, 600)
    );
    let (text, usage) =
        one_shot(provider, api_key, model, Some("low"), TITLE_INSTRUCTIONS, prompt).await?;
    let title = clean_title(&text);
    if title.is_empty() {
        Err("El modelo no devolvió un título".into())
    } else {
        Ok((title, usage))
    }
}

/// Primera línea, sin comillas, prefijos ni punto final, y como mucho 60 caracteres.
fn clean_title(raw: &str) -> String {
    let line = raw.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
    let line = line
        .strip_prefix("Título:")
        .or_else(|| line.strip_prefix("Title:"))
        .unwrap_or(line)
        .trim_start_matches('#')
        .trim()
        .trim_matches(|c| matches!(c, '"' | '\'' | '«' | '»' | '“' | '”' | '*' | '`'))
        .trim_end_matches('.')
        .trim();
    let mut title: String = line.chars().take(60).collect();
    if line.chars().count() > 60
        && let Some(space) = title.rfind(' ')
    {
        title.truncate(space);
    }
    title
}

/// Resume la parte antigua de la conversación. Con `force` (botón «Compactar
/// ahora») sólo se conserva el último mensaje. Devuelve `false` si no hay nada
/// que compactar (p. ej. sólo queda el último mensaje).
pub async fn compact(
    db: &Db,
    conversation_id: &str,
    provider: ProviderKind,
    api_key: &str,
    model: &str,
    window: usize,
    force: bool,
) -> Result<bool, String> {
    let messages = db.messages(conversation_id)?;
    let attachments = db.attachments_for_conversation(conversation_id)?;
    let previous = db.summary(conversation_id);
    let start = previous
        .as_ref()
        .and_then(|s| messages.iter().position(|m| m.id == s.last_message_id))
        .map_or(0, |pos| pos + 1);
    let active = &messages[start..];
    let chats: Vec<ChatMessage> = active
        .iter()
        .map(|m| message_to_chat(m.clone(), &attachments, true))
        .collect();
    let tokens: Vec<usize> = chats.iter().map(estimate_message).collect();

    // Corte: lo más reciente que quepa en KEEP_RATIO, empezando en un mensaje
    // que no sea resultado de herramienta (para no separar llamada y resultado).
    let budget = if force { 0 } else { (window as f32 * KEEP_RATIO) as usize };
    let mut cut = chats.len();
    let mut kept = 0;
    for i in (0..chats.len()).rev() {
        kept += tokens[i];
        if kept > budget {
            break;
        }
        cut = i;
    }
    while cut < chats.len() && chats[cut].role == Role::Tool {
        cut += 1;
    }
    if cut >= chats.len() {
        // Ni el último mensaje cabe: se conserva el último que no sea un resultado.
        cut = (0..chats.len())
            .rev()
            .find(|&i| chats[i].role != Role::Tool)
            .unwrap_or(0);
    }
    if cut == 0 {
        return Ok(false);
    }

    let transcript = chats[..cut]
        .iter()
        .filter_map(transcript_line)
        .collect::<Vec<_>>()
        .join("\n\n");
    let max_chars = (window as f32 * SUMMARY_INPUT_RATIO) as usize * 4;
    let mut prompt = String::new();
    if let Some(previous) = &previous {
        prompt.push_str("Resumen previo:\n");
        prompt.push_str(&previous.summary);
        prompt.push_str("\n\n");
    }
    prompt.push_str("Conversación a resumir:\n\n");
    prompt.push_str(&fit(transcript, max_chars));

    let (summary, usage) = summarize(provider, api_key, model, prompt).await?;
    let _ = db.record_usage(provider, model, "compact", Some(conversation_id), &usage);
    let summarized = previous.map_or(0, |s| s.summarized) + cut;
    db.set_summary(conversation_id, &summary, &active[cut - 1].id, summarized)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles_are_cleaned() {
        assert_eq!(clean_title("\"Receta de paella valenciana.\""), "Receta de paella valenciana");
        assert_eq!(clean_title("Título: **Viaje a Japón**\nOtra línea"), "Viaje a Japón");
        assert_eq!(clean_title("\n\n# Plan de estudio\n"), "Plan de estudio");
        let long = clean_title(&"palabra ".repeat(20));
        assert!(long.chars().count() <= 60 && !long.ends_with(' '));
    }

    #[test]
    fn usage_ratio_and_threshold() {
        let usage = ContextUsage {
            system: 1_000,
            summary: 0,
            messages: 75_000,
            window: 100_000,
            summarized: 0,
        };
        assert!(usage.needs_compaction());
        assert!((usage.ratio() - 0.76).abs() < 1e-6);
        let small = ContextUsage {
            messages: 10_000,
            ..usage
        };
        assert!(!small.needs_compaction());
    }

    #[test]
    fn known_windows_win_over_estimates() {
        let mut info = ModelInfo::new("m", "m");
        assert_eq!(context_window(ProviderKind::Anthropic, "m", Some(&info)), 200_000);
        info.context_window = Some(50_000);
        assert_eq!(context_window(ProviderKind::Anthropic, "m", Some(&info)), 50_000);
    }

    #[test]
    fn compacted_history_starts_with_summary() {
        use crate::db::models::{ConversationMode, MessageBody};
        let db = Db::open(std::path::Path::new(":memory:")).unwrap();
        let conv = db
            .create_conversation(ConversationMode::Code, "t", None)
            .unwrap()
            .id;
        let mut ids = Vec::new();
        for (role, text) in [
            (Role::User, "uno"),
            (Role::Assistant, "dos"),
            (Role::User, "tres"),
            (Role::Assistant, "cuatro"),
        ] {
            ids.push(
                db.insert_message(&conv, role, &MessageBody::text(text), None, None)
                    .unwrap()
                    .id,
            );
        }
        // Resumen hasta «dos»: queda un mensaje del usuario con el resumen delante.
        db.set_summary(&conv, "RESUMEN", &ids[1], 2).unwrap();
        let history = crate::providers::build_history(&db, &conv, true).unwrap();
        assert_eq!(history.len(), 2);
        assert_eq!(history[0].role, Role::User);
        assert!(history[0].text().contains("RESUMEN"));
        assert!(history[0].text().contains("tres"));
        // Resumen hasta «tres»: el primero sería del asistente, así que va uno propio.
        db.set_summary(&conv, "RESUMEN 2", &ids[2], 3).unwrap();
        let history = crate::providers::build_history(&db, &conv, true).unwrap();
        assert_eq!(history.len(), 2);
        assert_eq!(history[0].role, Role::User);
        assert_eq!(history[1].role, Role::Assistant);
    }

    #[test]
    fn fit_keeps_head_and_tail() {
        let text = "a".repeat(100) + &"b".repeat(100);
        let out = fit(text, 40);
        assert!(out.starts_with("aaaaaaaaaa"));
        assert!(out.ends_with(&"b".repeat(30)));
    }
}
