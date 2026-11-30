//! Google Gemini: `streamGenerateContent` (SSE) con visión y function calling,
//! más generación de imágenes con `responseModalities: ["IMAGE"]`.

use std::ops::ControlFlow;

use base64::Engine;
use futures::StreamExt;
use futures::future::BoxFuture;
use futures::stream::BoxStream;
use serde_json::{Value, json};

use super::turn_end::{Failure, SseDecoder};
use super::*;

const BASE_URL: &str = "https://generativelanguage.googleapis.com/v1beta";
/// Prefijo para IDs generados localmente cuando la API no devuelve uno.
pub(super) const LOCAL_ID_PREFIX: &str = "local-";

pub struct GeminiProvider {
    api_key: String,
}

impl GeminiProvider {
    pub fn new(api_key: String) -> Self {
        Self { api_key }
    }
}

impl LlmProvider for GeminiProvider {
    fn kind(&self) -> ProviderKind {
        ProviderKind::Gemini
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
        let api_key = self.api_key.clone();
        let url = format!(
            "{BASE_URL}/models/{}:streamGenerateContent?alt=sse",
            request.model
        );
        let body = build_body(&request);
        Box::pin(async_stream::stream! {
            let response = http()
                .post(url)
                .header("x-goog-api-key", &api_key)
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
        request: ImageRequest,
    ) -> BoxFuture<'static, Result<ImageOutput, String>> {
        let api_key = self.api_key.clone();
        Box::pin(async move {
            let mut image_config = json!({
                "aspectRatio": request
                    .option("aspect_ratio")
                    .unwrap_or(request.size.aspect_ratio()),
            });
            if let Some(size) = request.option("image_size") {
                image_config["imageSize"] = Value::String(size.to_string());
            }
            // Las imágenes de referencia van delante del texto, en la misma petición.
            let mut parts: Vec<Value> = request
                .references
                .iter()
                .map(|r| json!({ "inlineData": { "mimeType": r.mime_type, "data": r.base64() } }))
                .collect();
            parts.push(json!({ "text": request.prompt }));
            let mut generation = json!({
                "responseModalities": ["IMAGE"],
                "imageConfig": image_config
            });
            if let Some(seed) = request.option("seed").and_then(|s| s.trim().parse::<i64>().ok()) {
                generation["seed"] = json!(seed);
            }
            let body = json!({
                "contents": [{ "parts": parts }],
                "generationConfig": generation
            });
            let value = send_json(
                http()
                    .post(format!(
                        "{BASE_URL}/models/{}:generateContent",
                        request.model
                    ))
                    .header("x-goog-api-key", &api_key)
                    .json(&body),
            )
            .await?;
            let parts = value
                .pointer("/candidates/0/content/parts")
                .and_then(Value::as_array)
                .ok_or("La respuesta no contiene contenido")?;
            for part in parts {
                if let Some(inline) = part.get("inlineData") {
                    let data = inline["data"].as_str().unwrap_or_default();
                    let bytes = base64::engine::general_purpose::STANDARD
                        .decode(data)
                        .map_err(|e| e.to_string())?;
                    return Ok(ImageOutput {
                        bytes,
                        mime_type: inline["mimeType"]
                            .as_str()
                            .unwrap_or("image/png")
                            .to_string(),
                    });
                }
            }
            Err("El modelo no devolvió ninguna imagen".into())
        })
    }

    fn list_models(&self) -> BoxFuture<'static, Result<Vec<ModelInfo>, String>> {
        let api_key = self.api_key.clone();
        Box::pin(async move {
            let mut models = Vec::new();
            let mut page_token: Option<String> = None;
            loop {
                let mut request = http()
                    .get(format!("{BASE_URL}/models"))
                    .query(&[("pageSize", "1000")])
                    .header("x-goog-api-key", &api_key);
                if let Some(token) = &page_token {
                    request = request.query(&[("pageToken", token.as_str())]);
                }
                let value = send_json(request).await?;
                for model in value
                    .get("models")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    let Some(name) = model.get("name").and_then(Value::as_str) else {
                        continue;
                    };
                    let id = name.trim_start_matches("models/").to_string();
                    let generates = model
                        .get("supportedGenerationMethods")
                        .and_then(Value::as_array)
                        .is_some_and(|m| m.iter().any(|v| v.as_str() == Some("generateContent")));
                    if !generates || is_auxiliary_model(&id) {
                        continue;
                    }
                    let image = id.contains("image") || id.contains("nano-banana");
                    let label = model
                        .get("displayName")
                        .and_then(Value::as_str)
                        .unwrap_or(&id)
                        .to_string();
                    let thinking = model.get("thinking").and_then(Value::as_bool) == Some(true);
                    let mut info = ModelInfo::new(id, label);
                    info.context_window = model
                        .get("inputTokenLimit")
                        .and_then(Value::as_u64)
                        .map(|n| n as usize);
                    info.chat = !image;
                    info.code = !image;
                    info.image = image;
                    if thinking {
                        info.efforts = ["low", "medium", "high"].map(String::from).to_vec();
                    }
                    models.push(info);
                }
                page_token = value
                    .get("nextPageToken")
                    .and_then(Value::as_str)
                    .filter(|t| !t.is_empty())
                    .map(str::to_string);
                if page_token.is_none() {
                    break;
                }
            }
            Ok(models)
        })
    }
}

/// Lee el stream de `streamGenerateContent`. No hay evento de cierre: la
/// respuesta está completa si un fragmento trae `finishReason: STOP`.
#[derive(Default)]
struct Decoder {
    usage: TokenUsage,
    finish_reason: Option<String>,
    error: Option<String>,
    calls: Vec<ToolCall>,
    /// Nombre de una llamada que no se puede ejecutar.
    invalid_call: Option<String>,
}

impl SseDecoder for Decoder {
    fn event(&mut self, data: &str, out: &mut Vec<StreamEvent>) -> ControlFlow<()> {
        let Ok(chunk) = serde_json::from_str::<Value>(data) else {
            return ControlFlow::Continue(());
        };
        // Cada fragmento trae el uso acumulado; vale el último.
        if let Some(meta) = chunk.get("usageMetadata") {
            let count = |key: &str| meta.get(key).and_then(Value::as_u64).unwrap_or(0);
            let thoughts = count("thoughtsTokenCount");
            self.usage = TokenUsage {
                input: count("promptTokenCount"),
                cached: count("cachedContentTokenCount"),
                output: count("candidatesTokenCount") + thoughts,
                reasoning: thoughts,
                cost_usd: None,
            };
        }
        if let Some(error) = chunk.get("error") {
            let message = error["message"].as_str().unwrap_or("Error de streaming");
            self.error = Some(turn_end::provider_error(message));
            return ControlFlow::Break(());
        }
        if let Some(reason) = chunk
            .pointer("/promptFeedback/blockReason")
            .and_then(Value::as_str)
            .filter(|r| *r != "BLOCK_REASON_UNSPECIFIED")
        {
            self.error = Some(format!(
                "Gemini bloqueó la solicitud por sus filtros de contenido ({reason})"
            ));
            return ControlFlow::Break(());
        }
        // Se sigue leyendo tras el motivo; uno de corte no se olvida.
        if let Some(reason) = chunk
            .pointer("/candidates/0/finishReason")
            .and_then(Value::as_str)
            .filter(|r| *r != "FINISH_REASON_UNSPECIFIED")
            && self.finish_reason.as_deref().is_none_or(|r| r == "STOP")
        {
            self.finish_reason = Some(reason.to_string());
        }
        let parts = chunk
            .pointer("/candidates/0/content/parts")
            .and_then(Value::as_array)
            .into_iter()
            .flatten();
        for part in parts {
            if part.get("thought").and_then(Value::as_bool) == Some(true) {
                continue;
            }
            if let Some(text) = part.get("text").and_then(Value::as_str)
                && !text.is_empty()
            {
                out.push(StreamEvent::TextDelta(text.to_string()));
            }
            if let Some(call) = part.get("functionCall") {
                let name = call["name"].as_str().unwrap_or_default().to_string();
                // Sin `args`, la herramienta no tiene parámetros.
                let arguments = match call.get("args") {
                    None | Some(Value::Null) => json!({}),
                    Some(args) => args.clone(),
                };
                if name.is_empty() || !arguments.is_object() {
                    self.invalid_call = Some(name);
                    continue;
                }
                let id = call
                    .get("id")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("{LOCAL_ID_PREFIX}{}", crate::db::new_id()));
                self.calls.push(ToolCall {
                    id,
                    name,
                    arguments,
                    thought_signature: part
                        .get("thoughtSignature")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                });
            }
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
        match self.finish_reason.as_deref() {
            None => Err(Failure::Unfinished),
            Some("STOP") => match self.invalid_call {
                Some(name) => Err(turn_end::invalid_call(&name)),
                None => Ok(self.calls),
            },
            Some(reason) => Err(Failure::Reason(stop_message(reason))),
        }
    }
}

/// Motivo por el que Gemini dejó la respuesta sin terminar.
fn stop_message(reason: &str) -> String {
    match reason {
        "MAX_TOKENS" | "CONTINUATION" => turn_end::TOKEN_LIMIT.into(),
        "SAFETY" | "BLOCKLIST" | "PROHIBITED_CONTENT" | "SPII" | "IMAGE_SAFETY"
        | "IMAGE_PROHIBITED_CONTENT" | "ESCALATION" => {
            format!("{} ({reason})", turn_end::SAFETY_FILTER)
        }
        "RECITATION" | "IMAGE_RECITATION" => {
            format!("Gemini cortó la respuesta porque repetía texto de otras fuentes ({reason})")
        }
        "LANGUAGE" => "Gemini cortó la respuesta: no admite ese idioma".into(),
        "MALFORMED_FUNCTION_CALL" | "UNEXPECTED_TOOL_CALL" | "TOO_MANY_TOOL_CALLS" => format!(
            "Gemini cortó la respuesta por una llamada a herramienta no válida ({reason}); \
             no se ha ejecutado ninguna"
        ),
        other => turn_end::unknown_reason(other),
    }
}

fn build_body(request: &ChatRequest) -> Value {
    let mut contents: Vec<Value> = Vec::new();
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
                let parts: Vec<Value> = message
                    .parts
                    .iter()
                    .map(|part| match part {
                        ContentPart::Text(text) => json!({ "text": text }),
                        ContentPart::Image {
                            mime_type,
                            data_base64,
                        } => json!({
                            "inlineData": { "mimeType": mime_type, "data": data_base64 }
                        }),
                    })
                    .collect();
                contents.push(json!({ "role": "user", "parts": parts }));
            }
            Role::Assistant => {
                let mut parts = Vec::new();
                let text = message.text();
                if !text.is_empty() {
                    parts.push(json!({ "text": text }));
                }
                for call in &message.tool_calls {
                    let mut function_call = json!({ "name": call.name, "args": call.arguments });
                    if !call.id.starts_with(LOCAL_ID_PREFIX) {
                        function_call["id"] = Value::String(call.id.clone());
                    }
                    let mut part = json!({ "functionCall": function_call });
                    if let Some(signature) = &call.thought_signature {
                        part["thoughtSignature"] = Value::String(signature.clone());
                    }
                    parts.push(part);
                }
                if !parts.is_empty() {
                    contents.push(json!({ "role": "model", "parts": parts }));
                }
            }
            Role::Tool => {
                let id = message.tool_call_id.clone().unwrap_or_default();
                let mut response = json!({
                    "name": message.tool_name.clone().unwrap_or_default(),
                    "response": { "result": message.text() },
                });
                if !id.is_empty() && !id.starts_with(LOCAL_ID_PREFIX) {
                    response["id"] = Value::String(id);
                }
                let part = json!({ "functionResponse": response });
                let merged = contents.last_mut().is_some_and(|last| {
                    let is_responses = last["role"] == "user"
                        && last["parts"]
                            .as_array()
                            .is_some_and(|p| p.iter().all(|x| x.get("functionResponse").is_some()));
                    if is_responses {
                        last["parts"].as_array_mut().unwrap().push(part.clone());
                    }
                    is_responses
                });
                if !merged {
                    contents.push(json!({ "role": "user", "parts": [part] }));
                }
            }
        }
    }

    let mut body = json!({ "contents": contents });
    if let Some(effort) = &request.effort {
        body["generationConfig"] = json!({ "thinkingConfig": { "thinkingLevel": effort } });
    }
    if !system.is_empty() {
        body["systemInstruction"] = json!({ "parts": [{ "text": system }] });
    }
    if !request.tools.is_empty() {
        let declarations: Vec<Value> = request
            .tools
            .iter()
            .map(|tool| {
                json!({
                    "name": tool.name,
                    "description": tool.description,
                    "parametersJsonSchema": tool.parameters,
                })
            })
            .collect();
        body["tools"] = json!([{ "functionDeclarations": declarations }]);
    }
    body
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::turn_end::testing::{Reply, run, run_dropped};

    fn chunk(parts: Value, finish: Option<&str>) -> String {
        let mut candidate = json!({ "content": { "parts": parts } });
        if let Some(reason) = finish {
            candidate["finishReason"] = json!(reason);
        }
        json!({ "candidates": [candidate],
            "usageMetadata": { "promptTokenCount": 4, "candidatesTokenCount": 2 } })
        .to_string()
    }

    fn text(finish: Option<&str>) -> String {
        chunk(json!([{ "text": "Hola" }]), finish)
    }

    fn call(function: Value, finish: Option<&str>) -> String {
        chunk(json!([{ "functionCall": function }]), finish)
    }

    fn read_file() -> Value {
        json!({ "name": "read_file", "args": { "path": "a.rs" } })
    }

    fn gemini(events: &[&str]) -> Reply {
        run(Decoder::default(), events)
    }

    #[test]
    fn a_reply_with_stop_is_complete() {
        let reply = gemini(&[&text(None), &call(read_file(), Some("STOP"))]);
        assert_eq!(reply.complete().text, "Hola");
        assert_eq!(reply.calls[0].arguments, json!({ "path": "a.rs" }));
        assert_eq!(reply.usage[0].output, 2);
        let reply = gemini(&[&call(json!({ "name": "update_todos" }), Some("STOP"))]);
        assert_eq!(reply.complete().calls[0].arguments, json!({}));
        // Tras el final, un corte de red ya no importa.
        run_dropped(Decoder::default(), &[&text(Some("STOP"))], "reset").complete();
    }

    #[test]
    fn cuts_and_blocks_are_errors_without_tool_calls() {
        for (reason, expected) in [
            ("MAX_TOKENS", turn_end::TOKEN_LIMIT),
            ("SAFETY", turn_end::SAFETY_FILTER),
            ("PROHIBITED_CONTENT", turn_end::SAFETY_FILTER),
            ("RECITATION", "otras fuentes"),
            ("MALFORMED_FUNCTION_CALL", "no válida"),
            ("OTHER", "OTHER"),
        ] {
            let end = chunk(json!([]), Some(reason));
            let reply = gemini(&[&text(None), &call(read_file(), None), &end]);
            assert!(reply.failure().contains(expected), "{reason}: {reply:?}");
            assert_eq!(reply.text, "Hola");
            // Lo gastado se registra igual.
            assert_eq!(reply.usage[0].output, 2);
        }
        // Un `STOP` posterior no tapa el corte.
        let reply = gemini(&[&text(Some("MAX_TOKENS")), &text(Some("STOP"))]);
        assert_eq!(reply.failure(), turn_end::TOKEN_LIMIT);
        let blocked = r#"{"promptFeedback":{"blockReason":"SAFETY"}}"#;
        assert!(gemini(&[blocked]).failure().contains("bloqueó la solicitud"));
        let error = r#"{"error":{"message":"boom"}}"#;
        let reply = gemini(&[&call(read_file(), None), error]);
        assert!(reply.failure().contains("boom"));
    }

    #[test]
    fn a_stream_without_finish_reason_is_not_complete() {
        let half = text(None);
        let pending = call(read_file(), None);
        let unspecified = text(Some("FINISH_REASON_UNSPECIFIED"));
        for events in [
            &[][..],
            &[half.as_str()],
            &[&half, &pending],
            &[&unspecified],
        ] {
            assert!(gemini(events).failure().contains("se cerró antes"), "{events:?}");
        }
        let reply = run_dropped(Decoder::default(), &[&half], "reset");
        assert!(reply.failure().contains("reset"));
    }

    #[test]
    fn broken_calls_stop_every_call() {
        for broken in [
            json!({ "name": "read_file", "args": "a.rs" }),
            json!({ "name": "read_file", "args": [1] }),
            json!({ "args": {} }),
        ] {
            let reply = gemini(&[&call(read_file(), None), &call(broken, Some("STOP"))]);
            assert!(reply.failure().contains("no se ha ejecutado ninguna"));
        }
    }
}
