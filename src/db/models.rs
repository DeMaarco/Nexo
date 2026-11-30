use serde::{Deserialize, Serialize};

use crate::providers::ToolCall;

/// Proveedores soportados por la aplicación.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ProviderKind {
    OpenAi,
    Anthropic,
    Gemini,
    OpenRouter,
    /// Cuenta de ChatGPT conectada mediante el Codex oficial de OpenAI (OAuth).
    ChatGpt,
    /// Cuenta de Google conectada mediante Antigravity CLI, el agente oficial de Google.
    GoogleAccount,
}

impl ProviderKind {
    pub const ALL: [ProviderKind; 6] = [
        ProviderKind::OpenAi,
        ProviderKind::Anthropic,
        ProviderKind::Gemini,
        ProviderKind::OpenRouter,
        ProviderKind::ChatGpt,
        ProviderKind::GoogleAccount,
    ];

    /// Proveedores que se configuran con API key.
    pub const WITH_API_KEY: [ProviderKind; 4] = [
        ProviderKind::OpenAi,
        ProviderKind::Anthropic,
        ProviderKind::Gemini,
        ProviderKind::OpenRouter,
    ];

    /// Se autentica con una cuenta (OAuth gestionado por Codex o Antigravity) en lugar de API key.
    pub fn uses_account(&self) -> bool {
        matches!(self, ProviderKind::ChatGpt | ProviderKind::GoogleAccount)
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            ProviderKind::OpenAi => "openai",
            ProviderKind::Anthropic => "anthropic",
            ProviderKind::Gemini => "gemini",
            ProviderKind::OpenRouter => "openrouter",
            ProviderKind::ChatGpt => "chatgpt",
            ProviderKind::GoogleAccount => "google",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "openai" => Some(ProviderKind::OpenAi),
            "anthropic" => Some(ProviderKind::Anthropic),
            "gemini" => Some(ProviderKind::Gemini),
            "openrouter" => Some(ProviderKind::OpenRouter),
            "chatgpt" => Some(ProviderKind::ChatGpt),
            "google" => Some(ProviderKind::GoogleAccount),
            _ => None,
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            ProviderKind::OpenAi => "OpenAI",
            ProviderKind::Anthropic => "Anthropic",
            ProviderKind::Gemini => "Google Gemini",
            ProviderKind::OpenRouter => "OpenRouter",
            ProviderKind::ChatGpt => "ChatGPT (cuenta)",
            ProviderKind::GoogleAccount => "Google (cuenta)",
        }
    }

    /// Modelo de chat sugerido cuando el usuario aún no configuró uno.
    pub fn suggested_chat_model(&self) -> &'static str {
        match self {
            ProviderKind::OpenAi => "gpt-6.2-astra",
            ProviderKind::Anthropic => "claude-opus-5-5",
            ProviderKind::Gemini => "gemini-3.8-flash",
            ProviderKind::OpenRouter => "openai/gpt-5.2",
            ProviderKind::ChatGpt => "gpt-5.6-terra",
            ProviderKind::GoogleAccount => "gemini-3.8-flash",
        }
    }

    /// Modelo de imágenes sugerido (None si el proveedor no genera imágenes).
    pub fn suggested_image_model(&self) -> Option<&'static str> {
        match self {
            ProviderKind::OpenAi => Some("gpt-image-2.6-flare"),
            ProviderKind::Anthropic => None,
            ProviderKind::Gemini => Some("gemini-nano-banana-2.1"),
            ProviderKind::OpenRouter => Some("bytedance-seed/seedream-4.5"),
            ProviderKind::ChatGpt => Some("gpt-5.6-terra"),
            ProviderKind::GoogleAccount => None,
        }
    }
}

/// Fila de `provider_keys`.
#[derive(Debug, Clone)]
pub struct ProviderKey {
    pub provider: ProviderKind,
    pub api_key: String,
    pub default_chat_model: String,
    pub default_image_model: Option<String>,
    pub enabled: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConversationMode {
    Chat,
    Code,
}

impl ConversationMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            ConversationMode::Chat => "chat",
            ConversationMode::Code => "code",
        }
    }

    pub fn parse(value: &str) -> Self {
        if value == "code" {
            ConversationMode::Code
        } else {
            ConversationMode::Chat
        }
    }
}

/// Fila de `conversations`.
#[derive(Debug, Clone)]
pub struct Conversation {
    pub id: String,
    pub mode: ConversationMode,
    pub title: String,
    /// Modo Código: carpeta de trabajo. Modo Chat: id del espacio de trabajo
    /// (`None` = espacio general).
    pub workspace_path: Option<String>,
    pub created_at: String,
}

/// Fila de `chat_workspaces`: espacio de trabajo que agrupa conversaciones del Modo Chat.
#[derive(Debug, Clone)]
pub struct ChatWorkspace {
    pub id: String,
    pub name: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Role {
    System,
    User,
    Assistant,
    Tool,
}

impl Role {
    pub fn as_str(&self) -> &'static str {
        match self {
            Role::System => "system",
            Role::User => "user",
            Role::Assistant => "assistant",
            Role::Tool => "tool",
        }
    }

    pub fn parse(value: &str) -> Self {
        match value {
            "system" => Role::System,
            "assistant" => Role::Assistant,
            "tool" => Role::Tool,
            _ => Role::User,
        }
    }
}

/// Contenido serializado en la columna `messages.content`.
///
/// Se guarda como JSON para conservar llamadas a herramientas y sus resultados
/// sin ambigüedad al reconstruir el historial para cualquier proveedor.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MessageBody {
    #[serde(default)]
    pub text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<ToolCall>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    /// Pasos del agente en este turno, en orden (Codex).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub steps: Vec<WorkStep>,
    /// Última lista de tareas del agente en este turno (Codex).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub plan: Vec<SavedPlanItem>,
    /// Duración del turno, si terminó.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub elapsed_ms: Option<u64>,
    /// El usuario detuvo la respuesta antes de que terminara.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stopped: bool,
    /// La respuesta se cortó o falló: el motivo. El texto está a medias.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub incomplete: Option<String>,
}

/// Qué tipo de paso dio el agente.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepKind {
    Think,
    Note,
    Read,
    Search,
    List,
    Command,
    Edit,
    Web,
    Tool,
    Image,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepStatus {
    #[default]
    Running,
    Done,
    Failed,
}

/// Un paso del agente: qué hizo, cuándo empezó (ms desde el inicio del turno),
/// cuánto tardó y el detalle (salida de un comando, archivos tocados…).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkStep {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub kind: StepKind,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default)]
    pub status: StepStatus,
    #[serde(default)]
    pub started_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
}

/// Tarea de la lista del agente, tal como se guarda.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SavedPlanItem {
    pub content: String,
    /// `pending`, `in_progress` o `completed`.
    pub status: String,
}

impl MessageBody {
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            ..Default::default()
        }
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    /// Texto del mensaje con un resumen de los pasos dados, para dárselo como
    /// contexto a un modelo que no vio el turno (otro proveedor o un hilo nuevo).
    pub fn context_text(&self) -> String {
        let actions: Vec<String> = self
            .steps
            .iter()
            .filter(|s| !matches!(s.kind, StepKind::Think | StepKind::Note))
            .map(|s| {
                let mark = match s.status {
                    StepStatus::Done => "",
                    StepStatus::Failed => " (falló)",
                    StepStatus::Running => " (sin terminar)",
                };
                format!("- {}{mark}", s.title)
            })
            .collect();
        let mut out = self.text.clone();
        if !actions.is_empty() {
            if !out.is_empty() {
                out.push_str("\n\n");
            }
            out.push_str("[Acciones realizadas en este turno]\n");
            out.push_str(&actions.join("\n"));
            if self.elapsed_ms.is_none() && !self.stopped {
                out.push_str("\n[El turno se interrumpió antes de terminar]");
            }
        }
        if self.stopped {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str("[El usuario detuvo esta respuesta antes de que terminara]");
        }
        if self.incomplete.is_some() {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str("[Esta respuesta se cortó por un error y está incompleta]");
        }
        out
    }

    pub fn from_json(raw: &str) -> Self {
        serde_json::from_str(raw).unwrap_or_else(|_| MessageBody::text(raw))
    }
}

/// Fila de `messages`.
#[derive(Debug, Clone)]
pub struct Message {
    pub id: String,
    pub conversation_id: String,
    pub role: Role,
    pub body: MessageBody,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttachmentKind {
    Image,
    Document,
}

impl AttachmentKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            AttachmentKind::Image => "image",
            AttachmentKind::Document => "document",
        }
    }

    pub fn parse(value: &str) -> Self {
        if value == "image" {
            AttachmentKind::Image
        } else {
            AttachmentKind::Document
        }
    }
}

/// Fila de `attachments`.
#[derive(Debug, Clone)]
pub struct Attachment {
    pub id: String,
    pub message_id: String,
    pub kind: AttachmentKind,
    pub file_path: String,
    pub mime_type: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArtifactKind {
    Chart,
    Image,
    File,
}

impl ArtifactKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            ArtifactKind::Chart => "chart",
            ArtifactKind::Image => "image",
            ArtifactKind::File => "file",
        }
    }

    pub fn parse(value: &str) -> Self {
        match value {
            "chart" => ArtifactKind::Chart,
            "image" => ArtifactKind::Image,
            _ => ArtifactKind::File,
        }
    }
}

/// Fila de `artifacts`.
#[derive(Debug, Clone)]
pub struct Artifact {
    pub id: String,
    pub message_id: String,
    pub kind: ArtifactKind,
    pub title: String,
    pub payload_json: Option<String>,
    pub file_path: Option<String>,
}

/// Fila de `generated_images`.
#[derive(Debug, Clone)]
pub struct GeneratedImage {
    pub id: String,
    pub prompt: String,
    pub provider: String,
    pub model: String,
    pub file_path: String,
    pub width: Option<i64>,
    pub height: Option<i64>,
    pub created_at: String,
    /// Opciones con que se generó (JSON clave → valor), para reutilizarlas.
    pub options_json: Option<String>,
    /// Tanda a la que pertenece (varias imágenes de una misma petición).
    pub batch_id: Option<String>,
    /// Imagen de la que parte (edición, variación o ampliación).
    pub parent_id: Option<String>,
    pub favorite: bool,
}

/// Resumen de los mensajes antiguos de una conversación compactada.
#[derive(Debug, Clone)]
pub struct ConversationSummary {
    pub summary: String,
    /// Último mensaje incluido en el resumen; los posteriores se envían tal cual.
    pub last_message_id: String,
    /// Mensajes que cubre el resumen.
    pub summarized: usize,
}

/// Fila de `usage_events`.
#[derive(Debug, Clone)]
pub struct UsageEvent {
    pub created_at: String,
    pub provider: String,
    pub model: String,
    pub mode: String,
    pub input: u64,
    pub cached: u64,
    pub output: u64,
    pub reasoning: u64,
    pub cost_usd: Option<f64>,
}

/// Precio de un modelo en dólares por millón de tokens.
#[derive(Debug, Clone, PartialEq)]
pub struct ModelPrice {
    pub provider: String,
    pub model: String,
    pub input: f64,
    pub cached: f64,
    pub output: f64,
}
