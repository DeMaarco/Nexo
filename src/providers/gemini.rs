//! Google Gemini: `streamGenerateContent` (SSE) con visión y function calling,
//! más generación de imágenes con `responseModalities: ["IMAGE"]`.

use base64::Engine;
use futures::StreamExt;
use futures::future::BoxFuture;
use futures::stream::BoxStream;
use serde_json::{Value, json};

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
                let Ok(chunk) = serde_json::from_str::<Value>(&event.data) else {
                    continue;
                };
                // Cada fragmento trae el uso acumulado; vale el último.
                if let Some(meta) = chunk.get("usageMetadata") {
                    let count = |key: &str| meta.get(key).and_then(Value::as_u64).unwrap_or(0);
                    let thoughts = count("thoughtsTokenCount");
                    usage = TokenUsage {
                        input: count("promptTokenCount"),
                        cached: count("cachedContentTokenCount"),
                        output: count("candidatesTokenCount") + thoughts,
                        reasoning: thoughts,
                        cost_usd: None,
                    };
                }
                if let Some(error) = chunk.get("error") {
                    let message = error["message"].as_str().unwrap_or("Error de streaming").to_string();
                    yield StreamEvent::Error(message);
                    break;
                }
                if let Some(reason) = chunk.pointer("/promptFeedback/blockReason").and_then(Value::as_str) {
                    yield StreamEvent::Error(format!("Solicitud bloqueada: {reason}"));
                    break;
                }
                let parts = chunk
                    .pointer("/candidates/0/content/parts")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                for part in parts {
                    if part.get("thought").and_then(Value::as_bool) == Some(true) {
                        continue;
                    }
                    if let Some(text) = part.get("text").and_then(Value::as_str)
                        && !text.is_empty()
                    {
                        yield StreamEvent::TextDelta(text.to_string());
                    }
                    if let Some(call) = part.get("functionCall") {
                        let id = call
                            .get("id")
                            .and_then(Value::as_str)
                            .map(str::to_string)
                            .unwrap_or_else(|| format!("{LOCAL_ID_PREFIX}{}", crate::db::new_id()));
                        yield StreamEvent::ToolCall(ToolCall {
                            id,
                            name: call["name"].as_str().unwrap_or_default().to_string(),
                            arguments: call.get("args").cloned().unwrap_or_else(|| json!({})),
                            thought_signature: part
                                .get("thoughtSignature")
                                .and_then(Value::as_str)
                                .map(str::to_string),
                        });
                    }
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
