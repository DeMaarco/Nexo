//! Capa de proveedores: trait común `LlmProvider`, metadatos de capacidad y
//! router multi-proveedor (incluida la redirección de generación de imágenes).

pub mod anthropic;
pub mod antigravity;
pub mod codex;
pub mod context;
pub mod pricing;
pub mod gemini;
pub mod image_options;
pub mod openai;
pub mod openrouter;
mod turn_end;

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
    /// Esfuerzo de razonamiento (valor nativo del proveedor); `None` = predeterminado.
    pub effort: Option<String>,
}

/// Tokens que consumió una respuesta. `input` incluye los de caché y
/// `output` incluye los de razonamiento.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct TokenUsage {
    pub input: u64,
    pub cached: u64,
    pub output: u64,
    pub reasoning: u64,
    /// Coste que informa el proveedor (OpenRouter), en dólares.
    pub cost_usd: Option<f64>,
}

impl TokenUsage {
    pub fn is_empty(&self) -> bool {
        self.input == 0 && self.output == 0 && self.cost_usd.is_none()
    }

    pub fn add(&mut self, other: &TokenUsage) {
        self.input += other.input;
        self.cached += other.cached;
        self.output += other.output;
        self.reasoning += other.reasoning;
        self.cost_usd = match (self.cost_usd, other.cost_usd) {
            (Some(a), Some(b)) => Some(a + b),
            (a, b) => a.or(b),
        };
    }
}

/// Eventos emitidos durante el streaming de una respuesta.
#[derive(Debug, Clone)]
pub enum StreamEvent {
    TextDelta(String),
    ToolCall(ToolCall),
    /// Tokens consumidos por la respuesta (al final del streaming).
    Usage(TokenUsage),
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

/// Modelo disponible en un proveedor, clasificado por uso.
#[derive(Debug, Clone)]
pub struct ModelInfo {
    pub id: String,
    pub label: String,
    /// Apto para conversación (Modo Chat).
    pub chat: bool,
    /// Apto para programación (Modo Código).
    pub code: bool,
    /// Genera imágenes (Modo Imágenes).
    pub image: bool,
    /// Niveles de esfuerzo de razonamiento admitidos (valores nativos del proveedor).
    pub efforts: Vec<String>,
    /// Esfuerzo que aplica el proveedor si no se indica ninguno.
    pub default_effort: Option<String>,
    /// Tokens de entrada que admite el modelo, si el proveedor lo publica.
    pub context_window: Option<usize>,
}

impl ModelInfo {
    pub fn new(id: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            chat: true,
            code: true,
            image: false,
            efforts: Vec::new(),
            default_effort: None,
            context_window: None,
        }
    }
}

/// Etiqueta legible de un nivel de esfuerzo.
pub fn effort_label(effort: &str) -> String {
    match effort {
        "none" => "Sin razonamiento".into(),
        "minimal" => "Mínimo".into(),
        "low" => "Bajo".into(),
        "medium" => "Medio".into(),
        "high" => "Alto".into(),
        "xhigh" => "Muy alto".into(),
        "max" => "Máximo".into(),
        "ultra" => "Ultra".into(),
        other => other.to_string(),
    }
}

/// Modelos que no sirven ni para chat ni para imágenes (embeddings, audio, etc.).
pub(crate) fn is_auxiliary_model(id: &str) -> bool {
    const AUX: [&str; 12] = [
        "embedding",
        "embed",
        "tts",
        "whisper",
        "transcribe",
        "audio",
        "realtime",
        "moderation",
        "aqa",
        "davinci",
        "babbage",
        "search",
    ];
    let id = id.to_ascii_lowercase();
    AUX.iter().any(|w| id.contains(w))
}

#[derive(Debug, Clone)]
pub struct ImageRequest {
    pub model: String,
    pub prompt: String,
    /// Tamaño genérico (se usa cuando `options` no fija uno propio del modelo).
    pub size: ImageSize,
    /// Opciones propias del modelo elegidas en el Modo Imágenes
    /// (ver `image_options`); vacío = valores por defecto del proveedor.
    pub options: image_options::ImageOptionValues,
    /// Imágenes de referencia (editar, variar o combinar); vacío = generar desde cero.
    pub references: Vec<ImageOutput>,
    /// Máscara PNG para editar sólo una zona (transparente = zona a cambiar).
    /// Sólo la usa OpenAI y se aplica a la primera referencia.
    pub mask: Option<Vec<u8>>,
}

impl ImageRequest {
    pub fn option(&self, key: &str) -> Option<&str> {
        self.options.get(key).map(String::as_str)
    }
}

impl ImageOutput {
    /// Lee una imagen del disco (para usarla como referencia).
    pub fn from_path(path: &std::path::Path) -> Result<Self, String> {
        let bytes = std::fs::read(path)
            .map_err(|e| format!("No se pudo leer {}: {e}", path.display()))?;
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("png")
            .to_ascii_lowercase();
        let mime_type = match ext.as_str() {
            "jpg" | "jpeg" => "image/jpeg",
            "webp" => "image/webp",
            "gif" => "image/gif",
            _ => "image/png",
        };
        Ok(Self {
            bytes,
            mime_type: mime_type.to_string(),
        })
    }

    pub fn base64(&self) -> String {
        use base64::Engine;
        base64::engine::general_purpose::STANDARD.encode(&self.bytes)
    }

    pub fn extension(&self) -> &'static str {
        match self.mime_type.as_str() {
            "image/jpeg" => "jpg",
            "image/webp" => "webp",
            "image/gif" => "gif",
            _ => "png",
        }
    }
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

    /// Lista los modelos disponibles con la API key (sirve también de test de conexión).
    fn list_models(&self) -> BoxFuture<'static, Result<Vec<ModelInfo>, String>>;
}

pub fn create_provider(kind: ProviderKind, api_key: &str) -> Arc<dyn LlmProvider> {
    let api_key = api_key.trim().to_string();
    match kind {
        ProviderKind::OpenAi => Arc::new(openai::OpenAiProvider::new(api_key)),
        ProviderKind::Anthropic => Arc::new(anthropic::AnthropicProvider::new(api_key)),
        ProviderKind::Gemini => Arc::new(gemini::GeminiProvider::new(api_key)),
        ProviderKind::OpenRouter => Arc::new(openrouter::OpenRouterProvider::new(api_key)),
        ProviderKind::ChatGpt => Arc::new(codex::CodexProvider),
        ProviderKind::GoogleAccount => Arc::new(antigravity::AntigravityProvider),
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
                && (kind.uses_account() || !k.api_key.trim().is_empty())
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
        ProviderKind::ChatGpt,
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
    /// Número de línea (1-based) en la versión original, si existe.
    pub old_line: Option<usize>,
    /// Número de línea (1-based) en la versión nueva, si existe.
    pub new_line: Option<usize>,
}

impl DiffLine {
    /// Separador entre bloques o cabecera de archivo (sin números de línea).
    pub fn separator(text: impl Into<String>) -> Self {
        Self {
            tag: similar::ChangeTag::Equal,
            text: text.into(),
            old_line: None,
            new_line: None,
        }
    }

    pub fn is_separator(&self) -> bool {
        self.old_line.is_none() && self.new_line.is_none()
    }
}

/// Estado de una tarea de la lista del agente.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanStatus {
    Pending,
    InProgress,
    Completed,
}

impl PlanStatus {
    pub fn parse(value: &str) -> Self {
        match value {
            "in_progress" | "inProgress" => Self::InProgress,
            "completed" => Self::Completed,
            _ => Self::Pending,
        }
    }
}

/// Tarea de la lista del agente.
#[derive(Debug, Clone, PartialEq)]
pub struct PlanItem {
    pub content: String,
    pub status: PlanStatus,
}

impl PlanItem {
    pub fn to_saved(&self) -> crate::db::models::SavedPlanItem {
        crate::db::models::SavedPlanItem {
            content: self.content.clone(),
            status: match self.status {
                PlanStatus::Pending => "pending",
                PlanStatus::InProgress => "in_progress",
                PlanStatus::Completed => "completed",
            }
            .into(),
        }
    }

    pub fn from_saved(saved: &crate::db::models::SavedPlanItem) -> Self {
        Self {
            content: saved.content.clone(),
            status: PlanStatus::parse(&saved.status),
        }
    }
}

/// Frase corta con lo que hace una llamada a herramienta («Leyendo src/main.rs»).
pub fn describe_call(call: &ToolCall) -> String {
    let arg = |name: &str| {
        call.arguments
            .get(name)
            .and_then(serde_json::Value::as_str)
            .map(|s| s.lines().next().unwrap_or("").chars().take(80).collect::<String>())
            .filter(|s| !s.trim().is_empty())
    };
    match call.name.as_str() {
        "list_files" => match arg("pattern") {
            Some(pattern) => format!("Buscando archivos {pattern}"),
            None => format!("Listando {}", arg("path").unwrap_or_else(|| ".".into())),
        },
        "search_files" => format!("Buscando «{}»", arg("query").unwrap_or_default()),
        "read_file" => match call.arguments.get("paths").and_then(|p| p.as_array()) {
            Some(paths) if paths.len() > 1 => format!("Leyendo {} archivos", paths.len()),
            Some(paths) if paths.len() == 1 => {
                format!("Leyendo {}", paths[0].as_str().unwrap_or("?"))
            }
            _ => format!("Leyendo {}", arg("path").unwrap_or_else(|| "?".into())),
        },
        "edit_file" | "write_file" | "propose_edit" => {
            format!("Editando {}", arg("path").unwrap_or_else(|| "?".into()))
        }
        "run_command" => format!("Ejecutando {}", arg("command").unwrap_or_default()),
        "update_todos" => "Actualizando la lista de tareas".into(),
        "find_symbol" => format!("Buscando la definición de {}", arg("name").unwrap_or_default()),
        "web_fetch" => format!("Leyendo {}", arg("url").unwrap_or_default()),
        "diagnostics" => "Comprobando errores del proyecto".into(),
        "present_plan" => "Presentando el plan".into(),
        "explore" => format!("Subagente: {}", arg("task").unwrap_or_default()),
        "generate_image" => "Generando una imagen".into(),
        "render_native_chart" => "Creando un gráfico".into(),
        other => format!("Usando {other}"),
    }
}

/// Cuánto pregunta el Modo Código antes de cambiar archivos o ejecutar comandos.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PermissionMode {
    /// Pide aprobación para cada edición y cada comando.
    #[default]
    Ask,
    /// Aplica ediciones y comandos seguros; pregunta sólo por lo importante.
    Auto,
    /// No pregunta nada.
    Full,
    /// Sólo lee y propone un plan; edita cuando el usuario lo aprueba.
    Plan,
}

impl PermissionMode {
    pub const ALL: [PermissionMode; 4] = [Self::Plan, Self::Ask, Self::Auto, Self::Full];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ask => "ask",
            Self::Auto => "auto",
            Self::Full => "full",
            Self::Plan => "plan",
        }
    }

    pub fn parse(value: &str) -> Self {
        match value {
            "auto" => Self::Auto,
            "full" => Self::Full,
            "plan" => Self::Plan,
            _ => Self::Ask,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Ask => "Preguntar",
            Self::Auto => "Supervisado",
            Self::Full => "Libre",
            Self::Plan => "Plan",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::Ask => "Pide permiso para cada cambio y cada comando",
            Self::Auto => "Edita sin preguntar; los comandos (salvo consultas de git) y la red piden permiso",
            Self::Full => "No pregunta nada. Úsalo sólo en proyectos de confianza",
            Self::Plan => "Sólo investiga y propone un plan; edita cuando lo apruebas",
        }
    }
}

#[derive(Debug, Clone)]
pub enum ApprovalKind {
    Edit {
        path: String,
        reason: String,
        diff: Vec<DiffLine>,
        /// Llamada a herramienta que originó la edición (si la hay).
        call_id: Option<String>,
    },
    Command {
        command: String,
        /// Llamada a herramienta que originó el comando (si la hay).
        call_id: Option<String>,
    },
    /// Plan propuesto en el modo Plan (Markdown).
    Plan { plan: String, call_id: Option<String> },
}

impl ApprovalKind {
    pub fn call_id(&self) -> Option<&str> {
        match self {
            ApprovalKind::Edit { call_id, .. }
            | ApprovalKind::Command { call_id, .. }
            | ApprovalKind::Plan { call_id, .. } => call_id.as_deref(),
        }
    }
}

/// Solicitud de aprobación explícita enviada desde Tokio a la UI.
#[derive(Clone)]
pub struct ApprovalRequest {
    pub kind: ApprovalKind,
    responder: Arc<std::sync::Mutex<Option<futures::channel::oneshot::Sender<bool>>>>,
    /// Ediciones: se pueden aceptar bloques sueltos del diff.
    pub partial: bool,
    /// Bloques del diff aceptados (`None` = todos).
    hunks: Arc<std::sync::Mutex<Option<Vec<bool>>>>,
    /// Comandos: el usuario eligió «Permitir siempre».
    always: Arc<std::sync::atomic::AtomicBool>,
    /// Regla que guardaría «Permitir siempre»; sin ella no se ofrece.
    pub always_rule: Option<String>,
}

impl ApprovalRequest {
    pub fn new(kind: ApprovalKind) -> (Self, futures::channel::oneshot::Receiver<bool>) {
        let (tx, rx) = futures::channel::oneshot::channel();
        (
            Self {
                kind,
                responder: Arc::new(std::sync::Mutex::new(Some(tx))),
                partial: false,
                hunks: Arc::default(),
                always: Arc::default(),
                always_rule: None,
            },
            rx,
        )
    }

    /// Permite aprobar sólo algunos bloques del diff.
    pub fn with_partial(mut self) -> Self {
        self.partial = true;
        self
    }

    /// Ofrece «Permitir siempre» con esta regla.
    pub fn offering_always(mut self, rule: Option<String>) -> Self {
        self.always_rule = rule;
        self
    }

    pub fn respond(&self, approved: bool) {
        if let Some(tx) = self.responder.lock().unwrap().take() {
            let _ = tx.send(approved);
        }
    }

    /// Aprueba sólo los bloques marcados (en el orden del diff).
    pub fn respond_hunks(&self, accepted: Vec<bool>) {
        let any = accepted.iter().any(|a| *a);
        *self.hunks.lock().unwrap() = Some(accepted);
        self.respond(any);
    }

    /// Aprueba el comando y recuerda la regla para el proyecto.
    pub fn respond_always(&self) {
        self.always.store(true, std::sync::atomic::Ordering::SeqCst);
        self.respond(true);
    }

    pub fn accepted_hunks(&self) -> Option<Vec<bool>> {
        self.hunks.lock().unwrap().clone()
    }

    pub fn always(&self) -> bool {
        self.always.load(std::sync::atomic::Ordering::SeqCst)
    }
}

/// Eventos enviados por el canal Tokio → GPUI.
#[derive(Clone)]
pub enum AgentEvent {
    /// Fragmento de texto en streaming.
    Delta(String),
    /// Sustituye todo el texto en streaming.
    SetText(String),
    /// Aviso de progreso del modelo (preámbulo); `None` lo retira.
    Progress(Option<String>),
    /// La conversación cambió en SQLite: la UI debe recargarla.
    Reload,
    Approval(ApprovalRequest),
    /// Edición aplicada sin pedir permiso (modos Auto y Libre): su diff.
    EditApplied {
        call_id: String,
        diff: Vec<DiffLine>,
    },
    CommandOutput {
        command: String,
        output: String,
    },
    /// Comando del Modo Código que empieza a ejecutarse (`id` = llamada).
    CommandStarted {
        id: String,
        command: String,
    },
    /// Fragmento de salida en vivo de un comando.
    CommandChunk {
        id: String,
        text: String,
    },
    /// El comando terminó: salida completa (con el código de salida).
    CommandFinished {
        id: String,
        output: String,
    },
    /// El agente cambió el modo de permisos (plan aprobado).
    PermissionChanged(PermissionMode),
    Error(String),
    /// Algo falló, pero el turno sigue adelante.
    Warning(String),
    /// La conversación se compactó (hay un resumen nuevo).
    Compacted,
    /// Qué está haciendo el agente ahora (`None` = nada en concreto).
    Activity(Option<String>),
    /// Lista de tareas del agente (update_todos o el plan de Codex).
    Plan(Vec<PlanItem>),
    /// Pasos del agente hasta ahora (Codex) y el mensaje donde se guardan.
    Steps {
        message_id: String,
        steps: Vec<crate::db::models::WorkStep>,
    },
    Finished,
}

/// Ejecutor de herramientas de un modo (Chat o Código).
pub trait ToolExecutor: Send + Sync + 'static {
    fn system_prompt(&self) -> String;
    /// Ajustes para ejecutar el turno con Codex (cuenta de ChatGPT).
    fn codex_settings(&self) -> codex::CodexTurnSettings;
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
    pub effort: Option<String>,
    /// Modo de la conversación (para el registro de gasto).
    pub mode: crate::db::models::ConversationMode,
    /// Ventana de contexto del modelo; con valor, se autocompacta al pasar del 75 %.
    pub context_window: Option<usize>,
    /// Se activa cuando el usuario detiene la respuesta.
    pub cancel: Cancel,
}

/// Señal para detener un turno en curso. Se puede clonar y esperar desde
/// cualquier tarea; una vez activada queda activada.
#[derive(Clone)]
pub struct Cancel(Arc<tokio::sync::watch::Sender<bool>>);

impl Default for Cancel {
    fn default() -> Self {
        Self(Arc::new(tokio::sync::watch::Sender::new(false)))
    }
}

impl Cancel {
    pub fn cancel(&self) {
        self.0.send_replace(true);
    }

    pub fn is_cancelled(&self) -> bool {
        *self.0.borrow()
    }

    /// Termina cuando se detiene el turno (al momento si ya lo estaba).
    pub async fn cancelled(&self) {
        let mut rx = self.0.subscribe();
        let _ = rx.wait_for(|stopped| *stopped).await;
    }
}

/// Texto que reciben como resultado las herramientas que no llegaron a terminar.
pub(crate) const STOPPED_TOOL_RESULT: &str = "[Detenido por el usuario antes de terminar]";

/// Convierte un mensaje guardado (con sus adjuntos) al formato normalizado.
pub(crate) fn message_to_chat(
    message: crate::db::models::Message,
    attachments: &[crate::db::models::Attachment],
    supports_vision: bool,
) -> ChatMessage {
    let mut parts = Vec::new();
    let text = message.body.context_text();
    if !text.is_empty() {
        parts.push(ContentPart::Text(text));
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
}

/// Resultado de una herramienta de la que no quedó constancia (la app se cerró
/// o falló mientras se ejecutaba).
const INTERRUPTED_TOOL_RESULT: &str = "[La herramienta no llegó a terminar y no hay resultado. \
    Comprueba su efecto antes de repetirla.]";

/// Los proveedores rechazan un historial con una llamada sin resultado o un
/// resultado sin llamada: los huecos se completan y los sueltos se descartan.
fn close_pending_tool_calls(history: Vec<ChatMessage>) -> Vec<ChatMessage> {
    let mut closed = Vec::with_capacity(history.len());
    let mut messages = history.into_iter().peekable();
    while let Some(message) = messages.next() {
        // Un resultado que llega aquí no sigue a su llamada.
        if message.role == Role::Tool {
            continue;
        }
        let calls = message.tool_calls.clone();
        closed.push(message);
        if calls.is_empty() {
            continue;
        }
        let mut results = Vec::new();
        while let Some(result) = messages.next_if(|m| m.role == Role::Tool) {
            results.push(result);
        }
        for call in calls {
            let found = results
                .iter()
                .position(|r| r.tool_call_id.as_deref() == Some(call.id.as_str()));
            closed.push(match found {
                Some(index) => results.remove(index),
                None => ChatMessage {
                    role: Role::Tool,
                    parts: vec![ContentPart::Text(INTERRUPTED_TOOL_RESULT.to_string())],
                    tool_calls: Vec::new(),
                    tool_call_id: Some(call.id),
                    tool_name: Some(call.name),
                },
            });
        }
    }
    closed
}

/// Identificadores de las llamadas que ya están en la conversación.
fn used_call_ids(db: &Db, conversation_id: &str) -> std::collections::HashSet<String> {
    db.messages(conversation_id)
        .unwrap_or_default()
        .into_iter()
        .flat_map(|m| m.body.tool_calls)
        .map(|call| call.id)
        .collect()
}

/// El identificador de una llamada la une con su resultado y con su punto de
/// restauración, y algunos modelos repiten los suyos («call_0»): se cambian.
fn make_call_ids_unique(
    calls: &mut [ToolCall],
    used: &mut std::collections::HashSet<String>,
    prefix: &str,
) {
    for call in calls {
        if call.id.is_empty()
            || used.contains(&call.id)
            || crate::workspace::checkpoints::exists(&call.id)
        {
            call.id = format!("{prefix}{}", uuid::Uuid::new_v4().simple());
        }
        used.insert(call.id.clone());
    }
}

/// Reconstruye el historial normalizado de una conversación desde SQLite. Si la
/// conversación está compactada, empieza por el resumen y sigue con los
/// mensajes posteriores a él.
pub fn build_history(
    db: &Db,
    conversation_id: &str,
    supports_vision: bool,
) -> Result<Vec<ChatMessage>, String> {
    let mut messages = db.messages(conversation_id)?;
    let attachments = db.attachments_for_conversation(conversation_id)?;
    let summary = db.summary(conversation_id).and_then(|summary| {
        let pos = messages
            .iter()
            .position(|m| m.id == summary.last_message_id)?;
        messages.drain(..=pos);
        Some(summary.summary)
    });
    let mut history = close_pending_tool_calls(
        messages
            .into_iter()
            .map(|message| message_to_chat(message, &attachments, supports_vision))
            .collect(),
    );
    if let Some(summary) = summary {
        let text = format!("{}\n\n{summary}", context::SUMMARY_HEADER);
        // El historial debe empezar por el usuario: el resumen se une al primer
        // mensaje si es suyo o va delante como mensaje propio.
        match history.first_mut() {
            Some(first) if first.role == Role::User => {
                first.parts.insert(0, ContentPart::Text(text));
            }
            _ => history.insert(
                0,
                ChatMessage {
                    role: Role::User,
                    parts: vec![ContentPart::Text(format!(
                        "{text}\n\nContinúa con la tarea a partir de aquí."
                    ))],
                    tool_calls: Vec::new(),
                    tool_call_id: None,
                    tool_name: None,
                },
            ),
        }
    }
    Ok(history)
}

/// Compacta la conversación antes de enviarla si supera el 75 % de la ventana.
async fn maybe_compact(
    config: &AgentConfig,
    system: &str,
    tools: &[ToolSpec],
    events: &async_channel::Sender<AgentEvent>,
) {
    let Some(window) = config.context_window else {
        return;
    };
    let usage = context::measure(&config.db, &config.conversation_id, system, tools, window);
    if !usage.needs_compaction() {
        return;
    }
    let _ = events
        .send(AgentEvent::Progress(Some("Compactando el contexto…".into())))
        .await;
    let result = context::compact(
        &config.db,
        &config.conversation_id,
        config.provider,
        &config.api_key,
        &config.model,
        window,
        false,
    )
    .await;
    let _ = events.send(AgentEvent::Progress(None)).await;
    match result {
        Ok(true) => {
            let _ = events.send(AgentEvent::Compacted).await;
            let _ = events.send(AgentEvent::Reload).await;
        }
        Ok(false) => {}
        Err(error) => {
            let _ = events
                .send(AgentEvent::Warning(format!(
                    "No se pudo compactar el contexto: {error}"
                )))
                .await;
        }
    }
}

/// Lo que se guarda de una respuesta, si algo. Al detenerla o si falla, sus
/// llamadas se descartan: no se van a ejecutar y quedarían sin resultado. El
/// texto a medias se conserva marcado, para no darlo por completo. Si el turno
/// ya iba por un paso posterior (`continuing`), la marca se guarda aun sin
/// texto: lo anterior no es la respuesta entera.
fn reply_body(
    text: String,
    mut tool_calls: Vec<ToolCall>,
    stopped: bool,
    error: Option<&str>,
    continuing: bool,
) -> Option<crate::db::models::MessageBody> {
    if stopped || error.is_some() {
        tool_calls.clear();
    }
    let cut_turn = continuing && error.is_some();
    if text.is_empty() && tool_calls.is_empty() && !stopped && !cut_turn {
        return None;
    }
    Some(crate::db::models::MessageBody {
        text,
        tool_calls,
        stopped,
        incomplete: error.filter(|_| !stopped).map(str::to_string),
        ..Default::default()
    })
}

/// Ejecuta un turno completo: streaming, persistencia, herramientas y re-envío.
pub async fn run_agent(
    config: AgentConfig,
    executor: Arc<dyn ToolExecutor>,
    events: async_channel::Sender<AgentEvent>,
) {
    use crate::db::models::MessageBody;

    // La cuenta de ChatGPT se ejecuta a través del agente oficial de Codex.
    if config.provider == ProviderKind::ChatGpt {
        let instructions = executor.codex_settings().instructions.unwrap_or_default();
        maybe_compact(&config, &instructions, &[], &events).await;
        codex::run_turn(config, executor, events).await;
        return;
    }
    // La cuenta de Google, a través del agente oficial de Antigravity.
    if config.provider == ProviderKind::GoogleAccount {
        antigravity::run_turn(config, executor, events).await;
        return;
    }

    let provider = create_provider(config.provider, &config.api_key);
    provider.prepare().await;
    let capabilities = provider.capabilities(&config.model);
    let tools = if capabilities.supports_tools {
        executor.tools()
    } else {
        Vec::new()
    };

    let system = executor.system_prompt();
    for step in 0..MAX_AGENT_STEPS {
        maybe_compact(&config, &system, &tools, &events).await;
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
            system: Some(system.clone()),
            messages: history,
            tools: tools.clone(),
            effort: config.effort.clone(),
        };

        let _ = events
            .send(AgentEvent::Activity(Some("Pensando…".into())))
            .await;
        let mut stream = provider.chat_stream(request);
        let mut text = String::new();
        let mut received = Vec::new();
        let mut error = None;
        let mut stopped = false;
        loop {
            let event = tokio::select! {
                biased;
                _ = config.cancel.cancelled() => {
                    stopped = true;
                    break;
                }
                event = stream.next() => match event {
                    Some(event) => event,
                    None => break,
                },
            };
            match event {
                StreamEvent::TextDelta(delta) => {
                    if text.is_empty() {
                        let _ = events
                            .send(AgentEvent::Activity(Some("Escribiendo…".into())))
                            .await;
                    }
                    text.push_str(&delta);
                    let _ = events.send(AgentEvent::Delta(delta)).await;
                }
                StreamEvent::ToolCall(call) => received.push(call),
                StreamEvent::Usage(usage) => {
                    let _ = config.db.record_usage(
                        config.provider,
                        &config.model,
                        config.mode.as_str(),
                        Some(&config.conversation_id),
                        &usage,
                    );
                }
                StreamEvent::Error(e) => error = Some(e),
                StreamEvent::Done => break,
            }
        }

        drop(stream);
        let mut assistant_id = None;
        let mut calls = Vec::new();
        if let Some(mut body) = reply_body(text, received, stopped, error.as_deref(), step > 0) {
            if !body.tool_calls.is_empty() {
                let mut used = used_call_ids(&config.db, &config.conversation_id);
                let prefix = match config.provider {
                    ProviderKind::Gemini => gemini::LOCAL_ID_PREFIX,
                    _ => "call_",
                };
                make_call_ids_unique(&mut body.tool_calls, &mut used, prefix);
                calls = body.tool_calls.clone();
            }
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
            // Cada llamada necesita su resultado en el historial; las que no
            // llegan a ejecutarse se cierran como detenidas.
            let result = if config.cancel.is_cancelled() {
                STOPPED_TOOL_RESULT.to_string()
            } else {
                let _ = events
                    .send(AgentEvent::Activity(Some(describe_call(&call))))
                    .await;
                tokio::select! {
                    biased;
                    _ = config.cancel.cancelled() => STOPPED_TOOL_RESULT.to_string(),
                    result = executor.execute(call.clone(), assistant_id.clone(), events.clone()) => result,
                }
            };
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
        if config.cancel.is_cancelled() {
            break;
        }
    }
    let _ = events.send(AgentEvent::Finished).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(id: &str) -> ToolCall {
        ToolCall {
            id: id.to_string(),
            name: "read_file".to_string(),
            arguments: serde_json::json!({}),
            thought_signature: None,
        }
    }

    fn message(role: Role, calls: &[&str], result_of: Option<&str>) -> ChatMessage {
        ChatMessage {
            role,
            parts: vec![ContentPart::Text("x".to_string())],
            tool_calls: calls.iter().map(|id| call(id)).collect(),
            tool_call_id: result_of.map(str::to_string),
            tool_name: result_of.map(|_| "read_file".to_string()),
        }
    }

    fn shape(history: &[ChatMessage]) -> Vec<String> {
        history
            .iter()
            .map(|m| match &m.tool_call_id {
                Some(id) => format!("result {id}"),
                None => format!("{} {}", m.role.as_str(), m.tool_calls.len()),
            })
            .collect()
    }

    #[test]
    fn interrupted_tools_do_not_break_the_history() {
        let history = close_pending_tool_calls(vec![
            message(Role::User, &[], None),
            message(Role::Assistant, &["a", "b"], None),
            // Sólo llegó el resultado de la segunda.
            message(Role::Tool, &[], Some("b")),
            message(Role::User, &[], None),
            // Un resultado sin llamada no se envía.
            message(Role::Tool, &[], Some("suelto")),
            // La app se cerró con la herramienta en marcha.
            message(Role::Assistant, &["c"], None),
        ]);
        assert_eq!(
            shape(&history),
            [
                "user 0",
                "assistant 2",
                "result a",
                "result b",
                "user 0",
                "assistant 1",
                "result c",
            ]
        );
        assert_eq!(history[2].text(), INTERRUPTED_TOOL_RESULT);
        assert_eq!(history[3].text(), "x");
        // Repetir el arreglo no cambia nada.
        assert_eq!(shape(&close_pending_tool_calls(history.clone())), shape(&history));
    }

    #[test]
    fn a_cut_reply_is_kept_marked_and_runs_nothing() {
        let reply = |text: &str, stopped, error| {
            reply_body(text.into(), vec![call("a")], stopped, error, false)
        };
        let body = reply("a medi", false, Some("cortada")).unwrap();
        assert!(body.tool_calls.is_empty());
        assert_eq!(body.incomplete.as_deref(), Some("cortada"));
        // Sigue marcada al guardarla, y el modelo lo sabe.
        let saved = crate::db::models::MessageBody::from_json(&body.to_json());
        assert_eq!(saved.incomplete.as_deref(), Some("cortada"));
        assert!(saved.context_text().starts_with("a medi\n["));
        assert!(saved.context_text().contains("incompleta"));
        // Sin texto no queda nada que guardar, salvo que el turno ya hubiera
        // avanzado: entonces lo anterior no puede parecer la respuesta entera.
        assert!(reply("", false, Some("cortada")).is_none());
        let later = reply_body(String::new(), Vec::new(), false, Some("cortada"), true).unwrap();
        assert_eq!(later.incomplete.as_deref(), Some("cortada"));
        assert!(later.context_text().contains("incompleta"));
        assert!(reply_body(String::new(), Vec::new(), false, None, true).is_none());
        // Lo detenido por el usuario no es un fallo.
        let stopped = reply("a", true, Some("x")).unwrap();
        assert!(stopped.stopped && stopped.incomplete.is_none() && stopped.tool_calls.is_empty());
        let complete = reply("a", false, None).unwrap();
        assert!(complete.incomplete.is_none() && complete.tool_calls.len() == 1);
        assert!(!complete.to_json().contains("incomplete"));
    }

    #[test]
    fn repeated_call_ids_are_replaced() {
        let mut used = std::collections::HashSet::from(["call_0".to_string()]);
        let mut calls = [call("call_0"), call("nuevo"), call("nuevo"), call("")];
        make_call_ids_unique(&mut calls, &mut used, "call_");
        assert_eq!(calls[1].id, "nuevo");
        let ids: std::collections::HashSet<&str> = calls.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids.len(), 4);
        assert!(!ids.contains("call_0"));
        // OpenAI no admite identificadores de más de 40 caracteres.
        assert!(calls.iter().all(|c| !c.id.is_empty() && c.id.len() <= 40));
    }
}
