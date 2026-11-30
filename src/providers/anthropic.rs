//! Anthropic: Messages API con streaming, visión y tool calling.
//! No genera imágenes (`supports_image_generation = false`).

use std::collections::BTreeMap;
use std::ops::ControlFlow;

use futures::StreamExt;
use futures::future::BoxFuture;
use futures::stream::BoxStream;
use serde_json::{Value, json};

use super::turn_end::{Failure, SseDecoder};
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

            let mut reply = turn_end::decode(sse_events(response), Decoder::default());
            while let Some(event) = reply.next().await {
                yield event;
            }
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

/// Lee el stream de la Messages API. La respuesta está completa con
/// `message_stop` y un `stop_reason` de final normal.
#[derive(Default)]
struct Decoder {
    usage: TokenUsage,
    stop_reason: Option<String>,
    /// Llegó `message_stop`.
    ended: bool,
    error: Option<String>,
    /// Bloques `tool_use` abiertos: índice -> (id, nombre, json parcial).
    open: BTreeMap<u64, (String, String, String)>,
    /// Bloques cerrados, sin interpretar hasta saber cómo acaba la respuesta.
    calls: Vec<(String, String, String)>,
}

impl SseDecoder for Decoder {
    fn event(&mut self, data: &str, out: &mut Vec<StreamEvent>) -> ControlFlow<()> {
        let Ok(data) = serde_json::from_str::<Value>(data) else {
            return ControlFlow::Continue(());
        };
        let kind = data.get("type").and_then(Value::as_str).unwrap_or_default();
        let index = data.get("index").and_then(Value::as_u64).unwrap_or(0);
        match kind {
            "message_start" => {
                let u = &data["message"]["usage"];
                let read = u["cache_read_input_tokens"].as_u64().unwrap_or(0);
                let created = u["cache_creation_input_tokens"].as_u64().unwrap_or(0);
                self.usage.input = u["input_tokens"].as_u64().unwrap_or(0) + read + created;
                self.usage.cached = read;
                self.usage.output = u["output_tokens"].as_u64().unwrap_or(0);
            }
            "message_delta" => {
                if let Some(output) = data.pointer("/usage/output_tokens").and_then(Value::as_u64) {
                    self.usage.output = output;
                }
                if let Some(reason) = data.pointer("/delta/stop_reason").and_then(Value::as_str) {
                    self.stop_reason = Some(reason.to_string());
                }
            }
            "content_block_start" => {
                let block = &data["content_block"];
                if block.get("type").and_then(Value::as_str) == Some("tool_use") {
                    self.open.insert(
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
                            out.push(StreamEvent::TextDelta(text.to_string()));
                        }
                    }
                    Some("input_json_delta") => {
                        if let (Some(block), Some(partial)) =
                            (self.open.get_mut(&index), delta["partial_json"].as_str())
                        {
                            block.2.push_str(partial);
                        }
                    }
                    _ => {}
                }
            }
            "content_block_stop" => {
                if let Some(call) = self.open.remove(&index) {
                    self.calls.push(call);
                }
            }
            "error" => {
                let message = data
                    .pointer("/error/message")
                    .and_then(Value::as_str)
                    .unwrap_or("Error de streaming");
                self.error = Some(turn_end::provider_error(message));
                return ControlFlow::Break(());
            }
            "message_stop" => {
                self.ended = true;
                return ControlFlow::Break(());
            }
            _ => {}
        }
        ControlFlow::Continue(())
    }

    fn finish(self, out: &mut Vec<StreamEvent>) -> Result<Vec<ToolCall>, Failure> {
        if !self.usage.is_empty() {
            out.push(StreamEvent::Usage(self.usage));
        }
        if let Some(error) = self.error {
            return Err(Failure::Reason(error));
        }
        // El motivo de un corte vale más que lo que falte después de él.
        match self.stop_reason.as_deref() {
            None | Some("end_turn" | "tool_use" | "stop_sequence") => {}
            Some(reason) => {
                return Err(Failure::Reason(match reason {
                    "max_tokens" => turn_end::TOKEN_LIMIT.into(),
                    "model_context_window_exceeded" => turn_end::CONTEXT_LIMIT.into(),
                    "refusal" => turn_end::REFUSAL.into(),
                    "pause_turn" => "Anthropic pausó la respuesta antes de terminarla".into(),
                    other => turn_end::unknown_reason(other),
                }));
            }
        }
        if !self.ended {
            return Err(Failure::Unfinished);
        }
        if self.stop_reason.is_none() {
            return Err(turn_end::missing_reason());
        }
        if let Some((_, name, _)) = self.open.values().next() {
            return Err(turn_end::cut_call(name));
        }
        self.calls
            .into_iter()
            .map(|(id, name, raw)| turn_end::text_call(id, name, &raw))
            .collect()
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::turn_end::testing::{run, run_dropped};

    const START: &str = r#"{"type":"message_start","message":{"usage":{"input_tokens":10,"output_tokens":1}}}"#;
    const TEXT: &str = r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Hola"}}"#;
    const TOOL_START: &str = r#"{"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"toolu_1","name":"read_file","input":{}}}"#;
    const TOOL_STOP: &str = r#"{"type":"content_block_stop","index":1}"#;
    const STOP: &str = r#"{"type":"message_stop"}"#;

    fn arguments(partial: &str) -> String {
        json!({ "type": "content_block_delta", "index": 1,
            "delta": { "type": "input_json_delta", "partial_json": partial } })
        .to_string()
    }

    fn reason(reason: &str) -> String {
        json!({ "type": "message_delta", "delta": { "stop_reason": reason },
            "usage": { "output_tokens": 7 } })
        .to_string()
    }

    #[test]
    fn a_reply_with_its_final_event_is_complete() {
        let args = arguments(r#"{"path":"a.rs"}"#);
        let done = reason("tool_use");
        let reply = run(
            Decoder::default(),
            &[START, TEXT, TOOL_START, &args, TOOL_STOP, &done, STOP],
        );
        assert_eq!(reply.complete().text, "Hola");
        assert_eq!(reply.calls[0].arguments, json!({ "path": "a.rs" }));
        assert_eq!(reply.usage[0].output, 7);
        // Una herramienta sin parámetros no manda argumentos.
        let reply = run(Decoder::default(), &[TOOL_START, TOOL_STOP, &done, STOP]);
        assert_eq!(reply.complete().calls[0].arguments, json!({}));
        for ok in ["end_turn", "stop_sequence"] {
            run(Decoder::default(), &[TEXT, &reason(ok), STOP]).complete();
        }
    }

    #[test]
    fn cuts_and_blocks_are_errors_without_tool_calls() {
        let args = arguments(r#"{"path":"a.rs"}"#);
        for (stop, expected) in [
            ("max_tokens", turn_end::TOKEN_LIMIT),
            ("model_context_window_exceeded", turn_end::CONTEXT_LIMIT),
            ("refusal", turn_end::REFUSAL),
            ("pause_turn", "pausó"),
            ("motivo_nuevo", "motivo_nuevo"),
        ] {
            let done = reason(stop);
            let reply = run(
                Decoder::default(),
                &[START, TEXT, TOOL_START, &args, TOOL_STOP, &done, STOP],
            );
            assert!(reply.failure().contains(expected), "{stop}: {reply:?}");
            assert_eq!(reply.text, "Hola");
            // Lo gastado se registra igual.
            assert_eq!(reply.usage[0].output, 7);
        }
        // El límite de tokens parte los argumentos: se avisa del límite.
        let half = arguments(r#"{"path":"a"#);
        let done = reason("max_tokens");
        let reply = run(Decoder::default(), &[TOOL_START, &half, TOOL_STOP, &done, STOP]);
        assert_eq!(reply.failure(), turn_end::TOKEN_LIMIT);
    }

    #[test]
    fn a_stream_without_message_stop_is_not_complete() {
        let args = arguments(r#"{"path":"a.rs"}"#);
        let done = reason("end_turn");
        for events in [
            &[][..],
            &[START, TEXT],
            &[START, TEXT, TOOL_START, &args, TOOL_STOP],
            &[START, TEXT, &done],
        ] {
            let reply = run(Decoder::default(), events);
            assert!(reply.failure().contains("se cerró antes"), "{events:?}");
        }
        let reply = run_dropped(Decoder::default(), &[START, TEXT], "reset");
        assert!(reply.failure().contains("se cerró antes") && reply.failure().contains("reset"));
        assert!(run(Decoder::default(), &[TEXT, STOP]).failure().contains("sin indicar"));
        let error = r#"{"type":"error","error":{"type":"overloaded_error","message":"Overloaded"}}"#;
        let reply = run(Decoder::default(), &[TEXT, error]);
        assert!(reply.failure().contains("interrumpió") && reply.failure().contains("Overloaded"));
    }

    #[test]
    fn broken_arguments_never_run_as_empty_ones() {
        let done = reason("tool_use");
        for raw in [r#"{"path":"a"#, "[1]", "null", "texto"] {
            let args = arguments(raw);
            let reply = run(Decoder::default(), &[TOOL_START, &args, TOOL_STOP, &done, STOP]);
            assert!(reply.failure().contains("argumentos no válidos"), "{raw}");
        }
        // Un bloque que no se cerró.
        let args = arguments(r#"{"path":"a.rs"}"#);
        let reply = run(Decoder::default(), &[TOOL_START, &args, &done, STOP]);
        assert!(reply.failure().contains("cortada"));
    }
}
