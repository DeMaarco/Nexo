//! Editar o regenerar un mensaje sustituye todo lo que venía después. Lo
//! sustituido se guarda hasta saber que la respuesta nueva ha llegado: si falla,
//! o la app se cierra a medias, la conversación vuelve a quedar como estaba.

use std::collections::HashSet;
use std::fs::{File, OpenOptions};
use std::path::Path;

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use super::models::{MessageBody, Role};
use super::{Db, DbResult, err};

#[derive(Serialize, Deserialize)]
struct MessageRow {
    id: String,
    role: String,
    content: String,
    provider: Option<String>,
    model: Option<String>,
    created_at: String,
}

#[derive(Serialize, Deserialize)]
struct AttachmentRow {
    id: String,
    message_id: String,
    kind: String,
    file_path: String,
    mime_type: String,
}

#[derive(Serialize, Deserialize)]
struct ArtifactRow {
    id: String,
    message_id: String,
    kind: String,
    title: String,
    payload_json: Option<String>,
    file_path: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct SummaryRow {
    summary: String,
    last_message_id: String,
    summarized: i64,
    created_at: String,
}

#[derive(Serialize, Deserialize)]
struct Backup {
    /// Mensaje del usuario desde el que se vuelve a responder.
    anchor_id: String,
    anchor_content: String,
    /// Título anterior, si se cambió.
    title: Option<String>,
    /// Mensajes que no se han tocado: el ancla y los anteriores.
    kept: Vec<String>,
    messages: Vec<MessageRow>,
    attachments: Vec<AttachmentRow>,
    artifacts: Vec<ArtifactRow>,
    summary: Option<SummaryRow>,
}

/// Cómo acabó una sustitución.
#[derive(Debug, PartialEq)]
pub enum Rewind {
    /// No había ninguna pendiente.
    None,
    /// Se conserva la respuesta nueva.
    Kept,
    /// Se recuperó lo anterior. Si era una edición, el texto nuevo queda
    /// guardado (ver `take_rewind_draft`).
    Restored,
}

impl Db {
    /// Aparta lo posterior a `anchor_id` para volver a responderle, y reescribe
    /// ese mensaje (y el título) si se indica. Se hace todo o nada. El hilo de
    /// Codex se olvida porque recuerda lo apartado, y el resumen también si
    /// cubría ese mensaje.
    pub fn begin_rewind(
        &self,
        conversation_id: &str,
        anchor_id: &str,
        body: Option<&MessageBody>,
        title: Option<&str>,
    ) -> DbResult<()> {
        let conn = self.lock();
        let tx = conn.unchecked_transaction().map_err(err)?;
        // Si quedó una sin resolver, primero se recupera.
        restore(&tx, conversation_id)?;
        // Un texto pendiente de una edición anterior ya no tiene sentido.
        tx.execute(
            "DELETE FROM rewind_drafts WHERE conversation_id = ?1",
            params![conversation_id],
        )
        .map_err(err)?;
        let mut messages = message_rows(&tx, conversation_id)?;
        let pos = messages
            .iter()
            .position(|m| m.id == anchor_id)
            .ok_or("El mensaje ya no existe")?;
        let summary = summary_row(&tx, conversation_id)?;
        let summary_covers = summary
            .as_ref()
            .and_then(|s| messages.iter().position(|m| m.id == s.last_message_id))
            .is_some_and(|end| end >= pos);
        let old_title = match title {
            Some(_) => tx
                .query_row(
                    "SELECT title FROM conversations WHERE id = ?1",
                    params![conversation_id],
                    |row| row.get::<_, String>(0),
                )
                .optional()
                .map_err(err)?,
            None => None,
        };
        let later = messages.split_off(pos + 1);
        let ids: HashSet<&str> = later.iter().map(|m| m.id.as_str()).collect();
        let attachments = attachment_rows(&tx, conversation_id)?
            .into_iter()
            .filter(|a| ids.contains(a.message_id.as_str()))
            .collect();
        let artifacts = artifact_rows(&tx, conversation_id)?
            .into_iter()
            .filter(|a| ids.contains(a.message_id.as_str()))
            .collect();
        drop(ids);
        let backup = Backup {
            anchor_id: anchor_id.to_string(),
            anchor_content: messages[pos].content.clone(),
            title: old_title,
            kept: messages.into_iter().map(|m| m.id).collect(),
            messages: later,
            attachments,
            artifacts,
            summary,
        };
        let json = serde_json::to_string(&backup).map_err(|e| e.to_string())?;
        tx.execute(
            "INSERT INTO pending_rewinds (conversation_id, backup) VALUES (?1, ?2)",
            params![conversation_id, json],
        )
        .map_err(err)?;
        for message in &backup.messages {
            tx.execute("DELETE FROM messages WHERE id = ?1", params![message.id])
                .map_err(err)?;
        }
        if let Some(body) = body {
            tx.execute(
                "UPDATE messages SET content = ?2 WHERE id = ?1",
                params![anchor_id, body.to_json()],
            )
            .map_err(err)?;
        }
        if let Some(title) = title {
            tx.execute(
                "UPDATE conversations SET title = ?2 WHERE id = ?1",
                params![conversation_id, title],
            )
            .map_err(err)?;
        }
        forget_sessions(&tx, conversation_id)?;
        if summary_covers {
            delete_summary(&tx, conversation_id)?;
        }
        tx.commit().map_err(err)
    }

    /// Al terminar el turno: la respuesta nueva se queda si no falló y trae
    /// algo; si no, vuelve lo anterior.
    pub fn settle_rewind(&self, conversation_id: &str, failed: bool) -> DbResult<Rewind> {
        let conn = self.lock();
        let tx = conn.unchecked_transaction().map_err(err)?;
        let Some(backup) = pending(&tx, conversation_id)? else {
            return Ok(Rewind::None);
        };
        let outcome = if !failed && has_reply(&tx, conversation_id, &backup)? {
            delete_pending(&tx, conversation_id)?;
            Rewind::Kept
        } else {
            restore(&tx, conversation_id)?
        };
        tx.commit().map_err(err)?;
        Ok(outcome)
    }

    /// Texto de una edición que no llegó a tener respuesta, como (mensaje,
    /// texto). Se entrega una sola vez.
    pub fn take_rewind_draft(&self, conversation_id: &str) -> DbResult<Option<(String, String)>> {
        self.lock()
            .query_row(
                "DELETE FROM rewind_drafts WHERE conversation_id = ?1
                 RETURNING message_id, text",
                params![conversation_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(err)
    }

    /// Se llama al arrancar: si no hay otro Nexo abierto, deshace las
    /// sustituciones a medias (con otro abierto, pueden ser respuestas que se
    /// están escribiendo ahora). Devuelve el candado que marca esta instancia,
    /// para conservarlo mientras la app esté abierta.
    pub fn recover_if_alone(&self, lock_path: &Path) -> DbResult<File> {
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(lock_path)
            .map_err(|e| e.to_string())?;
        let mut recovered = Ok(());
        if lock.try_lock().is_ok() {
            recovered = self.restore_pending_rewinds();
            lock.unlock().map_err(|e| e.to_string())?;
        }
        lock.lock_shared().map_err(|e| e.to_string())?;
        recovered.map(|_| lock)
    }

    fn restore_pending_rewinds(&self) -> DbResult<()> {
        let ids: Vec<String> = {
            let conn = self.lock();
            let mut stmt = conn
                .prepare("SELECT conversation_id FROM pending_rewinds")
                .map_err(err)?;
            let rows = stmt.query_map([], |row| row.get(0)).map_err(err)?;
            rows.collect::<Result<_, _>>().map_err(err)?
        };
        let mut failure = Ok(());
        for id in ids {
            // Cada conversación por separado: una copia dañada no frena a las demás.
            if let Err(e) = self.settle_rewind(&id, true) {
                failure = Err(e);
            }
        }
        failure
    }

    /// Archivos que usan los mensajes apartados: de una conversación, o de todas.
    pub fn pending_rewind_files(&self, conversation_id: Option<&str>) -> DbResult<Vec<String>> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare(
                "SELECT backup FROM pending_rewinds WHERE ?1 IS NULL OR conversation_id = ?1",
            )
            .map_err(err)?;
        let rows = stmt
            .query_map(params![conversation_id], |row| row.get::<_, String>(0))
            .map_err(err)?;
        let mut files = Vec::new();
        for row in rows {
            let backup: Backup =
                serde_json::from_str(&row.map_err(err)?).map_err(|e| e.to_string())?;
            files.extend(backup.attachments.into_iter().map(|a| a.file_path));
            files.extend(backup.artifacts.into_iter().filter_map(|a| a.file_path));
        }
        Ok(files)
    }
}

fn pending(conn: &Connection, conversation_id: &str) -> DbResult<Option<Backup>> {
    let json: Option<String> = conn
        .query_row(
            "SELECT backup FROM pending_rewinds WHERE conversation_id = ?1",
            params![conversation_id],
            |row| row.get(0),
        )
        .optional()
        .map_err(err)?;
    json.map(|json| serde_json::from_str(&json).map_err(|e| e.to_string()))
        .transpose()
}

fn delete_pending(conn: &Connection, conversation_id: &str) -> DbResult<()> {
    conn.execute(
        "DELETE FROM pending_rewinds WHERE conversation_id = ?1",
        params![conversation_id],
    )
    .map_err(err)?;
    Ok(())
}

/// ¿Llegó una respuesta con la que sustituir lo anterior? Cuenta un texto (que
/// no sea el que precede a una herramienta) o un artefacto. Pensar o pedir una
/// herramienta no basta: al detener ahí todavía no hay respuesta. Tampoco una
/// respuesta cortada.
fn has_reply(conn: &Connection, conversation_id: &str, backup: &Backup) -> DbResult<bool> {
    let artifacts = artifact_rows(conn, conversation_id)?;
    Ok(message_rows(conn, conversation_id)?
        .iter()
        .filter(|m| !backup.kept.contains(&m.id) && Role::parse(&m.role) == Role::Assistant)
        .any(|m| {
            let body = MessageBody::from_json(&m.content);
            (!body.text.trim().is_empty()
                && body.tool_calls.is_empty()
                && body.incomplete.is_none())
                || artifacts.iter().any(|a| a.message_id == m.id)
        }))
}

fn restore(conn: &Connection, conversation_id: &str) -> DbResult<Rewind> {
    let Some(backup) = pending(conn, conversation_id)? else {
        return Ok(Rewind::None);
    };
    for message in message_rows(conn, conversation_id)? {
        if !backup.kept.contains(&message.id) {
            conn.execute("DELETE FROM messages WHERE id = ?1", params![message.id])
                .map_err(err)?;
        }
    }
    let current: Option<String> = conn
        .query_row(
            "SELECT content FROM messages WHERE id = ?1",
            params![backup.anchor_id],
            |row| row.get(0),
        )
        .optional()
        .map_err(err)?;
    // Si era una edición, el texto nuevo no se pierde.
    if let Some(content) = current.filter(|content| *content != backup.anchor_content) {
        conn.execute(
            "INSERT OR REPLACE INTO rewind_drafts (conversation_id, message_id, text)
             VALUES (?1, ?2, ?3)",
            params![
                conversation_id,
                backup.anchor_id,
                MessageBody::from_json(&content).text
            ],
        )
        .map_err(err)?;
    }
    conn.execute(
        "UPDATE messages SET content = ?2 WHERE id = ?1",
        params![backup.anchor_id, backup.anchor_content],
    )
    .map_err(err)?;
    if let Some(title) = &backup.title {
        conn.execute(
            "UPDATE conversations SET title = ?2 WHERE id = ?1",
            params![conversation_id, title],
        )
        .map_err(err)?;
    }
    for m in &backup.messages {
        conn.execute(
            "INSERT INTO messages (id, conversation_id, role, content, provider, model, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![m.id, conversation_id, m.role, m.content, m.provider, m.model, m.created_at],
        )
        .map_err(err)?;
    }
    for a in &backup.attachments {
        conn.execute(
            "INSERT INTO attachments (id, message_id, kind, file_path, mime_type)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![a.id, a.message_id, a.kind, a.file_path, a.mime_type],
        )
        .map_err(err)?;
    }
    for a in &backup.artifacts {
        conn.execute(
            "INSERT INTO artifacts (id, message_id, kind, title, payload_json, file_path)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![a.id, a.message_id, a.kind, a.title, a.payload_json, a.file_path],
        )
        .map_err(err)?;
    }
    delete_summary(conn, conversation_id)?;
    if let Some(s) = &backup.summary {
        conn.execute(
            "INSERT INTO conversation_summaries
                 (conversation_id, summary, last_message_id, summarized, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![conversation_id, s.summary, s.last_message_id, s.summarized, s.created_at],
        )
        .map_err(err)?;
    }
    // Las sesiones abiertas durante el intento recuerdan la respuesta descartada.
    forget_sessions(conn, conversation_id)?;
    delete_pending(conn, conversation_id)?;
    Ok(Rewind::Restored)
}

fn forget_sessions(conn: &Connection, conversation_id: &str) -> DbResult<()> {
    for table in ["codex_threads", "agent_sessions"] {
        conn.execute(
            &format!("DELETE FROM {table} WHERE conversation_id = ?1"),
            params![conversation_id],
        )
        .map_err(err)?;
    }
    Ok(())
}

fn delete_summary(conn: &Connection, conversation_id: &str) -> DbResult<()> {
    conn.execute(
        "DELETE FROM conversation_summaries WHERE conversation_id = ?1",
        params![conversation_id],
    )
    .map_err(err)?;
    Ok(())
}

fn summary_row(conn: &Connection, conversation_id: &str) -> DbResult<Option<SummaryRow>> {
    conn.query_row(
        "SELECT summary, last_message_id, summarized, created_at
         FROM conversation_summaries WHERE conversation_id = ?1",
        params![conversation_id],
        |row| {
            Ok(SummaryRow {
                summary: row.get(0)?,
                last_message_id: row.get(1)?,
                summarized: row.get(2)?,
                created_at: row.get(3)?,
            })
        },
    )
    .optional()
    .map_err(err)
}

fn message_rows(conn: &Connection, conversation_id: &str) -> DbResult<Vec<MessageRow>> {
    let mut stmt = conn
        .prepare(
            "SELECT id, role, content, provider, model, created_at
             FROM messages WHERE conversation_id = ?1 ORDER BY created_at ASC, rowid ASC",
        )
        .map_err(err)?;
    let rows = stmt
        .query_map(params![conversation_id], |row| {
            Ok(MessageRow {
                id: row.get(0)?,
                role: row.get(1)?,
                content: row.get(2)?,
                provider: row.get(3)?,
                model: row.get(4)?,
                created_at: row.get(5)?,
            })
        })
        .map_err(err)?;
    rows.collect::<Result<_, _>>().map_err(err)
}

fn attachment_rows(conn: &Connection, conversation_id: &str) -> DbResult<Vec<AttachmentRow>> {
    let mut stmt = conn
        .prepare(
            "SELECT a.id, a.message_id, a.kind, a.file_path, a.mime_type
             FROM attachments a JOIN messages m ON m.id = a.message_id
             WHERE m.conversation_id = ?1 ORDER BY a.rowid ASC",
        )
        .map_err(err)?;
    let rows = stmt
        .query_map(params![conversation_id], |row| {
            Ok(AttachmentRow {
                id: row.get(0)?,
                message_id: row.get(1)?,
                kind: row.get(2)?,
                file_path: row.get(3)?,
                mime_type: row.get(4)?,
            })
        })
        .map_err(err)?;
    rows.collect::<Result<_, _>>().map_err(err)
}

fn artifact_rows(conn: &Connection, conversation_id: &str) -> DbResult<Vec<ArtifactRow>> {
    let mut stmt = conn
        .prepare(
            "SELECT a.id, a.message_id, a.kind, a.title, a.payload_json, a.file_path
             FROM artifacts a JOIN messages m ON m.id = a.message_id
             WHERE m.conversation_id = ?1 ORDER BY a.rowid ASC",
        )
        .map_err(err)?;
    let rows = stmt
        .query_map(params![conversation_id], |row| {
            Ok(ArtifactRow {
                id: row.get(0)?,
                message_id: row.get(1)?,
                kind: row.get(2)?,
                title: row.get(3)?,
                payload_json: row.get(4)?,
                file_path: row.get(5)?,
            })
        })
        .map_err(err)?;
    rows.collect::<Result<_, _>>().map_err(err)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::models::{ArtifactKind, AttachmentKind, ConversationMode};

    /// Todo lo que se puede perder, en orden.
    fn snapshot(db: &Db, id: &str) -> Vec<String> {
        let conn = db.lock();
        let title: String = conn
            .query_row(
                "SELECT title FROM conversations WHERE id = ?1",
                params![id],
                |row| row.get(0),
            )
            .unwrap();
        let mut all = vec![title];
        for m in message_rows(&conn, id).unwrap() {
            all.push(serde_json::to_string(&m).unwrap());
        }
        for a in attachment_rows(&conn, id).unwrap() {
            all.push(serde_json::to_string(&a).unwrap());
        }
        for a in artifact_rows(&conn, id).unwrap() {
            all.push(serde_json::to_string(&a).unwrap());
        }
        if let Some(s) = summary_row(&conn, id).unwrap() {
            all.push(serde_json::to_string(&s).unwrap());
        }
        all
    }

    #[test]
    fn a_failed_rerun_gives_back_everything() {
        let path = std::env::temp_dir().join(format!("nexo-rewind-{}.db", uuid::Uuid::new_v4()));
        let db = Db::open(&path).unwrap();
        let id = db
            .create_conversation(ConversationMode::Chat, "Título bueno", None)
            .unwrap()
            .id;
        let add = |role, text: &str| {
            db.insert_message(&id, role, &MessageBody::text(text), None, None)
                .unwrap()
                .id
        };
        let first = add(Role::User, "uno");
        let reply = add(Role::Assistant, "respuesta uno");
        let second = add(Role::User, "dos");
        let last = add(Role::Assistant, "respuesta dos");
        db.insert_attachment(&second, AttachmentKind::Document, "C:/a.txt", "text/plain")
            .unwrap();
        db.insert_artifact(&last, ArtifactKind::Image, "foto", None, Some("C:/foto.png"))
            .unwrap();
        db.set_summary(&id, "resumen", &reply, 2).unwrap();
        let before = snapshot(&db, &id);
        let edited = MessageBody::text("uno cambiado");

        // Falla sin respuesta: vuelve todo, y se conserva el texto editado.
        db.begin_rewind(&id, &first, Some(&edited), Some("Título nuevo"))
            .unwrap();
        assert_eq!(db.messages(&id).unwrap().len(), 1);
        assert!(db.summary(&id).is_none());
        let files = db.pending_rewind_files(Some(&id)).unwrap();
        assert_eq!(files, ["C:/a.txt", "C:/foto.png"]);
        assert_eq!(db.settle_rewind(&id, false).unwrap(), Rewind::Restored);
        assert_eq!(snapshot(&db, &id), before);
        assert_eq!(
            db.take_rewind_draft(&id).unwrap(),
            Some((first.clone(), "uno cambiado".to_string()))
        );
        assert_eq!(db.take_rewind_draft(&id).unwrap(), None);

        // Se detiene mientras piensa o usa una herramienta: aún no hay respuesta.
        db.begin_rewind(&id, &first, None, None).unwrap();
        let working = MessageBody {
            text: "Voy a buscarlo".into(),
            tool_calls: vec![crate::providers::ToolCall {
                id: "c".into(),
                name: "web_search".into(),
                arguments: serde_json::json!({}),
                thought_signature: None,
            }],
            ..Default::default()
        };
        db.insert_message(&id, Role::Assistant, &working, None, None)
            .unwrap();
        let thinking = MessageBody {
            steps: vec![serde_json::from_value(serde_json::json!({
                "kind": "think", "title": "Pensando", "status": "done"
            }))
            .unwrap()],
            stopped: true,
            ..Default::default()
        };
        db.insert_message(&id, Role::Assistant, &thinking, None, None)
            .unwrap();
        assert_eq!(db.settle_rewind(&id, false).unwrap(), Rewind::Restored);
        assert_eq!(snapshot(&db, &id), before);
        assert_eq!(db.take_rewind_draft(&id).unwrap(), None);

        // Falla a medias: la respuesta incompleta no sustituye a la anterior.
        db.begin_rewind(&id, &second, None, None).unwrap();
        add(Role::Assistant, "a medi");
        assert_eq!(db.settle_rewind(&id, true).unwrap(), Rewind::Restored);
        assert_eq!(snapshot(&db, &id), before);

        // Una respuesta marcada como cortada no cuenta ni sin aviso de fallo.
        db.begin_rewind(&id, &second, None, None).unwrap();
        let cut = MessageBody {
            text: "a medi".into(),
            incomplete: Some("cortada".into()),
            ..Default::default()
        };
        db.insert_message(&id, Role::Assistant, &cut, None, None)
            .unwrap();
        assert_eq!(db.settle_rewind(&id, false).unwrap(), Rewind::Restored);
        assert_eq!(snapshot(&db, &id), before);

        // La app se cierra durante la respuesta.
        db.begin_rewind(&id, &first, Some(&edited), None).unwrap();
        add(Role::Assistant, "cortada");
        drop(db);
        let db = Db::open(&path).unwrap();
        let lock = path.with_extension("lock");
        // Con otro Nexo abierto no se toca: puede estar escribiéndola él.
        let other = File::create(&lock).unwrap();
        other.lock_shared().unwrap();
        drop(db.recover_if_alone(&lock).unwrap());
        assert_eq!(db.messages(&id).unwrap().len(), 2);
        drop(other);
        let instance = db.recover_if_alone(&lock).unwrap();
        assert_eq!(snapshot(&db, &id), before);
        assert!(db.take_rewind_draft(&id).unwrap().is_some());
        drop(instance);

        // Llega la respuesta nueva: se queda y no hay nada que recuperar.
        db.begin_rewind(&id, &second, None, None).unwrap();
        db.insert_message(&id, Role::Assistant, &MessageBody::text("otra"), None, None)
            .unwrap();
        assert_eq!(db.settle_rewind(&id, false).unwrap(), Rewind::Kept);
        assert_eq!(db.settle_rewind(&id, true).unwrap(), Rewind::None);
        let texts: Vec<String> = db
            .messages(&id)
            .unwrap()
            .into_iter()
            .map(|m| m.body.text)
            .collect();
        assert_eq!(texts, ["uno", "respuesta uno", "dos", "otra"]);

        // Borrar el chat también borra la copia pendiente.
        db.begin_rewind(&id, &first, None, None).unwrap();
        db.delete_conversation(&id).unwrap();
        assert!(db.pending_rewind_files(None).unwrap().is_empty());
        drop(db);
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(&lock);
    }
}
