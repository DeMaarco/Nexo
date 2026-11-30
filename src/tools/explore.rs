//! Subagente de exploración del Modo Código: un bucle de agente aparte, de sólo
//! lectura, que investiga el proyecto con su propio contexto y devuelve un
//! informe breve. Así una búsqueda amplia no llena el contexto del agente
//! principal. También ofrece `complete_once` (una respuesta sin herramientas).

use std::sync::Arc;

use futures::StreamExt;

use crate::db::Db;
use crate::db::models::{ProviderKind, Role};
use crate::providers::{
    AgentEvent, ChatMessage, ChatRequest, ContentPart, StreamEvent, ToolCall, ToolSpec,
    TokenUsage, create_provider, describe_call,
};
use crate::workspace::fs_guard::FsGuard;

const MAX_STEPS: usize = 10;
const MAX_REPORT_CHARS: usize = 12_000;

/// Modelo con el que trabajan el subagente y las respuestas sueltas.
#[derive(Clone)]
pub struct ModelAccess {
    pub db: Db,
    pub provider: ProviderKind,
    pub api_key: String,
    pub model: String,
}

impl ModelAccess {
    fn record(&self, usage: &TokenUsage) {
        let _ = self
            .db
            .record_usage(self.provider, &self.model, "code", None, usage);
    }
}

fn text_message(role: Role, text: String) -> ChatMessage {
    ChatMessage {
        role,
        parts: vec![ContentPart::Text(text)],
        tool_calls: Vec::new(),
        tool_call_id: None,
        tool_name: None,
    }
}

/// Una ronda con el modelo: texto, llamadas a herramientas y uso.
async fn round(
    access: &ModelAccess,
    system: &str,
    messages: Vec<ChatMessage>,
    tools: Vec<ToolSpec>,
) -> Result<(String, Vec<ToolCall>), String> {
    let provider = create_provider(access.provider, &access.api_key);
    provider.prepare().await;
    let mut stream = provider.chat_stream(ChatRequest {
        model: access.model.clone(),
        system: Some(system.to_string()),
        messages,
        tools,
        effort: None,
    });
    let mut text = String::new();
    let mut calls = Vec::new();
    while let Some(event) = stream.next().await {
        match event {
            StreamEvent::TextDelta(delta) => text.push_str(&delta),
            StreamEvent::ToolCall(call) => calls.push(call),
            StreamEvent::Usage(usage) => access.record(&usage),
            StreamEvent::Error(e) => return Err(e),
            StreamEvent::Done => break,
        }
    }
    Ok((text, calls))
}

/// Una respuesta de texto sin herramientas (p. ej. un mensaje de commit).
pub async fn complete_once(
    access: &ModelAccess,
    system: &str,
    prompt: &str,
) -> Result<String, String> {
    if access.provider == ProviderKind::ChatGpt {
        let (text, usage) =
            crate::providers::codex::complete_text(&access.model, system, prompt).await?;
        access.record(&usage);
        return Ok(text);
    }
    if access.provider == ProviderKind::GoogleAccount {
        let (text, usage) = crate::providers::antigravity::complete_text_with_effort(
            &access.model,
            None,
            system,
            prompt,
        )
        .await?;
        access.record(&usage);
        return Ok(text);
    }
    let (text, _) = round(
        access,
        system,
        vec![text_message(Role::User, prompt.to_string())],
        Vec::new(),
    )
    .await?;
    Ok(text)
}

const SYSTEM: &str = "Eres un subagente de exploración de código de sólo lectura. \
Investiga el proyecto con list_files, search_files, find_symbol y read_file para \
responder a la tarea. Pide en la misma respuesta las herramientas que no dependan \
entre sí. No puedes modificar nada. Termina con un informe conciso en el idioma de \
la tarea: lo que encontraste, con rutas y números de línea (ruta:línea), sin copiar \
archivos enteros.";

/// Ejecuta el subagente y devuelve su informe.
pub async fn explore(
    access: ModelAccess,
    guard: Arc<FsGuard>,
    task: String,
    events: async_channel::Sender<AgentEvent>,
) -> Result<String, String> {
    if access.provider.uses_account() {
        return Err(
            "El subagente no está disponible con una cuenta (ChatGPT o Google); explora directamente"
                .into(),
        );
    }
    let tools: Vec<ToolSpec> = crate::tools::code_harness::tool_specs()
        .into_iter()
        .filter(|t| {
            matches!(
                t.name,
                "list_files" | "search_files" | "read_file" | "find_symbol"
            )
        })
        .collect();
    let mut messages = vec![text_message(Role::User, task)];
    let mut steps = 0;
    for step in 0..MAX_STEPS {
        let last = step + 1 == MAX_STEPS;
        let (text, calls) = round(
            &access,
            SYSTEM,
            messages.clone(),
            if last { Vec::new() } else { tools.clone() },
        )
        .await?;
        if calls.is_empty() {
            let mut report = text.trim().to_string();
            if report.chars().count() > MAX_REPORT_CHARS {
                report = report.chars().take(MAX_REPORT_CHARS).collect();
                report.push_str("\n[… informe truncado …]");
            }
            return Ok(format!(
                "Informe del subagente ({steps} herramientas usadas):\n\n{report}"
            ));
        }
        messages.push(ChatMessage {
            role: Role::Assistant,
            parts: if text.is_empty() {
                Vec::new()
            } else {
                vec![ContentPart::Text(text)]
            },
            tool_calls: calls.clone(),
            tool_call_id: None,
            tool_name: None,
        });
        for call in calls {
            steps += 1;
            let _ = events
                .send(AgentEvent::Activity(Some(format!(
                    "Subagente · {}",
                    describe_call(&call)
                ))))
                .await;
            let result = crate::tools::code_harness::run_read_only(&guard, &call)
                .unwrap_or_else(|e| format!("Error: {e}"));
            messages.push(ChatMessage {
                role: Role::Tool,
                parts: vec![ContentPart::Text(result)],
                tool_calls: Vec::new(),
                tool_call_id: Some(call.id.clone()),
                tool_name: Some(call.name.clone()),
            });
        }
    }
    Err("El subagente no terminó a tiempo".into())
}
