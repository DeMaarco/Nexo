//! Cuenta de ChatGPT: la Responses API pagada con el plan del usuario, con el
//! token de [`super::chatgpt_auth`]. El bucle de agente y las herramientas son
//! los de Nexo, igual que con una API key.

use futures::StreamExt;
use futures::future::BoxFuture;
use futures::stream::BoxStream;
use reqwest::StatusCode;
use serde_json::Value;

use super::*;

const BASE_URL: &str = "https://api.openai.com/v1";
/// Página donde el usuario ve y gestiona el uso de su plan.
pub const USAGE_URL: &str = "https://chatgpt.com/settings/usage";

const NO_IMAGES: &str = "El plan de ChatGPT no permite generar imágenes desde apps externas. \
    Usa un proveedor con API key";

pub struct ChatGptProvider;

impl LlmProvider for ChatGptProvider {
    fn kind(&self) -> ProviderKind {
        ProviderKind::ChatGpt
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
        // El plan exige `store: false` y `stream: true` y rechaza parámetros
        // como `temperature` o `max_output_tokens`: el cuerpo no los lleva.
        let body = openai::build_responses_body(&request);
        Box::pin(async_stream::stream! {
            let response = match send(body).await {
                Ok(response) => response,
                Err(error) => {
                    yield StreamEvent::Error(error);
                    yield StreamEvent::Done;
                    return;
                }
            };
            let mut reply = openai::decode_responses(response);
            while let Some(event) = reply.next().await {
                yield event;
            }
        })
    }

    fn generate_image(
        &self,
        _request: ImageRequest,
    ) -> BoxFuture<'static, Result<ImageOutput, String>> {
        Box::pin(async { Err(NO_IMAGES.into()) })
    }

    fn list_models(&self) -> BoxFuture<'static, Result<Vec<ModelInfo>, String>> {
        Box::pin(async {
            let token = chatgpt_auth::access_token().await?;
            let response = http()
                .get(format!("{BASE_URL}/models"))
                .bearer_auth(token)
                .send()
                .await
                .map_err(|e| e.to_string())?;
            let value: Value = check(response)
                .await?
                .json()
                .await
                .map_err(|e| e.to_string())?;
            let models = parse_models(&value);
            if models.is_empty() {
                Err("Tu cuenta de ChatGPT no ofrece modelos para apps externas".into())
            } else {
                Ok(models)
            }
        })
    }
}

async fn send(body: Value) -> Result<reqwest::Response, String> {
    let token = chatgpt_auth::access_token().await?;
    let response = http()
        .post(format!("{BASE_URL}/responses"))
        .bearer_auth(token)
        .json(&body)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    check(response).await
}

async fn check(response: reqwest::Response) -> Result<reqwest::Response, String> {
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }
    let request_id = response
        .headers()
        .get("x-request-id")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let body = response.text().await.unwrap_or_default();
    Err(http_error(status, &body, request_id.as_deref()))
}

/// Los modelos que la cuenta puede usar, en el orden en que llegan. La
/// documentación sólo garantiza `slug`, `display_name` y `visibility`; el resto
/// de datos se aprovechan si vienen.
fn parse_models(value: &Value) -> Vec<ModelInfo> {
    value["models"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|m| m["visibility"] == "list")
        .filter_map(|model| {
            let id = model["slug"].as_str()?;
            let label = model["display_name"].as_str().unwrap_or(id);
            let mut info = ModelInfo::new(id, label);
            info.context_window = model["max_context_window"]
                .as_u64()
                .or_else(|| model["context_window"].as_u64())
                .map(|n| n as usize);
            info.efforts = model["supported_reasoning_levels"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|level| level["effort"].as_str().or_else(|| level.as_str()))
                .map(str::to_string)
                .collect();
            info.default_effort = model["default_reasoning_level"]
                .as_str()
                .map(str::to_string);
            // Sin esos datos, los mismos niveles que con una API key.
            if info.efforts.is_empty() && openai::is_reasoning_model(id) {
                info.efforts = openai::DEFAULT_EFFORTS.map(String::from).to_vec();
            }
            Some(info)
        })
        .collect()
}

/// Explicación de los errores propios del uso del plan (`error.code`).
pub(crate) fn plan_error(code: &str, param: Option<&str>) -> Option<String> {
    Some(match code {
        "subscription_sharing_usage_limit_exceeded" => {
            format!("Has alcanzado el límite de uso de tu plan de ChatGPT. Revísalo en {USAGE_URL}")
        }
        "subscription_sharing_usage_unavailable" | "subscription_sharing_user_unavailable" => {
            "OpenAI no puede comprobar el uso de tu plan ahora mismo. Inténtalo dentro de un \
             momento"
                .into()
        }
        "subscription_sharing_user_not_eligible" => {
            "Tu cuenta o tu plan de ChatGPT no permiten usarlo desde apps externas".into()
        }
        "subscription_sharing_unsupported_capability" => match param {
            Some(param) => format!(
                "El plan de ChatGPT no admite algo de esta petición ({param}). Prueba otro \
                 modelo o esfuerzo de razonamiento"
            ),
            None => "El plan de ChatGPT no admite algo de esta petición".into(),
        },
        "subscription_sharing_invalid_user" => {
            "OpenAI no reconoce la sesión. Vuelve a conectar la cuenta en Ajustes".into()
        }
        "subscription_sharing_route_not_supported"
        | "chatpass_v2_scope_not_authorized"
        | "chatpass_v2_invalid_authorization_context" => {
            format!("La autorización de Nexo no permite esta petición ({code})")
        }
        _ => return None,
    })
}

fn http_error(status: StatusCode, body: &str, request_id: Option<&str>) -> String {
    let value: Value = serde_json::from_str(body).unwrap_or_default();
    let param = value["error"]["param"].as_str();
    let mut message = value["error"]["code"]
        .as_str()
        .and_then(|code| plan_error(code, param))
        .unwrap_or_else(|| {
            // Los rechazos previos llegan como `{"detail": "…"}`.
            let detail = value["detail"]
                .as_str()
                .map(str::to_string)
                .unwrap_or_else(|| api_error_message(body));
            format!("HTTP {status}: {detail}")
        });
    if let Some(id) = request_id {
        message.push_str(&format!(" (petición {id})"));
    }
    message
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn only_listed_models_are_offered_in_order() {
        let models = parse_models(&json!({ "models": [
            { "slug": "gpt-6.2-sol", "display_name": "Sol", "visibility": "list" },
            { "slug": "interno", "visibility": "hide" },
            { "slug": "gpt-6.1-luna", "visibility": "list", "context_window": 200000,
              "supported_reasoning_levels": [{ "effort": "low" }, "high"],
              "default_reasoning_level": "low" },
        ] }));
        let ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, ["gpt-6.2-sol", "gpt-6.1-luna"]);
        assert_eq!(models[0].label, "Sol");
        assert_eq!(models[0].efforts, openai::DEFAULT_EFFORTS);
        assert_eq!(models[1].efforts, ["low", "high"]);
        assert_eq!(models[1].context_window, Some(200_000));
        assert!(models.iter().all(|m| m.chat && m.code && !m.image));
        assert!(parse_models(&json!({ "data": [] })).is_empty());
    }

    #[test]
    fn plan_errors_are_explained() {
        let limit = r#"{"error":{"code":"subscription_sharing_usage_limit_exceeded"}}"#;
        let message = http_error(StatusCode::TOO_MANY_REQUESTS, limit, Some("req_1"));
        assert!(message.contains(USAGE_URL) && message.contains("req_1"));
        let detail = http_error(StatusCode::FORBIDDEN, r#"{"detail":"región"}"#, None);
        assert_eq!(detail, "HTTP 403 Forbidden: región");
        let unsupported = r#"{"error":{"code":"subscription_sharing_unsupported_capability","param":"reasoning.effort"}}"#;
        assert!(
            http_error(StatusCode::BAD_REQUEST, unsupported, None).contains("reasoning.effort")
        );
        assert_eq!(plan_error("otro", None), None);
    }

    #[test]
    fn the_body_has_only_what_the_plan_accepts() {
        let body = openai::build_responses_body(&ChatRequest {
            model: "gpt-6.2-sol".into(),
            system: Some("instrucciones".into()),
            messages: vec![ChatMessage {
                role: Role::System,
                parts: vec![ContentPart::Text("nota".into())],
                tool_calls: Vec::new(),
                tool_call_id: None,
                tool_name: None,
            }],
            tools: vec![ToolSpec {
                name: "read_file",
                description: "Lee",
                parameters: json!({ "type": "object" }),
            }],
            effort: Some("high".into()),
        });
        let mut fields: Vec<&str> = body
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        fields.sort();
        assert_eq!(
            fields,
            [
                "input",
                "instructions",
                "model",
                "reasoning",
                "store",
                "stream",
                "tools"
            ]
        );
        assert_eq!(body["store"], false);
        assert_eq!(body["stream"], true);
        // No admite mensajes con el rol `system`.
        assert_eq!(body["input"][0]["role"], "developer");
        assert_eq!(body["tools"][0]["type"], "function");
    }
}
