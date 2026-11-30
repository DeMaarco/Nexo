pub mod models;
pub mod search;

use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};

use rusqlite::{Connection, params};

use models::*;

const MIGRATIONS: &str = r#"
PRAGMA foreign_keys = ON;

CREATE TABLE IF NOT EXISTS provider_keys (
    provider TEXT PRIMARY KEY,
    api_key TEXT NOT NULL,
    default_chat_model TEXT NOT NULL,
    default_image_model TEXT,
    enabled INTEGER NOT NULL DEFAULT 1
);

CREATE TABLE IF NOT EXISTS conversations (
    id TEXT PRIMARY KEY,
    mode TEXT NOT NULL,
    title TEXT NOT NULL,
    workspace_path TEXT,
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS messages (
    id TEXT PRIMARY KEY,
    conversation_id TEXT NOT NULL,
    role TEXT NOT NULL,
    content TEXT NOT NULL,
    provider TEXT,
    model TEXT,
    created_at TEXT NOT NULL,
    FOREIGN KEY (conversation_id) REFERENCES conversations(id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS attachments (
    id TEXT PRIMARY KEY,
    message_id TEXT NOT NULL,
    kind TEXT NOT NULL,
    file_path TEXT NOT NULL,
    mime_type TEXT NOT NULL,
    FOREIGN KEY (message_id) REFERENCES messages(id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS artifacts (
    id TEXT PRIMARY KEY,
    message_id TEXT NOT NULL,
    kind TEXT NOT NULL,
    title TEXT NOT NULL,
    payload_json TEXT,
    file_path TEXT,
    FOREIGN KEY (message_id) REFERENCES messages(id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS chat_workspaces (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS app_settings (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

-- Resumen de la parte antigua de una conversación (autocompactado del Modo Código).
CREATE TABLE IF NOT EXISTS conversation_summaries (
    conversation_id TEXT PRIMARY KEY,
    summary TEXT NOT NULL,
    last_message_id TEXT NOT NULL,
    summarized INTEGER NOT NULL,
    created_at TEXT NOT NULL,
    FOREIGN KEY (conversation_id) REFERENCES conversations(id) ON DELETE CASCADE
);

-- Tokens de cada respuesta de un modelo (panel de Gasto).
CREATE TABLE IF NOT EXISTS usage_events (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    created_at TEXT NOT NULL,
    provider TEXT NOT NULL,
    model TEXT NOT NULL,
    mode TEXT NOT NULL,
    conversation_id TEXT,
    input_tokens INTEGER NOT NULL,
    cached_tokens INTEGER NOT NULL,
    output_tokens INTEGER NOT NULL,
    reasoning_tokens INTEGER NOT NULL,
    cost_usd REAL
);
CREATE INDEX IF NOT EXISTS usage_events_created ON usage_events(created_at);

-- Precios por millón de tokens que el usuario fija a mano.
CREATE TABLE IF NOT EXISTS model_prices (
    provider TEXT NOT NULL,
    model TEXT NOT NULL,
    input REAL NOT NULL,
    cached REAL NOT NULL,
    output REAL NOT NULL,
    PRIMARY KEY (provider, model)
);

-- Hilo de Codex de cada conversación, para reanudarlo con su contexto
-- (comandos, archivos leídos…). `synced_message_id` es el último mensaje
-- que el hilo ya conoce.
CREATE TABLE IF NOT EXISTS codex_threads (
    conversation_id TEXT PRIMARY KEY,
    thread_id TEXT NOT NULL,
    synced_message_id TEXT,
    updated_at TEXT NOT NULL,
    FOREIGN KEY (conversation_id) REFERENCES conversations(id) ON DELETE CASCADE
);

-- Sesión de un agente externo (Antigravity) de cada conversación, como
-- `codex_threads` pero por proveedor.
CREATE TABLE IF NOT EXISTS agent_sessions (
    conversation_id TEXT NOT NULL,
    provider TEXT NOT NULL,
    session_id TEXT NOT NULL,
    synced_message_id TEXT,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (conversation_id, provider),
    FOREIGN KEY (conversation_id) REFERENCES conversations(id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS generated_images (
    id TEXT PRIMARY KEY,
    prompt TEXT NOT NULL,
    provider TEXT NOT NULL,
    model TEXT NOT NULL,
    file_path TEXT NOT NULL,
    width INTEGER,
    height INTEGER,
    created_at TEXT NOT NULL
);
"#;

pub type DbResult<T> = Result<T, String>;

fn err(e: rusqlite::Error) -> String {
    e.to_string()
}

fn add_column_if_missing(
    conn: &Connection,
    table: &str,
    column: &str,
    declaration: &str,
) -> DbResult<()> {
    let mut stmt = conn
        .prepare(&format!("PRAGMA table_info({table})"))
        .map_err(err)?;
    let exists = stmt
        .query_map([], |row| row.get::<_, String>(1))
        .map_err(err)?
        .filter_map(Result::ok)
        .any(|name| name == column);
    if !exists {
        conn.execute_batch(&format!(
            "ALTER TABLE {table} ADD COLUMN {column} {declaration}"
        ))
        .map_err(err)?;
    }
    Ok(())
}

pub fn new_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

pub fn now() -> String {
    chrono::Local::now().to_rfc3339()
}

/// Conexión SQLite compartida entre el hilo de UI y las tareas de Tokio.
#[derive(Clone)]
pub struct Db {
    conn: Arc<Mutex<Connection>>,
}

impl gpui::Global for Db {}

impl Db {
    pub fn open(path: &Path) -> DbResult<Self> {
        let conn = Connection::open(path).map_err(err)?;
        conn.execute_batch(MIGRATIONS).map_err(err)?;
        // Columnas añadidas después de la primera versión del esquema.
        for (table, column, declaration) in [
            ("generated_images", "options_json", "TEXT"),
            ("generated_images", "batch_id", "TEXT"),
            ("generated_images", "parent_id", "TEXT"),
            ("generated_images", "favorite", "INTEGER NOT NULL DEFAULT 0"),
        ] {
            add_column_if_missing(&conn, table, column, declaration)?;
        }
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    fn lock(&self) -> MutexGuard<'_, Connection> {
        self.conn
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    // ---------------------------------------------------------------- provider_keys

    pub fn provider_keys(&self) -> DbResult<Vec<ProviderKey>> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare(
                "SELECT provider, api_key, default_chat_model, default_image_model, enabled
                 FROM provider_keys",
            )
            .map_err(err)?;
        let rows = stmt
            .query_map([], |row| {
                let provider: String = row.get(0)?;
                Ok((
                    provider,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, i64>(4)?,
                ))
            })
            .map_err(err)?;
        let mut keys = Vec::new();
        for row in rows {
            let (provider, api_key, chat, image, enabled) = row.map_err(err)?;
            if let Some(provider) = ProviderKind::parse(&provider) {
                keys.push(ProviderKey {
                    provider,
                    api_key,
                    default_chat_model: chat,
                    default_image_model: image,
                    enabled: enabled != 0,
                });
            }
        }
        keys.sort_by_key(|k| ProviderKind::ALL.iter().position(|p| *p == k.provider));
        Ok(keys)
    }

    pub fn provider_key(&self, provider: ProviderKind) -> DbResult<Option<ProviderKey>> {
        Ok(self
            .provider_keys()?
            .into_iter()
            .find(|k| k.provider == provider))
    }

    pub fn upsert_provider_key(&self, key: &ProviderKey) -> DbResult<()> {
        self.lock()
            .execute(
                "INSERT INTO provider_keys (provider, api_key, default_chat_model, default_image_model, enabled)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(provider) DO UPDATE SET
                    api_key = excluded.api_key,
                    default_chat_model = excluded.default_chat_model,
                    default_image_model = excluded.default_image_model,
                    enabled = excluded.enabled",
                params![
                    key.provider.as_str(),
                    key.api_key,
                    key.default_chat_model,
                    key.default_image_model,
                    key.enabled as i64
                ],
            )
            .map_err(err)?;
        Ok(())
    }

    // ---------------------------------------------------------------- conversations

    pub fn create_conversation(
        &self,
        mode: ConversationMode,
        title: &str,
        workspace_path: Option<&str>,
    ) -> DbResult<Conversation> {
        let conversation = Conversation {
            id: new_id(),
            mode,
            title: title.to_string(),
            workspace_path: workspace_path.map(str::to_string),
            created_at: now(),
        };
        self.lock()
            .execute(
                "INSERT INTO conversations (id, mode, title, workspace_path, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    conversation.id,
                    conversation.mode.as_str(),
                    conversation.title,
                    conversation.workspace_path,
                    conversation.created_at
                ],
            )
            .map_err(err)?;
        Ok(conversation)
    }

    pub fn rename_conversation(&self, id: &str, title: &str) -> DbResult<()> {
        self.lock()
            .execute(
                "UPDATE conversations SET title = ?1 WHERE id = ?2",
                params![title, id],
            )
            .map_err(err)?;
        Ok(())
    }

    pub fn conversations(
        &self,
        mode: ConversationMode,
        workspace_path: Option<&str>,
    ) -> DbResult<Vec<Conversation>> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare(
                "SELECT id, mode, title, workspace_path, created_at FROM conversations
                 WHERE mode = ?1 AND workspace_path IS ?2
                 ORDER BY created_at DESC",
            )
            .map_err(err)?;
        let rows = stmt
            .query_map(params![mode.as_str(), workspace_path], |row| {
                Ok(Conversation {
                    id: row.get(0)?,
                    mode: ConversationMode::parse(&row.get::<_, String>(1)?),
                    title: row.get(2)?,
                    workspace_path: row.get(3)?,
                    created_at: row.get(4)?,
                })
            })
            .map_err(err)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(err)
    }

    /// Busca en los títulos y en los mensajes del usuario y del modelo. En el
    /// Modo Chat busca en todos los espacios; en el Modo Código, sólo en la
    /// carpeta `workspace_path`.
    pub fn search_conversations(
        &self,
        mode: ConversationMode,
        workspace_path: Option<&str>,
        query: &str,
    ) -> DbResult<Vec<search::SearchHit>> {
        let terms = search::terms(query);
        if terms.is_empty() {
            return Ok(Vec::new());
        }
        let scoped = mode == ConversationMode::Code;
        let conn = self.lock();
        let mut stmt = conn
            .prepare(
                "SELECT id, mode, title, workspace_path, created_at FROM conversations
                 WHERE mode = ?1 AND (?2 = 0 OR workspace_path IS ?3)",
            )
            .map_err(err)?;
        let conversations = stmt
            .query_map(params![mode.as_str(), scoped as i64, workspace_path], |row| {
                Ok(Conversation {
                    id: row.get(0)?,
                    mode: ConversationMode::parse(&row.get::<_, String>(1)?),
                    title: row.get(2)?,
                    workspace_path: row.get(3)?,
                    created_at: row.get(4)?,
                })
            })
            .map_err(err)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(err)?;
        let mut stmt = conn
            .prepare(
                "SELECT m.conversation_id, m.id, m.content FROM messages m
                 JOIN conversations c ON c.id = m.conversation_id
                 WHERE c.mode = ?1 AND (?2 = 0 OR c.workspace_path IS ?3)
                   AND m.role IN ('user', 'assistant')
                 ORDER BY m.created_at ASC, m.rowid ASC",
            )
            .map_err(err)?;
        let rows = stmt
            .query_map(params![mode.as_str(), scoped as i64, workspace_path], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })
            .map_err(err)?;
        let mut messages: std::collections::HashMap<String, Vec<(String, String)>> =
            std::collections::HashMap::new();
        for row in rows {
            let (conversation, id, content) = row.map_err(err)?;
            let text = MessageBody::from_json(&content).text;
            if !text.trim().is_empty() {
                messages.entry(conversation).or_default().push((id, text));
            }
        }
        let candidates = conversations
            .into_iter()
            .map(|conversation| search::Candidate {
                messages: messages.remove(&conversation.id).unwrap_or_default(),
                conversation,
            })
            .collect();
        Ok(search::rank(candidates, &terms))
    }

    /// Borra una conversación con sus mensajes, adjuntos y artefactos (en cascada).
    /// Devuelve las rutas de los adjuntos para borrar también los archivos copiados.
    pub fn delete_conversation(&self, id: &str) -> DbResult<Vec<String>> {
        let files = self
            .attachments_for_conversation(id)?
            .into_iter()
            .map(|a| a.file_path)
            .collect();
        self.lock()
            .execute("DELETE FROM conversations WHERE id = ?1", params![id])
            .map_err(err)?;
        Ok(files)
    }

    /// Mueve un chat del Modo Chat a otro espacio (`None` = General).
    pub fn move_conversation(&self, id: &str, workspace: Option<&str>) -> DbResult<()> {
        self.lock()
            .execute(
                "UPDATE conversations SET workspace_path = ?2 WHERE id = ?1 AND mode = 'chat'",
                params![id, workspace],
            )
            .map_err(err)?;
        Ok(())
    }

    // ---------------------------------------------------------------- chat_workspaces

    pub fn chat_workspaces(&self) -> DbResult<Vec<ChatWorkspace>> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare("SELECT id, name, created_at FROM chat_workspaces ORDER BY created_at ASC")
            .map_err(err)?;
        let rows = stmt
            .query_map([], |row| {
                Ok(ChatWorkspace {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    created_at: row.get(2)?,
                })
            })
            .map_err(err)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(err)
    }

    pub fn create_chat_workspace(&self, name: &str) -> DbResult<ChatWorkspace> {
        let workspace = ChatWorkspace {
            id: new_id(),
            name: name.to_string(),
            created_at: now(),
        };
        self.lock()
            .execute(
                "INSERT INTO chat_workspaces (id, name, created_at) VALUES (?1, ?2, ?3)",
                params![workspace.id, workspace.name, workspace.created_at],
            )
            .map_err(err)?;
        Ok(workspace)
    }

    pub fn rename_chat_workspace(&self, id: &str, name: &str) -> DbResult<()> {
        self.lock()
            .execute(
                "UPDATE chat_workspaces SET name = ?1 WHERE id = ?2",
                params![name, id],
            )
            .map_err(err)?;
        Ok(())
    }

    /// Borra un espacio de trabajo; sus conversaciones pasan al espacio General.
    pub fn delete_chat_workspace(&self, id: &str) -> DbResult<()> {
        let mut conn = self.lock();
        let tx = conn.transaction().map_err(err)?;
        tx.execute(
            "UPDATE conversations SET workspace_path = NULL
             WHERE mode = 'chat' AND workspace_path = ?1",
            params![id],
        )
        .map_err(err)?;
        tx.execute("DELETE FROM chat_workspaces WHERE id = ?1", params![id])
            .map_err(err)?;
        tx.commit().map_err(err)
    }

    /// Número de conversaciones de un espacio de trabajo del Modo Chat.
    pub fn chat_workspace_size(&self, id: &str) -> usize {
        self.lock()
            .query_row(
                "SELECT COUNT(*) FROM conversations WHERE mode = 'chat' AND workspace_path = ?1",
                params![id],
                |row| row.get::<_, i64>(0),
            )
            .map(|n| n as usize)
            .unwrap_or(0)
    }

    // ---------------------------------------------------------------- app_settings

    pub fn setting(&self, key: &str) -> Option<String> {
        self.lock()
            .query_row(
                "SELECT value FROM app_settings WHERE key = ?1",
                params![key],
                |row| row.get(0),
            )
            .ok()
    }

    pub fn set_setting(&self, key: &str, value: &str) -> DbResult<()> {
        self.lock()
            .execute(
                "INSERT INTO app_settings (key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![key, value],
            )
            .map_err(err)?;
        Ok(())
    }

    // ---------------------------------------------------------------- messages

    pub fn insert_message(
        &self,
        conversation_id: &str,
        role: Role,
        body: &MessageBody,
        provider: Option<&str>,
        model: Option<&str>,
    ) -> DbResult<Message> {
        let message = Message {
            id: new_id(),
            conversation_id: conversation_id.to_string(),
            role,
            body: body.clone(),
            provider: provider.map(str::to_string),
            model: model.map(str::to_string),
            created_at: now(),
        };
        self.lock()
            .execute(
                "INSERT INTO messages (id, conversation_id, role, content, provider, model, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    message.id,
                    message.conversation_id,
                    message.role.as_str(),
                    message.body.to_json(),
                    message.provider,
                    message.model,
                    message.created_at
                ],
            )
            .map_err(err)?;
        Ok(message)
    }

    /// Reescribe el contenido de un mensaje (p. ej. el del agente mientras trabaja).
    pub fn update_message_body(&self, id: &str, body: &MessageBody) -> DbResult<()> {
        self.lock()
            .execute(
                "UPDATE messages SET content = ?2 WHERE id = ?1",
                params![id, body.to_json()],
            )
            .map_err(err)?;
        Ok(())
    }

    pub fn delete_message(&self, id: &str) -> DbResult<()> {
        self.lock()
            .execute("DELETE FROM messages WHERE id = ?1", params![id])
            .map_err(err)?;
        Ok(())
    }

    /// Borra los mensajes posteriores a `message_id` para volver a generar la
    /// respuesta desde él (al editarlo o regenerar). El hilo de Codex se olvida
    /// porque recuerda lo borrado, y el resumen también si cubría ese mensaje.
    pub fn rewind_after(&self, conversation_id: &str, message_id: &str) -> DbResult<()> {
        let messages = self.messages(conversation_id)?;
        let pos = messages
            .iter()
            .position(|m| m.id == message_id)
            .ok_or("El mensaje ya no existe")?;
        let summary_covers = self
            .summary(conversation_id)
            .and_then(|s| messages.iter().position(|m| m.id == s.last_message_id))
            .is_some_and(|end| end >= pos);
        let conn = self.lock();
        let tx = conn.unchecked_transaction().map_err(err)?;
        for message in &messages[pos + 1..] {
            tx.execute("DELETE FROM messages WHERE id = ?1", params![message.id])
                .map_err(err)?;
        }
        tx.execute(
            "DELETE FROM codex_threads WHERE conversation_id = ?1",
            params![conversation_id],
        )
        .map_err(err)?;
        tx.execute(
            "DELETE FROM agent_sessions WHERE conversation_id = ?1",
            params![conversation_id],
        )
        .map_err(err)?;
        if summary_covers {
            tx.execute(
                "DELETE FROM conversation_summaries WHERE conversation_id = ?1",
                params![conversation_id],
            )
            .map_err(err)?;
        }
        tx.commit().map_err(err)
    }

    // ---------------------------------------------------------------- codex_threads

    /// Hilo de Codex de una conversación y el último mensaje que conoce.
    pub fn codex_thread(&self, conversation_id: &str) -> Option<(String, Option<String>)> {
        self.lock()
            .query_row(
                "SELECT thread_id, synced_message_id FROM codex_threads WHERE conversation_id = ?1",
                params![conversation_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .ok()
    }

    pub fn set_codex_thread(
        &self,
        conversation_id: &str,
        thread_id: &str,
        synced_message_id: Option<&str>,
    ) -> DbResult<()> {
        self.lock()
            .execute(
                "INSERT INTO codex_threads (conversation_id, thread_id, synced_message_id, updated_at)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(conversation_id) DO UPDATE SET
                    thread_id = excluded.thread_id,
                    synced_message_id = excluded.synced_message_id,
                    updated_at = excluded.updated_at",
                params![conversation_id, thread_id, synced_message_id, now()],
            )
            .map_err(err)?;
        Ok(())
    }

    // ---------------------------------------------------------------- agent_sessions

    /// Sesión del agente de `provider` en una conversación y el último mensaje que conoce.
    pub fn agent_session(
        &self,
        conversation_id: &str,
        provider: ProviderKind,
    ) -> Option<(String, Option<String>)> {
        self.lock()
            .query_row(
                "SELECT session_id, synced_message_id FROM agent_sessions
                 WHERE conversation_id = ?1 AND provider = ?2",
                params![conversation_id, provider.as_str()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .ok()
    }

    pub fn set_agent_session(
        &self,
        conversation_id: &str,
        provider: ProviderKind,
        session_id: &str,
        synced_message_id: Option<&str>,
    ) -> DbResult<()> {
        self.lock()
            .execute(
                "INSERT INTO agent_sessions
                    (conversation_id, provider, session_id, synced_message_id, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(conversation_id, provider) DO UPDATE SET
                    session_id = excluded.session_id,
                    synced_message_id = excluded.synced_message_id,
                    updated_at = excluded.updated_at",
                params![conversation_id, provider.as_str(), session_id, synced_message_id, now()],
            )
            .map_err(err)?;
        Ok(())
    }

    pub fn messages(&self, conversation_id: &str) -> DbResult<Vec<Message>> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare(
                "SELECT id, conversation_id, role, content, provider, model, created_at
                 FROM messages WHERE conversation_id = ?1 ORDER BY created_at ASC, rowid ASC",
            )
            .map_err(err)?;
        let rows = stmt
            .query_map(params![conversation_id], |row| {
                Ok(Message {
                    id: row.get(0)?,
                    conversation_id: row.get(1)?,
                    role: Role::parse(&row.get::<_, String>(2)?),
                    body: MessageBody::from_json(&row.get::<_, String>(3)?),
                    provider: row.get(4)?,
                    model: row.get(5)?,
                    created_at: row.get(6)?,
                })
            })
            .map_err(err)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(err)
    }

    // ---------------------------------------------------------------- gasto

    pub fn record_usage(
        &self,
        provider: ProviderKind,
        model: &str,
        mode: &str,
        conversation_id: Option<&str>,
        usage: &crate::providers::TokenUsage,
    ) -> DbResult<()> {
        if usage.is_empty() {
            return Ok(());
        }
        self.lock()
            .execute(
                "INSERT INTO usage_events (created_at, provider, model, mode, conversation_id,
                     input_tokens, cached_tokens, output_tokens, reasoning_tokens, cost_usd)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![
                    now(),
                    provider.as_str(),
                    model,
                    mode,
                    conversation_id,
                    usage.input as i64,
                    usage.cached as i64,
                    usage.output as i64,
                    usage.reasoning as i64,
                    usage.cost_usd
                ],
            )
            .map_err(err)?;
        Ok(())
    }

    /// Eventos de uso desde una fecha RFC 3339 (`None` = todos).
    pub fn usage_events(&self, since: Option<&str>) -> DbResult<Vec<UsageEvent>> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare(
                "SELECT created_at, provider, model, mode, input_tokens, cached_tokens,
                     output_tokens, reasoning_tokens, cost_usd
                 FROM usage_events WHERE ?1 IS NULL OR created_at >= ?1
                 ORDER BY created_at ASC",
            )
            .map_err(err)?;
        let rows = stmt
            .query_map(params![since], |row| {
                Ok(UsageEvent {
                    created_at: row.get(0)?,
                    provider: row.get(1)?,
                    model: row.get(2)?,
                    mode: row.get(3)?,
                    input: row.get::<_, i64>(4)? as u64,
                    cached: row.get::<_, i64>(5)? as u64,
                    output: row.get::<_, i64>(6)? as u64,
                    reasoning: row.get::<_, i64>(7)? as u64,
                    cost_usd: row.get(8)?,
                })
            })
            .map_err(err)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(err)
    }

    /// Imágenes generadas por proveedor y modelo desde una fecha.
    pub fn image_counts(&self, since: Option<&str>) -> DbResult<Vec<(String, String, String)>> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare(
                "SELECT created_at, provider, model FROM generated_images
                 WHERE ?1 IS NULL OR created_at >= ?1",
            )
            .map_err(err)?;
        let rows = stmt
            .query_map(params![since], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .map_err(err)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(err)
    }

    pub fn model_prices(&self) -> DbResult<Vec<ModelPrice>> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare("SELECT provider, model, input, cached, output FROM model_prices")
            .map_err(err)?;
        let rows = stmt
            .query_map([], |row| {
                Ok(ModelPrice {
                    provider: row.get(0)?,
                    model: row.get(1)?,
                    input: row.get(2)?,
                    cached: row.get(3)?,
                    output: row.get(4)?,
                })
            })
            .map_err(err)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(err)
    }

    pub fn set_model_price(&self, price: &ModelPrice) -> DbResult<()> {
        self.lock()
            .execute(
                "INSERT INTO model_prices (provider, model, input, cached, output)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(provider, model) DO UPDATE SET input = ?3, cached = ?4, output = ?5",
                params![price.provider, price.model, price.input, price.cached, price.output],
            )
            .map_err(err)?;
        Ok(())
    }

    pub fn delete_model_price(&self, provider: &str, model: &str) -> DbResult<()> {
        self.lock()
            .execute(
                "DELETE FROM model_prices WHERE provider = ?1 AND model = ?2",
                params![provider, model],
            )
            .map_err(err)?;
        Ok(())
    }

    // ---------------------------------------------------------------- resúmenes

    pub fn summary(&self, conversation_id: &str) -> Option<ConversationSummary> {
        self.lock()
            .query_row(
                "SELECT summary, last_message_id, summarized
                 FROM conversation_summaries WHERE conversation_id = ?1",
                params![conversation_id],
                |row| {
                    Ok(ConversationSummary {
                        summary: row.get(0)?,
                        last_message_id: row.get(1)?,
                        summarized: row.get::<_, i64>(2)? as usize,
                    })
                },
            )
            .ok()
    }

    /// Guarda (o sustituye) el resumen que cubre hasta `last_message_id`.
    pub fn set_summary(
        &self,
        conversation_id: &str,
        summary: &str,
        last_message_id: &str,
        summarized: usize,
    ) -> DbResult<()> {
        self.lock()
            .execute(
                "INSERT INTO conversation_summaries
                     (conversation_id, summary, last_message_id, summarized, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(conversation_id) DO UPDATE SET summary = ?2,
                     last_message_id = ?3, summarized = ?4, created_at = ?5",
                params![conversation_id, summary, last_message_id, summarized as i64, now()],
            )
            .map_err(err)?;
        Ok(())
    }

    // ---------------------------------------------------------------- attachments

    pub fn insert_attachment(
        &self,
        message_id: &str,
        kind: AttachmentKind,
        file_path: &str,
        mime_type: &str,
    ) -> DbResult<Attachment> {
        let attachment = Attachment {
            id: new_id(),
            message_id: message_id.to_string(),
            kind,
            file_path: file_path.to_string(),
            mime_type: mime_type.to_string(),
        };
        self.lock()
            .execute(
                "INSERT INTO attachments (id, message_id, kind, file_path, mime_type)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    attachment.id,
                    attachment.message_id,
                    attachment.kind.as_str(),
                    attachment.file_path,
                    attachment.mime_type
                ],
            )
            .map_err(err)?;
        Ok(attachment)
    }

    pub fn attachments_for_conversation(&self, conversation_id: &str) -> DbResult<Vec<Attachment>> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare(
                "SELECT a.id, a.message_id, a.kind, a.file_path, a.mime_type
                 FROM attachments a JOIN messages m ON m.id = a.message_id
                 WHERE m.conversation_id = ?1",
            )
            .map_err(err)?;
        let rows = stmt
            .query_map(params![conversation_id], |row| {
                Ok(Attachment {
                    id: row.get(0)?,
                    message_id: row.get(1)?,
                    kind: AttachmentKind::parse(&row.get::<_, String>(2)?),
                    file_path: row.get(3)?,
                    mime_type: row.get(4)?,
                })
            })
            .map_err(err)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(err)
    }

    // ---------------------------------------------------------------- artifacts

    pub fn insert_artifact(
        &self,
        message_id: &str,
        kind: ArtifactKind,
        title: &str,
        payload_json: Option<&str>,
        file_path: Option<&str>,
    ) -> DbResult<Artifact> {
        let artifact = Artifact {
            id: new_id(),
            message_id: message_id.to_string(),
            kind,
            title: title.to_string(),
            payload_json: payload_json.map(str::to_string),
            file_path: file_path.map(str::to_string),
        };
        self.lock()
            .execute(
                "INSERT INTO artifacts (id, message_id, kind, title, payload_json, file_path)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    artifact.id,
                    artifact.message_id,
                    artifact.kind.as_str(),
                    artifact.title,
                    artifact.payload_json,
                    artifact.file_path
                ],
            )
            .map_err(err)?;
        Ok(artifact)
    }

    pub fn artifacts_for_conversation(&self, conversation_id: &str) -> DbResult<Vec<Artifact>> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare(
                "SELECT a.id, a.message_id, a.kind, a.title, a.payload_json, a.file_path
                 FROM artifacts a JOIN messages m ON m.id = a.message_id
                 WHERE m.conversation_id = ?1 ORDER BY a.rowid ASC",
            )
            .map_err(err)?;
        let rows = stmt
            .query_map(params![conversation_id], |row| {
                Ok(Artifact {
                    id: row.get(0)?,
                    message_id: row.get(1)?,
                    kind: ArtifactKind::parse(&row.get::<_, String>(2)?),
                    title: row.get(3)?,
                    payload_json: row.get(4)?,
                    file_path: row.get(5)?,
                })
            })
            .map_err(err)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(err)
    }

    // ---------------------------------------------------------------- generated_images

    pub fn insert_generated_image(&self, image: &GeneratedImage) -> DbResult<()> {
        self.lock()
            .execute(
                "INSERT INTO generated_images (id, prompt, provider, model, file_path, width, height,
                     created_at, options_json, batch_id, parent_id, favorite)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                params![
                    image.id,
                    image.prompt,
                    image.provider,
                    image.model,
                    image.file_path,
                    image.width,
                    image.height,
                    image.created_at,
                    image.options_json,
                    image.batch_id,
                    image.parent_id,
                    image.favorite as i64
                ],
            )
            .map_err(err)?;
        Ok(())
    }

    pub fn generated_images(&self) -> DbResult<Vec<GeneratedImage>> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare(
                "SELECT id, prompt, provider, model, file_path, width, height, created_at,
                     options_json, batch_id, parent_id, favorite
                 FROM generated_images ORDER BY created_at DESC, rowid DESC",
            )
            .map_err(err)?;
        let rows = stmt
            .query_map([], |row| {
                Ok(GeneratedImage {
                    id: row.get(0)?,
                    prompt: row.get(1)?,
                    provider: row.get(2)?,
                    model: row.get(3)?,
                    file_path: row.get(4)?,
                    width: row.get(5)?,
                    height: row.get(6)?,
                    created_at: row.get(7)?,
                    options_json: row.get(8)?,
                    batch_id: row.get(9)?,
                    parent_id: row.get(10)?,
                    favorite: row.get::<_, i64>(11)? != 0,
                })
            })
            .map_err(err)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(err)
    }

    pub fn set_image_favorite(&self, id: &str, favorite: bool) -> DbResult<()> {
        self.lock()
            .execute(
                "UPDATE generated_images SET favorite = ?2 WHERE id = ?1",
                params![id, favorite as i64],
            )
            .map_err(err)?;
        Ok(())
    }

    /// Quita una imagen de la galería (el archivo lo borra quien llama).
    pub fn delete_generated_image(&self, id: &str) -> DbResult<()> {
        self.lock()
            .execute("DELETE FROM generated_images WHERE id = ?1", params![id])
            .map_err(err)?;
        Ok(())
    }
}
