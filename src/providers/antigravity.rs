//! Cuenta de Google a través de Antigravity CLI, el agente oficial de Google.
//!
//! Igual que con ChatGPT y Codex, Nexo no implementa OAuth ni guarda
//! credenciales: lanza `agy acp` (el servidor Agent Client Protocol que
//! Antigravity ofrece a editores y herramientas) y es Antigravity quien inicia
//! sesión con Google y guarda los tokens. Cada conversación de Chat o Código es
//! una sesión ACP; Nexo retransmite el texto, los pasos y los permisos.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::pin::Pin;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures::channel::oneshot;
use futures::future::BoxFuture;
use futures::stream::BoxStream;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};

use super::codex::{headline, tail};
use super::*;
use crate::db::models::{MessageBody, SavedPlanItem, StepKind, StepStatus, WorkStep};
use crate::workspace::fs_guard::FsGuard;

const PROVIDER: ProviderKind = ProviderKind::GoogleAccount;

/// Carpeta de datos de Antigravity propia de Nexo (dentro de `~/.gemini`). Sus
/// ajustes no tocan los del usuario y las conversaciones de Nexo no se mezclan
/// con las suyas; la sesión de Google es la misma.
const APP_DATA_DIR: &str = "antigravity-nexo";

/// Niveles de razonamiento que Antigravity añade como sufijo al modelo.
const EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

#[derive(Clone, Debug)]
enum Incoming {
    Notification { method: String, params: Value },
    Request { id: Value, method: String, params: Value },
    Closed,
}

/// Una petición en curso: sus avisos y, al final, su respuesta. Antigravity
/// manda los avisos antes de responder, pero aquí llegan por caminos distintos:
/// con la respuesta en la mano todavía pueden quedar trozos de texto en la cola.
struct PromptStream<F> {
    prompt: Pin<Box<F>>,
    messages: async_channel::Receiver<Incoming>,
    finished: Option<Result<Value, String>>,
}

enum Next {
    Message(Incoming),
    /// La respuesta, cuando ya no quedan avisos por leer.
    Done(Result<Value, String>),
}

impl<F: Future<Output = Result<Value, String>>> PromptStream<F> {
    fn new(prompt: F, messages: async_channel::Receiver<Incoming>) -> Self {
        Self {
            prompt: Box::pin(prompt),
            messages,
            finished: None,
        }
    }

    /// Se puede cancelar sin perder nada. Tras `Done` no se vuelve a llamar.
    async fn next(&mut self) -> Next {
        if self.finished.is_none() {
            tokio::select! {
                biased;
                message = self.messages.recv() => return match message {
                    Ok(message) => Next::Message(message),
                    Err(_) => Next::Done(Err("Antigravity se cerró".into())),
                },
                result = &mut self.prompt => self.finished = Some(result),
            }
        }
        // Sólo quedan por leer los avisos: un permiso que se pidiera ahora ya
        // no tiene turno al que aplicarse.
        while let Ok(message) = self.messages.try_recv() {
            if matches!(message, Incoming::Notification { .. }) {
                return Next::Message(message);
            }
        }
        Next::Done(
            self.finished
                .take()
                .unwrap_or_else(|| Err("Antigravity se cerró".into())),
        )
    }
}

struct Inner {
    stdin: tokio::sync::Mutex<ChildStdin>,
    pending: Mutex<HashMap<i64, oneshot::Sender<Result<Value, String>>>>,
    subscribers: Mutex<Vec<async_channel::Sender<Incoming>>>,
    next_id: AtomicI64,
    alive: AtomicBool,
    /// Sesiones abiertas o cargadas en este proceso.
    sessions: Mutex<HashSet<String>>,
    child: Mutex<Child>,
}

#[derive(Clone)]
struct AcpClient {
    inner: Arc<Inner>,
}

fn gemini_home() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(|home| PathBuf::from(home).join(".gemini"))
}

/// Ruta de `agy`: la instalación estándar en Windows o el PATH.
fn agy_path() -> PathBuf {
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        let path = PathBuf::from(local).join("agy").join("bin").join("agy.exe");
        if path.exists() {
            return path;
        }
    }
    PathBuf::from("agy")
}

/// Ajustes de la carpeta de Nexo: Antigravity pide permiso antes de cada
/// edición y cada comando, y Nexo decide según su modo de permisos.
fn ensure_settings() {
    let Some(dir) = gemini_home().map(|home| home.join(APP_DATA_DIR)) else {
        return;
    };
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("settings.json");
    let mut settings = std::fs::read_to_string(&path)
        .ok()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}));
    if settings.get("toolPermission").and_then(Value::as_str) == Some("strict") {
        return;
    }
    settings["toolPermission"] = json!("strict");
    if let Ok(text) = serde_json::to_string_pretty(&settings) {
        let _ = std::fs::write(&path, text);
    }
}

impl AcpClient {
    async fn spawn() -> Result<Self, String> {
        ensure_settings();
        let mut command = Command::new(agy_path());
        command
            .args(["acp", "--app-data-dir", APP_DATA_DIR])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        #[cfg(windows)]
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        let mut child = command.spawn().map_err(|e| {
            format!(
                "No se encontró Antigravity CLI ({e}). Instálalo desde antigravity.google para conectar tu cuenta de Google."
            )
        })?;
        let stdin = child.stdin.take().ok_or("Antigravity no abrió stdin")?;
        let stdout = child.stdout.take().ok_or("Antigravity no abrió stdout")?;
        let inner = Arc::new(Inner {
            stdin: tokio::sync::Mutex::new(stdin),
            pending: Mutex::new(HashMap::new()),
            subscribers: Mutex::new(Vec::new()),
            next_id: AtomicI64::new(1),
            alive: AtomicBool::new(true),
            sessions: Mutex::new(HashSet::new()),
            child: Mutex::new(child),
        });

        let reader = inner.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let Ok(message) = serde_json::from_str::<Value>(&line) else {
                    continue;
                };
                let method = message.get("method").and_then(Value::as_str).map(str::to_string);
                let id = message.get("id").cloned().filter(|id| !id.is_null());
                let params = message.get("params").cloned().unwrap_or(Value::Null);
                match (method, id) {
                    (Some(method), Some(id)) => {
                        broadcast(&reader, Incoming::Request { id, method, params })
                    }
                    (Some(method), None) => {
                        broadcast(&reader, Incoming::Notification { method, params })
                    }
                    (None, Some(id)) => {
                        let id = id
                            .as_i64()
                            .or_else(|| id.as_str().and_then(|s| s.parse().ok()));
                        let Some(id) = id else { continue };
                        let sender = reader.pending.lock().unwrap().remove(&id);
                        if let Some(sender) = sender {
                            let result = match message.get("error") {
                                Some(error) => Err(error
                                    .get("message")
                                    .and_then(Value::as_str)
                                    .unwrap_or("Error de Antigravity")
                                    .to_string()),
                                None => Ok(message.get("result").cloned().unwrap_or(Value::Null)),
                            };
                            let _ = sender.send(result);
                        }
                    }
                    (None, None) => {}
                }
            }
            reader.alive.store(false, Ordering::SeqCst);
            for (_, sender) in reader.pending.lock().unwrap().drain() {
                let _ = sender.send(Err("Antigravity se cerró".into()));
            }
            broadcast(&reader, Incoming::Closed);
        });

        let client = Self { inner };
        client
            .request(
                "initialize",
                json!({
                    "protocolVersion": 1,
                    "clientCapabilities": {
                        "fs": { "readTextFile": false, "writeTextFile": false },
                        "terminal": false,
                    },
                    "clientInfo": {
                        "name": "nexo",
                        "title": crate::APP_NAME,
                        "version": env!("CARGO_PKG_VERSION"),
                    },
                }),
            )
            .await?;
        Ok(client)
    }

    fn is_alive(&self) -> bool {
        self.inner.alive.load(Ordering::SeqCst)
    }

    fn kill(&self) {
        let _ = self.inner.child.lock().unwrap().start_kill();
    }

    async fn write(&self, message: Value) -> Result<(), String> {
        let mut line = message.to_string();
        line.push('\n');
        let mut stdin = self.inner.stdin.lock().await;
        stdin
            .write_all(line.as_bytes())
            .await
            .map_err(|e| format!("No se pudo escribir a Antigravity: {e}"))?;
        stdin.flush().await.map_err(|e| e.to_string())
    }

    async fn request(&self, method: &str, params: Value) -> Result<Value, String> {
        let id = self.inner.next_id.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        self.inner.pending.lock().unwrap().insert(id, tx);
        self.write(json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }))
            .await?;
        rx.await.map_err(|_| "Antigravity se cerró".to_string())?
    }

    async fn notify(&self, method: &str, params: Value) -> Result<(), String> {
        self.write(json!({ "jsonrpc": "2.0", "method": method, "params": params }))
            .await
    }

    async fn respond(&self, id: Value, result: Value) -> Result<(), String> {
        self.write(json!({ "jsonrpc": "2.0", "id": id, "result": result }))
            .await
    }

    async fn respond_error(&self, id: Value, message: &str) -> Result<(), String> {
        self.write(json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": -32601, "message": message },
        }))
        .await
    }

    fn subscribe(&self) -> async_channel::Receiver<Incoming> {
        let (tx, rx) = async_channel::unbounded();
        self.inner.subscribers.lock().unwrap().push(tx);
        rx
    }

    fn has_session(&self, id: &str) -> bool {
        self.inner.sessions.lock().unwrap().contains(id)
    }

    fn remember_session(&self, id: &str) {
        self.inner.sessions.lock().unwrap().insert(id.to_string());
    }

    async fn new_session(&self, cwd: &str) -> Result<Value, String> {
        let created = self
            .request("session/new", json!({ "cwd": cwd, "mcpServers": [] }))
            .await?;
        if let Some(id) = created.get("sessionId").and_then(Value::as_str) {
            self.remember_session(id);
        }
        Ok(created)
    }

    /// Cierra una sesión que ya no se va a usar (si Antigravity lo admite).
    async fn close_session(&self, id: &str) {
        let _ = self
            .request("session/close", json!({ "sessionId": id }))
            .await;
        self.inner.sessions.lock().unwrap().remove(id);
    }

    /// Elige el modelo (y el nivel de razonamiento, como sufijo) de la sesión.
    async fn set_model(&self, session_id: &str, model: &str, effort: Option<&str>) -> Result<(), String> {
        if let Some(effort) = effort.filter(|e| EFFORTS.contains(e)) {
            let variant = format!("{model}-{effort}");
            if self
                .request("session/set_model", json!({ "sessionId": session_id, "modelId": variant }))
                .await
                .is_ok()
            {
                return Ok(());
            }
        }
        self.request("session/set_model", json!({ "sessionId": session_id, "modelId": model }))
            .await
            .map(|_| ())
    }
}

fn broadcast(inner: &Inner, message: Incoming) {
    inner
        .subscribers
        .lock()
        .unwrap()
        .retain(|tx| tx.try_send(message.clone()).is_ok());
}

static CLIENT: tokio::sync::Mutex<Option<AcpClient>> = tokio::sync::Mutex::const_new(None);

/// Cliente compartido; se relanza si el proceso de Antigravity terminó.
async fn client() -> Result<AcpClient, String> {
    let mut guard = CLIENT.lock().await;
    if let Some(client) = guard.as_ref()
        && client.is_alive()
    {
        return Ok(client.clone());
    }
    let client = AcpClient::spawn().await?;
    *guard = Some(client.clone());
    Ok(client)
}

// ------------------------------------------------------------------ cuenta

/// Cuenta de Google con la que Antigravity tiene sesión iniciada.
#[derive(Clone, Debug)]
pub struct AccountInfo {
    /// Plan de la cuenta (p. ej. «Google AI Pro»).
    pub plan: Option<String>,
}

pub enum AccountStatus {
    SignedIn(AccountInfo),
    /// Sin sesión, con el motivo que da Antigravity.
    SignedOut(String),
}

/// Modelos de la última comprobación de la cuenta.
static MODELS: Mutex<Vec<ModelInfo>> = Mutex::new(Vec::new());

/// Comprueba la sesión abriendo (y cerrando) una sesión ACP de prueba: así se
/// conocen también el plan y los modelos de la cuenta. No consume cuota.
pub async fn account() -> Result<AccountStatus, String> {
    let client = client().await?;
    let cwd = std::env::temp_dir().to_string_lossy().into_owned();
    let created = match client.new_session(&cwd).await {
        Ok(created) => created,
        Err(error) => return Ok(AccountStatus::SignedOut(error)),
    };
    if let Some(id) = created.get("sessionId").and_then(Value::as_str) {
        client.close_session(id).await;
    }
    *MODELS.lock().unwrap() = parse_models(&created);
    Ok(AccountStatus::SignedIn(AccountInfo {
        plan: created
            .pointer("/_meta/antigravity/tier/name")
            .and_then(Value::as_str)
            .map(str::to_string),
    }))
}

/// Inicia sesión con Google: Antigravity abre la página oficial de Google en el
/// navegador y guarda la sesión. Termina cuando el usuario completa el login.
pub async fn login() -> Result<AccountInfo, String> {
    let client = client().await?;
    client
        .request("authenticate", json!({ "methodId": "oauth-personal" }))
        .await?;
    match account().await? {
        AccountStatus::SignedIn(info) => Ok(info),
        AccountStatus::SignedOut(error) => Err(error),
    }
}

/// Cancela un login en curso: el proceso se relanza en la siguiente petición.
pub async fn cancel_login() {
    if let Some(client) = CLIENT.lock().await.take() {
        client.kill();
    }
}

/// Modelos de la cuenta. Antigravity da cada modelo con una variante por nivel
/// de razonamiento (`gemini-4-neon-high`); Nexo los agrupa como esfuerzos.
fn parse_models(created: &Value) -> Vec<ModelInfo> {
    let variants: Vec<&str> = created
        .pointer("/models/availableModels")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|m| m.get("modelId").and_then(Value::as_str))
        .collect();
    let bases: Vec<(&str, &str)> = created
        .get("configOptions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find(|option| option.get("id").and_then(Value::as_str) == Some("model"))
        .and_then(|option| option.get("options"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|o| {
            let value = o.get("value").and_then(Value::as_str)?;
            Some((value, o.get("name").and_then(Value::as_str).unwrap_or(value)))
        })
        .collect();
    if bases.is_empty() {
        return created
            .pointer("/models/availableModels")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|m| {
                let id = m.get("modelId").and_then(Value::as_str)?;
                Some(ModelInfo::new(id, m.get("name").and_then(Value::as_str).unwrap_or(id)))
            })
            .collect();
    }
    bases
        .into_iter()
        .map(|(id, label)| {
            let prefix = format!("{id}-");
            let efforts: Vec<String> = EFFORTS
                .iter()
                .filter(|effort| variants.contains(&format!("{prefix}{effort}").as_str()))
                .map(|effort| effort.to_string())
                .collect();
            let mut info = ModelInfo::new(id, label);
            info.default_effort = efforts
                .iter()
                .find(|e| *e == "medium")
                .or(efforts.first())
                .cloned();
            info.efforts = efforts;
            info
        })
        .collect()
}

// ------------------------------------------------------------------ proveedor

/// Proveedor «Google (cuenta)». El chat se ejecuta con [`run_turn`], no con
/// `chat_stream`, porque Antigravity mantiene su propio bucle de agente.
pub struct AntigravityProvider;

impl LlmProvider for AntigravityProvider {
    fn kind(&self) -> ProviderKind {
        PROVIDER
    }

    fn capabilities(&self, _model: &str) -> Capabilities {
        Capabilities {
            supports_streaming: true,
            supports_vision: true,
            supports_tools: false,
            supports_image_generation: false,
        }
    }

    fn chat_stream(&self, _request: ChatRequest) -> BoxStream<'static, StreamEvent> {
        Box::pin(futures::stream::iter([
            StreamEvent::Error("Google (cuenta) se ejecuta a través de Antigravity".into()),
            StreamEvent::Done,
        ]))
    }

    fn generate_image(
        &self,
        _request: ImageRequest,
    ) -> BoxFuture<'static, Result<ImageOutput, String>> {
        Box::pin(async { Err("La cuenta de Google no genera imágenes en Nexo".into()) })
    }

    fn list_models(&self) -> BoxFuture<'static, Result<Vec<ModelInfo>, String>> {
        Box::pin(async {
            let cached = MODELS.lock().unwrap().clone();
            if !cached.is_empty() {
                return Ok(cached);
            }
            match account().await? {
                AccountStatus::SignedIn(_) => Ok(MODELS.lock().unwrap().clone()),
                AccountStatus::SignedOut(_) => Err("Cuenta de Google sin conectar".into()),
            }
        })
    }
}

// ------------------------------------------------------------------ turnos

/// Texto del primer mensaje de una sesión o de uno que trae mensajes que la
/// sesión no conoce: instrucciones, conversación previa y mensaje actual.
fn prompt_text(
    instructions: Option<&str>,
    previous: &[(Role, String)],
    last: Option<&ChatMessage>,
) -> String {
    let mut text = String::new();
    if let Some(instructions) = instructions.filter(|i| !i.trim().is_empty()) {
        text.push_str("Instrucciones de la aplicación (Nexo):\n");
        text.push_str(instructions.trim());
        text.push_str("\n\n");
    }
    let mut transcript = String::new();
    for (role, message) in previous {
        let speaker = match role {
            Role::User => "Usuario",
            Role::Assistant => "Asistente",
            Role::Tool => "Resultado de herramienta",
            Role::System => "Sistema",
        };
        if !message.trim().is_empty() {
            transcript.push_str(&format!("{speaker}:\n{message}\n\n"));
        }
    }
    if !transcript.is_empty() {
        text.push_str("Conversación previa (contexto):\n\n");
        text.push_str(&transcript);
    }
    if !text.is_empty() {
        text.push_str("Mensaje actual del usuario:\n");
    }
    if let Some(last) = last {
        text.push_str(&last.text());
    }
    text
}

fn prompt_blocks(text: String, last: Option<&ChatMessage>) -> Vec<Value> {
    let mut blocks = vec![json!({ "type": "text", "text": text })];
    for part in last.into_iter().flat_map(|m| &m.parts) {
        if let ContentPart::Image {
            mime_type,
            data_base64,
        } = part
        {
            blocks.push(json!({ "type": "image", "mimeType": mime_type, "data": data_base64 }));
        }
    }
    blocks
}

fn usage_from(result: &Value) -> TokenUsage {
    let count = |key: &str| {
        result
            .pointer(&format!("/usage/{key}"))
            .and_then(Value::as_u64)
            .unwrap_or(0)
    };
    TokenUsage {
        input: count("inputTokens"),
        cached: count("cachedReadTokens"),
        output: count("outputTokens"),
        reasoning: count("thoughtTokens"),
        cost_usd: None,
    }
}

fn step_kind(kind: &str) -> StepKind {
    match kind {
        "read" => StepKind::Read,
        "search" => StepKind::Search,
        "edit" | "delete" | "move" => StepKind::Edit,
        "execute" => StepKind::Command,
        "fetch" => StepKind::Web,
        "think" => StepKind::Think,
        _ => StepKind::Tool,
    }
}

/// Ruta en formato de Windows (`/C:/x/y` → `C:\x\y`).
fn native_path(path: &str) -> String {
    let path = match path.as_bytes() {
        [b'/', _, b':', ..] => &path[1..],
        _ => path,
    };
    path.replace('/', "\\")
}

fn file_name(path: &str) -> String {
    native_path(path)
        .rsplit('\\')
        .next()
        .unwrap_or(path)
        .to_string()
}

fn tool_paths(tool: &Value) -> Vec<String> {
    tool.get("locations")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|l| l.get("path").and_then(Value::as_str))
        .map(native_path)
        .collect()
}

fn tool_command(tool: &Value) -> String {
    tool.pointer("/rawInput/CommandLine")
        .and_then(Value::as_str)
        .or_else(|| tool.get("title").and_then(Value::as_str))
        .unwrap_or("")
        .to_string()
}

/// Frase corta con lo que hace una herramienta de Antigravity.
fn describe_tool(tool: &Value) -> String {
    let kind = tool.get("kind").and_then(Value::as_str).unwrap_or("other");
    let title = tool.get("title").and_then(Value::as_str).unwrap_or("").trim();
    let first = tool_paths(tool).first().map(|p| file_name(p));
    let short = |text: &str| headline(text, 80);
    match kind {
        "read" => format!("Leyendo {}", first.unwrap_or_else(|| short(title))),
        "edit" => format!("Editando {}", first.unwrap_or_else(|| short(title))),
        "delete" => format!("Borrando {}", first.unwrap_or_else(|| short(title))),
        "move" => format!("Moviendo {}", first.unwrap_or_else(|| short(title))),
        "search" => format!("Buscando {}", short(title)),
        "execute" => format!("Ejecutando {}", short(&tool_command(tool))),
        "fetch" => format!("Consultando {}", short(title)),
        _ => match tool.get("name").and_then(Value::as_str) {
            Some(name) if title.is_empty() => format!("Usando {name}"),
            _ => short(title),
        },
    }
}

/// Texto de los bloques `content` de una herramienta (p. ej. la salida de un comando).
fn content_text(tool: &Value) -> String {
    tool.get("content")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|c| c.pointer("/content/text").and_then(Value::as_str))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Diff de una edición propuesta (bloques `diff` con `oldText`/`newText`).
fn edit_diff(tool: &Value) -> (String, Vec<DiffLine>) {
    let mut paths = Vec::new();
    let mut lines = Vec::new();
    for item in tool.get("content").and_then(Value::as_array).into_iter().flatten() {
        if item.get("type").and_then(Value::as_str) != Some("diff") {
            continue;
        }
        let path = native_path(item.get("path").and_then(Value::as_str).unwrap_or("?"));
        if !lines.is_empty() {
            lines.push(DiffLine::separator(""));
        }
        lines.push(DiffLine::separator(format!("── {path}")));
        let old = item.get("oldText").and_then(Value::as_str).unwrap_or("");
        let new = item.get("newText").and_then(Value::as_str).unwrap_or("");
        lines.extend(crate::tools::code_harness::compute_diff(old, new));
        paths.push(path);
    }
    if paths.is_empty() {
        paths = tool_paths(tool);
    }
    (paths.join(", "), lines)
}

/// Todas las rutas que toca una herramienta: las que anuncia y las de su diff.
fn touched_paths(tool: &Value) -> Vec<String> {
    let mut paths = tool_paths(tool);
    paths.extend(
        tool.get("content")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|c| c.get("type").and_then(Value::as_str) == Some("diff"))
            .map(|c| native_path(c.get("path").and_then(Value::as_str).unwrap_or("?"))),
    );
    paths
}

/// Lo que se decide sin preguntar: `Some(true)` aprueba, `Some(false)` rechaza y
/// `None` pregunta. Sin rutas, o con alguna dudosa, nunca se aprueba solo.
fn auto_decision(
    tool: &Value,
    mode: Option<PermissionMode>,
    guard: Option<&FsGuard>,
) -> Option<bool> {
    let kind = tool.get("kind").and_then(Value::as_str).unwrap_or("other");
    if kind == "think" {
        return Some(true);
    }
    // En Chat no se leen archivos, ni se sale a la red, ni se ejecuta nada.
    let Some(mode) = mode else {
        return Some(false);
    };
    if mode == PermissionMode::Full {
        return Some(true);
    }
    let paths = touched_paths(tool);
    let all = |allowed: fn(&FsGuard, &str) -> bool| {
        !paths.is_empty() && guard.is_some_and(|g| paths.iter().all(|p| allowed(g, p)))
    };
    match kind {
        "read" | "search" => all(FsGuard::allows_read).then_some(true),
        // Salir a la red permite sacar datos: se pregunta.
        "fetch" => None,
        "execute" | "delete" | "move" if mode == PermissionMode::Plan => Some(false),
        // En Plan no se toca el proyecto; fuera de él (el plan que guarda el
        // propio agente) decide el usuario.
        "edit" if mode == PermissionMode::Plan => guard
            .is_some_and(|g| paths.iter().any(|p| g.allows_write(p)))
            .then_some(false),
        "edit" if mode == PermissionMode::Auto => all(FsGuard::allows_write).then_some(true),
        _ => None,
    }
}

/// La petición completa, para que el usuario vea todo lo que va a aprobar.
fn approval_text(tool: &Value) -> String {
    if tool.get("kind").and_then(Value::as_str) == Some("execute") {
        return tool_command(tool);
    }
    let mut text = tool
        .get("title")
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| describe_tool(tool));
    for path in touched_paths(tool) {
        text.push('\n');
        text.push_str(&path);
    }
    if let Some(input) = tool.get("rawInput").filter(|v| !v.is_null()) {
        text.push('\n');
        text.push_str(&input.to_string());
    }
    text
}

async fn ask(
    cancel: &Cancel,
    events: &async_channel::Sender<AgentEvent>,
    kind: ApprovalKind,
) -> (bool, ApprovalRequest) {
    let (request, response) = ApprovalRequest::new(kind);
    if events.send(AgentEvent::Approval(request.clone())).await.is_err() {
        return (false, request);
    }
    let approved = tokio::select! {
        biased;
        _ = cancel.cancelled() => false,
        approved = response => approved.unwrap_or(false),
    };
    (approved, request)
}

/// Decide una petición de permiso según el modo de Nexo (preguntando si hace
/// falta) y devuelve la respuesta ACP.
async fn decide_permission(
    params: &Value,
    settings: &codex::CodexTurnSettings,
    cancel: &Cancel,
    events: &async_channel::Sender<AgentEvent>,
) -> Value {
    let tool = &params["toolCall"];
    let options: Vec<&Value> = params
        .get("options")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .collect();
    let option = |kinds: &[&str]| {
        kinds.iter().find_map(|kind| {
            options
                .iter()
                .find(|o| o.get("kind").and_then(Value::as_str) == Some(*kind))
                .and_then(|o| o.get("optionId").cloned())
        })
    };
    let selected = |id: Option<Value>| match id {
        Some(id) => json!({ "outcome": { "outcome": "selected", "optionId": id } }),
        None => json!({ "outcome": { "outcome": "cancelled" } }),
    };
    if cancel.is_cancelled() {
        return json!({ "outcome": { "outcome": "cancelled" } });
    }
    let kind = tool.get("kind").and_then(Value::as_str).unwrap_or("other");
    let edits = matches!(kind, "edit" | "delete" | "move");
    let guard = FsGuard::new(&settings.cwd).ok();
    let approved = match auto_decision(tool, settings.permissions, guard.as_ref()) {
        Some(decision) => decision,
        None => {
            let kind = if edits {
                let (path, diff) = edit_diff(tool);
                ApprovalKind::Edit {
                    path: if path.is_empty() {
                        "Cambios de archivos".into()
                    } else {
                        path
                    },
                    reason: String::new(),
                    diff,
                    call_id: None,
                }
            } else {
                ApprovalKind::Command {
                    command: approval_text(tool),
                    call_id: None,
                }
            };
            ask(cancel, events, kind).await.0
        }
    };
    // Sólo permisos de un uso: nunca `allow_always`.
    if approved {
        selected(option(&["allow_once"]))
    } else {
        selected(option(&["reject_once", "reject_always"]))
    }
}

/// Pasos, texto y plan del turno en curso.
struct TurnState {
    started: Instant,
    text: String,
    steps: Vec<WorkStep>,
    plan: Vec<SavedPlanItem>,
    /// Paso de razonamiento abierto y su texto.
    thought: Option<(usize, String)>,
}

impl TurnState {
    fn new() -> Self {
        Self {
            started: Instant::now(),
            text: String::new(),
            steps: Vec::new(),
            plan: Vec::new(),
            thought: None,
        }
    }

    fn now_ms(&self) -> u64 {
        self.started.elapsed().as_millis() as u64
    }

    fn close_thought(&mut self) -> bool {
        let Some((index, _)) = self.thought.take() else {
            return false;
        };
        let now = self.now_ms();
        let step = &mut self.steps[index];
        step.status = StepStatus::Done;
        step.duration_ms = Some(now.saturating_sub(step.started_ms));
        true
    }

    fn think(&mut self, chunk: &str) -> bool {
        let now = self.now_ms();
        let opened = self.thought.is_none();
        if opened {
            self.steps.push(WorkStep {
                id: None,
                kind: StepKind::Think,
                title: String::new(),
                detail: None,
                status: StepStatus::Running,
                started_ms: now,
                duration_ms: None,
            });
            self.thought = Some((self.steps.len() - 1, String::new()));
        }
        let (index, text) = self.thought.as_mut().unwrap();
        text.push_str(chunk);
        let step = &mut self.steps[*index];
        step.title = headline(text, 120);
        step.detail = (text.lines().filter(|l| !l.trim().is_empty()).count() > 1)
            .then(|| text.trim().to_string());
        opened
    }

    fn tool_started(&mut self, tool: &Value) {
        let id = tool.get("toolCallId").and_then(Value::as_str).unwrap_or("");
        if self.steps.iter().any(|s| s.id.as_deref() == Some(id)) {
            return;
        }
        let now = self.now_ms();
        self.steps.push(WorkStep {
            id: Some(id.to_string()),
            kind: step_kind(tool.get("kind").and_then(Value::as_str).unwrap_or("other")),
            title: describe_tool(tool),
            detail: None,
            status: StepStatus::Running,
            started_ms: now,
            duration_ms: None,
        });
    }

    /// Actualiza el paso de una herramienta; devuelve si terminó.
    fn tool_updated(&mut self, tool: &Value) -> bool {
        let id = tool.get("toolCallId").and_then(Value::as_str).unwrap_or("");
        if !self.steps.iter().any(|s| s.id.as_deref() == Some(id)) {
            self.tool_started(tool);
        }
        let now = self.now_ms();
        let Some(step) = self.steps.iter_mut().find(|s| s.id.as_deref() == Some(id)) else {
            return false;
        };
        let status = tool.get("status").and_then(Value::as_str).unwrap_or("");
        let finished = matches!(status, "completed" | "failed");
        if !finished {
            return false;
        }
        let kind = tool.get("kind").and_then(Value::as_str).unwrap_or("other");
        let exit_failed = tool
            .pointer("/rawOutput/exit_code")
            .and_then(Value::as_i64)
            .is_some_and(|code| code != 0);
        step.status = if status == "failed" || exit_failed {
            StepStatus::Failed
        } else {
            StepStatus::Done
        };
        step.duration_ms = Some(now.saturating_sub(step.started_ms));
        step.detail = match kind {
            "execute" => {
                let output = tool
                    .pointer("/rawOutput/output")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .unwrap_or_else(|| content_text(tool));
                let output = output
                    .split_once("Command output:")
                    .map_or(output.as_str(), |(_, rest)| rest)
                    .trim()
                    .to_string();
                let mut detail = format!("$ {}", tool_command(tool).trim());
                if !output.is_empty() {
                    detail.push('\n');
                    detail.push_str(&tail(&output, 40, 4000));
                }
                Some(detail)
            }
            "edit" | "delete" | "move" => {
                let paths = tool_paths(tool);
                (!paths.is_empty()).then(|| paths.join("\n"))
            }
            _ if step.status == StepStatus::Failed => {
                let text = content_text(tool);
                (!text.trim().is_empty()).then(|| tail(&text, 20, 2000))
            }
            _ => None,
        };
        true
    }

    fn finish(&mut self) {
        self.close_thought();
        let now = self.now_ms();
        for step in &mut self.steps {
            if step.status == StepStatus::Running {
                step.status = StepStatus::Failed;
                step.duration_ms = Some(now.saturating_sub(step.started_ms));
            }
        }
    }
}

/// Un turno sólo está completo si acaba con `end_turn`.
fn stop_failure(result: &Value) -> Option<String> {
    match result.get("stopReason").and_then(Value::as_str) {
        Some("end_turn") => None,
        Some("max_tokens") => Some(turn_end::TOKEN_LIMIT.into()),
        Some("max_turn_requests") => {
            Some("Antigravity cortó el turno al llegar a su máximo de pasos".into())
        }
        Some("refusal") => Some(turn_end::REFUSAL.into()),
        Some("cancelled") => Some("Antigravity canceló el turno antes de terminar".into()),
        Some(other) => Some(turn_end::unknown_reason(other)),
        None => Some("Antigravity terminó el turno sin indicar el motivo".into()),
    }
}

/// Por qué falló el turno, si falló. Lo que detiene el usuario no es un fallo.
fn turn_failure(outcome: &Result<Value, String>, stopped: bool) -> Option<String> {
    if stopped {
        return None;
    }
    match outcome {
        Ok(result) => stop_failure(result),
        Err(error) if error.is_empty() => Some("Antigravity no pudo terminar el turno".into()),
        Err(error) => Some(error.clone()),
    }
}

/// Ejecuta un turno de la conversación con Antigravity y guarda la respuesta.
pub async fn run_turn(
    config: AgentConfig,
    executor: Arc<dyn ToolExecutor>,
    events: async_channel::Sender<AgentEvent>,
) {
    let result = turn(&config, executor, &events).await;
    let _ = events.send(AgentEvent::Reload).await;
    if let Err(error) = result {
        let _ = events.send(AgentEvent::Error(error)).await;
    }
    let _ = events.send(AgentEvent::Finished).await;
}

async fn turn(
    config: &AgentConfig,
    executor: Arc<dyn ToolExecutor>,
    events: &async_channel::Sender<AgentEvent>,
) -> Result<(), String> {
    let client = client().await?;
    let settings = executor.codex_settings();
    let history = build_history(&config.db, &config.conversation_id, true)?;
    let stored_messages = config.db.messages(&config.conversation_id)?;
    let cwd = settings.cwd.to_string_lossy().into_owned();
    let last_user = history.last().filter(|m| m.role == Role::User);

    // Reanuda la sesión de la conversación (en este proceso o cargándola de
    // Antigravity); si no se puede, empieza una con el historial como texto.
    let resumed = match config.db.agent_session(&config.conversation_id, PROVIDER) {
        Some((session_id, synced)) => {
            let live = client.has_session(&session_id)
                || client
                    .request(
                        "session/load",
                        json!({ "sessionId": session_id, "cwd": cwd, "mcpServers": [] }),
                    )
                    .await
                    .is_ok();
            if live {
                client.remember_session(&session_id);
                Some((session_id, synced))
            } else {
                None
            }
        }
        None => None,
    };
    let (session_id, text) = match resumed {
        Some((session_id, synced)) => {
            let start = synced
                .as_deref()
                .and_then(|id| stored_messages.iter().position(|m| m.id == id))
                .map_or(stored_messages.len(), |i| i + 1);
            let end = stored_messages.len().saturating_sub(usize::from(last_user.is_some()));
            let unseen: Vec<(Role, String)> = stored_messages
                .get(start..end)
                .unwrap_or_default()
                .iter()
                .filter(|m| matches!(m.role, Role::User | Role::Assistant))
                .map(|m| (m.role, m.body.context_text()))
                .collect();
            (session_id, prompt_text(None, &unseen, last_user))
        }
        None => {
            let created = client.new_session(&cwd).await.map_err(|e| {
                format!("No se pudo abrir la sesión de Antigravity ({e}). Revisa la cuenta de Google en Ajustes.")
            })?;
            let session_id = created
                .get("sessionId")
                .and_then(Value::as_str)
                .ok_or("Antigravity no devolvió la sesión")?
                .to_string();
            let end = history.len().saturating_sub(usize::from(last_user.is_some()));
            let previous: Vec<(Role, String)> = history[..end]
                .iter()
                .map(|m| (m.role, m.text()))
                .collect();
            let text = prompt_text(settings.instructions.as_deref(), &previous, last_user);
            (session_id, text)
        }
    };

    client
        .set_model(&session_id, &config.model, config.effort.as_deref())
        .await?;
    let mode = if settings.permissions == Some(PermissionMode::Plan) {
        "plan"
    } else {
        "default"
    };
    let _ = client
        .request("session/set_mode", json!({ "sessionId": session_id, "modeId": mode }))
        .await;

    // El mensaje del agente se crea ya y se va guardando mientras trabaja.
    let message_id = config
        .db
        .insert_message(
            &config.conversation_id,
            Role::Assistant,
            &MessageBody::default(),
            Some(PROVIDER.as_str()),
            Some(&config.model),
        )?
        .id;
    config.db.set_agent_session(
        &config.conversation_id,
        PROVIDER,
        &session_id,
        Some(&message_id),
    )?;

    let mut state = TurnState::new();
    let save = |state: &TurnState, done: bool, incomplete: Option<&str>| {
        let body = MessageBody {
            text: state.text.clone(),
            steps: state.steps.clone(),
            plan: state.plan.clone(),
            elapsed_ms: done.then(|| state.now_ms()),
            stopped: config.cancel.is_cancelled(),
            incomplete: incomplete.map(str::to_string),
            ..Default::default()
        };
        let _ = config.db.update_message_body(&message_id, &body);
    };
    let _ = events
        .send(AgentEvent::Steps {
            message_id: message_id.clone(),
            steps: Vec::new(),
        })
        .await;

    let notifications = client.subscribe();
    let prompt = {
        let client = client.clone();
        let params = json!({ "sessionId": session_id, "prompt": prompt_blocks(text, last_user) });
        async move { client.request("session/prompt", params).await }
    };
    let mut turn = PromptStream::new(prompt, notifications);
    let mut cancelled_at: Option<Instant> = None;
    let outcome: Result<Value, String> = loop {
        let message = tokio::select! {
            biased;
            _ = config.cancel.cancelled(), if cancelled_at.is_none() => {
                cancelled_at = Some(Instant::now());
                let _ = events.send(AgentEvent::Activity(Some("Deteniendo…".into()))).await;
                let _ = client.notify("session/cancel", json!({ "sessionId": session_id })).await;
                continue;
            }
            _ = tokio::time::sleep(Duration::from_secs(1)), if cancelled_at.is_some() => {
                // Si no termina tras detenerlo, se deja de esperar.
                if cancelled_at.is_some_and(|t| t.elapsed() > Duration::from_secs(8)) {
                    break Err(String::new());
                }
                continue;
            }
            next = turn.next() => match next {
                Next::Message(message) => message,
                Next::Done(result) => break result,
            },
        };
        let mut steps_changed = false;
        match message {
            Incoming::Closed => break Err("Antigravity se cerró inesperadamente".into()),
            Incoming::Request { id, method, params } => {
                if params.get("sessionId").and_then(Value::as_str) != Some(session_id.as_str()) {
                    continue;
                }
                let sent = if method == "session/request_permission" {
                    let answer = decide_permission(&params, &settings, &config.cancel, events).await;
                    client.respond(id, answer).await
                } else {
                    client.respond_error(id, "Nexo no admite esta solicitud").await
                };
                // Salir con `?` dejaría lo escrito sin guardar ni marcar.
                if let Err(error) = sent {
                    break Err(error);
                }
            }
            Incoming::Notification { method, params } => {
                if method != "session/update"
                    || params.get("sessionId").and_then(Value::as_str) != Some(session_id.as_str())
                {
                    continue;
                }
                let update = &params["update"];
                match update.get("sessionUpdate").and_then(Value::as_str) {
                    Some("agent_message_chunk") => {
                        let Some(chunk) = update.pointer("/content/text").and_then(Value::as_str)
                        else {
                            continue;
                        };
                        steps_changed = state.close_thought();
                        if state.text.is_empty() {
                            let _ = events.send(AgentEvent::Progress(None)).await;
                        }
                        state.text.push_str(chunk);
                        let _ = events.send(AgentEvent::Delta(chunk.to_string())).await;
                    }
                    Some("agent_thought_chunk") => {
                        if let Some(chunk) = update.pointer("/content/text").and_then(Value::as_str)
                            && state.think(chunk)
                        {
                            steps_changed = true;
                            let _ = events
                                .send(AgentEvent::Activity(Some("Pensando…".into())))
                                .await;
                        }
                    }
                    Some("tool_call") => {
                        state.close_thought();
                        state.tool_started(update);
                        steps_changed = true;
                        let _ = events
                            .send(AgentEvent::Activity(Some(describe_tool(update))))
                            .await;
                    }
                    Some("tool_call_update") => {
                        if state.tool_updated(update) {
                            steps_changed = true;
                            if update.get("kind").and_then(Value::as_str) == Some("execute") {
                                let detail = state
                                    .steps
                                    .iter()
                                    .rev()
                                    .find(|s| {
                                        s.id.as_deref()
                                            == update.get("toolCallId").and_then(Value::as_str)
                                    })
                                    .and_then(|s| s.detail.clone())
                                    .unwrap_or_default();
                                let _ = events
                                    .send(AgentEvent::CommandOutput {
                                        command: tool_command(update),
                                        output: detail,
                                    })
                                    .await;
                            }
                            save(&state, false, None);
                        }
                    }
                    Some("plan") => {
                        let items: Vec<PlanItem> = update
                            .get("entries")
                            .and_then(Value::as_array)
                            .into_iter()
                            .flatten()
                            .filter_map(|entry| {
                                Some(PlanItem {
                                    content: entry.get("content")?.as_str()?.trim().to_string(),
                                    status: PlanStatus::parse(
                                        entry.get("status").and_then(Value::as_str).unwrap_or(""),
                                    ),
                                })
                            })
                            .filter(|item| !item.content.is_empty())
                            .collect();
                        if !items.is_empty() {
                            state.plan = items.iter().map(PlanItem::to_saved).collect();
                            save(&state, false, None);
                            let _ = events.send(AgentEvent::Plan(items)).await;
                        }
                    }
                    _ => {}
                }
            }
        }
        if steps_changed {
            let _ = events
                .send(AgentEvent::Steps {
                    message_id: message_id.clone(),
                    steps: state.steps.clone(),
                })
                .await;
        }
    };

    let stopped = config.cancel.is_cancelled();
    if let Ok(result) = &outcome {
        let _ = config.db.record_usage(
            PROVIDER,
            &config.model,
            config.mode.as_str(),
            Some(&config.conversation_id),
            &usage_from(result),
        );
    }
    let failure = turn_failure(&outcome, stopped);
    state.finish();
    save(&state, true, failure.as_deref());
    if state.text.trim().is_empty() && state.steps.is_empty() && !stopped {
        config.db.delete_message(&message_id)?;
        let synced = stored_messages.last().map(|m| m.id.as_str());
        config
            .db
            .set_agent_session(&config.conversation_id, PROVIDER, &session_id, synced)?;
    }
    match failure {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

/// Pide a Antigravity una respuesta de texto suelta (títulos, resúmenes…), en
/// una sesión aparte que se cierra al terminar y sin permisos para nada.
pub async fn complete_text_with_effort(
    model: &str,
    effort: Option<&str>,
    instructions: &str,
    prompt: &str,
) -> Result<(String, TokenUsage), String> {
    let client = client().await?;
    let cwd = std::env::temp_dir().to_string_lossy().into_owned();
    let created = client
        .new_session(&cwd)
        .await
        .map_err(|e| format!("Conecta tu cuenta de Google en Ajustes ({e})"))?;
    let session_id = created
        .get("sessionId")
        .and_then(Value::as_str)
        .ok_or("Antigravity no devolvió la sesión")?
        .to_string();
    let result = async {
        client.set_model(&session_id, model, effort).await?;
        let notifications = client.subscribe();
        let text = format!("{}\n\n{prompt}", instructions.trim());
        let prompt = {
            let client = client.clone();
            let params = json!({ "sessionId": session_id, "prompt": [{ "type": "text", "text": text }] });
            async move { client.request("session/prompt", params).await }
        };
        let mut turn = PromptStream::new(prompt, notifications);
        let mut answer = String::new();
        let result = loop {
            let message = match turn.next().await {
                Next::Message(message) => message,
                Next::Done(result) => break result?,
            };
            match message {
                Incoming::Notification { method, params }
                    if method == "session/update"
                        && params.get("sessionId").and_then(Value::as_str) == Some(session_id.as_str()) =>
                {
                    if params.pointer("/update/sessionUpdate").and_then(Value::as_str)
                        == Some("agent_message_chunk")
                        && let Some(chunk) = params.pointer("/update/content/text").and_then(Value::as_str)
                    {
                        answer.push_str(chunk);
                    }
                }
                Incoming::Request { id, params, .. }
                    if params.get("sessionId").and_then(Value::as_str) == Some(session_id.as_str()) =>
                {
                    client
                        .respond(id, json!({ "outcome": { "outcome": "cancelled" } }))
                        .await?;
                }
                Incoming::Closed => return Err("Antigravity se cerró".to_string()),
                _ => {}
            }
        };
        // Un título o un resumen cortado no sirve.
        if let Some(failure) = stop_failure(&result) {
            Err(failure)
        } else if answer.trim().is_empty() {
            Err("Antigravity no devolvió texto".to_string())
        } else {
            Ok((answer, usage_from(&result)))
        }
    }
    .await;
    client.close_session(&session_id).await;
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn the_end_of_a_reply_is_not_lost() {
        let (tx, rx) = async_channel::unbounded();
        let chunk = |text: &str| Incoming::Notification {
            method: "session/update".into(),
            params: json!({ "text": text }),
        };
        // Los últimos trozos y la respuesta llegan a la vez.
        let prompt = async move {
            tx.try_send(chunk("penúltimo")).unwrap();
            tx.try_send(Incoming::Request {
                id: json!(1),
                method: "session/request_permission".into(),
                params: Value::Null,
            })
            .unwrap();
            tx.try_send(chunk("último")).unwrap();
            tx.try_send(Incoming::Closed).unwrap();
            Ok(json!({ "stopReason": "end_turn" }))
        };
        let mut turn = PromptStream::new(prompt, rx);
        let mut texts = Vec::new();
        let result = loop {
            match turn.next().await {
                Next::Message(Incoming::Notification { params, .. }) => {
                    texts.push(params["text"].as_str().unwrap().to_string());
                }
                Next::Message(other) => panic!("sobra {other:?}"),
                Next::Done(result) => break result,
            }
        };
        assert_eq!(texts, ["penúltimo", "último"]);
        assert_eq!(result.unwrap()["stopReason"], "end_turn");
    }

    #[test]
    fn only_end_turn_completes_a_turn() {
        let ended = |reason: &str| Ok(json!({ "stopReason": reason }));
        assert_eq!(turn_failure(&ended("end_turn"), false), None);
        for (reason, expected) in [
            ("max_tokens", turn_end::TOKEN_LIMIT),
            ("max_turn_requests", "máximo de pasos"),
            ("refusal", turn_end::REFUSAL),
            ("cancelled", "canceló el turno"),
            ("motivo_nuevo", "motivo_nuevo"),
        ] {
            let failure = turn_failure(&ended(reason), false).expect(reason);
            assert!(failure.contains(expected), "{failure}");
            // Si lo detuvo el usuario, no es un fallo.
            assert_eq!(turn_failure(&ended(reason), true), None);
        }
        assert!(turn_failure(&Ok(json!({})), false).unwrap().contains("sin indicar"));
        let closed = Err("Antigravity se cerró inesperadamente".to_string());
        assert!(turn_failure(&closed, false).unwrap().contains("inesperadamente"));
        assert!(turn_failure(&Err(String::new()), false).is_some());
        assert_eq!(turn_failure(&Err(String::new()), true), None);
    }

    #[test]
    fn models_group_reasoning_variants() {
        let created = json!({
            "models": { "availableModels": [
                { "modelId": "gemini-4-neon-high" },
                { "modelId": "gemini-4-neon-low" },
                { "modelId": "gemini-4-neon-medium" },
                { "modelId": "gpt-oss-120b-medium" },
            ]},
            "configOptions": [{ "id": "model", "options": [
                { "value": "gemini-4-neon", "name": "Gemini 4 Neon" },
                { "value": "gpt-oss-120b-medium", "name": "GPT-OSS 120B (Medium)" },
            ]}],
        });
        let models = parse_models(&created);
        assert_eq!(models.len(), 2);
        assert_eq!(models[0].id, "gemini-4-neon");
        assert_eq!(models[0].efforts, ["low", "medium", "high"]);
        assert_eq!(models[0].default_effort.as_deref(), Some("medium"));
        assert!(models[1].efforts.is_empty());
    }

    #[test]
    fn nothing_doubtful_is_approved_without_asking() {
        use PermissionMode::{Ask, Auto, Full, Plan};
        assert_eq!(native_path("/C:/Users/x/a.txt"), r"C:\Users\x\a.txt");
        let dir = std::env::temp_dir().join(format!("nexo-acp-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("src")).unwrap();
        let guard = FsGuard::new(&dir).unwrap();
        let at = |name: &str| dir.join(name).to_string_lossy().into_owned();
        let tool = |kind: &str, paths: &[String]| {
            let locations: Vec<Value> = paths.iter().map(|p| json!({ "path": p })).collect();
            json!({ "kind": kind, "locations": locations })
        };
        let decide = |tool: &Value, mode| auto_decision(tool, mode, Some(&guard));
        let inside = [at("src/a.rs")];
        let escaping = [format!("{}\\..\\fuera.txt", dir.display())];

        // Chat: sólo pensar.
        for kind in ["read", "search", "fetch", "edit", "execute", "other"] {
            assert_eq!(decide(&tool(kind, &inside), None), Some(false), "{kind}");
        }
        assert_eq!(decide(&tool("think", &[]), None), Some(true));

        // Leer dentro del proyecto no pregunta; fuera, un `.env` o sin rutas, sí.
        assert_eq!(decide(&tool("read", &inside), Some(Ask)), Some(true));
        for paths in [&escaping[..], &[at(".env")][..], &[][..]] {
            assert_eq!(decide(&tool("read", paths), Some(Auto)), None, "{paths:?}");
        }
        assert_eq!(decide(&tool("fetch", &inside), Some(Auto)), None);

        // Supervisado: editar sólo si todas las rutas son claras y del proyecto.
        assert_eq!(decide(&tool("edit", &inside), Some(Auto)), Some(true));
        for paths in [&escaping[..], &[at(".GIT/hooks/x")][..], &[][..]] {
            assert_eq!(decide(&tool("edit", paths), Some(Auto)), None, "{paths:?}");
        }
        let mut hidden = tool("edit", &inside);
        hidden["content"] = json!([{ "type": "diff", "path": escaping[0], "newText": "x" }]);
        assert_eq!(decide(&hidden, Some(Auto)), None);
        for kind in ["delete", "move", "execute"] {
            assert_eq!(decide(&tool(kind, &inside), Some(Auto)), None, "{kind}");
        }

        // Plan no cambia nada; Libre no pregunta.
        for kind in ["edit", "delete", "move", "execute"] {
            assert_eq!(decide(&tool(kind, &inside), Some(Plan)), Some(false), "{kind}");
        }
        assert_eq!(decide(&tool("execute", &[]), Some(Full)), Some(true));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn approvals_never_grant_always() {
        let settings = codex::CodexTurnSettings {
            cwd: std::env::temp_dir(),
            permissions: Some(PermissionMode::Full),
            instructions: None,
        };
        let params = json!({
            "toolCall": { "kind": "execute", "title": "x" },
            "options": [
                { "optionId": "siempre", "kind": "allow_always" },
                { "optionId": "una", "kind": "allow_once" },
            ],
        });
        let (events, _kept) = async_channel::unbounded();
        let answer = decide_permission(&params, &settings, &Cancel::default(), &events).await;
        assert_eq!(answer["outcome"]["optionId"], "una");
        let mut only_always = params.clone();
        only_always["options"] = json!([{ "optionId": "siempre", "kind": "allow_always" }]);
        let answer = decide_permission(&only_always, &settings, &Cancel::default(), &events).await;
        assert_eq!(answer["outcome"]["outcome"], "cancelled");
    }
}
