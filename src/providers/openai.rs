//! OpenAI: Responses API con streaming, visión, tool calling y esfuerzo de
//! razonamiento (admite también los modelos `codex`), más generación de
//! imágenes (`/v1/images/generations`). El formato Chat Completions se conserva
//! para OpenRouter.

use std::collections::BTreeMap;

use base64::Engine;
use futures::StreamExt;
use futures::future::BoxFuture;
use futures::stream::BoxStream;
use serde_json::{Value, json};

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
                    let chat_only = id.contains("chat-latest") || id.starts_with("chatgpt-");
                    let reasoning = ["gpt-5", "gpt-6", "gpt-7", "o1", "o3", "o4"]
                        .iter()
                        .any(|p| id.starts_with(p))
                        && !chat_only;
                    (text || image).then(|| {
                        let mut info = ModelInfo::new(id.clone(), id);
                        info.chat = text && !codex;
                        info.code = text && !chat_only;
                        info.image = image;
                        if reasoning {
                            info.efforts = ["low", "medium", "high", "xhigh"]
                                .map(String::from)
                                .to_vec();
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

        let mut calls: BTreeMap<u64, PartialToolCall> = BTreeMap::new();
        let mut events = sse_events(response);
        while let Some(event) = events.next().await {
            let event = match event {
                Ok(e) => e,
                Err(e) => {
                    yield StreamEvent::Error(e);
                    break;
                }
            };
            if event.data == "[DONE]" {
                break;
            }
            let Ok(chunk) = serde_json::from_str::<Value>(&event.data) else {
                continue;
            };
            if let Some(error) = chunk.get("error") {
                let message = error
                    .get("message")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .unwrap_or_else(|| error.to_string());
                yield StreamEvent::Error(message);
                break;
            }
            // El último fragmento trae el uso (con `stream_options.include_usage`).
            if let Some(usage) = chunk.get("usage").filter(|u| u.is_object()) {
                yield StreamEvent::Usage(chat_usage(usage));
            }
            let Some(delta) = chunk.pointer("/choices/0/delta") else {
                continue;
            };
            if let Some(text) = delta.get("content").and_then(Value::as_str)
                && !text.is_empty()
            {
                yield StreamEvent::TextDelta(text.to_string());
            }
            if let Some(tool_calls) = delta.get("tool_calls").and_then(Value::as_array) {
                for call in tool_calls {
                    let index = call.get("index").and_then(Value::as_u64).unwrap_or(0);
                    let entry = calls.entry(index).or_default();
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
        }

        for (_, call) in calls {
            if call.name.is_empty() {
                continue;
            }
            let arguments = if call.arguments.trim().is_empty() {
                json!({})
            } else {
                serde_json::from_str(&call.arguments).unwrap_or_else(|_| json!({}))
            };
            yield StreamEvent::ToolCall(ToolCall {
                id: if call.id.is_empty() { crate::db::new_id() } else { call.id },
                name: call.name,
                arguments,
                thought_signature: None,
            });
        }
        yield StreamEvent::Done;
    })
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

        let mut events = sse_events(response);
        while let Some(event) = events.next().await {
            let event = match event {
                Ok(e) => e,
                Err(e) => {
                    yield StreamEvent::Error(e);
                    break;
                }
            };
            let Ok(data) = serde_json::from_str::<Value>(&event.data) else {
                continue;
            };
            match data.get("type").and_then(Value::as_str).unwrap_or_default() {
                "response.output_text.delta" => {
                    if let Some(delta) = data.get("delta").and_then(Value::as_str)
                        && !delta.is_empty()
                    {
                        yield StreamEvent::TextDelta(delta.to_string());
                    }
                }
                "response.output_item.done" => {
                    let item = &data["item"];
                    if item.get("type").and_then(Value::as_str) == Some("function_call") {
                        let raw = item.get("arguments").and_then(Value::as_str).unwrap_or("");
                        let arguments = if raw.trim().is_empty() {
                            json!({})
                        } else {
                            serde_json::from_str(raw).unwrap_or_else(|_| json!({}))
                        };
                        yield StreamEvent::ToolCall(ToolCall {
                            id: item
                                .get("call_id")
                                .and_then(Value::as_str)
                                .map(str::to_string)
                                .unwrap_or_else(crate::db::new_id),
                            name: item.get("name").and_then(Value::as_str).unwrap_or_default().to_string(),
                            arguments,
                            thought_signature: None,
                        });
                    }
                }
                "response.failed" | "response.incomplete" => {
                    let message = data
                        .pointer("/response/error/message")
                        .or_else(|| data.pointer("/response/incomplete_details/reason"))
                        .and_then(Value::as_str)
                        .unwrap_or("La respuesta no se completó")
                        .to_string();
                    yield StreamEvent::Error(message);
                    break;
                }
                "error" => {
                    let message = data
                        .get("message")
                        .or_else(|| data.pointer("/error/message"))
                        .and_then(Value::as_str)
                        .unwrap_or("Error de streaming")
                        .to_string();
                    yield StreamEvent::Error(message);
                    break;
                }
                "response.completed" => {
                    if let Some(usage) = data.pointer("/response/usage") {
                        yield StreamEvent::Usage(responses_usage(usage));
                    }
                    break;
                }
                _ => {}
            }
        }
        yield StreamEvent::Done;
    })
}
