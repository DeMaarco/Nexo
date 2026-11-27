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

fn has(list: &Value, item: &str) -> bool {
    list.as_array()
        .is_some_and(|items| items.iter().any(|v| v.as_str() == Some(item)))
}

async fn refresh_model_cache() -> Result<usize, String> {
    let mut found = HashMap::new();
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
            let architecture = &model["architecture"];
            found.insert(
                id.to_string(),
                Capabilities {
                    supports_streaming: true,
                    supports_vision: has(&architecture["input_modalities"], "image"),
                    supports_tools: has(&model["supported_parameters"], "tools"),
                    supports_image_generation: has(&architecture["output_modalities"], "image"),
                },
            );
        }
    }
    let count = found.len();
    model_cache().lock().unwrap().extend(found);
    Ok(count)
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
            let mut builder = http()
                .post(format!("{BASE_URL}/images"))
                .bearer_auth(&api_key)
                .json(&json!({ "model": request.model, "prompt": request.prompt }));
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

    fn test_connection(&self) -> BoxFuture<'static, Result<String, String>> {
        let api_key = self.api_key.clone();
        Box::pin(async move {
            let value =
                send_json(http().get(format!("{BASE_URL}/key")).bearer_auth(&api_key)).await?;
            let label = value
                .pointer("/data/label")
                .and_then(Value::as_str)
                .unwrap_or("clave válida")
                .to_string();
            let models = refresh_model_cache().await.unwrap_or(0);
            Ok(format!("Conexión correcta: {label} ({models} modelos)"))
        })
    }
}
