//! Sesión de la cuenta de ChatGPT con «Sign in with ChatGPT», la vía de OpenAI
//! para apps de código abierto que se ejecutan en el equipo del usuario:
//! <https://developers.openai.com/siwc/token-sharing-open-source>.
//!
//! Nexo se registra como cliente la primera vez, el usuario se autentica en la
//! página de OpenAI y la respuesta vuelve a un puerto local (OAuth con PKCE).
//! Las credenciales se guardan en un archivo cifrado por Windows (DPAPI) para el
//! usuario actual.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use reqwest::{StatusCode, Url};
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use super::{Cancel, http};

/// Nombre con el que OpenAI muestra la app. Debe ser siempre el mismo.
const AGENT_NAME: &str = "Nexo";
/// Identificador con el que se pide el registro del cliente la primera vez.
const REGISTRATION_CLIENT_ID: &str = "dynamic_agent_client";
const SCOPES: &str =
    "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct";
/// Permiso sin el que no se puede gastar el plan del usuario.
const PLAN_SCOPE: &str = "chatgpt.tokens.use.direct";
const RESOURCE: &str = "https://api.openai.com/v1";
const ISSUER: &str = "https://auth.openai.com";
const CALLBACK_PATH: &str = "/auth/callback";
/// Tiempo para completar el inicio de sesión en el navegador.
const LOGIN_TIMEOUT: Duration = Duration::from_secs(600);
/// Con menos de esto de vida, el token de acceso se renueva antes de usarlo.
const REFRESH_MARGIN_SECS: i64 = 300;
const CLOCK_SKEW_SECS: i64 = 5;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// Respuestas de renovación tras las que sólo vale volver a iniciar sesión.
const SESSION_ENDED: [&str; 6] = [
    "invalid_grant",
    "invalid_refresh_token",
    "token_expired",
    "refresh_token_expired",
    "refresh_token_invalidated",
    "refresh_token_reused",
];

pub const NOT_CONNECTED: &str = "Conecta tu cuenta de ChatGPT en Ajustes";
const EXPIRED: &str =
    "La sesión de ChatGPT ya no es válida. Vuelve a conectar la cuenta en Ajustes";
const PLAN_NOT_ALLOWED: &str =
    "No has autorizado a Nexo a usar tu plan de ChatGPT. Autorízalo en Ajustes";

// ------------------------------------------------------------------ datos guardados

/// Cuenta registrada. Se conserva al cerrar sesión para reutilizar el cliente.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Account {
    client_id: String,
    subject: String,
    email: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Tokens {
    access_token: String,
    refresh_token: Option<String>,
    id_token: String,
    /// Caducidad del token de acceso (segundos Unix).
    expires_at: i64,
    scopes: Vec<String>,
}

impl Tokens {
    fn allows_plan(&self) -> bool {
        self.scopes.iter().any(|s| s == PLAN_SCOPE)
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Stored {
    /// Identificador opaco de esta instalación (`ext_agent_host_id`).
    host_id: String,
    account: Option<Account>,
    tokens: Option<Tokens>,
}

/// Cuenta con la sesión iniciada, para la interfaz.
#[derive(Debug, Clone, PartialEq)]
pub struct AccountInfo {
    pub email: Option<String>,
    /// El usuario autorizó a Nexo a gastar su plan.
    pub plan_enabled: bool,
}

#[derive(Debug, Clone)]
struct Auth {
    authorize_url: String,
    token_url: String,
    discovery_url: String,
    /// Los endpoints que anuncia el descubrimiento deben empezar así.
    origin: String,
    store: PathBuf,
}

impl Auth {
    fn openai() -> Result<Self, String> {
        let database = crate::AppPaths::init()?.database;
        Ok(Self {
            authorize_url: format!("{ISSUER}/api/accounts/authorize"),
            token_url: format!("{ISSUER}/api/accounts/oauth/token"),
            discovery_url: format!("{ISSUER}/.well-known/openid-configuration"),
            origin: format!("{ISSUER}/"),
            store: database.with_file_name("chatgpt.session"),
        })
    }
}

// ------------------------------------------------------------------ interfaz pública

/// Cuenta con sesión iniciada (`None` si no la hay). No usa la red.
pub fn account() -> Result<Option<AccountInfo>, String> {
    Auth::openai()?.account()
}

/// Correo de la cuenta registrada, aunque la sesión esté cerrada. No usa la red.
pub fn remembered_account() -> Option<String> {
    let stored = Auth::openai().ok()?.load().ok()?;
    let account = stored.account?;
    Some(account.email.unwrap_or_else(|| "cuenta anterior".into()))
}

/// Prepara el inicio de sesión: abre el puerto local y construye la URL que hay
/// que abrir en el navegador. `ask_consent` vuelve a pedir los permisos a quien
/// entró sin autorizar el uso del plan.
pub async fn prepare_login(ask_consent: bool) -> Result<PendingLogin, String> {
    Auth::openai()?.prepare_login(ask_consent).await
}

/// Token de acceso vigente para gastar el plan, renovándolo si hace falta.
pub async fn access_token() -> Result<String, String> {
    Auth::openai()?.access_token().await
}

/// Cierra la sesión. Devuelve un aviso si OpenAI no confirmó la revocación.
pub async fn sign_out() -> Result<Option<String>, String> {
    Auth::openai()?.sign_out().await
}

/// Olvida la cuenta registrada para poder entrar con otra.
pub async fn forget_account() -> Result<(), String> {
    Auth::openai()?.forget_account().await
}

// ------------------------------------------------------------------ almacenamiento

impl Auth {
    fn load(&self) -> Result<Stored, String> {
        let bytes = match std::fs::read(&self.store) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Stored::default()),
            Err(e) => return Err(format!("No se pudo leer la sesión de ChatGPT: {e}")),
        };
        let plain = secret::unprotect(&bytes)?;
        serde_json::from_slice(&plain)
            .map_err(|e| format!("La sesión de ChatGPT guardada no es válida: {e}"))
    }

    /// Escritura atómica: o queda la sesión nueva entera o la anterior.
    fn save(&self, stored: &Stored) -> Result<(), String> {
        let plain = serde_json::to_vec(stored).map_err(|e| e.to_string())?;
        let bytes = secret::protect(&plain)?;
        let temporary = self.store.with_extension("session.tmp");
        std::fs::write(&temporary, bytes)
            .and_then(|()| secret::restrict(&temporary))
            .and_then(|()| std::fs::rename(&temporary, &self.store))
            .map_err(|e| format!("No se pudo guardar la sesión de ChatGPT: {e}"))
    }

    /// Bloqueo de la sesión, también entre dos instancias de Nexo: cada
    /// renovación invalida el token anterior y no pueden coincidir.
    async fn lock(&self) -> Result<std::fs::File, String> {
        let path = self.store.with_extension("lock");
        tokio::task::spawn_blocking(move || {
            let file = std::fs::OpenOptions::new()
                .create(true)
                .truncate(false)
                .write(true)
                .open(path)?;
            file.lock()?;
            Ok::<_, std::io::Error>(file)
        })
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| format!("No se pudo bloquear la sesión de ChatGPT: {e}"))
    }

    fn account(&self) -> Result<Option<AccountInfo>, String> {
        let stored = self.load()?;
        Ok(stored.tokens.map(|tokens| AccountInfo {
            email: stored.account.and_then(|a| a.email),
            plan_enabled: tokens.allows_plan(),
        }))
    }

    async fn forget_account(&self) -> Result<(), String> {
        let _lock = self.lock().await?;
        let mut stored = self.load().unwrap_or_default();
        stored.account = None;
        stored.tokens = None;
        self.save(&stored)
    }
}

// ------------------------------------------------------------------ inicio de sesión

fn random_token() -> Result<String, String> {
    let mut bytes = [0u8; 32];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| "No se pudo generar un número aleatorio".to_string())?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

fn code_challenge(verifier: &str) -> String {
    let digest = ring::digest::digest(&ring::digest::SHA256, verifier.as_bytes());
    URL_SAFE_NO_PAD.encode(digest.as_ref())
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

/// Inicio de sesión a la espera de que el navegador vuelva.
pub struct PendingLogin {
    /// Página de OpenAI que hay que abrir.
    pub url: String,
    auth: Auth,
    listener: TcpListener,
    redirect_uri: String,
    state: String,
    nonce: String,
    verifier: String,
    /// Cuenta ya registrada que se está volviendo a autorizar.
    returning: Option<Account>,
}

/// Lo que trae la vuelta del navegador.
#[derive(Debug, PartialEq)]
struct Callback {
    code: String,
    client_id: String,
}

impl Auth {
    async fn prepare_login(&self, ask_consent: bool) -> Result<PendingLogin, String> {
        let (host_id, returning, id_token) = {
            let _lock = self.lock().await?;
            // Una sesión ilegible se sustituye por la nueva.
            let mut stored = self.load().unwrap_or_default();
            if stored.host_id.is_empty() {
                // Debe quedar guardado antes del primer inicio de sesión.
                stored.host_id = format!("urn:uuid:{}", uuid::Uuid::new_v4());
                self.save(&stored)?;
            }
            (
                stored.host_id,
                stored.account,
                stored.tokens.map(|t| t.id_token),
            )
        };
        let listener = TcpListener::bind("127.0.0.1:0").await.map_err(|e| {
            format!("No se pudo abrir el puerto local para el inicio de sesión: {e}")
        })?;
        let port = listener.local_addr().map_err(|e| e.to_string())?.port();
        let redirect_uri = format!("http://127.0.0.1:{port}{CALLBACK_PATH}");
        let (state, nonce, verifier) = (random_token()?, random_token()?, random_token()?);

        let client_id = returning
            .as_ref()
            .map_or(REGISTRATION_CLIENT_ID, |a| a.client_id.as_str());
        let challenge = code_challenge(&verifier);
        let mut query = vec![
            ("client_id", client_id),
            ("ext_agent_host_id", host_id.as_str()),
            ("response_type", "code"),
            ("redirect_uri", redirect_uri.as_str()),
            ("scope", SCOPES),
            ("resource", RESOURCE),
            ("state", state.as_str()),
            ("nonce", nonce.as_str()),
            ("code_challenge_method", "S256"),
            ("code_challenge", challenge.as_str()),
        ];
        match &returning {
            None => query.push(("agent_name_hint", AGENT_NAME)),
            Some(account) => {
                if let Some(email) = &account.email {
                    query.push(("login_hint", email));
                }
                if let Some(token) = &id_token {
                    query.push(("id_token_hint", token));
                }
            }
        }
        if ask_consent {
            query.push(("prompt", "consent"));
        }
        let url = Url::parse_with_params(&self.authorize_url, &query)
            .map_err(|e| e.to_string())?
            .to_string();

        Ok(PendingLogin {
            url,
            auth: self.clone(),
            listener,
            redirect_uri,
            state,
            nonce,
            verifier,
            returning,
        })
    }
}

/// Qué hacer con una petición recibida en el puerto local.
#[derive(Debug, PartialEq)]
enum Received {
    /// No es la vuelta de este inicio de sesión: se sigue esperando.
    Ignore,
    Done(Result<Callback, String>),
}

/// `target` es la ruta con su consulta, tal como llega en la petición.
fn read_callback(target: &str, state: &str, returning: Option<&str>) -> Received {
    let Ok(url) = Url::parse(&format!("http://127.0.0.1{target}")) else {
        return Received::Ignore;
    };
    if url.path() != CALLBACK_PATH {
        return Received::Ignore;
    }
    let query: HashMap<String, String> = url.query_pairs().into_owned().collect();
    // Sin el `state` de este intento, la petición no viene de OpenAI.
    if query.get("state").map(String::as_str) != Some(state) {
        return Received::Ignore;
    }
    if let Some(error) = query.get("error") {
        return Received::Done(Err(if error == "access_denied" {
            "Has cancelado el acceso en la página de OpenAI".into()
        } else {
            let detail = query.get("error_description").unwrap_or(error);
            format!("OpenAI rechazó el inicio de sesión: {detail}")
        }));
    }
    let Some(code) = query.get("code").filter(|c| !c.is_empty()) else {
        return Received::Done(Err("OpenAI no devolvió el código de acceso".into()));
    };
    let issued = query.get("client_id").map(String::as_str);
    let client_id = match (returning, issued) {
        (Some(known), Some(issued)) if issued != known => {
            return Received::Done(Err(
                "OpenAI respondió con un cliente distinto del de tu cuenta".into(),
            ));
        }
        (Some(known), _) => known,
        (None, Some(issued)) if !issued.is_empty() && issued != REGISTRATION_CLIENT_ID => issued,
        (None, _) => {
            return Received::Done(Err("OpenAI no completó el registro de Nexo".into()));
        }
    };
    Received::Done(Ok(Callback {
        code: code.clone(),
        client_id: client_id.to_string(),
    }))
}

/// Primera línea de la petición HTTP: la ruta de un `GET`.
async fn request_target(socket: &mut TcpStream) -> Option<String> {
    let mut data = Vec::new();
    let mut buffer = [0; 4096];
    while !data.windows(4).any(|w| w == b"\r\n\r\n") {
        let read = socket.read(&mut buffer).await.ok()?;
        if read == 0 || data.len() + read > 32 * 1024 {
            return None;
        }
        data.extend_from_slice(&buffer[..read]);
    }
    let text = String::from_utf8_lossy(&data);
    let mut line = text.lines().next()?.split(' ');
    (line.next()? == "GET").then_some(())?;
    line.next().map(str::to_string)
}

async fn answer(socket: &mut TcpStream, status: &str, message: &str) {
    let body = format!(
        "<!doctype html><meta charset=\"utf-8\"><title>Nexo</title>\
         <body style=\"font-family:system-ui;background:#15161a;color:#e6e7ea;\
         display:grid;place-items:center;height:90vh\"><p>{message}</p>"
    );
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\n\
         Content-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = socket.write_all(response.as_bytes()).await;
    let _ = socket.shutdown().await;
}

/// Espera la vuelta del navegador. Cada conexión se atiende aparte: el navegador
/// puede abrir alguna que nunca envía nada.
async fn wait_callback(
    listener: &TcpListener,
    state: &str,
    returning: Option<&str>,
) -> Result<Callback, String> {
    let (found, mut results) = tokio::sync::mpsc::channel(1);
    let mut connections = tokio::task::JoinSet::new();
    loop {
        tokio::select! {
            accepted = listener.accept() => {
                let (mut socket, _) = accepted.map_err(|e| e.to_string())?;
                let found = found.clone();
                let state = state.to_string();
                let returning = returning.map(str::to_string);
                connections.spawn(async move {
                    let Some(target) = request_target(&mut socket).await else {
                        return;
                    };
                    match read_callback(&target, &state, returning.as_deref()) {
                        Received::Ignore => {
                            answer(&mut socket, "404 Not Found", "No encontrado").await;
                        }
                        Received::Done(result) => {
                            let message = if result.is_ok() {
                                "Listo. Vuelve a Nexo para terminar."
                            } else {
                                "No se completó el inicio de sesión. Vuelve a Nexo."
                            };
                            answer(&mut socket, "200 OK", message).await;
                            let _ = found.send(result).await;
                        }
                    }
                });
            }
            Some(result) = results.recv() => return result,
        }
    }
}

impl PendingLogin {
    /// Espera a que el usuario termine en el navegador y guarda la sesión.
    pub async fn wait(self, cancel: Cancel) -> Result<AccountInfo, String> {
        let returning = self.returning.as_ref().map(|a| a.client_id.as_str());
        let callback = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err("Inicio de sesión cancelado".into()),
            _ = tokio::time::sleep(LOGIN_TIMEOUT) => {
                return Err("Se agotó el tiempo para iniciar sesión".into());
            }
            callback = wait_callback(&self.listener, &self.state, returning) => callback?,
        };
        let response = self
            .auth
            .token_request(&[
                ("grant_type", "authorization_code"),
                ("client_id", &callback.client_id),
                ("code", &callback.code),
                ("code_verifier", &self.verifier),
                ("redirect_uri", &self.redirect_uri),
                ("resource", RESOURCE),
            ])
            .await
            .map_err(|e| format!("No se pudo completar el inicio de sesión: {}", e.message))?;
        let id_token = response
            .id_token
            .clone()
            .ok_or("OpenAI no devolvió la identidad de la cuenta")?;
        let keys = self.auth.signing_keys().await?;
        let identity = verify_id_token(&id_token, &keys, &callback.client_id, &self.nonce, now())?;
        if self
            .returning
            .as_ref()
            .is_some_and(|a| a.subject != identity.subject)
        {
            return Err(
                "Has entrado con una cuenta distinta. Pulsa «Usar otra cuenta» y vuelve a conectar"
                    .into(),
            );
        }
        let tokens = Tokens {
            access_token: response.access_token,
            refresh_token: response.refresh_token,
            id_token,
            expires_at: now() + response.expires_in.unwrap_or(3600),
            scopes: split_scopes(response.scope.as_deref().unwrap_or_default()),
        };
        if cancel.is_cancelled() {
            return Err("Inicio de sesión cancelado".into());
        }
        let info = AccountInfo {
            email: identity.email.clone(),
            plan_enabled: tokens.allows_plan(),
        };
        let _lock = self.auth.lock().await?;
        let mut stored = self.auth.load().unwrap_or_default();
        stored.account = Some(Account {
            client_id: callback.client_id,
            subject: identity.subject,
            email: identity.email,
        });
        stored.tokens = Some(tokens);
        self.auth.save(&stored)?;
        Ok(info)
    }
}

fn split_scopes(scope: &str) -> Vec<String> {
    scope.split_whitespace().map(str::to_string).collect()
}

// ------------------------------------------------------------------ tokens

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    refresh_token: Option<String>,
    id_token: Option<String>,
    expires_in: Option<i64>,
    scope: Option<String>,
}

struct TokenError {
    /// Código de OAuth, si la respuesta lo trae.
    code: Option<String>,
    message: String,
}

/// El error llega como `{"error":"…"}` o como `{"error":{"code":"…"}}`.
fn token_error(status: StatusCode, body: &str) -> TokenError {
    let value: Value = serde_json::from_str(body).unwrap_or_default();
    let code = value["error"]
        .as_str()
        .or_else(|| value["error"]["code"].as_str())
        .or_else(|| value["code"].as_str())
        .map(str::to_string);
    let detail = value["error_description"]
        .as_str()
        .or_else(|| value["error"]["message"].as_str())
        .or(code.as_deref());
    let message = match detail {
        Some(detail) => format!("HTTP {status}: {detail}"),
        None => format!("HTTP {status}"),
    };
    TokenError { code, message }
}

impl Auth {
    async fn token_request(&self, form: &[(&str, &str)]) -> Result<TokenResponse, TokenError> {
        let failed = |message: String| TokenError {
            code: None,
            message,
        };
        let response = http()
            .post(&self.token_url)
            .timeout(REQUEST_TIMEOUT)
            .form(form)
            .send()
            .await
            .map_err(|e| failed(e.to_string()))?;
        let status = response.status();
        let body = response.text().await.map_err(|e| failed(e.to_string()))?;
        if !status.is_success() {
            return Err(token_error(status, &body));
        }
        serde_json::from_str(&body).map_err(|e| failed(format!("respuesta no válida: {e}")))
    }

    async fn access_token(&self) -> Result<String, String> {
        // En una tarea propia: si quien lo pide se cancela a mitad de una
        // renovación, el token nuevo se guarda igualmente.
        let auth = self.clone();
        tokio::spawn(async move { auth.current_token().await })
            .await
            .map_err(|e| e.to_string())?
    }

    async fn current_token(&self) -> Result<String, String> {
        let _lock = self.lock().await?;
        // Se lee con el bloqueo: otra instancia puede haberlo renovado.
        let mut stored = self.load()?;
        let (Some(account), Some(tokens)) = (&stored.account, &stored.tokens) else {
            return Err(NOT_CONNECTED.into());
        };
        if !tokens.allows_plan() {
            return Err(PLAN_NOT_ALLOWED.into());
        }
        if tokens.expires_at - now() > REFRESH_MARGIN_SECS {
            return Ok(tokens.access_token.clone());
        }
        let Some(refresh_token) = tokens.refresh_token.clone() else {
            stored.tokens = None;
            self.save(&stored)?;
            return Err(EXPIRED.into());
        };
        let client_id = account.client_id.clone();
        let result = self
            .token_request(&[
                ("grant_type", "refresh_token"),
                ("client_id", &client_id),
                ("refresh_token", &refresh_token),
                ("resource", RESOURCE),
            ])
            .await;
        let mut tokens = tokens.clone();
        match result {
            Ok(response) => {
                tokens.access_token = response.access_token;
                tokens.expires_at = now() + response.expires_in.unwrap_or(3600);
                tokens.refresh_token = response.refresh_token.or(tokens.refresh_token);
                if let Some(id_token) = response.id_token {
                    tokens.id_token = id_token;
                }
                if let Some(scope) = response.scope {
                    tokens.scopes = split_scopes(&scope);
                }
                let allowed = tokens.allows_plan();
                let access_token = tokens.access_token.clone();
                stored.tokens = Some(tokens);
                self.save(&stored)?;
                if allowed {
                    Ok(access_token)
                } else {
                    Err(PLAN_NOT_ALLOWED.into())
                }
            }
            Err(error)
                if error
                    .code
                    .as_deref()
                    .is_some_and(|c| SESSION_ENDED.contains(&c)) =>
            {
                stored.tokens = None;
                self.save(&stored)?;
                Err(EXPIRED.into())
            }
            // Un fallo pasajero no borra la sesión.
            Err(_) if tokens.expires_at > now() => Ok(tokens.access_token),
            Err(error) => Err(format!(
                "No se pudo renovar la sesión de ChatGPT: {}",
                error.message
            )),
        }
    }

    // -------------------------------------------------------------- cierre

    async fn discovery(&self, key: &str) -> Result<String, String> {
        let value = super::send_json(http().get(&self.discovery_url).timeout(REQUEST_TIMEOUT))
            .await
            .map_err(|e| format!("No se pudo consultar a OpenAI: {e}"))?;
        value[key]
            .as_str()
            .filter(|url| url.starts_with(&self.origin))
            .map(str::to_string)
            .ok_or_else(|| format!("OpenAI no publica una dirección válida en «{key}»"))
    }

    async fn signing_keys(&self) -> Result<Value, String> {
        let url = self.discovery("jwks_uri").await?;
        super::send_json(http().get(url).timeout(REQUEST_TIMEOUT))
            .await
            .map_err(|e| format!("No se pudieron leer las claves de OpenAI: {e}"))
    }

    async fn revoke(&self, client_id: &str, refresh_token: &str) -> Result<(), String> {
        let url = self.discovery("revocation_endpoint").await?;
        let mut last = String::new();
        for attempt in 0..3 {
            if attempt > 0 {
                tokio::time::sleep(Duration::from_secs(attempt)).await;
            }
            let sent = http()
                .post(&url)
                .timeout(REQUEST_TIMEOUT)
                .form(&[
                    ("token", refresh_token),
                    ("token_type_hint", "refresh_token"),
                    ("client_id", client_id),
                ])
                .send()
                .await;
            match sent {
                Ok(response) if response.status() == StatusCode::OK => return Ok(()),
                Ok(response) if !response.status().is_server_error() => {
                    return Err(format!("HTTP {}", response.status()));
                }
                Ok(response) => last = format!("HTTP {}", response.status()),
                Err(e) => last = e.to_string(),
            }
        }
        Err(last)
    }

    async fn sign_out(&self) -> Result<Option<String>, String> {
        let _lock = self.lock().await?;
        let mut stored = self.load().unwrap_or_default();
        let mut warning = None;
        if let (Some(account), Some(tokens)) = (&stored.account, &stored.tokens)
            && let Some(refresh_token) = &tokens.refresh_token
            && let Err(error) = self.revoke(&account.client_id, refresh_token).await
        {
            warning = Some(format!(
                "La sesión se ha borrado de este equipo, pero OpenAI no confirmó la revocación \
                 ({error}). Puedes desconectar Nexo desde los ajustes de ChatGPT."
            ));
        }
        stored.tokens = None;
        self.save(&stored)?;
        Ok(warning)
    }
}

// ------------------------------------------------------------------ identidad

struct Identity {
    subject: String,
    email: Option<String>,
}

/// Comprueba la firma (RS256) y los datos del token de identidad.
fn verify_id_token(
    token: &str,
    keys: &Value,
    client_id: &str,
    nonce: &str,
    now: i64,
) -> Result<Identity, String> {
    let invalid = |reason: &str| format!("La identidad que devolvió OpenAI no es válida: {reason}");
    let decode = |part: &str| {
        URL_SAFE_NO_PAD
            .decode(part)
            .map_err(|_| invalid("no está bien codificada"))
    };
    let json = |part: &str| -> Result<Value, String> {
        serde_json::from_slice(&decode(part)?).map_err(|_| invalid("no es JSON"))
    };
    let parts: Vec<&str> = token.split('.').collect();
    let [header, payload, signature] = parts.as_slice() else {
        return Err(invalid("no tiene tres partes"));
    };
    let head = json(header)?;
    if head["alg"] != "RS256" {
        return Err(invalid("usa un algoritmo no admitido"));
    }
    let key = keys["keys"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|k| k["kty"] == "RSA" && k["kid"] == head["kid"])
        .ok_or_else(|| invalid("la firma no es de una clave conocida"))?;
    let number = |name: &str| decode(key[name].as_str().unwrap_or_default());
    ring::signature::RsaPublicKeyComponents {
        n: number("n")?,
        e: number("e")?,
    }
    .verify(
        &ring::signature::RSA_PKCS1_2048_8192_SHA256,
        format!("{header}.{payload}").as_bytes(),
        &decode(signature)?,
    )
    .map_err(|_| invalid("la firma no coincide"))?;

    let claims = json(payload)?;
    if claims["iss"] != ISSUER {
        return Err(invalid("el emisor no es OpenAI"));
    }
    let audience = &claims["aud"];
    if audience != client_id
        && !audience
            .as_array()
            .is_some_and(|list| list.iter().any(|a| a == client_id))
    {
        return Err(invalid("es para otra aplicación"));
    }
    if claims["exp"]
        .as_i64()
        .is_none_or(|exp| exp + CLOCK_SKEW_SECS < now)
    {
        return Err(invalid("ha caducado"));
    }
    if claims["nonce"] != nonce {
        return Err(invalid("no corresponde a este inicio de sesión"));
    }
    let subject = claims["sub"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| invalid("no identifica la cuenta"))?;
    Ok(Identity {
        subject: subject.to_string(),
        email: claims["email"].as_str().map(str::to_string),
    })
}

// ------------------------------------------------------------------ cifrado

/// Cifrado de Windows ligado a la cuenta de usuario (DPAPI).
#[cfg(windows)]
mod secret {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
    };

    fn blob(data: &[u8]) -> CRYPT_INTEGER_BLOB {
        CRYPT_INTEGER_BLOB {
            cbData: data.len() as u32,
            pbData: data.as_ptr().cast_mut(),
        }
    }

    /// Copia el resultado y libera la memoria que reservó Windows.
    ///
    /// # Safety
    /// `output` debe venir de una llamada correcta a DPAPI.
    unsafe fn take(output: CRYPT_INTEGER_BLOB) -> Vec<u8> {
        unsafe {
            let data = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
            LocalFree(output.pbData.cast());
            data
        }
    }

    pub fn protect(data: &[u8]) -> Result<Vec<u8>, String> {
        let input = blob(data);
        let mut output = blob(&[]);
        // SAFETY: `input` apunta a `data`, que vive durante la llamada, y DPAPI
        // no lo modifica; `output` sólo se usa si la llamada termina bien.
        unsafe {
            if CryptProtectData(
                &input,
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            ) == 0
            {
                return Err(format!(
                    "Windows no pudo cifrar la sesión: {}",
                    std::io::Error::last_os_error()
                ));
            }
            Ok(take(output))
        }
    }

    pub fn unprotect(data: &[u8]) -> Result<Vec<u8>, String> {
        let input = blob(data);
        let mut output = blob(&[]);
        // SAFETY: igual que en `protect`.
        unsafe {
            if CryptUnprotectData(
                &input,
                std::ptr::null_mut(),
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            ) == 0
            {
                return Err(format!(
                    "Windows no pudo descifrar la sesión: {}",
                    std::io::Error::last_os_error()
                ));
            }
            Ok(take(output))
        }
    }

    /// El archivo hereda los permisos de la carpeta de datos del usuario.
    pub fn restrict(_path: &std::path::Path) -> std::io::Result<()> {
        Ok(())
    }
}

/// Fuera de Windows: archivo legible sólo por su dueño.
#[cfg(not(windows))]
mod secret {
    pub fn protect(data: &[u8]) -> Result<Vec<u8>, String> {
        Ok(data.to_vec())
    }

    pub fn unprotect(data: &[u8]) -> Result<Vec<u8>, String> {
        Ok(data.to_vec())
    }

    pub fn restrict(path: &std::path::Path) -> std::io::Result<()> {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use serde_json::json;

    use super::*;

    // Token firmado con una clave RSA de usar y tirar; sólo se conserva la parte
    // pública. Datos: cliente «oaiapp_prueba», nonce «nonce-de-prueba».
    const ID_TOKEN: &str = concat!(
        "eyJhbGciOiJSUzI1NiIsImtpZCI6InBydWViYSIsInR5cCI6IkpXVCJ9.",
        "eyJpc3MiOiJodHRwczovL2F1dGgub3BlbmFpLmNvbSIsImF1ZCI6Im9haWFwcF9wcnVlYmEiLCJzdWIiOiJ1c3VhcmlvLTEiLCJlbWFpbCI6InBlcnNvbmFAZXhhbXBsZS5jb20iLCJub25jZSI6Im5vbmNlLWRlLXBydWViYSIsImlhdCI6MTcwMDAwMDAwMCwiZXhwIjo0MTAyNDQ0ODAwfQ.",
        "50kKi1Ci8BQwymU2_vM85gfv6snfWjKHmrLM8rIZLLzZpMgfzzP8Q7rpPMZYkvhH-hVRdGHBSbwhLrGZywK5p2P83RkL79HOs5NhL7KSEV2nsMpGNWUcaeVO40eegu5EafkdlGmH_BLb3Y2z_cg9yMub9CkRm9TpULFyvuKNYzjcOA4eUSE4NNMpetppmA5Rm6aNv56Hd_z9mUH2ffMzeKplxSdNZuCR19GgFp86dQm6OQH0wiUHqQVa3De-4dugIJpOlenxj-7yJCCdaOXKspP2igRwZgYeYfjT9_TemuYSxDtQJsWBsUQl-FlaHCppjg2k-cCW-6xWEYqMJ9bxHg",
    );
    const KEY_N: &str = "6daJkpvTc8gKFRdPfPXqvXpPcQp9IJNRaMDPTeOgKouxTFc2hQZMj6lsTYDiR_ShNVEidGi2Mxldvxu08UgOTlSz5uvpnGd_7Ag0_kGAPVVXXJBuOg-YDoM9CHQuFAtG8cNCZa9vfx_bQYlrqRmN07i8jmsYGfKLDOLeGyTGccxC_Z8u6Bd6aG0qRD2ShdBn6rM0VIEhnMEN4Ug6R0F65uzWEp-9smSixmaR4FEjA6b7UC3P3WyY4AakKehSbVIJwNpj2QO9iM1AOHim7BrtdqZFIZJHeTnklUgbh7jaUSrS3QzBFXhQM_QfoXnWGvQWHdxmy3DSydZR5k83i6HI9w";
    const NOW: i64 = 1_800_000_000;

    fn keys() -> Value {
        json!({ "keys": [{ "kty": "RSA", "kid": "prueba", "n": KEY_N, "e": "AQAB" }] })
    }

    fn auth(base: &str) -> (Auth, PathBuf) {
        let dir = std::env::temp_dir().join(format!("nexo-sesion-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let auth = Auth {
            authorize_url: format!("{base}/authorize"),
            token_url: format!("{base}/token"),
            discovery_url: format!("{base}/discovery"),
            origin: format!("{base}/"),
            store: dir.join("chatgpt.session"),
        };
        (auth, dir)
    }

    fn query(url: &str) -> HashMap<String, String> {
        Url::parse(url)
            .unwrap()
            .query_pairs()
            .into_owned()
            .collect()
    }

    #[test]
    fn pkce_matches_the_rfc_example() {
        assert_eq!(
            code_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
        let token = random_token().unwrap();
        assert!(token.len() == 43 && token != random_token().unwrap());
    }

    #[tokio::test]
    async fn the_first_login_registers_and_the_next_ones_reuse_the_client() {
        let (auth, dir) = auth("http://127.0.0.1:1");
        let first = auth.prepare_login(false).await.unwrap();
        let sent = query(&first.url);
        assert_eq!(sent["client_id"], REGISTRATION_CLIENT_ID);
        assert_eq!(sent["agent_name_hint"], "Nexo");
        assert_eq!(sent["scope"], SCOPES);
        assert_eq!(sent["resource"], RESOURCE);
        assert_eq!(sent["code_challenge"], code_challenge(&first.verifier));
        assert!(sent["redirect_uri"].starts_with("http://127.0.0.1:"));
        assert!(sent["redirect_uri"].ends_with(CALLBACK_PATH));
        assert!(sent["ext_agent_host_id"].starts_with("urn:uuid:"));
        assert!(!sent.contains_key("prompt"));

        let mut stored = auth.load().unwrap();
        stored.account = Some(Account {
            client_id: "oaiapp_prueba".into(),
            subject: "usuario-1".into(),
            email: Some("persona@example.com".into()),
        });
        auth.save(&stored).unwrap();
        let again = query(&auth.prepare_login(true).await.unwrap().url);
        assert_eq!(again["client_id"], "oaiapp_prueba");
        assert_eq!(again["login_hint"], "persona@example.com");
        assert_eq!(again["prompt"], "consent");
        assert!(!again.contains_key("agent_name_hint"));
        // La instalación se identifica siempre igual.
        assert_eq!(again["ext_agent_host_id"], sent["ext_agent_host_id"]);
        assert_ne!(again["state"], sent["state"]);

        auth.forget_account().await.unwrap();
        let other = query(&auth.prepare_login(false).await.unwrap().url);
        assert_eq!(other["client_id"], REGISTRATION_CLIENT_ID);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn callbacks_are_checked_before_accepting_them() {
        let read = |target: &str, known| read_callback(target, "s1", known);
        // Otra ruta u otro `state`: no es la vuelta de este intento.
        for target in [
            "/favicon.ico",
            "/callback?state=s1&code=c",
            "/auth/callback?code=c&client_id=oaiapp_x",
            "/auth/callback?state=otro&code=c&client_id=oaiapp_x",
        ] {
            assert_eq!(read(target, None), Received::Ignore, "{target}");
        }
        let error = |target: &str, known| match read(target, known) {
            Received::Done(Err(error)) => error,
            other => panic!("{target}: {other:?}"),
        };
        assert!(error("/auth/callback?state=s1&error=access_denied", None).contains("cancelado"));
        assert!(error("/auth/callback?state=s1&code=c", None).contains("registro"));
        let generic = "/auth/callback?state=s1&code=c&client_id=dynamic_agent_client";
        assert!(error(generic, None).contains("registro"));
        let other = "/auth/callback?state=s1&code=c&client_id=oaiapp_otro";
        assert!(error(other, Some("oaiapp_x")).contains("distinto"));
        let ok = |client_id: &str| {
            Received::Done(Ok(Callback {
                code: "a b".into(),
                client_id: client_id.into(),
            }))
        };
        assert_eq!(
            read(
                "/auth/callback?state=s1&code=a%20b&client_id=oaiapp_x",
                None
            ),
            ok("oaiapp_x")
        );
        assert_eq!(
            read("/auth/callback?state=s1&code=a+b", Some("oaiapp_x")),
            ok("oaiapp_x")
        );
    }

    #[test]
    fn only_a_signed_identity_for_this_login_is_accepted() {
        let check = |token: &str, client: &str, nonce: &str, now| {
            verify_id_token(token, &keys(), client, nonce, now)
        };
        let identity = check(ID_TOKEN, "oaiapp_prueba", "nonce-de-prueba", NOW).unwrap();
        assert_eq!(identity.subject, "usuario-1");
        assert_eq!(identity.email.as_deref(), Some("persona@example.com"));
        assert!(check(ID_TOKEN, "oaiapp_otro", "nonce-de-prueba", NOW).is_err());
        assert!(check(ID_TOKEN, "oaiapp_prueba", "otro", NOW).is_err());
        assert!(check(ID_TOKEN, "oaiapp_prueba", "nonce-de-prueba", 5_000_000_000).is_err());
        // Cambiar los datos rompe la firma.
        let parts: Vec<&str> = ID_TOKEN.split('.').collect();
        let forged = URL_SAFE_NO_PAD.encode(
            json!({ "iss": ISSUER, "aud": "oaiapp_prueba", "sub": "intruso",
                    "nonce": "nonce-de-prueba", "exp": 4_102_444_800u64 })
            .to_string(),
        );
        let forged = format!("{}.{forged}.{}", parts[0], parts[2]);
        assert!(check(&forged, "oaiapp_prueba", "nonce-de-prueba", NOW).is_err());
        let unsigned = URL_SAFE_NO_PAD.encode(r#"{"alg":"none","kid":"prueba"}"#);
        let unsigned = format!("{unsigned}.{}.", parts[1]);
        assert!(check(&unsigned, "oaiapp_prueba", "nonce-de-prueba", NOW).is_err());
    }

    #[test]
    fn the_session_is_not_stored_in_the_clear() {
        let (auth, dir) = auth("http://127.0.0.1:1");
        assert!(auth.account().unwrap().is_none());
        let stored = Stored {
            host_id: "urn:uuid:x".into(),
            account: None,
            tokens: Some(Tokens {
                access_token: "secreto-de-acceso".into(),
                refresh_token: None,
                id_token: "id".into(),
                expires_at: 0,
                scopes: vec![PLAN_SCOPE.into()],
            }),
        };
        auth.save(&stored).unwrap();
        // Guardar otra vez sustituye el archivo.
        auth.save(&stored).unwrap();
        let raw = std::fs::read(&auth.store).unwrap();
        if cfg!(windows) {
            assert!(!String::from_utf8_lossy(&raw).contains("secreto-de-acceso"));
        }
        assert!(auth.account().unwrap().unwrap().plan_enabled);
        std::fs::remove_dir_all(dir).unwrap();
    }

    // ---------------------------------------------------------- contra un servidor local

    /// Servidor de pega de OpenAI: apunta lo que recibe y responde lo que diga
    /// `reply` para cada ruta.
    async fn fake_openai(
        reply: impl Fn(&str, &str, &str) -> (u16, Value) + Send + 'static,
    ) -> (String, Arc<Mutex<Vec<(String, HashMap<String, String>)>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (log, origin) = (seen.clone(), base.clone());
        tokio::spawn(async move {
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut data = Vec::new();
                let mut buffer = [0; 4096];
                let (path, body) = loop {
                    let read = socket.read(&mut buffer).await.unwrap();
                    data.extend_from_slice(&buffer[..read]);
                    let text = String::from_utf8_lossy(&data).into_owned();
                    let Some((head, body)) = text.split_once("\r\n\r\n") else {
                        continue;
                    };
                    let length = head
                        .lines()
                        .find_map(|l| {
                            l.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .and_then(|v| v.trim().parse::<usize>().ok())
                        })
                        .unwrap_or(0);
                    if body.len() >= length {
                        let path = head.split(' ').nth(1).unwrap().to_string();
                        break (path, body.to_string());
                    }
                };
                let form: HashMap<String, String> =
                    query(&format!("http://x/?{body}")).into_iter().collect();
                log.lock().unwrap().push((path.clone(), form));
                let (status, value) = reply(&origin, &path, &body);
                let value = value.to_string();
                let response = format!(
                    "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\n\
                     Content-Length: {}\r\nConnection: close\r\n\r\n{value}",
                    value.len()
                );
                socket.write_all(response.as_bytes()).await.unwrap();
                socket.shutdown().await.ok();
            }
        });
        (base, seen)
    }

    fn discovery(origin: &str) -> Value {
        json!({ "jwks_uri": format!("{origin}/keys"),
                "revocation_endpoint": format!("{origin}/revoke") })
    }

    #[tokio::test]
    async fn a_whole_session_from_login_to_sign_out() {
        let (base, seen) = fake_openai(|origin, path, body| match path {
            "/discovery" => (200, discovery(origin)),
            "/keys" => (200, keys()),
            "/revoke" => (200, json!({})),
            "/token" if body.contains("grant_type=authorization_code") => (
                200,
                // Caduca ya, para forzar la renovación.
                json!({ "access_token": "acceso-1", "refresh_token": "renovar-1",
                        "id_token": ID_TOKEN, "expires_in": 1, "scope": SCOPES }),
            ),
            "/token" => (
                200,
                json!({ "access_token": "acceso-2", "refresh_token": "renovar-2",
                        "expires_in": 3600 }),
            ),
            _ => (404, json!({})),
        })
        .await;
        let (auth, dir) = auth(&base);
        let mut pending = auth.prepare_login(false).await.unwrap();
        pending.nonce = "nonce-de-prueba".into();
        let back = format!(
            "{}?state={}&code=codigo&client_id=oaiapp_prueba",
            pending.redirect_uri, pending.state
        );
        let verifier = pending.verifier.clone();
        let port = pending.listener.local_addr().unwrap().port();
        let browser = tokio::spawn(async move {
            // Una conexión que no envía nada no bloquea la vuelta.
            let _idle = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
            http().get(back).send().await.unwrap().text().await.unwrap()
        });
        let info = pending.wait(Cancel::default()).await.unwrap();
        assert!(browser.await.unwrap().contains("Vuelve a Nexo"));
        assert!(info.plan_enabled);
        assert_eq!(info.email.as_deref(), Some("persona@example.com"));

        assert_eq!(auth.access_token().await.unwrap(), "acceso-2");
        // Con tiempo de sobra no se vuelve a renovar.
        assert_eq!(auth.access_token().await.unwrap(), "acceso-2");
        assert!(auth.sign_out().await.unwrap().is_none());
        assert!(auth.account().unwrap().is_none());
        assert_eq!(auth.access_token().await.unwrap_err(), NOT_CONNECTED);
        // La cuenta se recuerda para no registrar otro cliente.
        assert_eq!(
            auth.load().unwrap().account.unwrap().client_id,
            "oaiapp_prueba"
        );

        let seen = seen.lock().unwrap();
        let tokens: Vec<_> = seen.iter().filter(|(p, _)| p == "/token").collect();
        assert_eq!(tokens.len(), 2);
        assert_eq!(tokens[0].1["code"], "codigo");
        assert_eq!(tokens[0].1["code_verifier"], verifier);
        assert_eq!(tokens[0].1["client_id"], "oaiapp_prueba");
        assert_eq!(tokens[1].1["refresh_token"], "renovar-1");
        assert!(!tokens[1].1.contains_key("scope"));
        let revoke = seen.iter().find(|(p, _)| p == "/revoke").unwrap();
        // Se revoca el token más reciente.
        assert_eq!(revoke.1["token"], "renovar-2");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn only_a_finished_session_is_erased() {
        for (status, body, erased) in [
            (400, json!({ "error": "invalid_grant" }), true),
            (
                401,
                json!({ "error": { "code": "refresh_token_reused" } }),
                true,
            ),
            (400, json!({ "error": "invalid_client" }), false),
            (503, json!({}), false),
        ] {
            let reply = body.clone();
            let (base, _) = fake_openai(move |_, _, _| (status, reply.clone())).await;
            let (auth, dir) = auth(&base);
            auth.save(&Stored {
                host_id: "urn:uuid:x".into(),
                account: Some(Account {
                    client_id: "oaiapp_prueba".into(),
                    subject: "usuario-1".into(),
                    email: None,
                }),
                tokens: Some(Tokens {
                    access_token: "caducado".into(),
                    refresh_token: Some("renovar".into()),
                    id_token: "id".into(),
                    expires_at: 0,
                    scopes: vec![PLAN_SCOPE.into()],
                }),
            })
            .unwrap();
            assert!(auth.access_token().await.is_err(), "{body}");
            assert_eq!(auth.account().unwrap().is_none(), erased, "{body}");
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[tokio::test]
    async fn a_login_can_be_cancelled() {
        let (auth, dir) = auth("http://127.0.0.1:1");
        let pending = auth.prepare_login(false).await.unwrap();
        let cancel = Cancel::default();
        cancel.cancel();
        assert!(
            pending
                .wait(cancel)
                .await
                .unwrap_err()
                .contains("cancelado")
        );
        assert!(auth.account().unwrap().is_none());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
