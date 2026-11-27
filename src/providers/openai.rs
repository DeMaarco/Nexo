//! OpenAI: Chat Completions con streaming, visión y tool calling, más
//! generación de imágenes (`/v1/images/generations`).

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
        let body = build_chat_body(&request, "developer");
        chat_completions_stream(
            format!("{BASE_URL}/chat/completions"),
            self.api_key.clone(),
            Vec::new(),
            body,
        )
    }

    fn generate_image(
        &self,
        request: ImageRequest,
    ) -> BoxFuture<'static, Result<ImageOutput, String>> {
        let api_key = self.api_key.clone();
        Box::pin(async move {
            // Los modelos GPT Image de primera generación sólo aceptan tamaños estándar.
            let size = if request.model.starts_with("gpt-image-1") {
                match request.size {
                    ImageSize::Square => "1024x1024",
                    ImageSize::Landscape => "1536x1024",
                    ImageSize::Portrait => "1024x1536",
                }
            } else {
                request.size.as_str()
            };
            let value = send_json(
                http()
                    .post(format!("{BASE_URL}/images/generations"))
                    .bearer_auth(&api_key)
                    .json(&json!({
                        "model": request.model,
                        "prompt": request.prompt,
                        "size": size,
                    })),
            )
            .await?;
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

    fn test_connection(&self) -> BoxFuture<'static, Result<String, String>> {
        let api_key = self.api_key.clone();
        Box::pin(async move {
            let value = send_json(
                http()
                    .get(format!("{BASE_URL}/models"))
                    .bearer_auth(&api_key),
            )
            .await?;
            let count = value
                .get("data")
                .and_then(Value::as_array)
                .map_or(0, Vec::len);
            Ok(format!("Conexión correcta ({count} modelos disponibles)"))
        })
    }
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
    });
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
