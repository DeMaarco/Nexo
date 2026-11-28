//! Anthropic: Messages API con streaming, visión y tool calling.
//! No genera imágenes (`supports_image_generation = false`).

use std::collections::HashMap;

use futures::StreamExt;
use futures::future::BoxFuture;
use futures::stream::BoxStream;
use serde_json::{Value, json};

use super::*;

const BASE_URL: &str = "https://api.anthropic.com/v1";
const API_VERSION: &str = "2026-10-21";
const MAX_TOKENS: u32 = 8192;

pub struct AnthropicProvider {
    api_key: String,
}

impl AnthropicProvider {
    pub fn new(api_key: String) -> Self {
        Self { api_key }
    }
}

impl LlmProvider for AnthropicProvider {
    fn kind(&self) -> ProviderKind {
        ProviderKind::Anthropic
    }

    fn capabilities(&self, _model: &str) -> Capabilities {
        Capabilities {
            supports_streaming: true,
            supports_vision: true,
            supports_tools: true,
            supports_image_generation: false,
        }
    }

    fn chat_stream(&self, request: ChatRequest) -> BoxStream<'static, StreamEvent> {
        let api_key = self.api_key.clone();
        let body = build_body(&request);
        Box::pin(async_stream::stream! {
            let response = http()
                .post(format!("{BASE_URL}/messages"))
                .header("x-api-key", &api_key)
                .header("anthropic-version", API_VERSION)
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

            // índice de bloque -> (id, nombre, json parcial)
            let mut tool_blocks: HashMap<u64, (String, String, String)> = HashMap::new();
            let mut usage = TokenUsage::default();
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
                let kind = data.get("type").and_then(Value::as_str).unwrap_or_default();
                let index = data.get("index").and_then(Value::as_u64).unwrap_or(0);
                match kind {
                    "message_start" => {
                        let u = &data["message"]["usage"];
                        let read = u["cache_read_input_tokens"].as_u64().unwrap_or(0);
                        let created = u["cache_creation_input_tokens"].as_u64().unwrap_or(0);
                        usage.input = u["input_tokens"].as_u64().unwrap_or(0) + read + created;
                        usage.cached = read;
                        usage.output = u["output_tokens"].as_u64().unwrap_or(0);
                    }
                    "message_delta" => {
                        if let Some(output) = data.pointer("/usage/output_tokens").and_then(Value::as_u64) {
                            usage.output = output;
                        }
                    }
                    "content_block_start" => {
                        let block = &data["content_block"];
                        if block.get("type").and_then(Value::as_str) == Some("tool_use") {
                            tool_blocks.insert(
                                index,
                                (
                                    block["id"].as_str().unwrap_or_default().to_string(),
                                    block["name"].as_str().unwrap_or_default().to_string(),
                                    String::new(),
                                ),
                            );
                        }
                    }
                    "content_block_delta" => {
                        let delta = &data["delta"];
                        match delta.get("type").and_then(Value::as_str) {
                            Some("text_delta") => {
                                if let Some(text) = delta["text"].as_str() {
                                    yield StreamEvent::TextDelta(text.to_string());
                                }
                            }
                            Some("input_json_delta") => {
                                if let (Some(block), Some(partial)) =
                                    (tool_blocks.get_mut(&index), delta["partial_json"].as_str())
                                {
                                    block.2.push_str(partial);
                                }
                            }
                            _ => {}
                        }
                    }
                    "content_block_stop" => {
                        if let Some((id, name, raw)) = tool_blocks.remove(&index) {
                            let arguments = if raw.trim().is_empty() {
                                json!({})
                            } else {
                                serde_json::from_str(&raw).unwrap_or_else(|_| json!({}))
                            };
                            yield StreamEvent::ToolCall(ToolCall {
                                id,
                                name,
                                arguments,
                                thought_signature: None,
                            });
                        }
                    }
                    "error" => {
                        let message = data
                            .pointer("/error/message")
                            .and_then(Value::as_str)
                            .unwrap_or("Error de streaming")
                            .to_string();
                        yield StreamEvent::Error(message);
                        break;
                    }
                    "message_stop" => break,
                    _ => {}
                }
            }
            if !usage.is_empty() {
                yield StreamEvent::Usage(usage);
            }
            yield StreamEvent::Done;
        })
    }

    fn generate_image(
        &self,
        _request: ImageRequest,
    ) -> BoxFuture<'static, Result<ImageOutput, String>> {
        Box::pin(async { Err("Anthropic no soporta generación de imágenes".to_string()) })
    }

    fn list_models(&self) -> BoxFuture<'static, Result<Vec<ModelInfo>, String>> {
        let api_key = self.api_key.clone();
        Box::pin(async move {
            let mut models = Vec::new();
            let mut after: Option<String> = None;
            loop {
                let mut request = http()
                    .get(format!("{BASE_URL}/models"))
                    .query(&[("limit", "1000")])
                    .header("x-api-key", &api_key)
                    .header("anthropic-version", API_VERSION);
                if let Some(after_id) = &after {
                    request = request.query(&[("after_id", after_id.as_str())]);
                }
                let value = send_json(request).await?;
                for model in value
                    .get("data")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    let Some(id) = model.get("id").and_then(Value::as_str) else {
                        continue;
                    };
                    let label = model
                        .get("display_name")
                        .and_then(Value::as_str)
                        .unwrap_or(id);
                    let mut info = ModelInfo::new(id, label);
                    info.context_window = model
                        .get("max_input_tokens")
                        .and_then(Value::as_u64)
                        .map(|n| n as usize);
                    // Niveles de esfuerzo que el modelo declara en sus capacidades.
                    let effort = &model["capabilities"]["effort"];
                    info.efforts = ["low", "medium", "high", "xhigh", "max"]
                        .into_iter()
                        .filter(|level| effort[*level]["supported"].as_bool() == Some(true))
                        .map(String::from)
                        .collect();
                    models.push(info);
                }
                let has_more = value
                    .get("has_more")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                after = value
                    .get("last_id")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                if !has_more || after.is_none() {
                    break;
                }
            }
            Ok(models)
        })
    }
}

fn build_body(request: &ChatRequest) -> Value {
    let mut messages: Vec<Value> = Vec::new();
    let mut system = request.system.clone().unwrap_or_default();

    for message in &request.messages {
        match message.role {
            Role::System => {
                if !system.is_empty() {
                    system.push_str("\n\n");
                }
                system.push_str(&message.text());
            }
            Role::User => {
                let content: Vec<Value> = message
                    .parts
                    .iter()
                    .map(|part| match part {
                        ContentPart::Text(text) => json!({ "type": "text", "text": text }),
                        ContentPart::Image {
                            mime_type,
                            data_base64,
                        } => json!({
                            "type": "image",
                            "source": {
                                "type": "base64",
                                "media_type": mime_type,
                                "data": data_base64,
                            }
                        }),
                    })
                    .collect();
                messages.push(json!({ "role": "user", "content": content }));
            }
            Role::Assistant => {
                let mut content = Vec::new();
                let text = message.text();
                if !text.is_empty() {
                    content.push(json!({ "type": "text", "text": text }));
                }
                for call in &message.tool_calls {
                    content.push(json!({
                        "type": "tool_use",
                        "id": call.id,
                        "name": call.name,
                        "input": call.arguments,
                    }));
                }
                if !content.is_empty() {
                    messages.push(json!({ "role": "assistant", "content": content }));
                }
            }
            Role::Tool => {
                let block = json!({
                    "type": "tool_result",
                    "tool_use_id": message.tool_call_id.clone().unwrap_or_default(),
                    "content": message.text(),
                });
                // Los resultados consecutivos van juntos en un único mensaje de usuario.
                let merged = messages.last_mut().is_some_and(|last| {
                    let is_results = last["role"] == "user"
                        && last["content"]
                            .as_array()
                            .is_some_and(|c| c.iter().all(|b| b["type"] == "tool_result"));
                    if is_results {
                        last["content"].as_array_mut().unwrap().push(block.clone());
                    }
                    is_results
                });
                if !merged {
                    messages.push(json!({ "role": "user", "content": [block] }));
                }
            }
        }
    }

    let mut body = json!({
        "model": request.model,
        "max_tokens": MAX_TOKENS,
        "messages": messages,
        "stream": true,
    });
    if !system.is_empty() {
        body["system"] = Value::String(system);
    }
    if let Some(effort) = &request.effort {
        body["output_config"] = json!({ "effort": effort });
    }
    if !request.tools.is_empty() {
        body["tools"] = request
            .tools
            .iter()
            .map(|tool| {
                json!({
                    "name": tool.name,
                    "description": tool.description,
                    "input_schema": tool.parameters,
                })
            })
            .collect();
    }
    body
}
