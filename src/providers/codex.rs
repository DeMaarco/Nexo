//! Cuenta de ChatGPT a través del Codex oficial de OpenAI.
//!
//! Nexo no implementa OAuth ni guarda credenciales: lanza `codex app-server`
//! (el binario oficial, sin modificar) y le pide que inicie el login con
//! ChatGPT. El usuario se autentica en la página de OpenAI y Codex guarda los
//! tokens. Después, cada turno de Chat o Código se ejecuta como un hilo de
//! Codex, retransmitiendo el texto en streaming y las solicitudes de aprobación.

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};

use futures::channel::oneshot;
use futures::future::BoxFuture;
use futures::stream::BoxStream;
use serde_json::{Value, json};
use similar::ChangeTag;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};

use super::*;
use crate::db::models::MessageBody;

/// Ajustes de un turno ejecutado por Codex.
pub struct CodexTurnSettings {
    /// Carpeta de trabajo del hilo.
    pub cwd: PathBuf,
    /// Modo de permisos para cambios y comandos; `None` = sólo lectura y sin preguntas.
    pub permissions: Option<PermissionMode>,
    /// Instrucciones adicionales para el desarrollador.
    pub instructions: Option<String>,
}

/// Mensaje recibido de Codex que no es una respuesta a una petición nuestra.
#[derive(Clone, Debug)]
enum Incoming {
    Notification {
        method: String,
        params: Value,
    },
    Request {
        id: Value,
        method: String,
        params: Value,
    },
    Closed,
}

struct Inner {
    stdin: tokio::sync::Mutex<ChildStdin>,
    pending: Mutex<HashMap<i64, oneshot::Sender<Result<Value, String>>>>,
    subscribers: Mutex<Vec<async_channel::Sender<Incoming>>>,
    next_id: AtomicI64,
    alive: std::sync::atomic::AtomicBool,
    _child: Mutex<Child>,
}

#[derive(Clone)]
struct CodexClient {
    inner: Arc<Inner>,
}

impl CodexClient {
    async fn spawn() -> Result<Self, String> {
        let mut command = Command::new("codex");
        command
            .arg("app-server")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        #[cfg(windows)]
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        let mut child = command.spawn().map_err(|e| {
            format!(
                "No se encontró Codex ({e}). Instala el Codex oficial de OpenAI para conectar tu cuenta de ChatGPT."
            )
        })?;
        let stdin = child.stdin.take().ok_or("Codex no abrió stdin")?;
        let stdout = child.stdout.take().ok_or("Codex no abrió stdout")?;

        let inner = Arc::new(Inner {
            stdin: tokio::sync::Mutex::new(stdin),
            pending: Mutex::new(HashMap::new()),
            subscribers: Mutex::new(Vec::new()),
            next_id: AtomicI64::new(1),
            alive: std::sync::atomic::AtomicBool::new(true),
            _child: Mutex::new(child),
        });

        let reader_inner = inner.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let Ok(message) = serde_json::from_str::<Value>(&line) else {
                    continue;
                };
                let method = message
                    .get("method")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let id = message.get("id").cloned();
                match (method, id) {
                    (Some(method), Some(id)) => broadcast(
                        &reader_inner,
                        Incoming::Request {
                            id,
                            method,
                            params: message.get("params").cloned().unwrap_or(Value::Null),
                        },
                    ),
                    (Some(method), None) => broadcast(
                        &reader_inner,
                        Incoming::Notification {
                            method,
                            params: message.get("params").cloned().unwrap_or(Value::Null),
                        },
                    ),
                    (None, Some(id)) => {
                        let Some(id) = id.as_i64() else { continue };
                        let sender = reader_inner.pending.lock().unwrap().remove(&id);
                        if let Some(sender) = sender {
                            let result = match message.get("error") {
                                Some(error) => Err(error
                                    .get("message")
                                    .and_then(Value::as_str)
                                    .unwrap_or("Error de Codex")
                                    .to_string()),
                                None => Ok(message.get("result").cloned().unwrap_or(Value::Null)),
                            };
                            let _ = sender.send(result);
                        }
                    }
                    (None, None) => {}
                }
            }
            reader_inner.alive.store(false, Ordering::SeqCst);
            for (_, sender) in reader_inner.pending.lock().unwrap().drain() {
                let _ = sender.send(Err("Codex se cerró".into()));
            }
            broadcast(&reader_inner, Incoming::Closed);
        });

        let client = Self { inner };
        client
            .request(
                "initialize",
                json!({
                    "clientInfo": {
                        "name": "nexo",
                        "title": crate::APP_NAME,
                        "version": env!("CARGO_PKG_VERSION"),
                    },
                    "capabilities": { "experimentalApi": false, "requestAttestation": false },
                }),
            )
            .await?;
        client.notify("initialized", Value::Null).await?;
        Ok(client)
    }

    fn is_alive(&self) -> bool {
        self.inner.alive.load(Ordering::SeqCst)
    }

    async fn write(&self, message: Value) -> Result<(), String> {
        let mut line = message.to_string();
        line.push('\n');
        let mut stdin = self.inner.stdin.lock().await;
        stdin
            .write_all(line.as_bytes())
            .await
            .map_err(|e| format!("No se pudo escribir a Codex: {e}"))?;
        stdin.flush().await.map_err(|e| e.to_string())
    }

    async fn request(&self, method: &str, params: Value) -> Result<Value, String> {
        let id = self.inner.next_id.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        self.inner.pending.lock().unwrap().insert(id, tx);
        let message = if params.is_null() {
            json!({ "id": id, "method": method })
        } else {
            json!({ "id": id, "method": method, "params": params })
        };
        self.write(message).await?;
        rx.await.map_err(|_| "Codex se cerró".to_string())?
    }

    async fn notify(&self, method: &str, params: Value) -> Result<(), String> {
        if params.is_null() {
            self.write(json!({ "method": method })).await
        } else {
            self.write(json!({ "method": method, "params": params }))
                .await
        }
    }

    async fn respond(&self, id: Value, result: Value) -> Result<(), String> {
        self.write(json!({ "id": id, "result": result })).await
    }

    async fn respond_error(&self, id: Value, message: &str) -> Result<(), String> {
        self.write(json!({ "id": id, "error": { "code": -32601, "message": message } }))
            .await
    }

    fn subscribe(&self) -> async_channel::Receiver<Incoming> {
        let (tx, rx) = async_channel::unbounded();
        self.inner.subscribers.lock().unwrap().push(tx);
        rx
    }
}

fn broadcast(inner: &Inner, message: Incoming) {
    inner
        .subscribers
        .lock()
        .unwrap()
        .retain(|tx| tx.try_send(message.clone()).is_ok());
}

/// Cliente compartido; se relanza si el proceso de Codex terminó.
async fn client() -> Result<CodexClient, String> {
    static CLIENT: tokio::sync::Mutex<Option<CodexClient>> = tokio::sync::Mutex::const_new(None);
    let mut guard = CLIENT.lock().await;
    if let Some(client) = guard.as_ref()
        && client.is_alive()
    {
        return Ok(client.clone());
    }
    let client = CodexClient::spawn().await?;
    *guard = Some(client.clone());
    Ok(client)
}

// ------------------------------------------------------------------ cuenta

/// Cuenta de ChatGPT con la que Codex tiene sesión iniciada.
#[derive(Clone, Debug)]
pub struct AccountInfo {
    pub email: Option<String>,
    pub plan: String,
}

/// Lee la cuenta activa en Codex (`None` si no hay sesión de ChatGPT).
pub async fn account() -> Result<Option<AccountInfo>, String> {
    let result = client().await?.request("account/read", json!({})).await?;
    let account = result.get("account").filter(|a| !a.is_null());
    Ok(account
        .filter(|a| a.get("type").and_then(Value::as_str) == Some("chatgpt"))
        .map(|a| AccountInfo {
            email: a.get("email").and_then(Value::as_str).map(str::to_string),
            plan: a
                .get("planType")
                .and_then(Value::as_str)
                .unwrap_or("desconocido")
                .to_string(),
        }))
}

/// Inicia el login con ChatGPT. Devuelve `(login_id, url)`; la URL es la página
/// oficial de OpenAI que hay que abrir en el navegador.
pub async fn start_login() -> Result<(String, String), String> {
    let result = client()
        .await?
        .request("account/login/start", json!({ "type": "chatgpt" }))
        .await?;
    let login_id = result
        .get("loginId")
        .and_then(Value::as_str)
        .ok_or("Codex no devolvió un identificador de login")?
        .to_string();
    let url = result
        .get("authUrl")
        .and_then(Value::as_str)
        .ok_or("Codex no devolvió la URL de inicio de sesión")?
        .to_string();
    Ok((login_id, url))
}

/// Espera a que el usuario complete el login en el navegador.
pub async fn wait_login(login_id: String) -> Result<AccountInfo, String> {
    let events = client().await?.subscribe();
    while let Ok(event) = events.recv().await {
        match event {
            Incoming::Notification { method, params } if method == "account/login/completed" => {
                let matches = params
                    .get("loginId")
                    .and_then(Value::as_str)
                    .is_none_or(|id| id == login_id);
                if !matches {
                    continue;
                }
                if params.get("success").and_then(Value::as_bool) == Some(true) {
                    return account()
                        .await?
                        .ok_or_else(|| "El login terminó sin una cuenta de ChatGPT".to_string());
                }
                return Err(params
                    .get("error")
                    .and_then(Value::as_str)
                    .unwrap_or("No se completó el inicio de sesión")
                    .to_string());
            }
            Incoming::Closed => return Err("Codex se cerró durante el login".into()),
            _ => {}
        }
    }
    Err("Codex se cerró durante el login".into())
}

/// Cancela un login en curso.
pub async fn cancel_login(login_id: String) -> Result<(), String> {
    client()
        .await?
        .request("account/login/cancel", json!({ "loginId": login_id }))
        .await
        .map(|_| ())
}

/// Cierra la sesión de ChatGPT en Codex.
pub async fn logout() -> Result<(), String> {
    client()
        .await?
        .request("account/logout", Value::Null)
        .await
        .map(|_| ())
}

// ------------------------------------------------------------------ uso de la cuenta

/// Ventana de uso del plan de ChatGPT (p. ej. cada 5 horas, semanal o mensual).
#[derive(Clone, Debug, PartialEq)]
pub struct LimitWindow {
    pub used_percent: f32,
    pub window_mins: Option<u64>,
    /// Momento del reinicio (segundos Unix).
    pub resets_at: Option<i64>,
}

/// Uso de la cuenta de ChatGPT según Codex.
#[derive(Clone, Debug, PartialEq)]
pub struct RateLimits {
    pub plan: Option<String>,
    pub windows: Vec<LimitWindow>,
    /// Saldo de créditos, si el plan los tiene.
    pub credits: Option<f64>,
    pub unlimited_credits: bool,
    /// Se alcanzó algún límite.
    pub reached: bool,
    /// Reinicios gratuitos disponibles.
    pub reset_credits: usize,
}

/// Lee el uso del plan de ChatGPT (no consume cuota).
pub async fn rate_limits() -> Result<RateLimits, String> {
    let codex = client().await?;
    if account().await?.is_none() {
        return Err("Cuenta de ChatGPT sin conectar".into());
    }
    let result = codex.request("account/rateLimits/read", Value::Null).await?;
    let limits = &result["rateLimits"];
    let windows = ["primary", "secondary"]
        .iter()
        .filter_map(|key| {
            let window = limits.get(*key).filter(|w| !w.is_null())?;
            Some(LimitWindow {
                used_percent: window.get("usedPercent").and_then(Value::as_f64)? as f32,
                window_mins: window.get("windowDurationMins").and_then(Value::as_u64),
                resets_at: window.get("resetsAt").and_then(Value::as_i64),
            })
        })
        .collect();
    let credits = &limits["credits"];
    Ok(RateLimits {
        plan: limits
            .get("planType")
            .and_then(Value::as_str)
            .map(str::to_string),
        windows,
        credits: credits
            .get("hasCredits")
            .and_then(Value::as_bool)
            .unwrap_or(false)
            .then(|| {
                credits
                    .get("balance")
                    .and_then(|b| b.as_str().and_then(|s| s.parse().ok()).or(b.as_f64()))
            })
            .flatten(),
        unlimited_credits: credits
            .get("unlimited")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        reached: !limits["rateLimitReachedType"].is_null()
            || limits.get("spendControlReached").and_then(Value::as_bool) == Some(true),
        reset_credits: result
            .pointer("/rateLimitResetCredits/availableCount")
            .and_then(Value::as_u64)
            .unwrap_or(0) as usize,
    })
}

/// Tokens que los modelos GPT-5 reservan para la respuesta, aparte de la entrada.
pub const MAX_OUTPUT_TOKENS: usize = 128_000;

/// Ventana total del modelo (entrada máxima + respuesta), p. ej. 872 k + 128 k = 1 M.
pub fn model_total_window(model: &str) -> Option<usize> {
    model_context_limit(model).map(|input| input + MAX_OUTPUT_TOKENS)
}

/// Entrada máxima de un modelo según los metadatos que Codex descarga de
/// OpenAI (`models_cache.json`): `max_context_window`, el máximo del modelo
/// (Codex usa por defecto una ventana menor, `context_window`).
pub fn model_context_limit(model: &str) -> Option<usize> {
    let home = std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .or_else(|| directories::BaseDirs::new().map(|d| d.home_dir().join(".codex")))?;
    let raw = std::fs::read_to_string(home.join("models_cache.json")).ok()?;
    let cache: Value = serde_json::from_str(&raw).ok()?;
    cache
        .get("models")?
        .as_array()?
        .iter()
        .find(|m| m.get("slug").and_then(Value::as_str) == Some(model))
        .and_then(|m| {
            m.get("max_context_window")
                .or_else(|| m.get("context_window"))
                .and_then(Value::as_u64)
        })
        .map(|n| n as usize)
}

/// Ajustes de hilo: ventana completa del modelo y herramienta de plan activada
/// (Nexo muestra el plan como lista de tareas).
fn context_config(model: &str) -> Value {
    let mut config = json!({ "tools.update_plan.enabled": true });
    if let Some(limit) = model_context_limit(model) {
        config["model_context_window"] = json!(limit);
    }
    config
}

async fn list_models() -> Result<Vec<ModelInfo>, String> {
    let codex = client().await?;
    let mut models = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let result = codex
            .request("model/list", json!({ "cursor": cursor }))
            .await?;
        for model in result
            .get("data")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if model.get("hidden").and_then(Value::as_bool) == Some(true) {
                continue;
            }
            let Some(id) = model.get("id").and_then(Value::as_str) else {
                continue;
            };
            let label = model
                .get("displayName")
                .and_then(Value::as_str)
                .unwrap_or(id);
            let mut info = ModelInfo::new(id, label);
            info.context_window = model_total_window(id);
            // Codex genera imágenes con su propia herramienta desde cualquier modelo.
            info.image = true;
            info.efforts = model
                .get("supportedReasoningEfforts")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|option| option.get("reasoningEffort").and_then(Value::as_str))
                .map(String::from)
                .collect();
            info.default_effort = model
                .get("defaultReasoningEffort")
                .and_then(Value::as_str)
                .map(String::from);
            // El modelo por defecto de la cuenta va primero.
            if model.get("isDefault").and_then(Value::as_bool) == Some(true) {
                models.insert(0, info);
            } else {
                models.push(info);
            }
        }
        cursor = result
            .get("nextCursor")
            .and_then(Value::as_str)
            .map(str::to_string);
        if cursor.is_none() {
            break;
        }
    }
    Ok(models)
}

// ------------------------------------------------------------------ proveedor

/// Proveedor «ChatGPT (cuenta)». El chat se ejecuta con [`run_turn`], no con
/// `chat_stream`, porque Codex mantiene su propio bucle de agente.
pub struct CodexProvider;

impl LlmProvider for CodexProvider {
    fn kind(&self) -> ProviderKind {
        ProviderKind::ChatGpt
    }

    fn capabilities(&self, _model: &str) -> Capabilities {
        Capabilities {
            supports_streaming: true,
            supports_vision: true,
            supports_tools: false,
            supports_image_generation: true,
        }
    }

    fn chat_stream(&self, _request: ChatRequest) -> BoxStream<'static, StreamEvent> {
        Box::pin(futures::stream::iter([
            StreamEvent::Error("ChatGPT (cuenta) se ejecuta a través de Codex".into()),
            StreamEvent::Done,
        ]))
    }

    fn generate_image(
        &self,
        request: ImageRequest,
    ) -> BoxFuture<'static, Result<ImageOutput, String>> {
        Box::pin(generate_image(request))
    }

    fn list_models(&self) -> BoxFuture<'static, Result<Vec<ModelInfo>, String>> {
        Box::pin(async {
            if account().await?.is_none() {
                return Err("Cuenta de ChatGPT sin conectar".into());
            }
            list_models().await
        })
    }
}

// ------------------------------------------------------------------ turnos

/// Convierte el historial normalizado en la entrada de un turno de Codex.
fn build_input(history: &[ChatMessage]) -> Vec<Value> {
    let (last, previous) = match history.split_last() {
        Some((last, previous)) if last.role == Role::User => (Some(last), previous),
        _ => (None, history),
    };
    let mut transcript = String::new();
    for message in previous {
        let speaker = match message.role {
            Role::User => "Usuario",
            Role::Assistant => "Asistente",
            Role::Tool => "Resultado de herramienta",
            Role::System => "Sistema",
        };
        let text = message.text();
        if !text.trim().is_empty() {
            transcript.push_str(&format!("{speaker}:\n{text}\n\n"));
        }
    }
    let mut text = String::new();
    if !transcript.is_empty() {
        text.push_str("Conversación previa (contexto):\n\n");
        text.push_str(&transcript);
        text.push_str("Mensaje actual del usuario:\n");
    }
    if let Some(last) = last {
        text.push_str(&last.text());
    }
    let mut input = vec![json!({ "type": "text", "text": text, "text_elements": [] })];
    if let Some(last) = last {
        for part in &last.parts {
            if let ContentPart::Image {
                mime_type,
                data_base64,
            } = part
            {
                input.push(json!({ "type": "image", "url": data_url(mime_type, data_base64) }));
            }
        }
    }
    input
}

/// Tokens acumulados de un hilo de Codex (`tokenUsage.total`).
fn thread_usage(total: &Value) -> TokenUsage {
    let count = |key: &str| total.get(key).and_then(Value::as_u64).unwrap_or(0);
    TokenUsage {
        input: count("inputTokens"),
        cached: count("cachedInputTokens"),
        output: count("outputTokens"),
        reasoning: count("reasoningOutputTokens"),
        cost_usd: None,
    }
}

/// Frase corta con lo que empieza a hacer Codex en un elemento del turno.
fn describe_item(item: &Value) -> Option<String> {
    let short = |text: &str| -> String {
        let line = text.lines().next().unwrap_or("").trim();
        let mut out: String = line.chars().take(80).collect();
        if line.chars().count() > 80 {
            out.push('…');
        }
        out
    };
    Some(match item.get("type").and_then(Value::as_str)? {
        "reasoning" => "Pensando…".into(),
        "agentMessage" => "Escribiendo…".into(),
        "commandExecution" => {
            // Codex interpreta el comando: lectura, búsqueda o listado.
            let action = item
                .get("commandActions")
                .and_then(Value::as_array)
                .and_then(|actions| actions.first());
            let field = |key: &str| action.and_then(|a| a.get(key)).and_then(Value::as_str);
            match action.and_then(|a| a.get("type")).and_then(Value::as_str) {
                Some("read") => format!("Leyendo {}", field("name").or(field("path")).unwrap_or("?")),
                Some("search") => match field("query") {
                    Some(query) => format!("Buscando «{}»", short(query)),
                    None => "Buscando en el proyecto".into(),
                },
                Some("listFiles") => format!("Listando {}", field("path").unwrap_or(".")),
                _ => format!(
                    "Ejecutando {}",
                    short(item.get("command").and_then(Value::as_str).unwrap_or(""))
                ),
            }
        }
        "fileChange" => {
            let paths: Vec<&str> = item
                .get("changes")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|c| c.get("path").and_then(Value::as_str))
                .map(|p| p.rsplit(['/', '\\']).next().unwrap_or(p))
                .collect();
            match paths.as_slice() {
                [] => "Editando archivos".into(),
                [one] => format!("Editando {one}"),
                many => format!("Editando {} archivos", many.len()),
            }
        }
        "webSearch" => "Buscando en la web".into(),
        "mcpToolCall" => format!(
            "Usando {}",
            item.get("tool").and_then(Value::as_str).unwrap_or("una herramienta")
        ),
        "imageGeneration" => "Generando una imagen".into(),
        _ => return None,
    })
}

/// Convierte los cambios de archivo de Codex en líneas de diff.
fn diff_lines(changes: &Value) -> (String, Vec<DiffLine>) {
    let mut paths = Vec::new();
    let mut lines = Vec::new();
    for change in changes.as_array().into_iter().flatten() {
        let path = change.get("path").and_then(Value::as_str).unwrap_or("?");
        paths.push(path.to_string());
        if !lines.is_empty() {
            lines.push(DiffLine::separator(""));
        }
        lines.push(DiffLine::separator(format!("── {path}")));
        let diff = change.get("diff").and_then(Value::as_str).unwrap_or("");
        let (mut old_no, mut new_no) = (1usize, 1usize);
        for line in diff.lines() {
            if line.starts_with("+++") || line.starts_with("---") || line.starts_with("diff ") {
                continue;
            }
            if line.starts_with("@@") {
                if let Some((old_start, new_start)) = parse_hunk_header(line) {
                    old_no = old_start;
                    new_no = new_start;
                }
                lines.push(DiffLine::separator("⋯"));
                continue;
            }
            let (tag, text, old_line, new_line) = if let Some(rest) = line.strip_prefix('+') {
                new_no += 1;
                (ChangeTag::Insert, rest, None, Some(new_no - 1))
            } else if let Some(rest) = line.strip_prefix('-') {
                old_no += 1;
                (ChangeTag::Delete, rest, Some(old_no - 1), None)
            } else {
                old_no += 1;
                new_no += 1;
                (
                    ChangeTag::Equal,
                    line.strip_prefix(' ').unwrap_or(line),
                    Some(old_no - 1),
                    Some(new_no - 1),
                )
            };
            lines.push(DiffLine {
                tag,
                text: text.to_string(),
                old_line,
                new_line,
            });
        }
    }
    (paths.join(", "), lines)
}

/// Extrae los inicios de una cabecera `@@ -a,b +c,d @@`.
fn parse_hunk_header(line: &str) -> Option<(usize, usize)> {
    let mut parts = line.split_whitespace().skip(1);
    let old = parts.next()?.strip_prefix('-')?;
    let new = parts.next()?.strip_prefix('+')?;
    let start = |s: &str| s.split(',').next()?.parse::<usize>().ok();
    Some((start(old)?, start(new)?))
}

async fn ask(events: &async_channel::Sender<AgentEvent>, kind: ApprovalKind) -> bool {
    let (request, response) = ApprovalRequest::new(kind);
    if events.send(AgentEvent::Approval(request)).await.is_err() {
        return false;
    }
    response.await.unwrap_or(false)
}

/// Ejecuta un turno de la conversación con Codex y guarda la respuesta.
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
    let codex = client().await?;
    if account().await?.is_none() {
        return Err("Conecta tu cuenta de ChatGPT en Ajustes".into());
    }
    let settings = executor.codex_settings();
    let history = build_history(&config.db, &config.conversation_id, true)?;
    let notifications = codex.subscribe();

    // Modos de Nexo → política de aprobación y sandbox de Codex.
    let (approval_policy, sandbox) = match settings.permissions {
        None => ("never", "read-only"),
        Some(PermissionMode::Ask) => ("untrusted", "read-only"),
        Some(PermissionMode::Auto) => ("on-request", "workspace-write"),
        Some(PermissionMode::Full) => ("never", "danger-full-access"),
    };
    let mut thread_params = json!({
        "model": config.model,
        "cwd": settings.cwd.to_string_lossy(),
        "approvalPolicy": approval_policy,
        "sandbox": sandbox,
        "ephemeral": true,
        "serviceName": crate::APP_NAME,
    });
    if let Some(instructions) = settings.instructions {
        thread_params["developerInstructions"] = Value::String(instructions);
    }
    let overrides = context_config(&config.model);
    if !overrides.is_null() {
        thread_params["config"] = overrides;
    }
    let started = codex.request("thread/start", thread_params).await?;
    let thread_id = started
        .pointer("/thread/id")
        .and_then(Value::as_str)
        .ok_or("Codex no devolvió el hilo")?
        .to_string();

    codex
        .request("turn/start", {
            let mut params = json!({ "threadId": thread_id, "input": build_input(&history) });
            if let Some(effort) = &config.effort {
                params["effort"] = Value::String(effort.clone());
            }
            params
        })
        .await?;

    let mut reply = Reply::default();
    let mut file_changes: HashMap<String, Value> = HashMap::new();
    let mut unlabeled_deltas = false;
    let mut images: Vec<(String, ImageOutput)> = Vec::new();
    let mut failure: Option<String> = None;
    let mut usage = TokenUsage::default();

    while let Ok(message) = notifications.recv().await {
        match message {
            Incoming::Closed => {
                failure = Some("Codex se cerró inesperadamente".into());
                break;
            }
            Incoming::Request { id, method, params } => {
                if params.get("threadId").and_then(Value::as_str) != Some(thread_id.as_str()) {
                    continue;
                }
                match method.as_str() {
                    "item/commandExecution/requestApproval" => {
                        let command = params
                            .get("command")
                            .and_then(Value::as_str)
                            .unwrap_or("(comando)")
                            .to_string();
                        let approved = ask(
                            events,
                            ApprovalKind::Command {
                                command,
                                call_id: None,
                            },
                        )
                        .await;
                        let decision = if approved { "accept" } else { "decline" };
                        codex.respond(id, json!({ "decision": decision })).await?;
                    }
                    "item/fileChange/requestApproval" => {
                        let item_id = params.get("itemId").and_then(Value::as_str).unwrap_or("");
                        let changes = file_changes.get(item_id).cloned().unwrap_or(Value::Null);
                        let (path, diff) = diff_lines(&changes);
                        let reason = params
                            .get("reason")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        let approved = ask(
                            events,
                            ApprovalKind::Edit {
                                path: if path.is_empty() {
                                    "Cambios de archivos".into()
                                } else {
                                    path
                                },
                                reason,
                                diff,
                                call_id: None,
                            },
                        )
                        .await;
                        let decision = if approved { "accept" } else { "decline" };
                        codex.respond(id, json!({ "decision": decision })).await?;
                    }
                    _ => {
                        codex
                            .respond_error(id, "Nexo no admite esta solicitud")
                            .await?;
                    }
                }
            }
            Incoming::Notification { method, params } => {
                if params.get("threadId").and_then(Value::as_str) != Some(thread_id.as_str()) {
                    continue;
                }
                match method.as_str() {
                    "item/agentMessage/delta" => {
                        if let Some(delta) = params.get("delta").and_then(Value::as_str) {
                            let item_id = params.get("itemId").and_then(Value::as_str);
                            if item_id.is_none() {
                                unlabeled_deltas = true;
                            }
                            for event in reply.push(item_id, delta) {
                                let _ = events.send(event).await;
                            }
                        }
                    }
                    "thread/tokenUsage/updated" => {
                        if let Some(total) = params.pointer("/tokenUsage/total") {
                            usage = thread_usage(total);
                        }
                    }
                    "turn/plan/updated" => {
                        let plan = params
                            .get("plan")
                            .and_then(Value::as_array)
                            .into_iter()
                            .flatten()
                            .filter_map(|step| {
                                Some(PlanItem {
                                    content: step.get("step")?.as_str()?.trim().to_string(),
                                    status: PlanStatus::parse(
                                        step.get("status").and_then(Value::as_str).unwrap_or(""),
                                    ),
                                })
                            })
                            .filter(|item| !item.content.is_empty())
                            .collect::<Vec<_>>();
                        if !plan.is_empty() {
                            let _ = events.send(AgentEvent::Plan(plan)).await;
                        }
                    }
                    "item/started" | "item/completed" => {
                        let item = &params["item"];
                        if method == "item/started"
                            && let Some(activity) = describe_item(item)
                        {
                            let _ = events.send(AgentEvent::Activity(Some(activity))).await;
                        }
                        match item.get("type").and_then(Value::as_str) {
                            Some("fileChange") => {
                                if let Some(id) = item.get("id").and_then(Value::as_str) {
                                    file_changes.insert(id.to_string(), item["changes"].clone());
                                }
                            }
                            Some("webSearch") if method == "item/started" => {
                                let query = item
                                    .get("query")
                                    .and_then(Value::as_str)
                                    .filter(|q| !q.trim().is_empty());
                                let status = match query {
                                    Some(q) => format!("Buscando en la web: {q}"),
                                    None => "Buscando en la web…".to_string(),
                                };
                                let _ = events.send(AgentEvent::Progress(Some(status))).await;
                            }
                            Some("commandExecution") if method == "item/completed" => {
                                let command = item
                                    .get("command")
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .to_string();
                                let output = item
                                    .get("aggregatedOutput")
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .to_string();
                                let code = item
                                    .get("exitCode")
                                    .and_then(Value::as_i64)
                                    .map_or("—".to_string(), |c| c.to_string());
                                let _ = events
                                    .send(AgentEvent::CommandOutput {
                                        command,
                                        output: format!("Código de salida: {code}\n{output}"),
                                    })
                                    .await;
                            }
                            Some("imageGeneration") if method == "item/completed" => {
                                match image_from_item(item) {
                                    Ok(Some(image)) => images.push(image),
                                    Ok(None) => {}
                                    Err(error) => {
                                        let note =
                                            format!("[No se pudo generar la imagen: {error}]");
                                        for event in reply.note(note) {
                                            let _ = events.send(event).await;
                                        }
                                    }
                                }
                            }
                            Some("agentMessage") if !unlabeled_deltas => {
                                let id = item.get("id").and_then(Value::as_str).unwrap_or("");
                                let commentary =
                                    item.get("phase").and_then(Value::as_str) == Some("commentary");
                                let full = (method == "item/completed")
                                    .then(|| item.get("text").and_then(Value::as_str))
                                    .flatten();
                                for event in reply.update(id, commentary, full) {
                                    let _ = events.send(event).await;
                                }
                            }
                            _ => {}
                        }
                    }
                    "error" => {
                        let will_retry = params
                            .get("willRetry")
                            .and_then(Value::as_bool)
                            .unwrap_or(false);
                        if !will_retry {
                            failure = params
                                .pointer("/error/message")
                                .and_then(Value::as_str)
                                .map(str::to_string);
                        }
                    }
                    "turn/completed" => {
                        let turn = &params["turn"];
                        if turn.get("status").and_then(Value::as_str) == Some("failed") {
                            failure = failure.or_else(|| {
                                turn.pointer("/error/message")
                                    .and_then(Value::as_str)
                                    .map(str::to_string)
                                    .or(Some("El turno de Codex falló".into()))
                            });
                        }
                        break;
                    }
                    _ => {}
                }
            }
        }
    }

    let _ = config.db.record_usage(
        ProviderKind::ChatGpt,
        &config.model,
        config.mode.as_str(),
        Some(&config.conversation_id),
        &usage,
    );
    let text = reply.answer();
    if !text.is_empty() || !images.is_empty() {
        let message = config.db.insert_message(
            &config.conversation_id,
            Role::Assistant,
            &MessageBody::text(text),
            Some(ProviderKind::ChatGpt.as_str()),
            Some(&config.model),
        )?;
        if !images.is_empty() {
            let paths = crate::AppPaths::init()?;
            let fallback = history.last().map(|m| m.text()).unwrap_or_default();
            for (prompt, output) in images {
                let prompt = if prompt.is_empty() {
                    fallback.clone()
                } else {
                    prompt
                };
                let saved = crate::tools::chat_artifacts::save_generated_image(
                    &config.db,
                    &paths.images,
                    &prompt,
                    ProviderKind::ChatGpt,
                    &config.model,
                    &output,
                )?;
                let title: String = prompt.chars().take(80).collect();
                config.db.insert_artifact(
                    &message.id,
                    crate::db::models::ArtifactKind::Image,
                    &title,
                    None,
                    Some(&saved.file_path),
                )?;
            }
        }
    }
    match failure {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

// ------------------------------------------------------------------ imágenes

/// Extrae la imagen de un elemento `imageGeneration` completado.
/// Devuelve `(prompt revisado, imagen)`.
fn image_from_item(item: &Value) -> Result<Option<(String, ImageOutput)>, String> {
    use base64::Engine;

    if let Some(failure) = item.get("failure").filter(|f| !f.is_null()) {
        return Err(failure
            .get("message")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| failure.to_string()));
    }
    let prompt = item
        .get("revisedPrompt")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let result = item.get("result").and_then(Value::as_str).unwrap_or("");
    if !result.is_empty() {
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(result.trim())
            .map_err(|e| format!("imagen inválida: {e}"))?;
        return Ok(Some((
            prompt,
            ImageOutput {
                bytes,
                mime_type: "image/png".into(),
            },
        )));
    }
    // Sin datos en línea: usa el archivo que Codex haya guardado.
    if let Some(path) = item.get("savedPath").and_then(Value::as_str) {
        let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
        return Ok(Some((
            prompt,
            ImageOutput {
                bytes,
                mime_type: "image/png".into(),
            },
        )));
    }
    Ok(None)
}

/// Pide a Codex una respuesta de texto suelta (p. ej. el resumen al compactar),
/// en un hilo efímero de sólo lectura y sin comandos.
pub async fn complete_text(
    model: &str,
    instructions: &str,
    prompt: &str,
) -> Result<(String, TokenUsage), String> {
    let codex = client().await?;
    if account().await?.is_none() {
        return Err("Conecta tu cuenta de ChatGPT en Ajustes".into());
    }
    let notifications = codex.subscribe();
    let started = codex
        .request(
            "thread/start",
            json!({
                "model": model,
                "cwd": std::env::temp_dir().to_string_lossy(),
                "approvalPolicy": "never",
                "sandbox": "read-only",
                "ephemeral": true,
                "serviceName": crate::APP_NAME,
                "developerInstructions": instructions,
            }),
        )
        .await?;
    let thread_id = started
        .pointer("/thread/id")
        .and_then(Value::as_str)
        .ok_or("Codex no devolvió el hilo")?
        .to_string();
    codex
        .request(
            "turn/start",
            json!({
                "threadId": thread_id,
                "input": [{ "type": "text", "text": prompt, "text_elements": [] }],
            }),
        )
        .await?;

    let mut answer = String::new();
    let mut usage = TokenUsage::default();
    let mut failure = None;
    while let Ok(message) = notifications.recv().await {
        match message {
            Incoming::Closed => return Err("Codex se cerró inesperadamente".into()),
            Incoming::Request { id, params, .. } => {
                if params.get("threadId").and_then(Value::as_str) == Some(thread_id.as_str()) {
                    codex
                        .respond_error(id, "Nexo no admite esta solicitud")
                        .await?;
                }
            }
            Incoming::Notification { method, params } => {
                if params.get("threadId").and_then(Value::as_str) != Some(thread_id.as_str()) {
                    continue;
                }
                match method.as_str() {
                    "item/completed"
                        if params.pointer("/item/type").and_then(Value::as_str)
                            == Some("agentMessage")
                            && params.pointer("/item/phase").and_then(Value::as_str)
                                != Some("commentary") =>
                    {
                        if let Some(text) = params.pointer("/item/text").and_then(Value::as_str) {
                            answer = text.to_string();
                        }
                    }
                    "thread/tokenUsage/updated" => {
                        if let Some(total) = params.pointer("/tokenUsage/total") {
                            usage = thread_usage(total);
                        }
                    }
                    "error"
                        if !params
                            .get("willRetry")
                            .and_then(Value::as_bool)
                            .unwrap_or(false) =>
                    {
                        failure = params
                            .pointer("/error/message")
                            .and_then(Value::as_str)
                            .map(str::to_string);
                    }
                    "turn/completed" => break,
                    _ => {}
                }
            }
        }
    }
    if answer.trim().is_empty() {
        Err(failure.unwrap_or_else(|| "Codex no devolvió texto".into()))
    } else {
        Ok((answer, usage))
    }
}

/// Genera una imagen con la herramienta de imágenes de Codex (Modo Imágenes y
/// redirección desde otros chats).
async fn generate_image(request: ImageRequest) -> Result<ImageOutput, String> {
    let codex = client().await?;
    if account().await?.is_none() {
        return Err("Conecta tu cuenta de ChatGPT en Ajustes".into());
    }
    let notifications = codex.subscribe();
    let size = match request.option("orientation") {
        Some("landscape") => ImageSize::Landscape,
        Some("portrait") => ImageSize::Portrait,
        Some(_) => ImageSize::Square,
        None => request.size,
    };
    let orientation = match size {
        ImageSize::Square => "cuadrada",
        ImageSize::Landscape => "horizontal (16:9)",
        ImageSize::Portrait => "vertical (9:16)",
    };
    let started = codex
        .request(
            "thread/start",
            json!({
                "model": request.model,
                "cwd": std::env::temp_dir().to_string_lossy(),
                "approvalPolicy": "never",
                "sandbox": "read-only",
                "ephemeral": true,
                "serviceName": crate::APP_NAME,
                "developerInstructions": "Tu única tarea es generar exactamente una imagen con tu herramienta \
                    de generación de imágenes a partir de la descripción del usuario. No ejecutes comandos.",
            }),
        )
        .await?;
    let thread_id = started
        .pointer("/thread/id")
        .and_then(Value::as_str)
        .ok_or("Codex no devolvió el hilo")?
        .to_string();
    let text = format!(
        "Genera una imagen {orientation} ({}). Descripción: {}",
        size.as_str(),
        request.prompt
    );
    codex
        .request(
            "turn/start",
            json!({
                "threadId": thread_id,
                "input": [{ "type": "text", "text": text, "text_elements": [] }],
            }),
        )
        .await?;

    let mut image = None;
    let mut failure = None;
    while let Ok(message) = notifications.recv().await {
        match message {
            Incoming::Closed => return Err("Codex se cerró inesperadamente".into()),
            Incoming::Request { id, params, .. } => {
                if params.get("threadId").and_then(Value::as_str) == Some(thread_id.as_str()) {
                    codex
                        .respond_error(id, "Nexo no admite esta solicitud")
                        .await?;
                }
            }
            Incoming::Notification { method, params } => {
                if params.get("threadId").and_then(Value::as_str) != Some(thread_id.as_str()) {
                    continue;
                }
                match method.as_str() {
                    "item/completed"
                        if params.pointer("/item/type").and_then(Value::as_str)
                            == Some("imageGeneration") =>
                    {
                        match image_from_item(&params["item"]) {
                            Ok(Some((_, output))) => image = Some(output),
                            Ok(None) => {}
                            Err(error) => failure = Some(error),
                        }
                    }
                    "error"
                        if !params
                            .get("willRetry")
                            .and_then(Value::as_bool)
                            .unwrap_or(false) =>
                    {
                        failure = params
                            .pointer("/error/message")
                            .and_then(Value::as_str)
                            .map(str::to_string);
                    }
                    "turn/completed" => break,
                    _ => {}
                }
            }
        }
    }
    image.ok_or_else(|| failure.unwrap_or_else(|| "Codex no generó ninguna imagen".into()))
}

/// Separador entre dos mensajes del agente dentro de la misma respuesta.
fn message_separator(text: &str) -> Option<&'static str> {
    if text.trim().is_empty() {
        None
    } else if text.ends_with("\n\n") {
        Some("")
    } else if text.ends_with('\n') {
        Some("\n")
    } else {
        Some("\n\n")
    }
}

/// Mensajes del agente de un turno. Los de fase `commentary` (preámbulos y
/// avisos de progreso) se muestran como estado y no forman parte de la respuesta.
#[derive(Default)]
struct Reply {
    segments: Vec<Segment>,
    notes: usize,
}

struct Segment {
    id: Option<String>,
    text: String,
    commentary: bool,
}

impl Reply {
    fn index(&mut self, id: Option<&str>) -> usize {
        match self.segments.iter().position(|s| s.id.as_deref() == id) {
            Some(i) => i,
            None => {
                self.segments.push(Segment {
                    id: id.map(str::to_string),
                    text: String::new(),
                    commentary: false,
                });
                self.segments.len() - 1
            }
        }
    }

    /// Texto final: los mensajes que no son comentario, separados.
    fn answer(&self) -> String {
        let mut out = String::new();
        let visible = self
            .segments
            .iter()
            .filter(|s| !s.commentary && !s.text.trim().is_empty());
        for segment in visible {
            out.push_str(message_separator(&out).unwrap_or(""));
            out.push_str(&segment.text);
        }
        if out.is_empty() {
            // Sin respuesta final: conserva al menos los comentarios.
            for segment in self.segments.iter().filter(|s| !s.text.trim().is_empty()) {
                out.push_str(message_separator(&out).unwrap_or(""));
                out.push_str(&segment.text);
            }
        }
        out
    }

    /// Añade un fragmento en streaming al mensaje `id`.
    fn push(&mut self, id: Option<&str>, delta: &str) -> Vec<AgentEvent> {
        let i = self.index(id);
        if self.segments[i].commentary {
            self.segments[i].text.push_str(delta);
            return vec![AgentEvent::Progress(Some(self.segments[i].text.clone()))];
        }
        let mut events = Vec::new();
        if self.segments[i].text.is_empty() {
            let before = self.answer_without(i);
            if let Some(sep) = message_separator(&before).filter(|s| !s.is_empty()) {
                events.push(AgentEvent::Delta(sep.to_string()));
            }
            events.push(AgentEvent::Progress(None));
        }
        self.segments[i].text.push_str(delta);
        events.push(AgentEvent::Delta(delta.to_string()));
        events
    }

    /// Nota del propio Nexo (p. ej. un error al guardar una imagen).
    fn note(&mut self, text: String) -> Vec<AgentEvent> {
        self.notes += 1;
        let id = format!("nexo-note-{}", self.notes);
        self.push(Some(&id), &text)
    }

    /// `item/started` o `item/completed` de un mensaje del agente.
    fn update(&mut self, id: &str, commentary: bool, full: Option<&str>) -> Vec<AgentEvent> {
        let i = self.index(Some(id));
        let mut events = Vec::new();
        if commentary && !self.segments[i].commentary {
            let had_text = !self.segments[i].text.is_empty();
            self.segments[i].commentary = true;
            if had_text {
                // Llegó como respuesta y resultó ser un comentario: rehace el texto.
                events.push(AgentEvent::SetText(self.answer_without(usize::MAX)));
                events.push(AgentEvent::Progress(Some(self.segments[i].text.clone())));
            }
        }
        if let Some(full) = full
            && self.segments[i].text.is_empty()
            && !full.trim().is_empty()
        {
            // No llegaron deltas: usa el texto completo del mensaje.
            events.extend(self.push(Some(id), full));
        }
        events
    }

    /// Respuesta visible sin contar el mensaje `skip` (aún vacío o en curso).
    fn answer_without(&self, skip: usize) -> String {
        let mut out = String::new();
        let visible = self
            .segments
            .iter()
            .enumerate()
            .filter(|(i, s)| *i != skip && !s.commentary && !s.text.trim().is_empty());
        for (_, segment) in visible {
            out.push_str(message_separator(&out).unwrap_or(""));
            out.push_str(&segment.text);
        }
        out
    }
}

#[cfg(test)]
mod diff_tests {
    use super::*;

    #[test]
    fn numbers_unified_diff_lines() {
        assert_eq!(
            parse_hunk_header("@@ -10,4 +12,5 @@ fn x()"),
            Some((10, 12))
        );
        let changes = json!([{ "path": "a.rs", "diff": "@@ -3,2 +3,2 @@\n ctx\n-old\n+new\n" }]);
        let (_, lines) = diff_lines(&changes);
        let numbered: Vec<_> = lines
            .iter()
            .filter(|l| !l.is_separator())
            .map(|l| (l.old_line, l.new_line))
            .collect();
        assert_eq!(
            numbered,
            vec![(Some(3), Some(3)), (Some(4), None), (None, Some(4))]
        );
    }
}
