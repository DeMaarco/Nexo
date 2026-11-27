//! Mini harness del Modo Código: list_files, search_files, read_file,
//! propose_edit y run_command. Las ediciones y los comandos requieren
//! aprobación explícita del usuario en la UI.

use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use serde_json::{Value, json};
use similar::{ChangeTag, TextDiff};

use crate::providers::{
    AgentEvent, ApprovalKind, ApprovalRequest, DiffLine, ToolCall, ToolExecutor, ToolSpec,
};
use crate::workspace::fs_guard::FsGuard;

const COMMAND_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_LIST_ENTRIES: usize = 500;
const MAX_SEARCH_RESULTS: usize = 200;
const MAX_READ_LINES: usize = 2000;
const MAX_OUTPUT_CHARS: usize = 20_000;
const MAX_SEARCH_FILE_BYTES: u64 = 2 * 1024 * 1024;

pub fn tool_specs() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            name: "list_files",
            description: "Lista archivos y carpetas visibles dentro del workspace (recursivo). Las carpetas terminan en '/'.",
            parameters: json!({
                "type": "object",
                "properties": { "path": { "type": "string", "description": "Ruta relativa a la raíz ('.' para la raíz)." } },
                "required": ["path"]
            }),
        },
        ToolSpec {
            name: "search_files",
            description: "Busca coincidencias de texto (sin distinguir mayúsculas) en los archivos del proyecto.",
            parameters: json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string" },
                    "glob": { "type": "string", "description": "Filtro opcional, p. ej. '*.rs' o 'src/**/*.ts'." }
                },
                "required": ["query"]
            }),
        },
        ToolSpec {
            name: "read_file",
            description: "Lee el contenido de un archivo permitido con números de línea.",
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "start_line": { "type": "number" },
                    "end_line": { "type": "number" }
                },
                "required": ["path"]
            }),
        },
        ToolSpec {
            name: "propose_edit",
            description: "Propone reemplazar el contenido completo de un archivo (o crearlo). Se muestra un diff y sólo se escribe si el usuario lo aprueba.",
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "new_content": { "type": "string", "description": "Contenido completo nuevo del archivo." },
                    "reason": { "type": "string" }
                },
                "required": ["path", "new_content", "reason"]
            }),
        },
        ToolSpec {
            name: "run_command",
            description: "Solicita ejecutar un comando de shell en la raíz del workspace (PowerShell en Windows, sh en macOS). Requiere aprobación del usuario y tiene un límite de 30 segundos.",
            parameters: json!({
                "type": "object",
                "properties": { "command": { "type": "string" } },
                "required": ["command"]
            }),
        },
    ]
}

/// Ejecutor de herramientas del Modo Código, limitado a una carpeta.
pub struct CodeToolExecutor {
    guard: Arc<FsGuard>,
}

impl CodeToolExecutor {
    pub fn new(root: &Path) -> Result<Arc<dyn ToolExecutor>, String> {
        Ok(Arc::new(Self {
            guard: Arc::new(FsGuard::new(root)?),
        }))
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

impl ToolExecutor for CodeToolExecutor {
    fn system_prompt(&self) -> String {
        format!(
            "Eres un asistente de programación trabajando en la carpeta local '{}'. Responde en el idioma del usuario. \
             Usa list_files, search_files y read_file para explorar antes de cambiar nada. \
             Para modificar o crear archivos usa propose_edit con el contenido COMPLETO del archivo; \
             el usuario verá un diff y decidirá si aplicarlo. Para ejecutar comandos usa run_command; \
             el usuario debe aprobarlo. Todas las rutas son relativas a la raíz del proyecto.",
            self.guard.root().display()
        )
    }

    fn tools(&self) -> Vec<ToolSpec> {
        tool_specs()
    }

    fn execute(
        &self,
        call: ToolCall,
        _assistant_message_id: String,
        events: async_channel::Sender<AgentEvent>,
    ) -> BoxFuture<'static, String> {
        let guard = self.guard.clone();
        Box::pin(async move {
            let result = match call.name.as_str() {
                "list_files" => list_files(&guard, &call),
                "search_files" => search_files(&guard, &call),
                "read_file" => read_file(&guard, &call),
                "propose_edit" => propose_edit(&guard, &call, &events).await,
                "run_command" => run_command(&guard, &call, &events).await,
                other => Err(format!("Herramienta desconocida: {other}")),
            };
            result.unwrap_or_else(|e| format!("Error: {e}"))
        })
    }
}

fn list_files(guard: &FsGuard, call: &ToolCall) -> Result<String, String> {
    let start = guard.resolve_existing(arg_str(call, "path").unwrap_or("."))?;
    if !start.is_dir() {
        return Err(format!("{} no es una carpeta", guard.relative(&start)));
    }
    let entries = guard.walk(&start, MAX_LIST_ENTRIES);
    if entries.is_empty() {
        return Ok("(carpeta vacía)".into());
    }
    let mut lines: Vec<String> = entries
        .iter()
        .map(|e| {
            if e.is_dir {
                format!("{}/", e.relative)
            } else {
                e.relative.clone()
            }
        })
        .collect();
    if entries.len() >= MAX_LIST_ENTRIES {
        lines.push(format!("[… limitado a {MAX_LIST_ENTRIES} entradas …]"));
    }
    Ok(lines.join("\n"))
}

fn search_files(guard: &FsGuard, call: &ToolCall) -> Result<String, String> {
    let query = arg_str(call, "query")
        .filter(|q| !q.is_empty())
        .ok_or("Falta `query`")?
        .to_lowercase();
    let glob = match arg_str(call, "glob").filter(|g| !g.trim().is_empty()) {
        Some(pattern) => {
            let mut builder = ignore::overrides::OverrideBuilder::new(guard.root());
            builder.add(pattern).map_err(|e| e.to_string())?;
            Some(builder.build().map_err(|e| e.to_string())?)
        }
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
            if line.to_lowercase().contains(&query) {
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

fn read_file(guard: &FsGuard, call: &ToolCall) -> Result<String, String> {
    let requested = arg_str(call, "path").ok_or("Falta `path`")?;
    let (_, text) = guard.read_text(requested)?;
    let lines: Vec<&str> = text.lines().collect();
    let total = lines.len();
    let start = arg_usize(call, "start_line").unwrap_or(1).max(1);
    let end = arg_usize(call, "end_line")
        .unwrap_or(total)
        .min(total)
        .min(start + MAX_READ_LINES - 1);
    if total == 0 {
        return Ok("(archivo vacío)".into());
    }
    if start > total {
        return Err(format!("El archivo sólo tiene {total} líneas"));
    }
    let mut out: Vec<String> = (start..=end)
        .map(|n| format!("{n:>5} | {}", lines[n - 1]))
        .collect();
    if end < total {
        out.push(format!("[… líneas {start}-{end} de {total} …]"));
    }
    Ok(out.join("\n"))
}

/// Calcula un diff por líneas con 3 líneas de contexto por bloque.
pub fn compute_diff(old: &str, new: &str) -> Vec<DiffLine> {
    let diff = TextDiff::from_lines(old, new);
    let mut lines = Vec::new();
    for (index, group) in diff.grouped_ops(3).iter().enumerate() {
        if index > 0 {
            lines.push(DiffLine {
                tag: ChangeTag::Equal,
                text: "⋯".into(),
            });
        }
        for op in group {
            for change in diff.iter_changes(op) {
                lines.push(DiffLine {
                    tag: change.tag(),
                    text: change.value().trim_end_matches(['\n', '\r']).to_string(),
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

async fn propose_edit(
    guard: &FsGuard,
    call: &ToolCall,
    events: &async_channel::Sender<AgentEvent>,
) -> Result<String, String> {
    let requested = arg_str(call, "path").ok_or("Falta `path`")?;
    let new_content = arg_str(call, "new_content").ok_or("Falta `new_content`")?;
    let reason = arg_str(call, "reason").unwrap_or("").to_string();
    let path = guard.resolve_for_write(requested)?;
    let old_content = if path.exists() {
        guard.read_text(requested)?.1
    } else {
        String::new()
    };
    let relative = guard.relative(&path);
    if old_content == new_content {
        return Ok(format!("Sin cambios en {relative}"));
    }
    let diff = compute_diff(&old_content, new_content);
    let approved = request_approval(
        events,
        ApprovalKind::Edit {
            path: relative.clone(),
            reason,
            diff,
        },
    )
    .await;
    if !approved {
        return Ok(format!(
            "El usuario rechazó la edición de {relative}. No se escribió nada."
        ));
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    std::fs::write(&path, new_content).map_err(|e| e.to_string())?;
    Ok(format!(
        "El usuario aprobó la edición. Cambios aplicados en {relative}."
    ))
}

async fn run_command(
    guard: &FsGuard,
    call: &ToolCall,
    events: &async_channel::Sender<AgentEvent>,
) -> Result<String, String> {
    let command = arg_str(call, "command")
        .filter(|c| !c.trim().is_empty())
        .ok_or("Falta `command`")?
        .to_string();
    let approved = request_approval(
        events,
        ApprovalKind::Command {
            command: command.clone(),
        },
    )
    .await;
    if !approved {
        return Ok(format!("El usuario rechazó ejecutar: {command}"));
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
    let output = match tokio::time::timeout(COMMAND_TIMEOUT, child.wait_with_output()).await {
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
            COMMAND_TIMEOUT.as_secs()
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
