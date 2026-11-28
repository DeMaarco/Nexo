//! Harness del Modo Código: explorar (list_files, search_files, read_file),
//! cambiar archivos (edit_file, write_file), ejecutar comandos (run_command) y
//! organizar el trabajo (update_todos). Según el modo de permisos, las
//! ediciones y los comandos piden aprobación explícita del usuario en la UI.

use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use serde_json::{Value, json};
use similar::{ChangeTag, TextDiff};

use crate::providers::{
    AgentEvent, ApprovalKind, ApprovalRequest, DiffLine, PermissionMode, PlanItem, PlanStatus,
    ToolCall, ToolExecutor, ToolSpec,
};
use crate::workspace::fs_guard::FsGuard;

const DEFAULT_COMMAND_TIMEOUT: u64 = 60;
const MAX_COMMAND_TIMEOUT: u64 = 300;
const MAX_LIST_ENTRIES: usize = 500;
const MAX_SEARCH_RESULTS: usize = 200;
const MAX_READ_LINES: usize = 2000;
const MAX_READ_FILES: usize = 10;
const MAX_OUTPUT_CHARS: usize = 20_000;
const MAX_SEARCH_FILE_BYTES: u64 = 2 * 1024 * 1024;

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
            description: "Ejecuta un comando de shell en la raíz del proyecto (PowerShell en Windows, sh en macOS) y devuelve su salida. Úsalo para compilar, pasar tests o inspeccionar el entorno. Según el modo de permisos puede requerir aprobación.",
            parameters: json!({
                "type": "object",
                "properties": {
                    "command": { "type": "string" },
                    "timeout_secs": { "type": "number", "description": "Límite en segundos (60 por defecto, máximo 300)." }
                },
                "required": ["command"]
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

/// Ejecutor de herramientas del Modo Código, limitado a una carpeta.
pub struct CodeToolExecutor {
    guard: Arc<FsGuard>,
    permissions: PermissionMode,
}

impl CodeToolExecutor {
    pub fn new(root: &Path, permissions: PermissionMode) -> Result<Arc<dyn ToolExecutor>, String> {
        Ok(Arc::new(Self {
            guard: Arc::new(FsGuard::new(root)?),
            permissions,
        }))
    }
}

/// Qué se le dice al modelo sobre el modo de permisos.
fn permissions_note(mode: PermissionMode) -> &'static str {
    match mode {
        PermissionMode::Ask => {
            "Cada cambio de archivos y cada comando necesitan la aprobación del usuario en Nexo; \
             el usuario verá un diff y decidirá si aplicarlo."
        }
        PermissionMode::Auto => {
            "Los cambios de archivos dentro del proyecto se aplican directamente. Los comandos \
             de sólo lectura, compilación y tests se ejecutan sin preguntar; el resto necesita \
             la aprobación del usuario."
        }
        PermissionMode::Full => {
            "Los cambios de archivos y los comandos se aplican directamente, sin pedir \
             aprobación. Actúa con cuidado: no borres ni sobrescribas nada que no se te haya pedido."
        }
    }
}

/// Primer token de un tramo de comando, sin `&` de invocación ni comillas.
fn first_word(segment: &str) -> (String, Vec<String>) {
    let mut words = segment
        .trim()
        .trim_start_matches('&')
        .split_whitespace()
        .map(|w| w.trim_matches(['"', '\'']).to_lowercase());
    let head = words.next().unwrap_or_default();
    let head = head.rsplit(['\\', '/']).next().unwrap_or(&head).to_string();
    let head = head.strip_suffix(".exe").unwrap_or(&head).to_string();
    (head, words.collect())
}

/// Modo Auto: comandos que no cambian nada fuera de lo esperable (leer, buscar,
/// compilar, pasar tests). Cualquier otra cosa se pregunta.
pub fn is_safe_command(command: &str) -> bool {
    // Redirecciones, subexpresiones y bloques de script pueden ocultar cualquier cosa.
    if ['>', '`', '{', '}'].iter().any(|c| command.contains(*c)) || command.contains("$(") {
        return false;
    }
    let segments = command
        .split(['\n', ';', '|', '&'])
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let mut any = false;
    for segment in segments {
        any = true;
        let (head, args) = first_word(segment);
        let sub = args.first().map(String::as_str).unwrap_or("");
        let version_only = matches!(sub, "--version" | "-v" | "version");
        let safe = match head.as_str() {
            "ls" | "dir" | "gci" | "get-childitem" | "cat" | "type" | "gc" | "get-content"
            | "pwd" | "get-location" | "echo" | "write-output" | "write-host" | "select-string"
            | "sls" | "findstr" | "rg" | "grep" | "head" | "tail" | "wc" | "measure-object"
            | "sort-object" | "select-object" | "test-path" | "get-item" | "resolve-path"
            | "get-command" | "which" | "where" | "tree" | "format-table"
            | "format-list" | "out-string" | "get-date" | "get-filehash" => true,
            "git" => {
                matches!(
                    sub,
                    "status" | "diff" | "log" | "show" | "rev-parse" | "ls-files" | "blame"
                        | "grep" | "describe" | "shortlog"
                ) || (sub == "branch"
                    && !args.iter().any(|a| a.starts_with("-d") || a.starts_with("-m") || a == "--delete"))
            }
            "cargo" => matches!(
                sub,
                "check" | "build" | "test" | "clippy" | "fmt" | "tree" | "metadata" | "doc"
            ) || version_only,
            "npm" | "pnpm" | "yarn" | "bun" => {
                matches!(sub, "test" | "ls" | "list" | "outdated") || version_only
            }
            "go" => matches!(sub, "build" | "test" | "vet" | "version" | "list"),
            "dotnet" => matches!(sub, "build" | "test" | "--version" | "--info"),
            "python" | "python3" | "py" | "node" | "rustc" | "java" | "deno" => version_only,
            _ => false,
        };
        if !safe {
            return false;
        }
    }
    any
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

impl ToolExecutor for CodeToolExecutor {
    fn system_prompt(&self) -> String {
        format!(
            "Eres un asistente de programación que trabaja en la carpeta local '{}'. Responde en el idioma del usuario.\n\
             \n\
             Forma de trabajar:\n\
             - Entiende antes de cambiar: list_files (con `pattern` para filtrar), search_files y read_file. \
             Lee varios archivos de una vez con `paths` y pide en la misma respuesta las herramientas que no dependan entre sí.\n\
             - En tareas de varios pasos, crea una lista con update_todos al empezar y actualízala al completar cada paso.\n\
             - Para modificar archivos usa edit_file con el texto exacto que quieres sustituir; write_file sólo para archivos nuevos o reescrituras completas.\n\
             - Comprueba el resultado: compila o pasa los tests con run_command cuando tenga sentido, y corrige lo que falle.\n\
             - Haz sólo lo que se pide; si algo es ambiguo, pregunta antes de hacer cambios grandes.\n\
             - Al terminar, resume en pocas líneas qué cambiaste y cómo lo comprobaste.\n\
             \n\
             {} Todas las rutas son relativas a la raíz del proyecto.",
            self.guard.root().display(),
            permissions_note(self.permissions),
        )
    }

    fn tools(&self) -> Vec<ToolSpec> {
        tool_specs()
    }

    fn codex_settings(&self) -> crate::providers::codex::CodexTurnSettings {
        crate::providers::codex::CodexTurnSettings {
            cwd: self.guard.root().to_path_buf(),
            permissions: Some(self.permissions),
            instructions: Some(format!(
                "Responde en el idioma del usuario. En tareas de varios pasos, mantén un plan \
                 actualizado. {}",
                permissions_note(self.permissions)
            )),
        }
    }

    fn execute(
        &self,
        call: ToolCall,
        _assistant_message_id: String,
        events: async_channel::Sender<AgentEvent>,
    ) -> BoxFuture<'static, String> {
        let guard = self.guard.clone();
        let mode = self.permissions;
        Box::pin(async move {
            let result = match call.name.as_str() {
                "list_files" => list_files(&guard, &call),
                "search_files" => search_files(&guard, &call),
                "read_file" => read_file(&guard, &call),
                "edit_file" => edit_file(&guard, &call, mode, &events).await,
                // `propose_edit` es el nombre antiguo de write_file (conversaciones previas).
                "write_file" | "propose_edit" => write_file(&guard, &call, mode, &events).await,
                "run_command" => run_command(&guard, &call, mode, &events).await,
                "update_todos" => update_todos(&call, &events).await,
                other => Err(format!("Herramienta desconocida: {other}")),
            };
            result.unwrap_or_else(|e| format!("Error: {e}"))
        })
    }
}

/// Glob relativo a la raíz del proyecto.
fn build_glob(guard: &FsGuard, pattern: &str) -> Result<ignore::overrides::Override, String> {
    let mut builder = ignore::overrides::OverrideBuilder::new(guard.root());
    builder.add(pattern).map_err(|e| e.to_string())?;
    builder.build().map_err(|e| e.to_string())
}

fn list_files(guard: &FsGuard, call: &ToolCall) -> Result<String, String> {
    let start = guard.resolve_existing(arg_str(call, "path").unwrap_or("."))?;
    if !start.is_dir() {
        return Err(format!("{} no es una carpeta", guard.relative(&start)));
    }
    let glob = match arg_str(call, "pattern").filter(|p| !p.trim().is_empty()) {
        Some(pattern) => Some(build_glob(guard, pattern)?),
        None => None,
    };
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
    let glob = match arg_str(call, "glob").filter(|g| !g.trim().is_empty()) {
        Some(pattern) => Some(build_glob(guard, pattern)?),
        None => None,
    };
    let mut results = Vec::new();
    'files: for entry in guard.walk(guard.root(), usize::MAX) {
        if entry.is_dir {
            continue;
        }
        if let Some(glob) = &glob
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
    if results.is_empty() {
        Ok("Sin coincidencias".into())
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

async fn request_approval(events: &async_channel::Sender<AgentEvent>, kind: ApprovalKind) -> bool {
    let (request, response) = ApprovalRequest::new(kind);
    if events.send(AgentEvent::Approval(request)).await.is_err() {
        return false;
    }
    response.await.unwrap_or(false)
}

/// Escribe `new_content` en `path` mostrando el diff y pidiendo permiso según el modo.
async fn apply_write(
    guard: &FsGuard,
    call: &ToolCall,
    path: &Path,
    old_content: &str,
    new_content: &str,
    mode: PermissionMode,
    events: &async_channel::Sender<AgentEvent>,
) -> Result<String, String> {
    let relative = guard.relative(path);
    if old_content == new_content {
        return Ok(format!("Sin cambios en {relative}"));
    }
    let reason = arg_str(call, "reason").unwrap_or("").to_string();
    let diff = compute_diff(old_content, new_content);
    let added = diff.iter().filter(|l| l.tag == ChangeTag::Insert).count();
    let removed = diff.iter().filter(|l| l.tag == ChangeTag::Delete).count();
    let asked = mode == PermissionMode::Ask;
    if asked {
        let approved = request_approval(
            events,
            ApprovalKind::Edit {
                path: relative.clone(),
                reason,
                diff,
                call_id: Some(call.id.clone()),
            },
        )
        .await;
        if !approved {
            return Ok(format!(
                "El usuario rechazó la edición de {relative}. No se escribió nada."
            ));
        }
    } else {
        let _ = events
            .send(AgentEvent::EditApplied {
                call_id: call.id.clone(),
                diff,
            })
            .await;
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    std::fs::write(path, new_content).map_err(|e| e.to_string())?;
    Ok(format!(
        "{}Cambios aplicados en {relative} (+{added} -{removed}).",
        if asked { "El usuario aprobó la edición. " } else { "" }
    ))
}

async fn write_file(
    guard: &FsGuard,
    call: &ToolCall,
    mode: PermissionMode,
    events: &async_channel::Sender<AgentEvent>,
) -> Result<String, String> {
    let requested = arg_str(call, "path").ok_or("Falta `path`")?;
    let new_content = arg_str(call, "new_content").ok_or("Falta `new_content`")?;
    let path = guard.resolve_for_write(requested)?;
    let old_content = if path.exists() {
        guard.read_text(requested)?.1
    } else {
        String::new()
    };
    apply_write(guard, call, &path, &old_content, new_content, mode, events).await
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
        n if replace_all => {
            let _ = n;
            Ok(content.replace(old.as_str(), &new))
        }
        n => Err(format!(
            "`old_string` aparece {n} veces. Añade líneas de contexto para que sea único o usa `replace_all`."
        )),
    }
}

async fn edit_file(
    guard: &FsGuard,
    call: &ToolCall,
    mode: PermissionMode,
    events: &async_channel::Sender<AgentEvent>,
) -> Result<String, String> {
    let requested = arg_str(call, "path").ok_or("Falta `path`")?;
    let old = arg_str(call, "old_string").ok_or("Falta `old_string`")?;
    let new = arg_str(call, "new_string").ok_or("Falta `new_string`")?;
    let replace_all = call.arguments.get("replace_all").and_then(Value::as_bool) == Some(true);
    let (path, content) = guard.read_text(requested)?;
    let updated = replace_exact(&content, old, new, replace_all)?;
    apply_write(guard, call, &path, &content, &updated, mode, events).await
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

async fn run_command(
    guard: &FsGuard,
    call: &ToolCall,
    mode: PermissionMode,
    events: &async_channel::Sender<AgentEvent>,
) -> Result<String, String> {
    let command = arg_str(call, "command")
        .filter(|c| !c.trim().is_empty())
        .ok_or("Falta `command`")?
        .to_string();
    let timeout = Duration::from_secs(
        arg_usize(call, "timeout_secs")
            .map_or(DEFAULT_COMMAND_TIMEOUT, |t| t as u64)
            .clamp(1, MAX_COMMAND_TIMEOUT),
    );
    let needs_approval = match mode {
        PermissionMode::Ask => true,
        PermissionMode::Auto => !is_safe_command(&command),
        PermissionMode::Full => false,
    };
    if needs_approval {
        let approved = request_approval(
            events,
            ApprovalKind::Command {
                command: command.clone(),
                call_id: Some(call.id.clone()),
            },
        )
        .await;
        if !approved {
            return Ok(format!("El usuario rechazó ejecutar: {command}"));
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
        p.args(["-c", &command]);
        p
    };
    process
        .current_dir(guard.root())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    process.creation_flags(0x0800_0000); // CREATE_NO_WINDOW

    let child = process
        .spawn()
        .map_err(|e| format!("No se pudo ejecutar: {e}"))?;
    let output = match tokio::time::timeout(timeout, child.wait_with_output()).await {
        Ok(Ok(output)) => {
            let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
            let stderr = String::from_utf8_lossy(&output.stderr);
            if !stderr.trim().is_empty() {
                text.push_str("\n[stderr]\n");
                text.push_str(&stderr);
            }
            let code = output
                .status
                .code()
                .map_or("desconocido".to_string(), |c| c.to_string());
            format!(
                "Código de salida: {code}\n{}",
                truncate(text, MAX_OUTPUT_CHARS)
            )
        }
        Ok(Err(e)) => format!("Error al ejecutar: {e}"),
        Err(_) => format!(
            "Tiempo agotado ({} s): el proceso fue terminado",
            timeout.as_secs()
        ),
    };
    let _ = events
        .send(AgentEvent::CommandOutput {
            command: command.clone(),
            output: output.clone(),
        })
        .await;
    Ok(output)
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
    fn tools_list_search_and_read_in_a_folder() {
        let dir = std::env::temp_dir().join(format!("nexo-harness-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("src/main.rs"), "fn main() {\n    saludo();\n}\n").unwrap();
        std::fs::write(dir.join("README.md"), "Saludo inicial\n").unwrap();
        let guard = FsGuard::new(&dir).unwrap();

        let listed = list_files(&guard, &call("list_files", json!({ "path": ".", "pattern": "**/*.rs" }))).unwrap();
        assert!(listed.contains("main.rs") && !listed.contains("README"));

        let found = search_files(&guard, &call("search_files", json!({ "query": "salu\\w+\\(", "regex": true }))).unwrap();
        assert!(found.contains("main.rs:2:") && !found.contains("README"));
        let literal = search_files(&guard, &call("search_files", json!({ "query": "SALUDO" }))).unwrap();
        assert!(literal.contains("README") && literal.contains("main.rs"));

        let both = read_file(&guard, &call("read_file", json!({ "paths": ["src/main.rs", "README.md"] }))).unwrap();
        assert!(both.contains("=== src/main.rs ===") && both.contains("Saludo inicial"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn auto_mode_runs_only_safe_commands() {
        for safe in [
            "git status",
            "cargo test --release",
            "Get-ChildItem src | Select-Object -First 5",
            "git diff && cargo check",
            r"& C:\Tools\git.exe log -5",
            "node --version",
        ] {
            assert!(is_safe_command(safe), "{safe}");
        }
        for risky in [
            "Remove-Item -Recurse build",
            "rm -rf target",
            "git push origin main",
            "git branch -D feature",
            "cargo run",
            "npm install left-pad",
            "echo hola > archivo.txt",
            "Get-ChildItem | ForEach-Object { Remove-Item $_ }",
            "git status; Remove-Item x",
            "python script.py",
            "",
        ] {
            assert!(!is_safe_command(risky), "{risky}");
        }
    }
}
