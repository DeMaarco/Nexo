//! OpenAI: Responses API con streaming, visión, tool calling y esfuerzo de
//! razonamiento (admite también los modelos `codex`), más generación de
//! imágenes (`/v1/images/generations`). El formato Chat Completions se conserva
//! para OpenRouter.

use std::collections::BTreeMap;
use std::ops::ControlFlow;

use base64::Engine;
use futures::StreamExt;
use futures::future::BoxFuture;
use futures::stream::BoxStream;
use serde_json::{Value, json};

use super::turn_end::{Failure, SseDecoder};
use super::*;

const BASE_URL: &str = "https://api.openai.com/v1";

pub struct OpenAiProvider {
    api_key: String,
}

impl OpenAiProvider {
    pub fn new(api_key: String) -> Self {
        Self { api_key }
    }
}

impl LlmProvider for OpenAiProvider {
    fn kind(&self) -> ProviderKind {
        ProviderKind::OpenAi
    }

    fn capabilities(&self, _model: &str) -> Capabilities {
        Capabilities {
            supports_streaming: true,
            supports_vision: true,
            supports_tools: true,
            supports_image_generation: true,
        }
    }

    fn chat_stream(&self, request: ChatRequest) -> BoxStream<'static, StreamEvent> {
        responses_stream(
            format!("{BASE_URL}/responses"),
            self.api_key.clone(),
            build_responses_body(&request),
        )
    }

    fn generate_image(
        &self,
        request: ImageRequest,
    ) -> BoxFuture<'static, Result<ImageOutput, String>> {
        let api_key = self.api_key.clone();
        Box::pin(async move {
            // Los modelos GPT Image de primera generación sólo aceptan tamaños estándar.
            let size = match request.option("size") {
                Some(size) => size,
                None if request.model.starts_with("gpt-image-1") => match request.size {
                    ImageSize::Square => "1024x1024",
                    ImageSize::Landscape => "1536x1024",
                    ImageSize::Portrait => "1024x1536",
                },
                None => request.size.as_str(),
            };
            // Sólo se envían los parámetros que el modelo admite (ver `image_options`).
            let mut params: Vec<(&str, String)> = vec![
                ("model", request.model.clone()),
                ("prompt", request.prompt.clone()),
                ("size", size.to_string()),
            ];
            for key in [
                "quality",
                "style",
                "background",
                "output_format",
                "moderation",
            ] {
                if let Some(value) = request.option(key) {
                    params.push((key, value.to_string()));
                }
            }
            let value = if request.references.is_empty() {
                let mut body = json!({});
                for (key, value) in params {
                    body[key] = Value::String(value);
                }
                send_json(
                    http()
                        .post(format!("{BASE_URL}/images/generations"))
                        .bearer_auth(&api_key)
                        .json(&body),
                )
                .await?
            } else {
                edit_image(&api_key, &request, params).await?
            };
            let image = value
                .pointer("/data/0")
                .ok_or("La respuesta no contiene imágenes")?;
            let format = value
                .get("output_format")
                .and_then(Value::as_str)
                .unwrap_or("png");
            if let Some(b64) = image.get("b64_json").and_then(Value::as_str) {
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(b64)
                    .map_err(|e| e.to_string())?;
                return Ok(ImageOutput {
                    bytes,
                    mime_type: format!("image/{format}"),
                });
            }
            if let Some(url) = image.get("url").and_then(Value::as_str) {
                return download_image(url).await;
            }
            Err("La respuesta no contiene datos de imagen".into())
        })
    }

    fn list_models(&self) -> BoxFuture<'static, Result<Vec<ModelInfo>, String>> {
        let api_key = self.api_key.clone();
        Box::pin(async move {
            let value = send_json(
                http()
                    .get(format!("{BASE_URL}/models"))
                    .bearer_auth(&api_key),
            )
            .await?;
            let mut entries: Vec<(i64, ModelInfo)> = value
                .get("data")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|model| {
                    let id = model.get("id")?.as_str()?.to_string();
                    let image = ["gpt-image", "dall-e", "chatgpt-image"]
                        .iter()
                        .any(|p| id.starts_with(p));
                    let text = !image && !is_auxiliary_model(&id) && !id.starts_with("sora");
                    let created = model.get("created").and_then(Value::as_i64).unwrap_or(0);
                    // Los modelos `codex` están pensados para programar; los `chat` para conversar.
                    let codex = id.contains("codex");
                    let chat_only = is_chat_only(&id);
                    let reasoning = is_reasoning_model(&id);
                    (text || image).then(|| {
                        let mut info = ModelInfo::new(id.clone(), id);
                        info.chat = text && !codex;
                        info.code = text && !chat_only;
                        info.image = image;
                        if reasoning {
                            info.efforts = DEFAULT_EFFORTS.map(String::from).to_vec();
                        }
                        (created, info)
                    })
                })
                .collect();
            entries.sort_by(|a, b| b.0.cmp(&a.0));
            Ok(entries.into_iter().map(|(_, m)| m).collect())
        })
    }
}

/// Niveles de esfuerzo de los modelos con razonamiento: la lista de modelos de
/// la API no los publica.
pub(crate) const DEFAULT_EFFORTS: [&str; 4] = ["low", "medium", "high", "xhigh"];

fn is_chat_only(id: &str) -> bool {
    id.contains("chat-latest") || id.starts_with("chatgpt-")
}

pub(crate) fn is_reasoning_model(id: &str) -> bool {
    ["gpt-5", "gpt-6", "gpt-7", "o1", "o3", "o4"]
        .iter()
        .any(|p| id.starts_with(p))
        && !is_chat_only(id)
}

/// Edición con imágenes de referencia (`/v1/images/edits`, multipart). Los
/// modelos GPT Image aceptan varias imágenes; DALL·E 2, una y cuadrada.
async fn edit_image(
    api_key: &str,
    request: &ImageRequest,
    params: Vec<(&str, String)>,
) -> Result<Value, String> {
    use reqwest::multipart::{Form, Part};
    if request.model.starts_with("dall-e-3") {
        return Err("DALL·E 3 no admite imágenes de referencia; usa un modelo GPT Image".into());
    }
    let multiple = !request.model.starts_with("dall-e-2");
    let mut form = Form::new();
    for (key, value) in params {
        // La edición no admite `style` ni `moderation`.
        if key != "style" && key != "moderation" {
            form = form.text(key.to_string(), value);
        }
    }
    let references = if multiple {
        &request.references[..]
    } else {
        &request.references[..1]
    };
    for (i, reference) in references.iter().enumerate() {
        let part = Part::bytes(reference.bytes.clone())
            .file_name(format!("referencia-{i}.{}", reference.extension()))
            .mime_str(&reference.mime_type)
            .map_err(|e| e.to_string())?;
        form = form.part(if multiple { "image[]" } else { "image" }, part);
    }
    if let Some(mask) = &request.mask {
        let part = Part::bytes(mask.clone())
            .file_name("mascara.png")
            .mime_str("image/png")
            .map_err(|e| e.to_string())?;
        form = form.part("mask", part);
    }
    send_json(
        http()
            .post(format!("{BASE_URL}/images/edits"))
            .bearer_auth(api_key)
            .multipart(form),
    )
    .await
}

pub(crate) async fn download_image(url: &str) -> Result<ImageOutput, String> {
    let response = check_response(http().get(url).send().await.map_err(|e| e.to_string())?).await?;
    let mime_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("image/png")
        .to_string();
    let bytes = response.bytes().await.map_err(|e| e.to_string())?.to_vec();
    Ok(ImageOutput { bytes, mime_type })
}

/// Construye el cuerpo de Chat Completions (formato compartido con OpenRouter).
pub(crate) fn build_chat_body(request: &ChatRequest, system_role: &str) -> Value {
    let mut messages = Vec::new();
    if let Some(system) = request.system.as_ref().filter(|s| !s.is_empty()) {
        messages.push(json!({ "role": system_role, "content": system }));
    }
    for message in &request.messages {
        match message.role {
            Role::System => {
                messages.push(json!({ "role": system_role, "content": message.text() }));
            }
            Role::User => {
                let parts: Vec<Value> = message
                    .parts
                    .iter()
                    .map(|part| match part {
                        ContentPart::Text(text) => json!({ "type": "text", "text": text }),
                        ContentPart::Image {
                            mime_type,
                            data_base64,
                        } => json!({
                            "type": "image_url",
                            "image_url": { "url": data_url(mime_type, data_base64) }
                        }),
                    })
                    .collect();
                messages.push(json!({ "role": "user", "content": parts }));
            }
            Role::Assistant => {
                let text = message.text();
                let mut value = json!({
                    "role": "assistant",
                    "content": if text.is_empty() { Value::Null } else { Value::String(text) },
                });
                if !message.tool_calls.is_empty() {
                    value["tool_calls"] = message
                        .tool_calls
                        .iter()
                        .map(|call| {
                            json!({
                                "id": call.id,
                                "type": "function",
                                "function": {
                                    "name": call.name,
                                    "arguments": call.arguments.to_string(),
                                }
                            })
                        })
                        .collect();
                }
                messages.push(value);
            }
            Role::Tool => {
                messages.push(json!({
                    "role": "tool",
                    "tool_call_id": message.tool_call_id.clone().unwrap_or_default(),
                    "content": message.text(),
                }));
            }
        }
    }

    let mut body = json!({
        "model": request.model,
        "messages": messages,
        "stream": true,
        "stream_options": { "include_usage": true },
    });
    if let Some(effort) = &request.effort {
        body["reasoning"] = json!({ "effort": effort });
    }
    if !request.tools.is_empty() {
        body["tools"] = request
            .tools
            .iter()
            .map(|tool| {
                json!({
                    "type": "function",
                    "function": {
                        "name": tool.name,
                        "description": tool.description,
                        "parameters": tool.parameters,
                    }
                })
            })
            .collect();
    }
    body
}

#[derive(Default)]
struct PartialToolCall {
    id: String,
    name: String,
    arguments: String,
}

fn tokens(value: &Value, pointer: &str) -> u64 {
    value.pointer(pointer).and_then(Value::as_u64).unwrap_or(0)
}

/// Uso de Chat Completions (OpenAI y OpenRouter, que añade el coste).
fn chat_usage(usage: &Value) -> TokenUsage {
    TokenUsage {
        input: tokens(usage, "/prompt_tokens"),
        cached: tokens(usage, "/prompt_tokens_details/cached_tokens"),
        output: tokens(usage, "/completion_tokens"),
        reasoning: tokens(usage, "/completion_tokens_details/reasoning_tokens"),
        cost_usd: usage.get("cost").and_then(Value::as_f64),
    }
}

/// Uso de la Responses API.
fn responses_usage(usage: &Value) -> TokenUsage {
    TokenUsage {
        input: tokens(usage, "/input_tokens"),
        cached: tokens(usage, "/input_tokens_details/cached_tokens"),
        output: tokens(usage, "/output_tokens"),
        reasoning: tokens(usage, "/output_tokens_details/reasoning_tokens"),
        cost_usd: None,
    }
}

/// Ejecuta una petición de Chat Completions en streaming y la traduce a `StreamEvent`.
pub(crate) fn chat_completions_stream(
    url: String,
    api_key: String,
    extra_headers: Vec<(&'static str, String)>,
    body: Value,
) -> BoxStream<'static, StreamEvent> {
    Box::pin(async_stream::stream! {
        let mut builder = http().post(url).bearer_auth(&api_key).json(&body);
        for (name, value) in extra_headers {
            builder = builder.header(name, value);
        }
        let response = match builder.send().await {
            Ok(r) => r,
            Err(e) => {
                yield StreamEvent::Error(e.to_string());
                yield StreamEvent::Done;
                return;
            }
        };
        let response = match check_response(response).await {
            Ok(r) => r,
            Err(e) => {
                yield StreamEvent::Error(e);
                yield StreamEvent::Done;
                return;
            }
        };

        let mut reply = turn_end::decode(sse_events(response), ChatDecoder::default());
        while let Some(event) = reply.next().await {
            yield event;
        }
    })
}

/// Lee el stream de Chat Completions (OpenAI y OpenRouter). La respuesta está
/// completa con `[DONE]` y un `finish_reason` de final normal.
#[derive(Default)]
struct ChatDecoder {
    /// Llegó `[DONE]`.
    done: bool,
    finish_reason: Option<String>,
    error: Option<String>,
    refusal: String,
    calls: BTreeMap<u64, PartialToolCall>,
}

/// `finish_reason` de una respuesta que terminó por sí sola.
fn chat_finished_well(reason: &str) -> bool {
    matches!(reason, "stop" | "tool_calls")
}

impl SseDecoder for ChatDecoder {
    fn event(&mut self, data: &str, out: &mut Vec<StreamEvent>) -> ControlFlow<()> {
        if data == "[DONE]" {
            self.done = true;
            return ControlFlow::Break(());
        }
        let Ok(chunk) = serde_json::from_str::<Value>(data) else {
            return ControlFlow::Continue(());
        };
        if let Some(error) = chunk.get("error").filter(|e| !e.is_null()) {
            let message = error
                .get("message")
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| error.to_string());
            self.error = Some(turn_end::provider_error(&message));
            return ControlFlow::Break(());
        }
        // El último fragmento trae el uso (con `stream_options.include_usage`).
        if let Some(usage) = chunk.get("usage").filter(|u| u.is_object()) {
            out.push(StreamEvent::Usage(chat_usage(usage)));
        }
        // OpenRouter repite el motivo en el fragmento del uso: un corte no se
        // olvida aunque después llegue otro.
        if let Some(reason) = chunk
            .pointer("/choices/0/finish_reason")
            .and_then(Value::as_str)
            && self.finish_reason.as_deref().is_none_or(chat_finished_well)
        {
            self.finish_reason = Some(reason.to_string());
        }
        let Some(delta) = chunk.pointer("/choices/0/delta") else {
            return ControlFlow::Continue(());
        };
        if let Some(text) = delta.get("content").and_then(Value::as_str)
            && !text.is_empty()
        {
            out.push(StreamEvent::TextDelta(text.to_string()));
        }
        if let Some(refusal) = delta.get("refusal").and_then(Value::as_str) {
            self.refusal.push_str(refusal);
        }
        if let Some(tool_calls) = delta.get("tool_calls").and_then(Value::as_array) {
            for call in tool_calls {
                let index = call.get("index").and_then(Value::as_u64).unwrap_or(0);
                let entry = self.calls.entry(index).or_default();
                if let Some(id) = call.get("id").and_then(Value::as_str) {
                    entry.id = id.to_string();
                }
                if let Some(function) = call.get("function") {
                    if let Some(name) = function.get("name").and_then(Value::as_str) {
                        entry.name.push_str(name);
                    }
                    if let Some(args) = function.get("arguments").and_then(Value::as_str) {
                        entry.arguments.push_str(args);
                    }
                }
            }
        }
        ControlFlow::Continue(())
    }

    fn finish(self, _out: &mut Vec<StreamEvent>) -> Result<Vec<ToolCall>, Failure> {
        if let Some(error) = self.error {
            return Err(Failure::Reason(error));
        }
        if let Some(reason) = self
            .finish_reason
            .as_deref()
            .filter(|r| !chat_finished_well(r))
        {
            return Err(Failure::Reason(match reason {
                "length" => turn_end::TOKEN_LIMIT.into(),
                "content_filter" => turn_end::SAFETY_FILTER.into(),
                "error" => "El proveedor interrumpió la respuesta con un error".into(),
                other => turn_end::unknown_reason(other),
            }));
        }
        if !self.done {
            return Err(Failure::Unfinished);
        }
        if self.finish_reason.is_none() {
            return Err(turn_end::missing_reason());
        }
        if !self.refusal.is_empty() {
            return Err(refused(&self.refusal));
        }
        self.calls
            .into_values()
            // Una entrada sin nada no es una llamada.
            .filter(|c| !(c.id.is_empty() && c.name.is_empty() && c.arguments.is_empty()))
            .map(|call| {
                let id = if call.id.is_empty() {
                    crate::db::new_id()
                } else {
                    call.id
                };
                turn_end::text_call(id, call.name, &call.arguments)
            })
            .collect()
    }
}

/// El modelo contestó con una negativa en lugar de con la respuesta.
fn refused(explanation: &str) -> Failure {
    Failure::Reason(format!("{}: {explanation}", turn_end::REFUSAL))
}

// ------------------------------------------------------------------ Responses API

/// Construye el cuerpo de `POST /v1/responses`.
pub(crate) fn build_responses_body(request: &ChatRequest) -> Value {
    let mut input: Vec<Value> = Vec::new();
    for message in &request.messages {
        match message.role {
            Role::System => {
                input.push(json!({ "role": "developer", "content": message.text() }));
            }
            Role::User => {
                let content: Vec<Value> = message
                    .parts
                    .iter()
                    .map(|part| match part {
                        ContentPart::Text(text) => json!({ "type": "input_text", "text": text }),
                        ContentPart::Image {
                            mime_type,
                            data_base64,
                        } => json!({
                            "type": "input_image",
                            "image_url": data_url(mime_type, data_base64),
                        }),
                    })
                    .collect();
                input.push(json!({ "role": "user", "content": content }));
            }
            Role::Assistant => {
                let text = message.text();
                if !text.is_empty() {
                    input.push(json!({ "role": "assistant", "content": text }));
                }
                for call in &message.tool_calls {
                    input.push(json!({
                        "type": "function_call",
                        "call_id": call.id,
                        "name": call.name,
                        "arguments": call.arguments.to_string(),
                    }));
                }
            }
            Role::Tool => {
                input.push(json!({
                    "type": "function_call_output",
                    "call_id": message.tool_call_id.clone().unwrap_or_default(),
                    "output": message.text(),
                }));
            }
        }
    }

    let mut body = json!({
        "model": request.model,
        "input": input,
        "stream": true,
        "store": false,
    });
    if let Some(system) = request.system.as_ref().filter(|s| !s.is_empty()) {
        body["instructions"] = Value::String(system.clone());
    }
    if let Some(effort) = &request.effort {
        body["reasoning"] = json!({ "effort": effort });
    }
    if !request.tools.is_empty() {
        body["tools"] = request
            .tools
            .iter()
            .map(|tool| {
                json!({
                    "type": "function",
                    "name": tool.name,
                    "description": tool.description,
                    "parameters": tool.parameters,
                    "strict": false,
                })
            })
            .collect();
    }
    body
}

/// Ejecuta una petición a la Responses API en streaming.
pub(crate) fn responses_stream(
    url: String,
    api_key: String,
    body: Value,
) -> BoxStream<'static, StreamEvent> {
    Box::pin(async_stream::stream! {
        let response = http()
            .post(url)
            .bearer_auth(&api_key)
            .json(&body)
            .send()
            .await;
        let response = match response {
            Ok(r) => r,
            Err(e) => {
                yield StreamEvent::Error(e.to_string());
                yield StreamEvent::Done;
                return;
            }
        };
        let response = match check_response(response).await {
            Ok(r) => r,
            Err(e) => {
                yield StreamEvent::Error(e);
                yield StreamEvent::Done;
                return;
            }
        };

        let mut reply = decode_responses(response);
        while let Some(event) = reply.next().await {
            yield event;
        }
    })
}

/// Traduce el streaming de una respuesta ya aceptada.
pub(crate) fn decode_responses(response: reqwest::Response) -> BoxStream<'static, StreamEvent> {
    turn_end::decode(sse_events(response), ResponsesDecoder::default())
}

/// Lee el stream de la Responses API. La respuesta sólo está completa con
/// `response.completed`.
#[derive(Default)]
struct ResponsesDecoder {
    /// Llegó `response.completed`.
    completed: bool,
    failure: Option<String>,
    refusal: String,
    /// Llamadas terminadas: (id, nombre, argumentos).
    calls: Vec<(String, String, String)>,
    /// Nombre de una llamada que la API marcó como incompleta.
    cut_call: Option<String>,
}

impl SseDecoder for ResponsesDecoder {
    fn event(&mut self, data: &str, out: &mut Vec<StreamEvent>) -> ControlFlow<()> {
        let Ok(data) = serde_json::from_str::<Value>(data) else {
            return ControlFlow::Continue(());
        };
        let text = |pointer: &str| data.pointer(pointer).and_then(Value::as_str);
        // Los tres finales traen el uso: lo gastado se registra aunque falle.
        let mut usage = || {
            if let Some(usage) = data.pointer("/response/usage").filter(|u| u.is_object()) {
                out.push(StreamEvent::Usage(responses_usage(usage)));
            }
        };
        match text("/type").unwrap_or_default() {
            "response.output_text.delta" => {
                if let Some(delta) = text("/delta").filter(|d| !d.is_empty()) {
                    out.push(StreamEvent::TextDelta(delta.to_string()));
                }
            }
            "response.refusal.delta" => self.refusal.push_str(text("/delta").unwrap_or_default()),
            "response.output_item.done" => {
                if text("/item/type") == Some("function_call") {
                    let name = text("/item/name").unwrap_or_default().to_string();
                    if text("/item/status") == Some("incomplete") {
                        self.cut_call = Some(name);
                    } else {
                        let id = text("/item/call_id")
                            .map(str::to_string)
                            .unwrap_or_else(crate::db::new_id);
                        let arguments = text("/item/arguments").unwrap_or_default().to_string();
                        self.calls.push((id, name, arguments));
                    }
                }
            }
            "response.completed" => {
                usage();
                self.completed = true;
                return ControlFlow::Break(());
            }
            "response.incomplete" => {
                usage();
                self.failure = Some(match text("/response/incomplete_details/reason") {
                    Some("max_output_tokens") => turn_end::TOKEN_LIMIT.into(),
                    Some("content_filter") => turn_end::SAFETY_FILTER.into(),
                    Some(other) => turn_end::unknown_reason(other),
                    None => "La respuesta no se completó".into(),
                });
                return ControlFlow::Break(());
            }
            "response.failed" => {
                usage();
                let message = text("/response/error/message").unwrap_or("la respuesta falló");
                // El límite del plan de ChatGPT puede llegar a mitad.
                self.failure = Some(
                    text("/response/error/code")
                        .and_then(|code| {
                            super::chatgpt::plan_error(code, text("/response/error/param"))
                        })
                        .unwrap_or_else(|| turn_end::provider_error(message)),
                );
                return ControlFlow::Break(());
            }
            "error" => {
                let message = text("/message")
                    .or_else(|| text("/error/message"))
                    .unwrap_or("Error de streaming");
                self.failure = Some(turn_end::provider_error(message));
                return ControlFlow::Break(());
            }
            _ => {}
        }
        ControlFlow::Continue(())
    }

    fn finish(self, _out: &mut Vec<StreamEvent>) -> Result<Vec<ToolCall>, Failure> {
        if let Some(failure) = self.failure {
            return Err(Failure::Reason(failure));
        }
        if !self.completed {
            return Err(Failure::Unfinished);
        }
        if !self.refusal.is_empty() {
            return Err(refused(&self.refusal));
        }
        if let Some(name) = self.cut_call {
            return Err(turn_end::cut_call(&name));
        }
        self.calls
            .into_iter()
            .map(|(id, name, raw)| turn_end::text_call(id, name, &raw))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::turn_end::testing::{Reply, collect, run, run_dropped};

    // ---------------------------------------------------------- Chat Completions

    fn chunk(delta: Value, finish: Value) -> String {
        json!({ "choices": [{ "index": 0, "delta": delta, "finish_reason": finish }] }).to_string()
    }

    fn text_chunk(text: &str) -> String {
        chunk(json!({ "content": text }), Value::Null)
    }

    fn call_chunk(name: &str, arguments: &str) -> String {
        let call = json!({ "index": 0, "id": "call_1",
            "function": { "name": name, "arguments": arguments } });
        chunk(json!({ "tool_calls": [call] }), Value::Null)
    }

    fn finish(reason: &str) -> String {
        chunk(json!({}), json!(reason))
    }

    fn chat(events: &[&str]) -> Reply {
        run(ChatDecoder::default(), events)
    }

    #[test]
    fn chat_reply_with_done_is_complete() {
        let call = call_chunk("read_file", r#"{"path":"a.rs"}"#);
        let usage = r#"{"choices":[],"usage":{"prompt_tokens":4,"completion_tokens":2}}"#;
        let reply = chat(&[&text_chunk("Hola"), &call, &finish("tool_calls"), usage, "[DONE]"]);
        assert_eq!(reply.complete().text, "Hola");
        assert_eq!(reply.calls[0].arguments, json!({ "path": "a.rs" }));
        assert_eq!(reply.usage[0].output, 2);
        // Sin parámetros; y OpenRouter repite el motivo junto al uso.
        let call = call_chunk("update_todos", "");
        let stop = finish("stop");
        let reply = chat(&[&call, &stop, &stop, "[DONE]"]);
        assert_eq!(reply.complete().calls[0].arguments, json!({}));
        // `"error": null` no es un error.
        let null = r#"{"error":null,"choices":[{"delta":{"content":"x"},"finish_reason":"stop"}]}"#;
        chat(&[null, "[DONE]"]).complete();
    }

    #[test]
    fn chat_cuts_and_blocks_are_errors_without_tool_calls() {
        let text = text_chunk("Hola");
        let call = call_chunk("read_file", r#"{"path":"a.rs"}"#);
        for (reason, expected) in [
            ("length", turn_end::TOKEN_LIMIT),
            ("content_filter", turn_end::SAFETY_FILTER),
            ("error", "interrumpió"),
            ("motivo_nuevo", "motivo_nuevo"),
        ] {
            let end = finish(reason);
            let reply = chat(&[&text, &call, &end, "[DONE]"]);
            assert!(reply.failure().contains(expected), "{reason}: {reply:?}");
            assert_eq!(reply.text, "Hola");
        }
        // Un final normal posterior no tapa el corte.
        let reply = chat(&[&text, &finish("length"), &finish("stop"), "[DONE]"]);
        assert_eq!(reply.failure(), turn_end::TOKEN_LIMIT);
        // Error de OpenRouter a mitad de la respuesta.
        let error = r#"{"error":{"code":502,"message":"Provider disconnected"},"choices":[{"delta":{"content":""},"finish_reason":"error"}]}"#;
        let reply = chat(&[&text, &call, error]);
        assert!(reply.failure().contains("Provider disconnected"));
        let refusal = chunk(json!({ "refusal": "No puedo." }), Value::Null);
        let reply = chat(&[&refusal, &finish("stop"), "[DONE]"]);
        assert!(reply.failure().contains("No puedo."));
    }

    #[test]
    fn chat_stream_without_done_is_not_complete() {
        let text = text_chunk("Hola");
        let call = call_chunk("read_file", r#"{"path":"a.rs"}"#);
        let stop = finish("stop");
        for events in [
            &[][..],
            &[text.as_str()],
            &[&text, &call],
            &[&text, &call, &stop],
            // `[DONE]` cortado a medias.
            &[&text, &stop, "[DON"],
        ] {
            assert!(chat(events).failure().contains("se cerró antes"), "{events:?}");
        }
        let reply = run_dropped(ChatDecoder::default(), &[&text], "reset");
        assert!(reply.failure().contains("reset"));
        assert!(chat(&[&text, "[DONE]"]).failure().contains("sin indicar"));
    }

    #[test]
    fn chat_broken_arguments_never_run_as_empty_ones() {
        let stop = finish("tool_calls");
        for raw in [r#"{"path":"a"#, "[1]", "null"] {
            let call = call_chunk("read_file", raw);
            let reply = chat(&[&call, &stop, "[DONE]"]);
            assert!(reply.failure().contains("argumentos no válidos"), "{raw}");
        }
        let nameless = call_chunk("", "{}");
        assert!(chat(&[&nameless, &stop, "[DONE]"]).failure().contains("sin nombre"));
    }

    // ------------------------------------------------------------- Responses API

    const DELTA: &str = r#"{"type":"response.output_text.delta","delta":"Hola"}"#;

    fn item(arguments: &str, status: &str) -> String {
        json!({ "type": "response.output_item.done", "item": {
            "type": "function_call", "call_id": "call_1", "name": "read_file",
            "arguments": arguments, "status": status } })
        .to_string()
    }

    fn end(kind: &str, extra: Value) -> String {
        let mut response = json!({ "usage": { "input_tokens": 4, "output_tokens": 2 } });
        for (key, value) in extra.as_object().into_iter().flatten() {
            response[key.as_str()] = value.clone();
        }
        json!({ "type": kind, "response": response }).to_string()
    }

    fn responses(events: &[&str]) -> Reply {
        run(ResponsesDecoder::default(), events)
    }

    #[test]
    fn responses_reply_with_completed_is_complete() {
        let call = item(r#"{"path":"a.rs"}"#, "completed");
        let done = end("response.completed", json!({}));
        let reply = responses(&[DELTA, &call, &done]);
        assert_eq!(reply.complete().text, "Hola");
        assert_eq!(reply.calls[0].arguments, json!({ "path": "a.rs" }));
        assert_eq!(reply.usage[0].output, 2);
    }

    #[test]
    fn responses_cuts_and_blocks_are_errors_without_tool_calls() {
        let call = item(r#"{"path":"a.rs"}"#, "completed");
        for (reason, expected) in [
            ("max_output_tokens", turn_end::TOKEN_LIMIT),
            ("content_filter", turn_end::SAFETY_FILTER),
            ("max_messages", "max_messages"),
        ] {
            let details = json!({ "incomplete_details": { "reason": reason } });
            let done = end("response.incomplete", details);
            let reply = responses(&[DELTA, &call, &done]);
            assert!(reply.failure().contains(expected), "{reason}: {reply:?}");
            // Lo gastado se registra igual.
            assert_eq!(reply.usage[0].output, 2);
        }
        let failed = end("response.failed", json!({ "error": { "message": "boom" } }));
        assert!(responses(&[DELTA, &call, &failed]).failure().contains("boom"));
        let error = r#"{"type":"error","message":"roto"}"#;
        assert!(responses(&[DELTA, &call, error]).failure().contains("roto"));
        let refusal = r#"{"type":"response.refusal.delta","delta":"No puedo."}"#;
        let done = end("response.completed", json!({}));
        assert!(responses(&[refusal, &done]).failure().contains("No puedo."));
    }

    #[test]
    fn responses_stream_without_completed_is_not_complete() {
        let call = item(r#"{"path":"a.rs"}"#, "completed");
        for events in [
            &[][..],
            &[DELTA],
            &[DELTA, &call],
            &[DELTA, &call, "[DONE]"],
        ] {
            assert!(responses(events).failure().contains("se cerró antes"), "{events:?}");
        }
        let reply = run_dropped(ResponsesDecoder::default(), &[DELTA], "reset");
        assert!(reply.failure().contains("reset"));
    }

    #[test]
    fn responses_broken_or_cut_calls_never_run() {
        let done = end("response.completed", json!({}));
        for raw in [r#"{"path":"a"#, "[1]"] {
            let call = item(raw, "completed");
            assert!(responses(&[&call, &done]).failure().contains("argumentos no válidos"));
        }
        let call = item(r#"{"path":"a.rs"}"#, "incomplete");
        assert!(responses(&[&call, &done]).failure().contains("cortada"));
    }

    // ---------------------------------------------------------- sobre HTTP real

    /// Sirve una vez, en local, un cuerpo SSE y cierra la conexión sin más.
    fn serve_once(events: &[String]) -> String {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let body: String = events.iter().map(|e| format!("data: {e}\r\n\r\n")).collect();
        std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            // Se lee la petición entera antes de responder y cerrar.
            let mut request = Vec::new();
            let mut buffer = [0; 1024];
            while !request.ends_with(b"{}") {
                let read = socket.read(&mut buffer).unwrap();
                assert!(read > 0);
                request.extend_from_slice(&buffer[..read]);
            }
            let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\
                        Connection: close\r\n\r\n";
            socket.write_all(format!("{head}{body}").as_bytes()).unwrap();
        });
        url
    }

    #[tokio::test]
    async fn a_clean_close_over_http_is_not_a_complete_reply() {
        let chat = |url| chat_completions_stream(url, "x".into(), Vec::new(), json!({}));
        let call = call_chunk("read_file", r#"{"path":"a.rs"}"#);
        let mut events = vec![text_chunk("Hola"), call, finish("stop")];
        let reply = collect(chat(serve_once(&events))).await;
        assert!(reply.failure().contains("se cerró antes"));
        assert_eq!(reply.text, "Hola");
        events.push("[DONE]".into());
        let reply = collect(chat(serve_once(&events))).await;
        assert_eq!(reply.complete().calls.len(), 1);

        let url = serve_once(&[DELTA.to_string()]);
        let reply = collect(responses_stream(url, "x".into(), json!({}))).await;
        assert!(reply.failure().contains("se cerró antes"));
    }
}
