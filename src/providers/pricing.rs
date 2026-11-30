//! Precios por modelo para el panel de Gasto, en dólares por millón de tokens.
//!
//! Orden de preferencia: precio puesto a mano, coste que informa el proveedor
//! (OpenRouter lo da en cada respuesta) y catálogo público de OpenRouter, que
//! publica el precio de casi todos los modelos de OpenAI, Anthropic y Google.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use serde_json::Value;

use crate::db::models::{ModelPrice, ProviderKind, UsageEvent};

const CATALOG_URL: &str = "https://openrouter.ai/api/v1/models";

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Price {
    pub input: f64,
    pub cached: f64,
    pub output: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PriceSource {
    Manual,
    OpenRouter,
}

impl PriceSource {
    pub fn label(self) -> &'static str {
        match self {
            PriceSource::Manual => "Manual",
            PriceSource::OpenRouter => "OpenRouter",
        }
    }
}

/// id de OpenRouter (`proveedor/modelo`) -> precio.
fn catalog() -> &'static Mutex<HashMap<String, Price>> {
    static CATALOG: OnceLock<Mutex<HashMap<String, Price>>> = OnceLock::new();
    CATALOG.get_or_init(|| Mutex::new(HashMap::new()))
}

pub fn catalog_loaded() -> bool {
    catalog().lock().is_ok_and(|c| !c.is_empty())
}

/// Descarga el catálogo público de precios de OpenRouter (sin clave).
pub async fn refresh_catalog() -> Result<usize, String> {
    let value = super::send_json(super::http().get(CATALOG_URL)).await?;
    let per_million = |pricing: &Value, key: &str| {
        pricing
            .get(key)
            .and_then(|v| v.as_str().and_then(|s| s.parse::<f64>().ok()).or(v.as_f64()))
            .filter(|p| *p >= 0.)
            .map(|p| p * 1_000_000.)
    };
    let mut prices = HashMap::new();
    for model in value
        .get("data")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let (Some(id), Some(pricing)) = (model.get("id").and_then(Value::as_str), model.get("pricing"))
        else {
            continue;
        };
        let (Some(input), Some(output)) =
            (per_million(pricing, "prompt"), per_million(pricing, "completion"))
        else {
            continue;
        };
        prices.insert(
            id.to_string(),
            Price {
                input,
                cached: per_million(pricing, "input_cache_read").unwrap_or(input),
                output,
            },
        );
    }
    let count = prices.len();
    if let Ok(mut catalog) = catalog().lock() {
        *catalog = prices;
    }
    Ok(count)
}

/// Nombre comparable entre proveedores: sin prefijo, variante, fecha ni signos.
/// `claude-sonnet-4-5-20250929` y `anthropic/claude-sonnet-4.5` dan lo mismo.
pub fn normalize(model: &str) -> String {
    let base = model.rsplit('/').next().unwrap_or(model);
    let base = base.split(':').next().unwrap_or(base).to_ascii_lowercase();
    // Fecha final: -20250929 o -2025-09-29.
    let parts: Vec<&str> = base.split('-').collect();
    let mut keep = parts.len();
    if keep > 1 && parts[keep - 1].len() == 8 && parts[keep - 1].chars().all(|c| c.is_ascii_digit()) {
        keep -= 1;
    } else if keep > 3
        && parts[keep - 3].len() == 4
        && parts[keep - 2].len() == 2
        && parts[keep - 1].len() == 2
        && parts[keep - 3..].iter().all(|p| p.chars().all(|c| c.is_ascii_digit()))
    {
        keep -= 3;
    }
    parts[..keep]
        .join("-")
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect()
}

fn vendor(provider: ProviderKind) -> Option<&'static str> {
    match provider {
        ProviderKind::OpenAi => Some("openai/"),
        ProviderKind::Anthropic => Some("anthropic/"),
        ProviderKind::Gemini => Some("google/"),
        ProviderKind::OpenRouter | ProviderKind::ChatGpt | ProviderKind::GoogleAccount => None,
    }
}

fn catalog_price(provider: ProviderKind, model: &str) -> Option<Price> {
    let catalog = catalog().lock().ok()?;
    if provider == ProviderKind::OpenRouter {
        return catalog.get(model).copied();
    }
    let prefix = vendor(provider)?;
    let wanted = normalize(model);
    // Varias entradas pueden coincidir (variantes «:thinking», fechas…): se elige
    // siempre la misma, primero la base sin variante y la de id más corto.
    catalog
        .iter()
        .filter(|(id, _)| id.starts_with(prefix) && normalize(id) == wanted)
        .min_by_key(|(id, _)| (id.contains(':'), id.len(), id.to_string()))
        .map(|(_, price)| *price)
}

/// Precio de un modelo. Las cuentas (ChatGPT, Google) no tienen precio por token (va en el plan).
pub fn price_for(
    provider: ProviderKind,
    model: &str,
    manual: &[ModelPrice],
) -> Option<(Price, PriceSource)> {
    if provider.uses_account() {
        return None;
    }
    if let Some(p) = manual
        .iter()
        .find(|p| p.provider == provider.as_str() && p.model == model)
    {
        return Some((
            Price {
                input: p.input,
                cached: p.cached,
                output: p.output,
            },
            PriceSource::Manual,
        ));
    }
    catalog_price(provider, model).map(|p| (p, PriceSource::OpenRouter))
}

/// Coste de un evento: el que informó el proveedor o el estimado con su precio.
/// `None` si no hay forma de saberlo.
pub fn event_cost(event: &UsageEvent, manual: &[ModelPrice]) -> Option<f64> {
    if let Some(cost) = event.cost_usd {
        return Some(cost);
    }
    let provider = ProviderKind::parse(&event.provider)?;
    let (price, _) = price_for(provider, &event.model, manual)?;
    let uncached = event.input.saturating_sub(event.cached) as f64;
    Some(
        (uncached * price.input + event.cached as f64 * price.cached + event.output as f64 * price.output)
            / 1_000_000.,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_match_across_providers() {
        assert_eq!(normalize("claude-sonnet-4-5-20250929"), normalize("anthropic/claude-sonnet-4.5"));
        assert_eq!(normalize("gpt-4.1-2025-04-14"), normalize("openai/gpt-4.1"));
        assert_eq!(normalize("models/gemini-2.5-flash"), normalize("google/gemini-2.5-flash"));
        assert_eq!(normalize("deepseek/deepseek-r1:free"), "deepseekr1");
        assert_ne!(normalize("gpt-4.1-mini"), normalize("gpt-4.1"));
    }

    #[test]
    fn catalog_prefers_the_base_variant() {
        let price = |input: f64| Price {
            input,
            cached: input,
            output: input,
        };
        {
            let mut catalog = catalog().lock().unwrap();
            catalog.insert("anthropic/claude-test-9.9:batch".into(), price(1.5));
            catalog.insert("anthropic/claude-test-9.9".into(), price(3.));
        }
        for _ in 0..5 {
            assert_eq!(
                catalog_price(ProviderKind::Anthropic, "claude-test-9-9-20990101").map(|p| p.input),
                Some(3.)
            );
        }
    }

    #[test]
    fn manual_price_and_reported_cost() {
        let manual = vec![ModelPrice {
            provider: "openai".into(),
            model: "gpt-x".into(),
            input: 2.,
            cached: 0.5,
            output: 8.,
        }];
        let event = UsageEvent {
            created_at: String::new(),
            provider: "openai".into(),
            model: "gpt-x".into(),
            mode: "code".into(),
            input: 1_000_000,
            cached: 400_000,
            output: 100_000,
            reasoning: 0,
            cost_usd: None,
        };
        // 600 k × 2 + 400 k × 0,5 + 100 k × 8 = 1,2 + 0,2 + 0,8 = 2,2 $
        assert!((event_cost(&event, &manual).unwrap() - 2.2).abs() < 1e-9);
        let reported = UsageEvent {
            cost_usd: Some(0.05),
            ..event.clone()
        };
        assert_eq!(event_cost(&reported, &manual), Some(0.05));
        let chatgpt = UsageEvent {
            provider: "chatgpt".into(),
            ..event
        };
        assert_eq!(event_cost(&chatgpt, &manual), None);
    }
}
