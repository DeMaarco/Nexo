//! OpenRouter: router unificado multi-modelo (formato Chat Completions) con
//! capacidades dependientes del modelo y generación de imágenes condicional.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use base64::Engine;
use futures::future::BoxFuture;
use futures::stream::BoxStream;
use serde_json::{Value, json};

use super::*;

const BASE_URL: &str = "https://openrouter.ai/api/v1";

/// Capacidades por modelo obtenidas de `GET /models`.
fn model_cache() -> &'static Mutex<HashMap<String, Capabilities>> {
    static CACHE: OnceLock<Mutex<HashMap<String, Capabilities>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// `supported_parameters` de los modelos de imágenes, por id.
fn image_params_cache() -> &'static Mutex<HashMap<String, Vec<String>>> {
    static CACHE: OnceLock<Mutex<HashMap<String, Vec<String>>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Parámetros de generación que acepta un modelo de imágenes (si se conocen).
pub fn image_parameters(model: &str) -> Option<Vec<String>> {
    image_params_cache().lock().ok()?.get(model).cloned()
}

/// Si el modelo acepta imágenes de entrada (referencias). Sin datos se asume que sí.
pub fn accepts_image_input(model: &str) -> bool {
    model_cache()
        .lock()
        .ok()
        .and_then(|cache| cache.get(model).map(|c| c.supports_vision))
        .unwrap_or(true)
}

fn has(list: &Value, item: &str) -> bool {
    list.as_array()
        .is_some_and(|items| items.iter().any(|v| v.as_str() == Some(item)))
}

async fn refresh_model_cache() -> Result<Vec<ModelInfo>, String> {
    let mut found: HashMap<String, Capabilities> = HashMap::new();
    let mut listed: Vec<(i64, ModelInfo)> = Vec::new();
    for url in [
        format!("{BASE_URL}/models"),
        format!("{BASE_URL}/models?output_modalities=image"),
    ] {
        let value = send_json(http().get(url)).await?;
        for model in value
            .get("data")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let Some(id) = model.get("id").and_then(Value::as_str) else {
                continue;
            };
            if found.contains_key(id) {
                continue;
            }
            let architecture = &model["architecture"];
            let capabilities = Capabilities {
                supports_streaming: true,
                supports_vision: has(&architecture["input_modalities"], "image"),
                supports_tools: has(&model["supported_parameters"], "tools"),
                supports_image_generation: has(&architecture["output_modalities"], "image"),
            };
            found.insert(id.to_string(), capabilities);
            if capabilities.supports_image_generation
                && let Some(params) = model["supported_parameters"].as_array()
                && let Ok(mut cache) = image_params_cache().lock()
            {
                cache.insert(
                    id.to_string(),
                    params
                        .iter()
                        .filter_map(Value::as_str)
                        .map(String::from)
                        .collect(),
                );
            }
            let chat = has(&architecture["output_modalities"], "text");
            let image = capabilities.supports_image_generation;
            if chat || image {
                listed.push(
                    (model.get("created").and_then(Value::as_i64).unwrap_or(0), {
                        let label = model.get("name").and_then(Value::as_str).unwrap_or(id);
                        let mut info = ModelInfo::new(id, label);
                        info.context_window = model
                            .get("context_length")
                            .or_else(|| model.pointer("/top_provider/context_length"))
                            .and_then(Value::as_u64)
                            .map(|n| n as usize);
                        info.chat = chat && !id.contains("codex");
                        info.code = chat;
                        info.image = image;
                        // `supported_efforts`: null = todos; ausente = sin selección de esfuerzo.
                        let reasoning = &model["reasoning"];
                        if let Some(efforts) = reasoning.get("supported_efforts") {
                            info.efforts = match efforts.as_array() {
                                Some(list) => list
                                    .iter()
                                    .rev()
                                    .filter_map(Value::as_str)
                                    .map(String::from)
                                    .collect(),
                                None => ["low", "medium", "high"].map(String::from).to_vec(),
                            };
                        }
                        info.default_effort = reasoning
                            .get("default_effort")
                            .and_then(Value::as_str)
                            .map(String::from);
                        info
                    }),
                );
            }
        }
    }
    model_cache().lock().unwrap().extend(found);
    listed.sort_by(|a, b| b.0.cmp(&a.0));
    Ok(listed.into_iter().map(|(_, m)| m).collect())
}

pub struct OpenRouterProvider {
    api_key: String,
}

impl OpenRouterProvider {
    pub fn new(api_key: String) -> Self {
        Self { api_key }
    }

    fn headers() -> Vec<(&'static str, String)> {
        vec![("X-OpenRouter-Title", crate::APP_NAME.to_string())]
    }
}

impl LlmProvider for OpenRouterProvider {
    fn kind(&self) -> ProviderKind {
        ProviderKind::OpenRouter
    }

    fn capabilities(&self, model: &str) -> Capabilities {
        model_cache()
            .lock()
            .unwrap()
            .get(model)
            .copied()
            .unwrap_or(Capabilities {
                supports_streaming: true,
                supports_vision: false,
                supports_tools: true,
                supports_image_generation: false,
            })
    }

    fn prepare(&self) -> BoxFuture<'static, ()> {
        Box::pin(async {
            if model_cache().lock().unwrap().is_empty() {
                let _ = refresh_model_cache().await;
            }
        })
    }

    fn chat_stream(&self, request: ChatRequest) -> BoxStream<'static, StreamEvent> {
        let body = openai::build_chat_body(&request, "system");
        openai::chat_completions_stream(
            format!("{BASE_URL}/chat/completions"),
            self.api_key.clone(),
            Self::headers(),
            body,
        )
    }

    fn generate_image(
        &self,
        request: ImageRequest,
    ) -> BoxFuture<'static, Result<ImageOutput, String>> {
        let api_key = self.api_key.clone();
        Box::pin(async move {
            if !request.references.is_empty() {
                return edit_with_chat(&api_key, &request).await;
            }
            let mut body = json!({ "model": request.model, "prompt": request.prompt });
            for key in [
                "aspect_ratio",
                "resolution",
                "quality",
                "background",
                "output_format",
            ] {
                if let Some(value) = request.option(key) {
                    body[key] = Value::String(value.to_string());
                }
            }
            let mut builder = http()
                .post(format!("{BASE_URL}/images"))
                .bearer_auth(&api_key)
                .json(&body);
            for (name, value) in Self::headers() {
                builder = builder.header(name, value);
            }
            let value = send_json(builder).await?;
            let image = value
                .pointer("/data/0")
                .ok_or("La respuesta no contiene imágenes")?;
            if let Some(b64) = image.get("b64_json").and_then(Value::as_str) {
                if let Some(decoded) = decode_data_url(b64) {
                    return Ok(decoded);
                }
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(b64)
                    .map_err(|e| e.to_string())?;
                return Ok(ImageOutput {
                    bytes,
                    mime_type: image["media_type"]
                        .as_str()
                        .unwrap_or("image/png")
                        .to_string(),
                });
            }
            if let Some(url) = image.get("url").and_then(Value::as_str) {
                return openai::download_image(url).await;
            }
            Err("La respuesta no contiene datos de imagen".into())
        })
    }

    fn list_models(&self) -> BoxFuture<'static, Result<Vec<ModelInfo>, String>> {
        let api_key = self.api_key.clone();
        Box::pin(async move {
            // Valida la clave (el listado de modelos es público).
            send_json(http().get(format!("{BASE_URL}/key")).bearer_auth(&api_key)).await?;
            refresh_model_cache().await
        })
    }
}

/// Con imágenes de referencia se usa Chat Completions con salida de imagen
/// (`modalities`), que admite imágenes de entrada en el mensaje.
async fn edit_with_chat(api_key: &str, request: &ImageRequest) -> Result<ImageOutput, String> {
    let mut content: Vec<Value> = request
        .references
        .iter()
        .map(|r| json!({ "type": "image_url", "image_url": { "url": data_url(&r.mime_type, &r.base64()) } }))
        .collect();
    content.push(json!({ "type": "text", "text": request.prompt }));
    let mut body = json!({
        "model": request.model,
        "messages": [{ "role": "user", "content": content }],
        "modalities": ["image", "text"],
    });
    if let Some(ratio) = request.option("aspect_ratio").filter(|r| *r != "auto") {
        body["image_config"] = json!({ "aspect_ratio": ratio });
    }
    let mut builder = http()
        .post(format!("{BASE_URL}/chat/completions"))
        .bearer_auth(api_key)
        .json(&body);
    for (name, value) in OpenRouterProvider::headers() {
        builder = builder.header(name, value);
    }
    let value = send_json(builder).await?;
    let url = value
        .pointer("/choices/0/message/images/0/image_url/url")
        .and_then(Value::as_str)
        .ok_or("El modelo no devolvió ninguna imagen")?;
    match decode_data_url(url) {
        Some(output) => Ok(output),
        None => openai::download_image(url).await,
    }
}
