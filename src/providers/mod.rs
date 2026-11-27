//! Capa de proveedores: trait común `LlmProvider`, metadatos de capacidad y
//! router multi-proveedor (incluida la redirección de generación de imágenes).

pub mod anthropic;
pub mod gemini;
pub mod openai;
pub mod openrouter;

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use futures::StreamExt;
use futures::future::BoxFuture;
use futures::stream::BoxStream;
use serde::{Deserialize, Serialize};

use crate::db::Db;
use crate::db::models::{ProviderKind, Role};

// ------------------------------------------------------------------ tipos comunes

/// Capacidades declaradas por cada proveedor (o por modelo en OpenRouter).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Capabilities {
    pub supports_streaming: bool,
    pub supports_vision: bool,
    pub supports_tools: bool,
    pub supports_image_generation: bool,
}

/// Llamada a herramienta emitida por el modelo.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: serde_json::Value,
    /// Firma opaca que Gemini exige devolver junto a la llamada en turnos posteriores.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thought_signature: Option<String>,
}

/// Definición de herramienta expuesta al modelo (JSON Schema en `parameters`).
#[derive(Debug, Clone)]
pub struct ToolSpec {
    pub name: &'static str,
    pub description: &'static str,
    pub parameters: serde_json::Value,
}

#[derive(Debug, Clone)]
pub enum ContentPart {
    Text(String),
    Image {
        mime_type: String,
        data_base64: String,
    },
}

/// Mensaje normalizado e independiente del proveedor.
#[derive(Debug, Clone)]
pub struct ChatMessage {
    pub role: Role,
    pub parts: Vec<ContentPart>,
    pub tool_calls: Vec<ToolCall>,
    pub tool_call_id: Option<String>,
    pub tool_name: Option<String>,
}

impl ChatMessage {
    pub fn text(&self) -> String {
        self.parts
            .iter()
            .filter_map(|p| match p {
                ContentPart::Text(t) => Some(t.as_str()),
                ContentPart::Image { .. } => None,
            })
            .collect::<Vec<_>>()
            .join("\n\n")
    }
}

#[derive(Debug, Clone)]
pub struct ChatRequest {
    pub model: String,
    pub system: Option<String>,
    pub messages: Vec<ChatMessage>,
    pub tools: Vec<ToolSpec>,
}

/// Eventos emitidos durante el streaming de una respuesta.
#[derive(Debug, Clone)]
pub enum StreamEvent {
    TextDelta(String),
    ToolCall(ToolCall),
    Error(String),
    Done,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageSize {
    Square,
    Landscape,
    Portrait,
}

impl ImageSize {
    pub const ALL: [ImageSize; 3] = [ImageSize::Square, ImageSize::Landscape, ImageSize::Portrait];

    pub fn as_str(&self) -> &'static str {
        match self {
            ImageSize::Square => "1024x1024",
            ImageSize::Landscape => "1792x1024",
            ImageSize::Portrait => "1024x1792",
        }
    }

    pub fn parse(value: &str) -> Self {
        match value {
            "1792x1024" => ImageSize::Landscape,
            "1024x1792" => ImageSize::Portrait,
            _ => ImageSize::Square,
        }
    }

    pub fn aspect_ratio(&self) -> &'static str {
        match self {
            ImageSize::Square => "1:1",
            ImageSize::Landscape => "16:9",
            ImageSize::Portrait => "9:16",
        }
    }
}

#[derive(Debug, Clone)]
pub struct ImageRequest {
    pub model: String,
    pub prompt: String,
    pub size: ImageSize,
}

#[derive(Debug, Clone)]
pub struct ImageOutput {
    pub bytes: Vec<u8>,
    pub mime_type: String,
}

// ------------------------------------------------------------------ trait

pub trait LlmProvider: Send + Sync {
    fn kind(&self) -> ProviderKind;

    /// Capacidades para un modelo concreto.
    fn capabilities(&self, model: &str) -> Capabilities;

    /// Preparación previa opcional (p. ej. cargar metadatos de modelos).
    fn prepare(&self) -> BoxFuture<'static, ()> {
        Box::pin(async {})
    }

    /// Chat con streaming, visión y tool calling.
    fn chat_stream(&self, request: ChatRequest) -> BoxStream<'static, StreamEvent>;

    /// Generación de imágenes (error si el proveedor no la soporta).
    fn generate_image(
        &self,
        request: ImageRequest,
    ) -> BoxFuture<'static, Result<ImageOutput, String>>;

    /// Verifica que la API key sea válida.
    fn test_connection(&self) -> BoxFuture<'static, Result<String, String>>;
}

pub fn create_provider(kind: ProviderKind, api_key: &str) -> Arc<dyn LlmProvider> {
    let api_key = api_key.trim().to_string();
    match kind {
        ProviderKind::OpenAi => Arc::new(openai::OpenAiProvider::new(api_key)),
        ProviderKind::Anthropic => Arc::new(anthropic::AnthropicProvider::new(api_key)),
        ProviderKind::Gemini => Arc::new(gemini::GeminiProvider::new(api_key)),
        ProviderKind::OpenRouter => Arc::new(openrouter::OpenRouterProvider::new(api_key)),
    }
}

/// Destino resuelto para una llamada de generación de imágenes.
#[derive(Clone)]
pub struct ImageTarget {
    pub provider: Arc<dyn LlmProvider>,
    pub model: String,
}

/// Regla de enrutamiento de imágenes: usa el proveedor activo si genera imágenes
/// y tiene modelo de imagen configurado; si no, redirige al primer proveedor
/// habilitado con modelo de imágenes por defecto definido en Ajustes.
pub fn resolve_image_target(db: &Db, active: Option<ProviderKind>) -> Result<ImageTarget, String> {
    let keys = db.provider_keys()?;
    let usable = |kind: ProviderKind| {
        keys.iter().find(|k| {
            k.provider == kind
                && k.enabled
                && !k.api_key.trim().is_empty()
                && kind != ProviderKind::Anthropic
                && k.default_image_model
                    .as_deref()
                    .is_some_and(|m| !m.trim().is_empty())
        })
    };
    let order = active.into_iter().chain([
        ProviderKind::OpenAi,
        ProviderKind::Gemini,
        ProviderKind::OpenRouter,
    ]);
    for kind in order {
        if let Some(key) = usable(kind) {
            return Ok(ImageTarget {
                provider: create_provider(kind, &key.api_key),
                model: key
                    .default_image_model
                    .clone()
                    .unwrap_or_default()
                    .trim()
                    .to_string(),
            });
        }
    }
    Err("No hay ningún proveedor de imágenes configurado en Ajustes".into())
}

// ------------------------------------------------------------------ utilidades HTTP

pub(crate) fn http() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(20))
            .user_agent(concat!("Nexo/", env!("CARGO_PKG_VERSION")))
            .build()
            .expect("cliente HTTP")
    })
}

/// Devuelve la respuesta si es 2xx; si no, un error legible con el mensaje de la API.
pub(crate) async fn check_response(
    response: reqwest::Response,
) -> Result<reqwest::Response, String> {
    if response.status().is_success() {
        return Ok(response);
    }
    let status = response.status();
    let body = response.text().await.unwrap_or_default();
    Err(format!("HTTP {status}: {}", api_error_message(&body)))
}

pub(crate) fn api_error_message(body: &str) -> String {
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(body) {
        let candidates = [
            value.pointer("/error/message"),
            value.pointer("/0/error/message"),
            value.get("message"),
            value.get("error"),
        ];
        for candidate in candidates.into_iter().flatten() {
            if let Some(text) = candidate.as_str() {
                return text.to_string();
            }
        }
    }
    body.chars().take(500).collect()
}

pub(crate) async fn send_json(
    builder: reqwest::RequestBuilder,
) -> Result<serde_json::Value, String> {
    let response = builder.send().await.map_err(|e| e.to_string())?;
    let response = check_response(response).await?;
    response.json().await.map_err(|e| e.to_string())
}

/// Evento SSE ya separado (líneas `data:` concatenadas).
pub(crate) struct SseEvent {
    pub data: String,
}

/// Convierte el cuerpo de una respuesta en un stream de eventos SSE.
/// Ignora comentarios (`: OPENROUTER PROCESSING`) y une líneas `data:` múltiples.
pub(crate) fn sse_events(
    response: reqwest::Response,
) -> BoxStream<'static, Result<SseEvent, String>> {
    Box::pin(async_stream::stream! {
        let mut body = response.bytes_stream();
        let mut pending: Vec<u8> = Vec::new();
        loop {
            match body.next().await {
                Some(Ok(chunk)) => pending.extend(chunk.iter().copied().filter(|b| *b != b'\r')),
                Some(Err(e)) => {
                    yield Err(e.to_string());
                    return;
                }
                None => break,
            }
            while let Some(pos) = pending.windows(2).position(|w| w == b"\n\n") {
                let raw: Vec<u8> = pending.drain(..pos + 2).collect();
                if let Some(event) = parse_sse_block(&String::from_utf8_lossy(&raw[..pos])) {
                    yield Ok(event);
                }
            }
        }
        if let Some(event) = parse_sse_block(&String::from_utf8_lossy(&pending)) {
            yield Ok(event);
        }
    })
}

fn parse_sse_block(block: &str) -> Option<SseEvent> {
    let mut data: Vec<&str> = Vec::new();
    for line in block.lines() {
        if line.starts_with(':') {
            continue;
        }
        if let Some(value) = line.strip_prefix("data:") {
            data.push(value.strip_prefix(' ').unwrap_or(value));
        }
    }
    if data.is_empty() {
        return None;
    }
    Some(SseEvent {
        data: data.join("\n"),
    })
}

pub(crate) fn data_url(mime_type: &str, data_base64: &str) -> String {
    format!("data:{mime_type};base64,{data_base64}")
}

/// Decodifica una data URL `data:<mime>;base64,<datos>`.
pub(crate) fn decode_data_url(url: &str) -> Option<ImageOutput> {
    use base64::Engine;
    let rest = url.strip_prefix("data:")?;
    let (meta, data) = rest.split_once(',')?;
    let mime_type = meta.split(';').next().unwrap_or("image/png").to_string();
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data)
        .ok()?;
    Some(ImageOutput { bytes, mime_type })
}

// ------------------------------------------------------------------ bucle de agente

/// Máximo de rondas modelo → herramientas por cada mensaje del usuario.
const MAX_AGENT_STEPS: usize = 12;

/// Línea de un diff calculado con `similar`.
#[derive(Debug, Clone)]
pub struct DiffLine {
    pub tag: similar::ChangeTag,
    pub text: String,
}

#[derive(Debug, Clone)]
pub enum ApprovalKind {
    Edit {
        path: String,
        reason: String,
        diff: Vec<DiffLine>,
    },
    Command {
        command: String,
    },
}

/// Solicitud de aprobación explícita enviada desde Tokio a la UI.
#[derive(Clone)]
pub struct ApprovalRequest {
    pub kind: ApprovalKind,
    responder: Arc<std::sync::Mutex<Option<futures::channel::oneshot::Sender<bool>>>>,
}

impl ApprovalRequest {
    pub fn new(kind: ApprovalKind) -> (Self, futures::channel::oneshot::Receiver<bool>) {
        let (tx, rx) = futures::channel::oneshot::channel();
        (
            Self {
                kind,
                responder: Arc::new(std::sync::Mutex::new(Some(tx))),
            },
            rx,
        )
    }

    pub fn respond(&self, approved: bool) {
        if let Some(tx) = self.responder.lock().unwrap().take() {
            let _ = tx.send(approved);
        }
    }
}

/// Eventos enviados por el canal Tokio → GPUI.
#[derive(Clone)]
pub enum AgentEvent {
    /// Fragmento de texto en streaming.
    Delta(String),
    /// La conversación cambió en SQLite: la UI debe recargarla.
    Reload,
    Approval(ApprovalRequest),
    CommandOutput {
        command: String,
        output: String,
    },
    Error(String),
    Finished,
}

/// Ejecutor de herramientas de un modo (Chat o Código).
pub trait ToolExecutor: Send + Sync + 'static {
    fn system_prompt(&self) -> String;
    fn tools(&self) -> Vec<ToolSpec>;
    fn execute(
        &self,
        call: ToolCall,
        assistant_message_id: String,
        events: async_channel::Sender<AgentEvent>,
    ) -> BoxFuture<'static, String>;
}

pub struct AgentConfig {
    pub db: Db,
    pub conversation_id: String,
    pub provider: ProviderKind,
    pub api_key: String,
    pub model: String,
}

/// Reconstruye el historial normalizado de una conversación desde SQLite.
pub fn build_history(
    db: &Db,
    conversation_id: &str,
    supports_vision: bool,
) -> Result<Vec<ChatMessage>, String> {
    let messages = db.messages(conversation_id)?;
    let attachments = db.attachments_for_conversation(conversation_id)?;
    Ok(messages
        .into_iter()
        .map(|message| {
            let mut parts = Vec::new();
            if !message.body.text.is_empty() {
                parts.push(ContentPart::Text(message.body.text.clone()));
            }
            for attachment in attachments.iter().filter(|a| a.message_id == message.id) {
                parts.push(crate::workspace::attachments::to_content_part(
                    attachment,
                    supports_vision,
                ));
            }
            if parts.is_empty() && message.role == Role::User {
                parts.push(ContentPart::Text(String::new()));
            }
            ChatMessage {
                role: message.role,
                parts,
                tool_calls: message.body.tool_calls,
                tool_call_id: message.body.tool_call_id,
                tool_name: message.body.tool_name,
            }
        })
        .collect())
}

/// Ejecuta un turno completo: streaming, persistencia, herramientas y re-envío.
pub async fn run_agent(
    config: AgentConfig,
    executor: Arc<dyn ToolExecutor>,
    events: async_channel::Sender<AgentEvent>,
) {
    use crate::db::models::MessageBody;

    let provider = create_provider(config.provider, &config.api_key);
    provider.prepare().await;
    let capabilities = provider.capabilities(&config.model);
    let tools = if capabilities.supports_tools {
        executor.tools()
    } else {
        Vec::new()
    };

    for _ in 0..MAX_AGENT_STEPS {
        let history = match build_history(
            &config.db,
            &config.conversation_id,
            capabilities.supports_vision,
        ) {
            Ok(h) => h,
            Err(e) => {
                let _ = events.send(AgentEvent::Error(e)).await;
                break;
            }
        };
        let request = ChatRequest {
            model: config.model.clone(),
            system: Some(executor.system_prompt()),
            messages: history,
            tools: tools.clone(),
        };

        let mut stream = provider.chat_stream(request);
        let mut text = String::new();
        let mut calls = Vec::new();
        let mut error = None;
        while let Some(event) = stream.next().await {
            match event {
                StreamEvent::TextDelta(delta) => {
                    text.push_str(&delta);
                    let _ = events.send(AgentEvent::Delta(delta)).await;
                }
                StreamEvent::ToolCall(call) => calls.push(call),
                StreamEvent::Error(e) => error = Some(e),
                StreamEvent::Done => break,
            }
        }

        let mut assistant_id = None;
        if !text.is_empty() || !calls.is_empty() {
            let body = MessageBody {
                text,
                tool_calls: calls.clone(),
                ..Default::default()
            };
            match config.db.insert_message(
                &config.conversation_id,
                Role::Assistant,
                &body,
                Some(config.provider.as_str()),
                Some(&config.model),
            ) {
                Ok(message) => assistant_id = Some(message.id),
                Err(e) => error = Some(e),
            }
        }
        let _ = events.send(AgentEvent::Reload).await;

        if let Some(e) = error {
            let _ = events.send(AgentEvent::Error(e)).await;
            break;
        }
        let Some(assistant_id) = assistant_id.filter(|_| !calls.is_empty()) else {
            break;
        };

        for call in calls {
            let result = executor
                .execute(call.clone(), assistant_id.clone(), events.clone())
                .await;
            let body = MessageBody {
                text: result,
                tool_call_id: Some(call.id.clone()),
                tool_name: Some(call.name.clone()),
                ..Default::default()
            };
            if let Err(e) = config.db.insert_message(
                &config.conversation_id,
                Role::Tool,
                &body,
                Some(config.provider.as_str()),
                Some(&config.model),
            ) {
                let _ = events.send(AgentEvent::Error(e)).await;
            }
            let _ = events.send(AgentEvent::Reload).await;
        }
    }
    let _ = events.send(AgentEvent::Finished).await;
}
