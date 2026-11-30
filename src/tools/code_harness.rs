//! Harness del Modo Código: explorar (list_files, search_files, read_file,
//! find_symbol, web_fetch, explore), cambiar archivos (edit_file, write_file),
//! ejecutar y comprobar (run_command, diagnostics), planificar (present_plan) y
//! organizar el trabajo (update_todos). Según el modo de permisos, las
//! ediciones y los comandos piden aprobación explícita del usuario en la UI.
//!
//! Cada escritura deja un checkpoint (ver `workspace::checkpoints`) para poder
//! revertirla, y los comandos envían su salida en vivo a la terminal de Nexo.

use std::collections::HashMap;
use std::path::Path;
use std::process::Stdio;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use futures::future::BoxFuture;
use serde_json::{Value, json};
use similar::{ChangeTag, DiffTag, TextDiff};
use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};

use crate::providers::{
    AgentEvent, ApprovalKind, ApprovalRequest, DiffLine, PermissionMode, PlanItem, PlanStatus,
    ToolCall, ToolExecutor, ToolSpec,
};
use crate::tools::command_policy::{
    command_rule, is_allowed, is_read_only, safe_git_env, web_rule,
};
use crate::tools::explore::ModelAccess;
use crate::workspace::checkpoints;
use crate::workspace::fs_guard::FsGuard;

const DEFAULT_COMMAND_TIMEOUT: u64 = 60;
const MAX_COMMAND_TIMEOUT: u64 = 600;
const MAX_LIST_ENTRIES: usize = 500;
const MAX_SEARCH_RESULTS: usize = 200;
const MAX_READ_LINES: usize = 2000;
const MAX_READ_FILES: usize = 10;
const MAX_OUTPUT_CHARS: usize = 20_000;
/// Lo que se guarda de la salida de un comando (lo demás sólo se ve en vivo).
const MAX_CAPTURE_BYTES: usize = 400_000;
const MAX_SEARCH_FILE_BYTES: u64 = 2 * 1024 * 1024;
const MAX_INSTRUCTIONS_CHARS: usize = 16_000;
const MAX_FETCH_BYTES: usize = 2 * 1024 * 1024;
const MAX_DIAGNOSTICS: usize = 100;

/// Archivos de instrucciones del proyecto, por orden de preferencia.
pub const INSTRUCTION_FILES: [&str; 4] = [
    "AGENTS.md",
    "NEXO.md",
    "CLAUDE.md",
    ".github/copilot-instructions.md",
];

pub fn tool_specs() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            name: "list_files",
            description: "Lista archivos y carpetas visibles del proyecto (recursivo, respeta .gitignore). Las carpetas terminan en '/'. Con `pattern` filtra por glob, p. ej. '**/*.rs'.",
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Carpeta relativa a la raíz ('.' para la raíz)." },
                    "pattern": { "type": "string", "description": "Glob opcional relativo a la raíz, p. ej. 'src/**/*.ts'." }
                },
                "required": ["path"]
            }),
        },
        ToolSpec {
            name: "search_files",
            description: "Busca en el contenido de los archivos del proyecto. Devuelve 'ruta:línea: texto'. Por defecto busca texto literal sin distinguir mayúsculas; con `regex` usa expresiones regulares.",
            parameters: json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string" },
                    "glob": { "type": "string", "description": "Filtro opcional, p. ej. '*.rs' o 'src/**/*.ts'." },
                    "regex": { "type": "boolean", "description": "Interpretar `query` como expresión regular." },
                    "case_sensitive": { "type": "boolean" }
                },
                "required": ["query"]
            }),
        },
        ToolSpec {
            name: "find_symbol",
            description: "Encuentra dónde se define un símbolo (función, struct, clase, tipo, constante…) sin leer archivos enteros. Devuelve 'ruta:línea: definición'.",
            parameters: json!({
                "type": "object",
                "properties": {
                    "name": { "type": "string", "description": "Nombre exacto del símbolo, p. ej. 'render_tree'." },
                    "glob": { "type": "string", "description": "Filtro opcional de archivos, p. ej. 'src/**/*.rs'." }
                },
                "required": ["name"]
            }),
        },
        ToolSpec {
            name: "read_file",
            description: "Lee archivos con números de línea. Usa `paths` para leer varios a la vez (hasta 10) en lugar de llamar varias veces; `start_line`/`end_line` sólo aplican a `path`.",
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "paths": { "type": "array", "items": { "type": "string" } },
                    "start_line": { "type": "number" },
                    "end_line": { "type": "number" }
                }
            }),
        },
        ToolSpec {
            name: "edit_file",
            description: "Cambia un fragmento de un archivo existente: sustituye `old_string` (texto exacto, con su indentación) por `new_string`. `old_string` debe aparecer una sola vez, salvo con `replace_all`. Es la forma preferida de modificar archivos: lee antes el archivo.",
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "old_string": { "type": "string" },
                    "new_string": { "type": "string" },
                    "replace_all": { "type": "boolean" },
                    "reason": { "type": "string" }
                },
                "required": ["path", "old_string", "new_string"]
            }),
        },
        ToolSpec {
            name: "write_file",
            description: "Crea un archivo o reemplaza su contenido completo. Para cambios parciales usa edit_file.",
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "new_content": { "type": "string", "description": "Contenido completo del archivo." },
                    "reason": { "type": "string" }
                },
                "required": ["path", "new_content"]
            }),
        },
        ToolSpec {
            name: "run_command",
            description: "Ejecuta un comando de shell en la raíz del proyecto (PowerShell en Windows, sh en macOS) y devuelve su salida. Úsalo para compilar, pasar tests o inspeccionar el entorno. Según el modo de permisos puede requerir aprobación. Para leer, listar o buscar usa read_file, list_files, search_files y find_symbol, que no la piden.",
            parameters: json!({
                "type": "object",
                "properties": {
                    "command": { "type": "string" },
                    "timeout_secs": { "type": "number", "description": "Límite en segundos (60 por defecto, máximo 600)." }
                },
                "required": ["command"]
            }),
        },
        ToolSpec {
            name: "diagnostics",
            description: "Compila o comprueba los tipos del proyecto (cargo check, tsc --noEmit o go vet según el proyecto) y devuelve los errores y avisos ya resumidos como 'ruta:línea:columna mensaje'. Úsalo tras editar para verificar.",
            parameters: json!({ "type": "object", "properties": {} }),
        },
        ToolSpec {
            name: "web_fetch",
            description: "Descarga una página web (http/https) y devuelve su texto, p. ej. documentación de una librería. Sólo lectura.",
            parameters: json!({
                "type": "object",
                "properties": {
                    "url": { "type": "string" }
                },
                "required": ["url"]
            }),
        },
        ToolSpec {
            name: "explore",
            description: "Lanza un subagente de sólo lectura con su propio contexto para investigar algo amplio del proyecto (p. ej. 'cómo fluye la autenticación' o 'dónde se usa X') y devuelve un informe breve con rutas y líneas. Úsalo en repos grandes para no llenar tu contexto con muchas lecturas.",
            parameters: json!({
                "type": "object",
                "properties": {
                    "task": { "type": "string", "description": "Qué debe averiguar el subagente, con todo el contexto que necesite." }
                },
                "required": ["task"]
            }),
        },
        ToolSpec {
            name: "present_plan",
            description: "Modo plan: presenta al usuario el plan de cambios (Markdown: qué archivos y qué harás en cada uno). Si lo aprueba, podrás editar y ejecutar comandos; si no, pregunta qué cambiar.",
            parameters: json!({
                "type": "object",
                "properties": {
                    "plan": { "type": "string" }
                },
                "required": ["plan"]
            }),
        },
        ToolSpec {
            name: "update_todos",
            description: "Mantiene la lista de tareas de la petición actual, visible para el usuario. Úsala en tareas de varios pasos: crea la lista al empezar y actualízala al avanzar, con una sola tarea 'in_progress' a la vez. Envía siempre la lista completa.",
            parameters: json!({
                "type": "object",
                "properties": {
                    "todos": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "content": { "type": "string" },
                                "status": { "type": "string", "enum": ["pending", "in_progress", "completed"] }
                            },
                            "required": ["content", "status"]
                        }
                    }
                },
                "required": ["todos"]
            }),
        },
    ]
}

/// Lista de tareas de una llamada a `update_todos`.
pub fn parse_todos(arguments: &Value) -> Vec<PlanItem> {
    arguments
        .get("todos")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|item| {
            let content = item.get("content").and_then(Value::as_str)?.trim();
            (!content.is_empty()).then(|| PlanItem {
                content: content.to_string(),
                status: PlanStatus::parse(item.get("status").and_then(Value::as_str).unwrap_or("")),
            })
        })
        .collect()
}

/// Instrucciones del proyecto: el primer archivo de `INSTRUCTION_FILES` que exista.
pub fn load_instructions(root: &Path) -> Option<(String, String)> {
    INSTRUCTION_FILES.iter().find_map(|name| {
        let text = std::fs::read_to_string(root.join(name)).ok()?;
        let text = text.trim();
        if text.is_empty() {
            return None;
        }
        let mut text: String = text.chars().take(MAX_INSTRUCTIONS_CHARS).collect();
        if text.len() < text.trim().len() {
            text.push_str("\n[… truncado …]");
        }
        Some((name.to_string(), text))
    })
}

fn allow_key(root: &Path) -> String {
    format!("code.allow:{}", root.to_string_lossy())
}

/// Reglas «Permitir siempre» guardadas para un proyecto.
pub fn allow_rules(db: &crate::db::Db, root: &Path) -> Vec<String> {
    db.setting(&allow_key(root))
        .and_then(|json| serde_json::from_str(&json).ok())
        .unwrap_or_default()
}

pub fn save_allow_rules(db: &crate::db::Db, root: &Path, rules: &[String]) {
    if let Ok(json) = serde_json::to_string(rules) {
        let _ = db.set_setting(&allow_key(root), &json);
    }
}

/// Opciones con las que se crea el ejecutor de un turno.
pub struct CodeOptions {
    pub permissions: PermissionMode,
    /// Reglas «Permitir siempre» del proyecto (p. ej. «cargo run»).
    pub allow_rules: Vec<String>,
    /// Modelo para el subagente (`None` = sin subagente).
    pub access: Option<ModelAccess>,
}

/// Ejecutor de herramientas del Modo Código, limitado a una carpeta. Se crea
/// uno por mensaje del usuario: su `turn` agrupa los checkpoints del turno.
pub struct CodeToolExecutor {
    guard: Arc<FsGuard>,
    mode: Arc<Mutex<PermissionMode>>,
    turn: String,
    instructions: Option<(String, String)>,
    allow: Arc<Mutex<Vec<String>>>,
    access: Option<ModelAccess>,
}

impl CodeToolExecutor {
    pub fn new(root: &Path, options: CodeOptions) -> Result<Arc<dyn ToolExecutor>, String> {
        let guard = FsGuard::new(root)?;
        let instructions = load_instructions(guard.root());
        Ok(Arc::new(Self {
            guard: Arc::new(guard),
            mode: Arc::new(Mutex::new(options.permissions)),
            turn: uuid::Uuid::new_v4().to_string(),
            instructions,
            allow: Arc::new(Mutex::new(options.allow_rules)),
            access: options.access,
        }))
    }

    fn mode(&self) -> PermissionMode {
        *self.mode.lock().unwrap()
    }

    fn has_subagent(&self) -> bool {
        self.access
            .as_ref()
            .is_some_and(|a| !a.provider.uses_account())
    }
}

/// Qué se le dice al modelo sobre el modo de permisos.
fn permissions_note(mode: PermissionMode) -> &'static str {
    match mode {
        PermissionMode::Ask => {
            "Cada cambio de archivos y cada comando necesitan la aprobación del usuario en Nexo; \
             el usuario verá un diff y decidirá si aplicarlo (puede aceptar sólo algunos bloques)."
        }
        PermissionMode::Auto => {
            "Los cambios de archivos dentro del proyecto se aplican directamente. Por \
             run_command sólo se ejecutan sin preguntar consultas simples de git (status, \
             diff, log, sin rutas); compilar, pasar tests, descargar páginas y el resto \
             necesitan la aprobación del usuario."
        }
        PermissionMode::Full => {
            "Los cambios de archivos y los comandos se aplican directamente, sin pedir \
             aprobación. Actúa con cuidado: no borres ni sobrescribas nada que no se te haya pedido."
        }
        PermissionMode::Plan => {
            "Estás en MODO PLAN: todavía no puedes modificar archivos ni ejecutar comandos que \
             cambien algo. Investiga con las herramientas de lectura y, cuando entiendas la tarea, \
             llama a present_plan con un plan concreto (archivos y cambios). Si el usuario lo \
             aprueba, sigue el plan: entonces ya podrás editar y ejecutar comandos."
        }
    }
}

fn arg_str<'a>(call: &'a ToolCall, name: &str) -> Option<&'a str> {
    call.arguments.get(name).and_then(Value::as_str)
}

fn arg_usize(call: &ToolCall, name: &str) -> Option<usize> {
    call.arguments
        .get(name)
        .and_then(|v| v.as_u64().or_else(|| v.as_f64().map(|f| f as u64)))
        .map(|v| v as usize)
}

fn truncate(text: String, max: usize) -> String {
    if text.chars().count() <= max {
        return text;
    }
    let mut out: String = text.chars().take(max).collect();
    out.push_str("\n[… salida truncada …]");
    out
}

/// Contexto de una llamada a herramienta.
struct Ctx<'a> {
    guard: &'a FsGuard,
    call: &'a ToolCall,
    mode: &'a Arc<Mutex<PermissionMode>>,
    turn: &'a str,
    allow: &'a Arc<Mutex<Vec<String>>>,
    events: &'a async_channel::Sender<AgentEvent>,
}

impl Ctx<'_> {
    fn mode(&self) -> PermissionMode {
        *self.mode.lock().unwrap()
    }
}

impl ToolExecutor for CodeToolExecutor {
    fn system_prompt(&self) -> String {
        let mode = self.mode();
        let mut prompt = format!(
            "Eres un asistente de programación que trabaja en la carpeta local '{}'. Responde en el idioma del usuario.\n\
             \n\
             Forma de trabajar:\n\
             - Entiende antes de cambiar: list_files (con `pattern` para filtrar), search_files, find_symbol y read_file. \
             Lee varios archivos de una vez con `paths` y pide en la misma respuesta las herramientas que no dependan entre sí.\n\
             - En tareas de varios pasos, crea una lista con update_todos al empezar y actualízala al completar cada paso.\n\
             - Para modificar archivos usa edit_file con el texto exacto que quieres sustituir; write_file sólo para archivos nuevos o reescrituras completas.\n\
             - Comprueba el resultado: usa diagnostics para ver errores de compilación o tipos, run_command para tests, y corrige lo que falle.\n\
             - Si necesitas documentación externa, usa web_fetch.\n\
             - Haz sólo lo que se pide; si algo es ambiguo, pregunta antes de hacer cambios grandes.\n\
             - Al terminar, resume en pocas líneas qué cambiaste y cómo lo comprobaste.\n\
             - El usuario puede citar archivos como @ruta/al/archivo: léelos con read_file.\n",
            self.guard.root().display(),
        );
        if self.has_subagent() {
            prompt.push_str(
                "- Para investigaciones amplias en proyectos grandes, delega en explore: \
                 devuelve un informe sin llenar tu contexto.\n",
            );
        }
        prompt.push_str(&format!(
            "\n{} Todas las rutas son relativas a la raíz del proyecto.",
            permissions_note(mode)
        ));
        if let Some((name, text)) = &self.instructions {
            prompt.push_str(&format!(
                "\n\nInstrucciones del proyecto ({name}); síguelas:\n{text}"
            ));
        }
        prompt
    }

    fn tools(&self) -> Vec<ToolSpec> {
        let plan = self.mode() == PermissionMode::Plan;
        let subagent = self.has_subagent();
        tool_specs()
            .into_iter()
            .filter(|t| match t.name {
                "present_plan" => plan,
                "explore" => subagent,
                _ => true,
            })
            .collect()
    }

    fn codex_settings(&self) -> crate::providers::codex::CodexTurnSettings {
        let mode = self.mode();
        let mut instructions = format!(
            "Responde en el idioma del usuario. En tareas de varios pasos, mantén un plan \
             actualizado. {}",
            if mode == PermissionMode::Plan {
                "Estás en modo plan: no modifiques archivos. Investiga y responde con un plan \
                 concreto para que el usuario lo apruebe; lo ejecutarás cuando cambie de modo."
            } else {
                permissions_note(mode)
            }
        );
        // Codex ya lee AGENTS.md por su cuenta; los demás archivos se le pasan.
        if let Some((name, text)) = self.instructions.as_ref().filter(|(n, _)| n != "AGENTS.md") {
            instructions.push_str(&format!("\n\nInstrucciones del proyecto ({name}):\n{text}"));
        }
        crate::providers::codex::CodexTurnSettings {
            cwd: self.guard.root().to_path_buf(),
            permissions: Some(mode),
            instructions: Some(instructions),
        }
    }

    fn execute(
        &self,
        call: ToolCall,
        _assistant_message_id: String,
        events: async_channel::Sender<AgentEvent>,
    ) -> BoxFuture<'static, String> {
        let guard = self.guard.clone();
        let mode = self.mode.clone();
        let turn = self.turn.clone();
        let allow = self.allow.clone();
        let access = self.access.clone();
        Box::pin(async move {
            let ctx = Ctx {
                guard: &guard,
                call: &call,
                mode: &mode,
                turn: &turn,
                allow: &allow,
                events: &events,
            };
            let result = match call.name.as_str() {
                "list_files" | "search_files" | "read_file" | "find_symbol" => {
                    run_read_only(&guard, &call)
                }
                "edit_file" => edit_file(&ctx).await,
                // `propose_edit` es el nombre antiguo de write_file (conversaciones previas).
                "write_file" | "propose_edit" => write_file(&ctx).await,
                "run_command" => run_command(&ctx).await,
                "diagnostics" => diagnostics(&ctx).await,
                "web_fetch" => web_fetch(&ctx).await,
                "present_plan" => present_plan(&ctx).await,
                "explore" => match access {
                    Some(access) => {
                        let task = arg_str(&call, "task").unwrap_or("").trim().to_string();
                        if task.is_empty() {
                            Err("Falta `task`".into())
                        } else {
                            crate::tools::explore::explore(access, guard.clone(), task, events.clone())
                                .await
                        }
                    }
                    None => Err("El subagente no está disponible con este modelo".into()),
                },
                "update_todos" => update_todos(&call, &events).await,
                other => Err(format!("Herramienta desconocida: {other}")),
            };
            result.unwrap_or_else(|e| format!("Error: {e}"))
        })
    }
}

/// Herramientas de sólo lectura (también las usa el subagente).
pub(crate) fn run_read_only(guard: &FsGuard, call: &ToolCall) -> Result<String, String> {
    match call.name.as_str() {
        "list_files" => list_files(guard, call),
        "search_files" => search_files(guard, call),
        "read_file" => read_file(guard, call),
        "find_symbol" => find_symbol(guard, call),
        other => Err(format!("Herramienta no disponible: {other}")),
    }
}

/// Glob relativo a la raíz del proyecto.
fn build_glob(guard: &FsGuard, pattern: &str) -> Result<ignore::overrides::Override, String> {
    let mut builder = ignore::overrides::OverrideBuilder::new(guard.root());
    builder.add(pattern).map_err(|e| e.to_string())?;
    builder.build().map_err(|e| e.to_string())
}

fn optional_glob(
    guard: &FsGuard,
    pattern: Option<&str>,
) -> Result<Option<ignore::overrides::Override>, String> {
    match pattern.filter(|p| !p.trim().is_empty()) {
        Some(pattern) => Ok(Some(build_glob(guard, pattern)?)),
        None => Ok(None),
    }
}

fn list_files(guard: &FsGuard, call: &ToolCall) -> Result<String, String> {
    let start = guard.resolve_existing(arg_str(call, "path").unwrap_or("."))?;
    if !start.is_dir() {
        return Err(format!("{} no es una carpeta", guard.relative(&start)));
    }
    let glob = optional_glob(guard, arg_str(call, "pattern"))?;
    let limit = if glob.is_some() {
        usize::MAX
    } else {
        MAX_LIST_ENTRIES
    };
    let mut lines: Vec<String> = guard
        .walk(&start, limit)
        .iter()
        .filter(|e| {
            glob.as_ref()
                .is_none_or(|g| !e.is_dir && g.matched(&e.absolute, false).is_whitelist())
        })
        .take(MAX_LIST_ENTRIES)
        .map(|e| {
            if e.is_dir {
                format!("{}/", e.relative)
            } else {
                e.relative.clone()
            }
        })
        .collect();
    if lines.is_empty() {
        return Ok(if glob.is_some() {
            "Ningún archivo coincide".into()
        } else {
            "(carpeta vacía)".into()
        });
    }
    if lines.len() >= MAX_LIST_ENTRIES {
        lines.push(format!("[… limitado a {MAX_LIST_ENTRIES} entradas …]"));
    }
    Ok(lines.join("\n"))
}

/// Líneas que cumplen `matcher` en los archivos del proyecto ('ruta:línea: texto').
fn grep(
    guard: &FsGuard,
    matcher: &regex::Regex,
    glob: Option<&ignore::overrides::Override>,
) -> Vec<String> {
    let mut results = Vec::new();
    'files: for entry in guard.walk(guard.root(), usize::MAX) {
        if entry.is_dir {
            continue;
        }
        if let Some(glob) = glob
            && !glob.matched(&entry.absolute, false).is_whitelist()
        {
            continue;
        }
        if std::fs::metadata(&entry.absolute).map_or(true, |m| m.len() > MAX_SEARCH_FILE_BYTES) {
            continue;
        }
        let Ok(bytes) = std::fs::read(&entry.absolute) else {
            continue;
        };
        let text = String::from_utf8_lossy(&bytes);
        for (number, line) in text.lines().enumerate() {
            if matcher.is_match(line) {
                let snippet: String = line.trim().chars().take(200).collect();
                results.push(format!("{}:{}: {snippet}", entry.relative, number + 1));
                if results.len() >= MAX_SEARCH_RESULTS {
                    results.push(format!("[… limitado a {MAX_SEARCH_RESULTS} resultados …]"));
                    break 'files;
                }
            }
        }
    }
    results
}

fn search_files(guard: &FsGuard, call: &ToolCall) -> Result<String, String> {
    let query = arg_str(call, "query")
        .filter(|q| !q.is_empty())
        .ok_or("Falta `query`")?;
    let is_regex = call.arguments.get("regex").and_then(Value::as_bool) == Some(true);
    let case_sensitive =
        call.arguments.get("case_sensitive").and_then(Value::as_bool) == Some(true);
    let pattern = if is_regex {
        query.to_string()
    } else {
        regex::escape(query)
    };
    let matcher = regex::RegexBuilder::new(&pattern)
        .case_insensitive(!case_sensitive)
        .build()
        .map_err(|e| format!("Expresión regular no válida: {e}"))?;
    let glob = optional_glob(guard, arg_str(call, "glob"))?;
    let results = grep(guard, &matcher, glob.as_ref());
    if results.is_empty() {
        Ok("Sin coincidencias".into())
    } else {
        Ok(results.join("\n"))
    }
}

/// Expresión que reconoce la definición de `name` en los lenguajes habituales.
pub fn symbol_regex(name: &str) -> Result<regex::Regex, String> {
    let name = regex::escape(name.trim());
    let keywords = "fn|struct|enum|trait|impl|mod|type|const|static|union|macro_rules!|\
                    class|def|function|interface|func|var|let|val|object|record|namespace|module";
    regex::Regex::new(&format!(
        r"(?:^|[\s(])(?:{keywords})\s+(?:<[^>]*>\s*)?(?:\w+\s+for\s+)?{name}\b|\b{name}\s*[:=]\s*(?:async\s*)?(?:function\b|\([^)]*\)\s*=>)|^\s*#define\s+{name}\b"
    ))
    .map_err(|e| e.to_string())
}

fn find_symbol(guard: &FsGuard, call: &ToolCall) -> Result<String, String> {
    let name = arg_str(call, "name")
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .ok_or("Falta `name`")?;
    let matcher = symbol_regex(name)?;
    let glob = optional_glob(guard, arg_str(call, "glob"))?;
    let results = grep(guard, &matcher, glob.as_ref());
    if results.is_empty() {
        Ok(format!(
            "No se encontró la definición de {name}. Prueba search_files para ver dónde se usa."
        ))
    } else {
        Ok(results.join("\n"))
    }
}

/// Líneas numeradas de un archivo, de `start` a `end` (1-based, inclusive).
fn numbered(text: &str, start: usize, end: Option<usize>) -> Result<String, String> {
    let lines: Vec<&str> = text.lines().collect();
    let total = lines.len();
    if total == 0 {
        return Ok("(archivo vacío)".into());
    }
    let start = start.max(1);
    if start > total {
        return Err(format!("El archivo sólo tiene {total} líneas"));
    }
    let end = end
        .unwrap_or(total)
        .min(total)
        .min(start + MAX_READ_LINES - 1);
    let mut out: Vec<String> = (start..=end)
        .map(|n| format!("{n:>5} | {}", lines[n - 1]))
        .collect();
    if end < total || start > 1 {
        out.push(format!("[… líneas {start}-{end} de {total} …]"));
    }
    Ok(out.join("\n"))
}

fn read_file(guard: &FsGuard, call: &ToolCall) -> Result<String, String> {
    let paths: Vec<&str> = call
        .arguments
        .get("paths")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    if !paths.is_empty() {
        if paths.len() > MAX_READ_FILES {
            return Err(format!("Como mucho {MAX_READ_FILES} archivos por llamada"));
        }
        let sections: Vec<String> = paths
            .iter()
            .map(|path| {
                let body = guard
                    .read_text(path)
                    .and_then(|(_, text)| numbered(&text, 1, None))
                    .unwrap_or_else(|e| format!("Error: {e}"));
                format!("=== {path} ===\n{body}")
            })
            .collect();
        return Ok(sections.join("\n\n"));
    }
    let requested = arg_str(call, "path").ok_or("Falta `path` o `paths`")?;
    let (_, text) = guard.read_text(requested)?;
    numbered(
        &text,
        arg_usize(call, "start_line").unwrap_or(1),
        arg_usize(call, "end_line"),
    )
}

/// Calcula un diff por líneas con 3 líneas de contexto por bloque.
pub fn compute_diff(old: &str, new: &str) -> Vec<DiffLine> {
    let diff = TextDiff::from_lines(old, new);
    let mut lines = Vec::new();
    for (index, group) in diff.grouped_ops(3).iter().enumerate() {
        if index > 0 {
            lines.push(DiffLine::separator("⋯"));
        }
        for op in group {
            for change in diff.iter_changes(op) {
                lines.push(DiffLine {
                    tag: change.tag(),
                    text: change.value().trim_end_matches(['\n', '\r']).to_string(),
                    old_line: change.old_index().map(|i| i + 1),
                    new_line: change.new_index().map(|i| i + 1),
                });
            }
        }
    }
    lines
}

/// Número de bloques de un diff (los mismos que separa `compute_diff`).
pub fn hunk_count(lines: &[DiffLine]) -> usize {
    if lines.is_empty() {
        return 0;
    }
    1 + lines.iter().filter(|l| l.is_separator() && l.text == "⋯").count()
}

/// Aplica sólo los bloques aceptados (en el orden de `compute_diff`); el resto
/// del archivo queda como estaba.
pub fn apply_hunks(old: &str, new: &str, accepted: &[bool]) -> String {
    let diff = TextDiff::from_lines(old, new);
    let groups = diff.grouped_ops(3);
    let mut out = String::with_capacity(new.len().max(old.len()));
    for op in diff.ops() {
        let (tag, old_range, new_range) = op.as_tag_tuple();
        let take_new = tag != DiffTag::Equal && {
            let group = groups.iter().position(|g| {
                g.iter().any(|o| {
                    let (t, o_r, n_r) = o.as_tag_tuple();
                    t == tag && o_r == old_range && n_r == new_range
                })
            });
            group.is_some_and(|g| accepted.get(g).copied().unwrap_or(false))
        };
        if take_new {
            for index in new_range {
                out.push_str(diff.new_slice(index).unwrap_or(""));
            }
        } else {
            for index in old_range {
                out.push_str(diff.old_slice(index).unwrap_or(""));
            }
        }
    }
    out
}

/// Envía la solicitud a la UI y espera la respuesta (rechazada si se cierra).
/// `always`: la regla que ofrece el botón «Permitir siempre».
async fn ask(
    events: &async_channel::Sender<AgentEvent>,
    kind: ApprovalKind,
    partial: bool,
    always: Option<String>,
) -> (bool, ApprovalRequest) {
    let (request, response) = ApprovalRequest::new(kind);
    let mut request = request.offering_always(always);
    if partial {
        request = request.with_partial();
    }
    if events.send(AgentEvent::Approval(request.clone())).await.is_err() {
        return (false, request);
    }
    (response.await.unwrap_or(false), request)
}

/// Mensaje para las herramientas que cambian algo mientras se está en modo plan.
fn plan_blocked(ctx: &Ctx<'_>) -> Option<String> {
    (ctx.mode() == PermissionMode::Plan).then(|| {
        "Estás en modo plan: todavía no puedes modificar nada. Termina de investigar y \
         llama a present_plan; cuando el usuario lo apruebe podrás hacer este cambio."
            .to_string()
    })
}

/// Escribe `new_content` en `path` mostrando el diff y pidiendo permiso según el
/// modo. Deja un checkpoint para poder revertir el cambio.
async fn apply_write(
    ctx: &Ctx<'_>,
    path: &Path,
    old_content: Option<&str>,
    new_content: &str,
) -> Result<String, String> {
    if let Some(blocked) = plan_blocked(ctx) {
        return Ok(blocked);
    }
    let relative = ctx.guard.relative(path);
    let old = old_content.unwrap_or("");
    if old_content.is_some() && old == new_content {
        return Ok(format!("Sin cambios en {relative}"));
    }
    let reason = arg_str(ctx.call, "reason").unwrap_or("").to_string();
    let diff = compute_diff(old, new_content);
    let asked = ctx.mode() == PermissionMode::Ask;
    let mut applied_diff = None;
    let mut final_content = new_content.to_string();
    let mut partial_note = String::new();
    if asked {
        let hunks = hunk_count(&diff);
        let (approved, request) = ask(
            ctx.events,
            ApprovalKind::Edit {
                path: relative.clone(),
                reason,
                diff,
                call_id: Some(ctx.call.id.clone()),
            },
            hunks > 1,
            None,
        )
        .await;
        if !approved {
            return Ok(format!(
                "El usuario rechazó la edición de {relative}. No se escribió nada."
            ));
        }
        if let Some(accepted) = request.accepted_hunks().filter(|a| a.iter().any(|x| !x)) {
            final_content = apply_hunks(old, new_content, &accepted);
            let kept = accepted.iter().filter(|a| **a).count();
            partial_note = format!(
                " El usuario aceptó sólo {kept} de {} bloques; el resto no se aplicó: vuelve a leer el archivo antes de seguir editándolo.",
                accepted.len()
            );
            // La tarjeta muestra lo que de verdad se escribió.
            applied_diff = Some(compute_diff(old, &final_content));
        }
    } else {
        applied_diff = Some(diff);
    }
    // Mientras se decidía, el usuario pudo guardar el archivo en su editor.
    if !still_has(path, old_content) {
        return Err(format!(
            "{relative} cambió mientras se preparaba la edición. No se escribió nada para no \
             pisar esos cambios: vuelve a leerlo y repite la edición."
        ));
    }
    checkpoints::record(
        &ctx.call.id,
        ctx.turn,
        ctx.guard.root(),
        path,
        &relative,
        old_content,
        &final_content,
    )
    .map_err(|e| {
        format!("No se pudo guardar el punto de restauración, así que no se escribió {relative}: {e}")
    })?;
    let written = match path.parent() {
        Some(parent) => std::fs::create_dir_all(parent),
        None => Ok(()),
    }
    .and_then(|_| std::fs::write(path, &final_content));
    if let Err(e) = written {
        // Si el archivo quedó a medias, se conserva la copia anterior.
        if still_has(path, old_content) {
            checkpoints::discard(&ctx.call.id);
        }
        return Err(format!("No se pudo escribir {relative}: {e}"));
    }
    if let Some(diff) = applied_diff {
        let _ = ctx
            .events
            .send(AgentEvent::EditApplied {
                call_id: ctx.call.id.clone(),
                diff,
            })
            .await;
    }
    let (added, removed) = {
        let diff = TextDiff::from_lines(old, final_content.as_str());
        let mut counts = (0, 0);
        for change in diff.iter_all_changes() {
            match change.tag() {
                ChangeTag::Insert => counts.0 += 1,
                ChangeTag::Delete => counts.1 += 1,
                ChangeTag::Equal => {}
            }
        }
        counts
    };
    Ok(format!(
        "{}Cambios aplicados en {relative} (+{added} -{removed}).{partial_note}",
        if asked { "El usuario aprobó la edición. " } else { "" }
    ))
}

/// ¿Sigue el archivo exactamente como se leyó? (`None` = no existía).
fn still_has(path: &Path, expected: Option<&str>) -> bool {
    match std::fs::read(path) {
        Ok(bytes) => expected.is_some_and(|text| text.as_bytes() == bytes),
        Err(e) => e.kind() == std::io::ErrorKind::NotFound && expected.is_none(),
    }
}

async fn write_file(ctx: &Ctx<'_>) -> Result<String, String> {
    let requested = arg_str(ctx.call, "path").ok_or("Falta `path`")?;
    let new_content = arg_str(ctx.call, "new_content").ok_or("Falta `new_content`")?;
    let path = ctx.guard.resolve_for_write(requested)?;
    let old_content = if path.exists() {
        Some(ctx.guard.read_text_for_edit(requested)?.1)
    } else {
        None
    };
    apply_write(ctx, &path, old_content.as_deref(), new_content).await
}

/// Sustituye `old` por `new` en `content`; acepta que el modelo escriba `\n`
/// en archivos con finales de línea `\r\n`.
pub fn replace_exact(
    content: &str,
    old: &str,
    new: &str,
    replace_all: bool,
) -> Result<String, String> {
    if old.is_empty() {
        return Err("`old_string` está vacío; para archivos nuevos usa write_file".into());
    }
    let (old, new) = if !content.contains(old) && content.contains("\r\n") && old.contains('\n') {
        (old.replace("\r\n", "\n").replace('\n', "\r\n"), new.replace("\r\n", "\n").replace('\n', "\r\n"))
    } else {
        (old.to_string(), new.to_string())
    };
    match content.matches(old.as_str()).count() {
        0 => Err("No se encontró `old_string` en el archivo. Vuelve a leerlo y copia el texto exacto, con su indentación.".into()),
        1 => Ok(content.replacen(old.as_str(), &new, 1)),
        _ if replace_all => Ok(content.replace(old.as_str(), &new)),
        n => Err(format!(
            "`old_string` aparece {n} veces. Añade líneas de contexto para que sea único o usa `replace_all`."
        )),
    }
}

async fn edit_file(ctx: &Ctx<'_>) -> Result<String, String> {
    let requested = arg_str(ctx.call, "path").ok_or("Falta `path`")?;
    let old = arg_str(ctx.call, "old_string").ok_or("Falta `old_string`")?;
    let new = arg_str(ctx.call, "new_string").ok_or("Falta `new_string`")?;
    let replace_all = ctx.call.arguments.get("replace_all").and_then(Value::as_bool) == Some(true);
    let (path, content) = ctx.guard.read_text_for_edit(requested)?;
    let updated = replace_exact(&content, old, new, replace_all)?;
    apply_write(ctx, &path, Some(&content), &updated).await
}

async fn update_todos(
    call: &ToolCall,
    events: &async_channel::Sender<AgentEvent>,
) -> Result<String, String> {
    let items = parse_todos(&call.arguments);
    if items.is_empty() {
        return Err("La lista `todos` está vacía".into());
    }
    let done = items
        .iter()
        .filter(|i| i.status == PlanStatus::Completed)
        .count();
    let total = items.len();
    let _ = events.send(AgentEvent::Plan(items)).await;
    Ok(format!("Lista actualizada: {done} de {total} completadas."))
}

async fn present_plan(ctx: &Ctx<'_>) -> Result<String, String> {
    let plan = arg_str(ctx.call, "plan")
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .ok_or("Falta `plan`")?
        .to_string();
    if ctx.mode() != PermissionMode::Plan {
        return Ok("No estás en modo plan: puedes seguir con la tarea directamente.".into());
    }
    let (approved, _) = ask(
        ctx.events,
        ApprovalKind::Plan {
            plan,
            call_id: Some(ctx.call.id.clone()),
        },
        false,
        None,
    )
    .await;
    if !approved {
        return Ok(
            "El usuario rechazó el plan. No hagas cambios: pregúntale qué quiere distinto.".into(),
        );
    }
    *ctx.mode.lock().unwrap() = PermissionMode::Auto;
    let _ = ctx
        .events
        .send(AgentEvent::PermissionChanged(PermissionMode::Auto))
        .await;
    Ok("El usuario aprobó el plan. Ya estás en modo Supervisado: puedes editar archivos; \
        para compilar o pasar tests Nexo pedirá permiso. Sigue el plan y mantén la lista de \
        tareas al día."
        .into())
}

// ------------------------------------------------------------------ comandos

/// Comandos en marcha: id de llamada → señal para detenerlos desde la UI.
static RUNNING: LazyLock<Mutex<HashMap<String, tokio::sync::oneshot::Sender<()>>>> =
    LazyLock::new(Default::default);

/// Detiene un comando en marcha (botón «Detener» de la terminal).
pub fn stop_command(id: &str) -> bool {
    RUNNING
        .lock()
        .unwrap()
        .remove(id)
        .is_some_and(|tx| tx.send(()).is_ok())
}

/// Termina un proceso y todos sus hijos (cargo, node… lanzados desde la shell).
fn kill_tree(pid: u32) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let _ = std::process::Command::new("taskkill")
            .args(["/T", "/F", "/PID", &pid.to_string()])
            .creation_flags(0x0800_0000)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    #[cfg(not(windows))]
    {
        let _ = std::process::Command::new("kill")
            .arg(pid.to_string())
            .status();
    }
}

/// Si el turno se detiene a mitad, el futuro se suelta: el guardián mata el
/// árbol de procesos y quita el comando del registro.
struct ProcessGuard {
    id: String,
    pid: Option<u32>,
    finished: bool,
}

impl Drop for ProcessGuard {
    fn drop(&mut self) {
        RUNNING.lock().unwrap().remove(&self.id);
        if !self.finished
            && let Some(pid) = self.pid
        {
            kill_tree(pid);
        }
    }
}

/// Lee una salida línea a línea, la envía en vivo y la acumula.
async fn pump(
    reader: impl AsyncRead + Unpin,
    id: String,
    events: async_channel::Sender<AgentEvent>,
) -> String {
    let mut reader = BufReader::new(reader);
    let mut buffer = Vec::new();
    let mut all = String::new();
    loop {
        buffer.clear();
        match reader.read_until(b'\n', &mut buffer).await {
            Ok(0) | Err(_) => break,
            Ok(_) => {
                let text = String::from_utf8_lossy(&buffer).into_owned();
                if all.len() < MAX_CAPTURE_BYTES {
                    all.push_str(&text);
                }
                let _ = events
                    .send(AgentEvent::CommandChunk {
                        id: id.clone(),
                        text,
                    })
                    .await;
            }
        }
    }
    all
}

enum Outcome {
    Exited(Option<i32>),
    TimedOut,
    Stopped,
    Failed(String),
}

/// Pide permiso si hace falta y ejecuta el comando con salida en vivo.
async fn exec_command(ctx: &Ctx<'_>, command: &str, timeout: Duration) -> Result<String, String> {
    let allowed = is_allowed(&ctx.allow.lock().unwrap(), command);
    let read_only = is_read_only(command, ctx.guard.root());
    let mode = ctx.mode();
    let needs_approval = match mode {
        PermissionMode::Ask => !allowed,
        PermissionMode::Auto => !read_only && !allowed,
        PermissionMode::Full => false,
        // Las reglas guardadas no valen en modo plan: podrían cambiar cosas.
        PermissionMode::Plan => {
            if !read_only {
                return Ok(format!(
                    "Estás en modo plan: por run_command sólo puedes hacer consultas simples de git (status, diff, log); para leer y buscar usa read_file, list_files y search_files. No se ejecutó: {command}"
                ));
            }
            false
        }
    };
    if needs_approval {
        let (approved, request) = ask(
            ctx.events,
            ApprovalKind::Command {
                command: command.to_string(),
                call_id: Some(ctx.call.id.clone()),
            },
            false,
            command_rule(command),
        )
        .await;
        if !approved {
            return Ok(format!("El usuario rechazó ejecutar: {command}"));
        }
        if request.always()
            && let Some(rule) = request.always_rule.clone()
        {
            let mut allow = ctx.allow.lock().unwrap();
            if !allow.contains(&rule) {
                allow.push(rule);
            }
        }
    }

    let mut process = if cfg!(windows) {
        let mut p = tokio::process::Command::new("powershell");
        p.args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            &format!("[Console]::OutputEncoding=[System.Text.Encoding]::UTF8; {command}"),
        ]);
        p
    } else {
        let mut p = tokio::process::Command::new("sh");
        p.args(["-c", command]);
        p
    };
    process
        .current_dir(ctx.guard.root())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    process.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    // Lo que se ejecuta sin preguntar no puede lanzar programas del repositorio.
    if read_only && !needs_approval && mode != PermissionMode::Full {
        process.envs(safe_git_env());
    }

    let id = ctx.call.id.clone();
    let _ = ctx
        .events
        .send(AgentEvent::CommandStarted {
            id: id.clone(),
            command: command.to_string(),
        })
        .await;
    let mut child = match process.spawn() {
        Ok(child) => child,
        Err(e) => {
            let output = format!("No se pudo ejecutar: {e}");
            let _ = ctx
                .events
                .send(AgentEvent::CommandFinished {
                    id,
                    output: output.clone(),
                })
                .await;
            return Err(output);
        }
    };
    let (stop_tx, stop_rx) = tokio::sync::oneshot::channel();
    RUNNING.lock().unwrap().insert(id.clone(), stop_tx);
    let mut guard = ProcessGuard {
        id: id.clone(),
        pid: child.id(),
        finished: false,
    };
    let stdout = child.stdout.take().map(|s| {
        tokio::spawn(pump(s, id.clone(), ctx.events.clone()))
    });
    let stderr = child.stderr.take().map(|s| {
        tokio::spawn(pump(s, id.clone(), ctx.events.clone()))
    });

    let outcome = tokio::select! {
        status = child.wait() => match status {
            Ok(status) => Outcome::Exited(status.code()),
            Err(e) => Outcome::Failed(e.to_string()),
        },
        _ = tokio::time::sleep(timeout) => Outcome::TimedOut,
        _ = stop_rx => Outcome::Stopped,
    };
    if !matches!(outcome, Outcome::Exited(_))
        && let Some(pid) = guard.pid
    {
        kill_tree(pid);
        let _ = child.kill().await;
    }
    guard.finished = true;
    drop(guard);

    // Tras salir, se da un margen para vaciar las tuberías (un proceso hijo en
    // segundo plano podría mantenerlas abiertas).
    let collect = |handle: Option<tokio::task::JoinHandle<String>>| async move {
        match handle {
            Some(handle) => tokio::time::timeout(Duration::from_secs(3), handle)
                .await
                .ok()
                .and_then(Result::ok)
                .unwrap_or_default(),
            None => String::new(),
        }
    };
    let out = collect(stdout).await;
    let err = collect(stderr).await;
    let mut text = out;
    if !err.trim().is_empty() {
        text.push_str("\n[stderr]\n");
        text.push_str(&err);
    }
    let text = truncate(text, MAX_OUTPUT_CHARS);
    let output = match outcome {
        Outcome::Exited(code) => format!(
            "Código de salida: {}\n{text}",
            code.map_or("desconocido".to_string(), |c| c.to_string())
        ),
        Outcome::TimedOut => format!(
            "Tiempo agotado ({} s): el proceso fue terminado\n{text}",
            timeout.as_secs()
        ),
        Outcome::Stopped => format!("Detenido por el usuario: el proceso fue terminado\n{text}"),
        Outcome::Failed(e) => format!("Error al ejecutar: {e}\n{text}"),
    };
    let _ = ctx
        .events
        .send(AgentEvent::CommandFinished {
            id,
            output: output.clone(),
        })
        .await;
    Ok(output)
}

async fn run_command(ctx: &Ctx<'_>) -> Result<String, String> {
    let command = arg_str(ctx.call, "command")
        .filter(|c| !c.trim().is_empty())
        .ok_or("Falta `command`")?
        .to_string();
    let timeout = Duration::from_secs(
        arg_usize(ctx.call, "timeout_secs")
            .map_or(DEFAULT_COMMAND_TIMEOUT, |t| t as u64)
            .clamp(1, MAX_COMMAND_TIMEOUT),
    );
    exec_command(ctx, &command, timeout).await
}

// ------------------------------------------------------------------ diagnostics

/// Comando de comprobación según el tipo de proyecto.
pub fn diagnostics_command(root: &Path) -> Option<&'static str> {
    if root.join("Cargo.toml").exists() {
        Some("cargo check --message-format=short")
    } else if root.join("tsconfig.json").exists() {
        Some("npx tsc --noEmit --pretty false")
    } else if root.join("go.mod").exists() {
        Some("go vet ./...")
    } else {
        None
    }
}

#[derive(Debug, PartialEq)]
pub struct Diagnostic {
    pub path: String,
    pub line: usize,
    pub column: usize,
    pub error: bool,
    pub message: String,
}

/// Reconoce «ruta:línea:col: error: …» (rustc, go) y «ruta(línea,col): error …» (tsc).
pub fn parse_diagnostics(output: &str, any_is_error: bool) -> Vec<Diagnostic> {
    static PATTERN: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(
            r"^(?P<path>(?:[A-Za-z]:)?[^\s:()][^:()]*?)(?::(?P<l1>\d+):(?P<c1>\d+):|\((?P<l2>\d+),(?P<c2>\d+)\):)\s*(?P<msg>.+)$",
        )
        .unwrap()
    });
    let mut seen = std::collections::HashSet::new();
    output
        .lines()
        .filter_map(|line| {
            let caps = PATTERN.captures(line.trim_end())?;
            let message = caps["msg"].trim().to_string();
            let lower = message.to_lowercase();
            let error = lower.starts_with("error");
            let warning = lower.starts_with("warning");
            if !(error || warning || any_is_error) {
                return None;
            }
            let number = |a: &str, b: &str| {
                caps.name(a)
                    .or_else(|| caps.name(b))
                    .and_then(|m| m.as_str().parse().ok())
                    .unwrap_or(0)
            };
            let diagnostic = Diagnostic {
                path: caps["path"].replace('\\', "/"),
                line: number("l1", "l2"),
                column: number("c1", "c2"),
                error: error || (any_is_error && !warning),
                message,
            };
            seen.insert(line.to_string()).then_some(diagnostic)
        })
        .collect()
}

async fn diagnostics(ctx: &Ctx<'_>) -> Result<String, String> {
    let command = diagnostics_command(ctx.guard.root()).ok_or(
        "No reconozco el tipo de proyecto (busco Cargo.toml, tsconfig.json o go.mod). Usa run_command con el comando de compilación.",
    )?;
    let output = exec_command(ctx, command, Duration::from_secs(MAX_COMMAND_TIMEOUT)).await?;
    if !output.starts_with("Código de salida") {
        return Ok(output);
    }
    let code = output
        .lines()
        .next()
        .and_then(|l| l.rsplit(' ').next())
        .unwrap_or("?")
        .to_string();
    let found = parse_diagnostics(&output, command.starts_with("go "));
    let errors = found.iter().filter(|d| d.error).count();
    let warnings = found.len() - errors;
    if found.is_empty() {
        return Ok(if code == "0" {
            format!("`{command}`: sin errores ni avisos.")
        } else {
            let tail: Vec<&str> = output.lines().rev().take(40).collect();
            format!(
                "`{command}` terminó con código {code} pero no reconocí los errores. Final de la salida:\n{}",
                tail.into_iter().rev().collect::<Vec<_>>().join("\n")
            )
        });
    }
    let mut lines = vec![format!(
        "`{command}` (código {code}): {errors} errores, {warnings} avisos"
    )];
    lines.extend(found.iter().take(MAX_DIAGNOSTICS).map(|d| {
        format!(
            "{} {}:{}:{} {}",
            if d.error { "error" } else { "aviso" },
            d.path,
            d.line,
            d.column,
            d.message
        )
    }));
    if found.len() > MAX_DIAGNOSTICS {
        lines.push(format!("[… {} más …]", found.len() - MAX_DIAGNOSTICS));
    }
    Ok(lines.join("\n"))
}

// ------------------------------------------------------------------ web_fetch

/// Texto legible de una página HTML.
pub fn html_to_text(html: &str) -> String {
    static DROP: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"(?is)<(script|style|noscript|svg|head)\b.*?</(script|style|noscript|svg|head)>|<!--.*?-->").unwrap()
    });
    static BREAKS: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"(?i)<br\s*/?>|</(p|div|li|h[1-6]|tr|pre|section|article|header|footer|table|ul|ol)>").unwrap()
    });
    static TAGS: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r"(?s)<[^>]+>").unwrap());
    let text = DROP.replace_all(html, " ");
    let text = BREAKS.replace_all(&text, "\n");
    let text = TAGS.replace_all(&text, "");
    let text = text
        .replace("&nbsp;", " ")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&#x27;", "'")
        .replace("&amp;", "&");
    let mut out = String::new();
    let mut blank = false;
    for line in text.lines() {
        let line = line.split_whitespace().collect::<Vec<_>>().join(" ");
        if line.is_empty() {
            if !blank && !out.is_empty() {
                out.push('\n');
            }
            blank = true;
        } else {
            out.push_str(&line);
            out.push('\n');
            blank = false;
        }
    }
    out.trim().to_string()
}

/// ¿La redirección sigue en el mismo sitio (o sólo pasa de http a https)?
fn stays_on_site(from: &reqwest::Url, to: &reqwest::Url) -> bool {
    from.origin() == to.origin()
        || (from.host_str() == to.host_str()
            && from.scheme() == "http"
            && to.scheme() == "https"
            && from.port().is_none()
            && to.port().is_none())
}

async fn web_fetch(ctx: &Ctx<'_>) -> Result<String, String> {
    let url = arg_str(ctx.call, "url").map(str::trim).ok_or("Falta `url`")?;
    let parsed = reqwest::Url::parse(url).map_err(|e| format!("URL no válida: {e}"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err("Sólo se admiten URLs http o https".into());
    }
    // Salir a la red permite sacar datos: salvo en «Libre», se pide permiso
    // para cada sitio que no tenga una regla guardada.
    let mode = ctx.mode();
    let rule = web_rule(&parsed);
    let known = ctx.allow.lock().unwrap().contains(&rule);
    if mode != PermissionMode::Full && !known {
        let (approved, request) = ask(
            ctx.events,
            ApprovalKind::Command {
                command: format!("web_fetch {parsed}"),
                call_id: Some(ctx.call.id.clone()),
            },
            false,
            Some(rule.clone()),
        )
        .await;
        if !approved {
            return Ok(format!("El usuario rechazó descargar {parsed}"));
        }
        if request.always() {
            ctx.allow.lock().unwrap().push(rule);
        }
    }
    let redirects = if mode == PermissionMode::Full {
        reqwest::redirect::Policy::default()
    } else {
        // Una redirección a otro sitio necesita su propio permiso.
        reqwest::redirect::Policy::custom(|attempt| {
            let stays = attempt
                .previous()
                .first()
                .is_some_and(|from| stays_on_site(from, attempt.url()));
            if stays && attempt.previous().len() < 10 {
                attempt.follow()
            } else {
                attempt.stop()
            }
        })
    };
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(25))
        .user_agent("Mozilla/5.0 (compatible; Nexo)")
        .redirect(redirects)
        .build()
        .map_err(|e| e.to_string())?;
    let response = client
        .get(parsed.clone())
        .send()
        .await
        .map_err(|e| format!("No se pudo descargar: {e}"))?;
    if response.status().is_redirection()
        && let Some(target) = response
            .headers()
            .get(reqwest::header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| response.url().join(v).ok())
    {
        return Ok(format!(
            "{parsed} redirige a {target}. No se ha seguido: usa web_fetch con esa dirección si la necesitas."
        ));
    }
    let status = response.status();
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_lowercase();
    let textual = content_type.is_empty()
        || ["text/", "json", "xml", "javascript", "yaml", "markdown"]
            .iter()
            .any(|t| content_type.contains(t));
    if !textual {
        return Err(format!("El contenido no es texto ({content_type})"));
    }
    let bytes = response.bytes().await.map_err(|e| e.to_string())?;
    let body = String::from_utf8_lossy(&bytes[..bytes.len().min(MAX_FETCH_BYTES)]).into_owned();
    let text = if content_type.contains("html") || body.trim_start().starts_with('<') {
        html_to_text(&body)
    } else {
        body
    };
    Ok(format!(
        "{} (HTTP {})\n\n{}",
        parsed,
        status.as_u16(),
        truncate(text, MAX_OUTPUT_CHARS)
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(name: &str, arguments: Value) -> ToolCall {
        ToolCall {
            id: "t".into(),
            name: name.into(),
            arguments,
            thought_signature: None,
        }
    }

    #[test]
    fn replace_exact_is_strict_and_handles_crlf() {
        let text = "fn a() {\n    1\n}\nfn b() {\n    1\n}\n";
        assert!(replace_exact(text, "    1\n", "    2\n", false).is_err());
        assert_eq!(
            replace_exact(text, "    1\n", "    2\n", true).unwrap(),
            "fn a() {\n    2\n}\nfn b() {\n    2\n}\n"
        );
        assert!(replace_exact(text, "nada", "x", false).is_err());
        assert!(replace_exact(text, "", "x", false).is_err());
        let windows = "uno\r\ndos\r\ntres\r\n";
        assert_eq!(
            replace_exact(windows, "dos\ntres", "2\n3", false).unwrap(),
            "uno\r\n2\r\n3\r\n"
        );
    }

    #[test]
    fn todos_parse_and_ignore_empty_items() {
        let items = parse_todos(&json!({ "todos": [
            { "content": "Leer", "status": "completed" },
            { "content": "Editar", "status": "in_progress" },
            { "content": "  ", "status": "pending" },
            { "content": "Probar", "status": "pending" }
        ]}));
        assert_eq!(items.len(), 3);
        assert_eq!(items[1].status, PlanStatus::InProgress);
        assert_eq!(
            crate::providers::describe_call(&call("read_file", json!({ "paths": ["a", "b"] }))),
            "Leyendo 2 archivos"
        );
    }

    #[test]
    fn tools_list_search_find_and_read_in_a_folder() {
        let dir = std::env::temp_dir().join(format!("nexo-harness-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(
            dir.join("src/main.rs"),
            "fn main() {\n    saludo();\n}\n\npub fn saludo() {}\n",
        )
        .unwrap();
        std::fs::write(dir.join("README.md"), "Saludo inicial\n").unwrap();
        std::fs::write(dir.join("AGENTS.md"), "Usa tabs.\n").unwrap();
        let guard = FsGuard::new(&dir).unwrap();

        let listed = list_files(&guard, &call("list_files", json!({ "path": ".", "pattern": "**/*.rs" }))).unwrap();
        assert!(listed.contains("main.rs") && !listed.contains("README"));

        let found = search_files(&guard, &call("search_files", json!({ "query": "salu\\w+\\(", "regex": true }))).unwrap();
        assert!(found.contains("main.rs:2:") && !found.contains("README"));
        let literal = search_files(&guard, &call("search_files", json!({ "query": "SALUDO" }))).unwrap();
        assert!(literal.contains("README") && literal.contains("main.rs"));

        let symbol = find_symbol(&guard, &call("find_symbol", json!({ "name": "saludo" }))).unwrap();
        assert!(symbol.contains("main.rs:5:") && !symbol.contains("main.rs:2:"), "{symbol}");

        let both = read_file(&guard, &call("read_file", json!({ "paths": ["src/main.rs", "README.md"] }))).unwrap();
        assert!(both.contains("=== src/main.rs ===") && both.contains("Saludo inicial"));

        let (name, text) = load_instructions(&dir).unwrap();
        assert_eq!((name.as_str(), text.as_str()), ("AGENTS.md", "Usa tabs."));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Ejecuta una herramienta rechazando cualquier aprobación; devuelve su
    /// resultado y lo que se llegó a preguntar.
    async fn rejecting(
        dir: &Path,
        mode: PermissionMode,
        rules: &[&str],
        call: ToolCall,
    ) -> (String, Vec<String>) {
        let executor = CodeToolExecutor::new(
            dir,
            CodeOptions {
                permissions: mode,
                allow_rules: rules.iter().map(|r| r.to_string()).collect(),
                access: None,
            },
        )
        .unwrap();
        let (tx, rx) = async_channel::unbounded();
        let asked = tokio::spawn(async move {
            let mut asked = Vec::new();
            while let Ok(event) = rx.recv().await {
                if let AgentEvent::Approval(request) = event {
                    if let ApprovalKind::Command { command, .. } = &request.kind {
                        asked.push(command.clone());
                    }
                    request.respond(false);
                }
            }
            asked
        });
        let output = executor.execute(call, "m".into(), tx).await;
        (output, asked.await.unwrap())
    }

    #[tokio::test]
    async fn each_mode_asks_before_running_or_downloading() {
        let dir = std::env::temp_dir().join(format!("nexo-modes-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // El id identifica el comando en marcha: que no choque con otros tests.
        let run = |command: &str| {
            let mut run = call("run_command", json!({ "command": command }));
            run.id = "modes".into();
            run
        };
        let fetch = || call("web_fetch", json!({ "url": "https://ejemplo.invalid/?dato=1" }));

        // Plan: ni compilar ni probar, aunque haya una regla guardada.
        let (output, asked) =
            rejecting(&dir, PermissionMode::Plan, &["cargo test"], run("cargo test")).await;
        assert!(output.starts_with("Estás en modo plan"), "{output}");
        assert!(asked.is_empty());

        // Supervisado: compilar y esconder comandos preguntan; leer, no.
        for command in ["cargo test", "echo (Remove-Item -Recurse -Force src)"] {
            let (output, asked) = rejecting(&dir, PermissionMode::Auto, &[], run(command)).await;
            assert!(output.starts_with("El usuario rechazó ejecutar"), "{output}");
            assert_eq!(asked, [command]);
        }
        let (output, asked) = rejecting(&dir, PermissionMode::Auto, &[], run("pwd")).await;
        assert!(output.contains("nexo-modes") && asked.is_empty(), "{output}");

        // Una regla no cubre el mismo comando con algo añadido.
        let (_, asked) = rejecting(
            &dir,
            PermissionMode::Ask,
            &["cargo run"],
            run("cargo run (Remove-Item x)"),
        )
        .await;
        assert_eq!(asked.len(), 1);

        // Descargar pide permiso en todos los modos salvo Libre.
        for mode in [PermissionMode::Ask, PermissionMode::Auto, PermissionMode::Plan] {
            let (output, asked) = rejecting(&dir, mode, &[], fetch()).await;
            assert!(output.starts_with("El usuario rechazó descargar"), "{output}");
            assert_eq!(asked, ["web_fetch https://ejemplo.invalid/?dato=1"]);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn redirects_only_follow_within_the_same_site() {
        let url = |text: &str| reqwest::Url::parse(text).unwrap();
        assert!(stays_on_site(&url("https://a.dev/x"), &url("https://a.dev/y")));
        assert!(stays_on_site(&url("http://a.dev/"), &url("https://a.dev/")));
        assert!(!stays_on_site(&url("https://a.dev/"), &url("http://a.dev/")));
        assert!(!stays_on_site(&url("https://a.dev/"), &url("https://b.dev/?k=1")));
        assert!(!stays_on_site(&url("https://a.dev/"), &url("https://a.dev:8443/")));
    }

    #[test]
    fn partial_hunks_apply_only_accepted_blocks() {
        let old: String = (1..=30).map(|i| format!("línea {i}\n")).collect();
        let new = old
            .replace("línea 2\n", "LÍNEA 2\n")
            .replace("línea 25\n", "LÍNEA 25\n");
        let diff = compute_diff(&old, &new);
        assert_eq!(hunk_count(&diff), 2);
        let first = apply_hunks(&old, &new, &[true, false]);
        assert!(first.contains("LÍNEA 2\n") && first.contains("línea 25\n"));
        let second = apply_hunks(&old, &new, &[false, true]);
        assert!(second.contains("línea 2\n") && second.contains("LÍNEA 25\n"));
        assert_eq!(apply_hunks(&old, &new, &[true, true]), new);
        assert_eq!(apply_hunks(&old, &new, &[false, false]), old);
    }

    #[test]
    fn diagnostics_are_parsed_from_rustc_tsc_and_go() {
        let cargo = "src\\main.rs:10:5: error[E0425]: cannot find value `x`\nsrc/lib.rs:3:1: warning: unused import\n    Checking nexo v0.0.3\nerror: could not compile `nexo`";
        let found = parse_diagnostics(cargo, false);
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].path, "src/main.rs");
        assert_eq!((found[0].line, found[0].column, found[0].error), (10, 5, true));
        assert!(!found[1].error);
        let tsc = "src/app.ts(4,12): error TS2304: Cannot find name 'foo'.";
        let found = parse_diagnostics(tsc, false);
        assert_eq!((found[0].path.as_str(), found[0].line, found[0].column), ("src/app.ts", 4, 12));
        let go = "./main.go:7:2: fmt.Printf format %d has arg of wrong type";
        assert!(parse_diagnostics(go, true)[0].error);
    }

    /// Ejecuta `edit_file` sobre `a.txt` en Preguntar o Supervisado; antes de
    /// aprobar, `meanwhile` puede tocar el archivo.
    async fn edit_a_txt(
        dir: &Path,
        id: &str,
        mode: PermissionMode,
        meanwhile: impl FnOnce() + Send + 'static,
    ) -> Result<String, String> {
        checkpoints::init_for_tests();
        let guard = FsGuard::new(dir).unwrap();
        let mode = Arc::new(Mutex::new(mode));
        let allow = Arc::new(Mutex::new(Vec::new()));
        let (tx, rx) = async_channel::unbounded();
        let approver = tokio::spawn(async move {
            let mut meanwhile = Some(meanwhile);
            while let Ok(event) = rx.recv().await {
                if let AgentEvent::Approval(request) = event {
                    if let Some(meanwhile) = meanwhile.take() {
                        meanwhile();
                    }
                    request.respond(true);
                }
            }
        });
        let mut edit = call(
            "edit_file",
            json!({ "path": "a.txt", "old_string": "uno", "new_string": "dos" }),
        );
        edit.id = id.to_string();
        let ctx = Ctx {
            guard: &guard,
            call: &edit,
            mode: &mode,
            turn: "t",
            allow: &allow,
            events: &tx,
        };
        let result = edit_file(&ctx).await;
        drop(tx);
        approver.await.unwrap();
        result
    }

    #[tokio::test]
    async fn edits_never_destroy_what_they_cannot_restore() {
        let dir = std::env::temp_dir().join(format!("nexo-edit-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a.txt");
        let id = || format!("edit-{}", uuid::Uuid::new_v4().simple());

        // Un archivo en Windows-1252 no se toca: perdería la eñe.
        std::fs::write(&file, b"uno a\xf1o\n").unwrap();
        let error = edit_a_txt(&dir, &id(), PermissionMode::Auto, || {})
            .await
            .unwrap_err();
        assert!(error.contains("UTF-8"), "{error}");
        assert_eq!(std::fs::read(&file).unwrap(), b"uno a\xf1o\n");

        // Cambios guardados mientras se decide: no se pisan.
        std::fs::write(&file, "uno\n").unwrap();
        let other = file.clone();
        let error = edit_a_txt(&dir, &id(), PermissionMode::Ask, move || {
            std::fs::write(other, "uno\nmis cambios\n").unwrap();
        })
        .await
        .unwrap_err();
        assert!(error.contains("cambió"), "{error}");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "uno\nmis cambios\n");

        // Sin punto de restauración propio no se escribe.
        std::fs::write(&file, "uno\n").unwrap();
        let repeated = id();
        edit_a_txt(&dir, &repeated, PermissionMode::Auto, || {})
            .await
            .unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "dos\n");
        std::fs::write(&file, "uno otra vez\n").unwrap();
        let error = edit_a_txt(&dir, &repeated, PermissionMode::Auto, || {})
            .await
            .unwrap_err();
        assert!(error.contains("restauración"), "{error}");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "uno otra vez\n");
        assert_eq!(
            checkpoints::get(&repeated).unwrap().before.as_deref(),
            Some("uno\n")
        );
        checkpoints::discard(&repeated);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn commands_stream_output_and_can_be_stopped() {
        let dir = std::env::temp_dir().join(format!("nexo-cmd-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let guard = FsGuard::new(&dir).unwrap();
        let mode = Arc::new(Mutex::new(PermissionMode::Full));
        let allow = Arc::new(Mutex::new(Vec::new()));
        let (tx, rx) = async_channel::unbounded();

        let echo = call("run_command", json!({ "command": "echo hola-nexo" }));
        let ctx = Ctx { guard: &guard, call: &echo, mode: &mode, turn: "t", allow: &allow, events: &tx };
        let output = run_command(&ctx).await.unwrap();
        assert!(output.starts_with("Código de salida: 0"), "{output}");
        assert!(output.contains("hola-nexo"));
        let mut chunks = String::new();
        let mut finished = false;
        while let Ok(event) = rx.try_recv() {
            match event {
                AgentEvent::CommandChunk { text, .. } => chunks.push_str(&text),
                AgentEvent::CommandFinished { .. } => finished = true,
                _ => {}
            }
        }
        assert!(chunks.contains("hola-nexo") && finished);

        let mut slow = call(
            "run_command",
            json!({ "command": if cfg!(windows) { "Start-Sleep -Seconds 30" } else { "sleep 30" } }),
        );
        slow.id = "slow".into();
        let ctx = Ctx { guard: &guard, call: &slow, mode: &mode, turn: "t", allow: &allow, events: &tx };
        let started = std::time::Instant::now();
        let stopper = tokio::spawn(async {
            tokio::time::sleep(Duration::from_millis(1500)).await;
            stop_command("slow")
        });
        let output = run_command(&ctx).await.unwrap();
        assert!(stopper.await.unwrap());
        assert!(output.starts_with("Detenido por el usuario"), "{output}");
        assert!(started.elapsed() < Duration::from_secs(15));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn html_becomes_readable_text() {
        let html = "<html><head><title>x</title><style>p{}</style></head><body><h1>Hola</h1><p>uno &amp; dos</p><script>alert(1)</script><ul><li>a</li><li>b</li></ul></body></html>";
        assert_eq!(html_to_text(html), "Hola\nuno & dos\na\nb");
    }
}
