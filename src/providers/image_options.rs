//! Opciones de generación de imágenes que admite cada modelo. La barra lateral
//! del Modo Imágenes se construye a partir de este catálogo y el proveedor
//! traduce los valores elegidos a los parámetros nativos de su API.

use std::collections::BTreeMap;

use crate::db::models::ProviderKind;

/// Claves comunes (independientes del proveedor).
pub const COUNT: &str = "count";
pub const STYLE: &str = "preset";
/// Texto que se pide evitar (se añade al prompt).
pub const NEGATIVE: &str = "negative";
/// Semilla (sólo modelos que la admiten, ver `supports_seed`).
pub const SEED: &str = "seed";

/// Valores elegidos por el usuario (clave → valor).
pub type ImageOptionValues = BTreeMap<String, String>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OptionLayout {
    /// Pocas opciones: chips en una fila.
    Chips,
    /// Proporciones: chips con un rectángulo que dibuja la forma.
    Ratios,
}

#[derive(Debug, Clone)]
pub struct OptionChoice {
    pub value: String,
    pub label: String,
}

#[derive(Debug, Clone)]
pub struct ImageOption {
    pub key: &'static str,
    pub label: &'static str,
    pub hint: Option<&'static str>,
    pub layout: OptionLayout,
    pub choices: Vec<OptionChoice>,
    pub default: String,
}

impl ImageOption {
    fn new(key: &'static str, label: &'static str, choices: &[(&str, &str)]) -> Self {
        let choices: Vec<OptionChoice> = choices
            .iter()
            .map(|(value, label)| OptionChoice {
                value: value.to_string(),
                label: label.to_string(),
            })
            .collect();
        let default = choices.first().map(|c| c.value.clone()).unwrap_or_default();
        Self {
            key,
            label,
            hint: None,
            layout: OptionLayout::Chips,
            choices,
            default,
        }
    }

    fn ratios(key: &'static str, label: &'static str, values: &[&str]) -> Self {
        let pairs: Vec<(&str, &str)> = values.iter().map(|v| (*v, *v)).collect();
        let mut option = Self::new(key, label, &pairs);
        option.layout = OptionLayout::Ratios;
        option
    }

    fn hint(mut self, hint: &'static str) -> Self {
        self.hint = Some(hint);
        self
    }

    fn default(mut self, value: &str) -> Self {
        self.default = value.to_string();
        self
    }

    /// Valor efectivo: el elegido si este modelo lo admite; si no, el de por defecto.
    pub fn resolve<'a>(&'a self, values: &'a ImageOptionValues) -> &'a str {
        values
            .get(self.key)
            .filter(|v| self.choices.iter().any(|c| &c.value == *v))
            .map(String::as_str)
            .unwrap_or(&self.default)
    }
}

/// Grupo de opciones con título (p. ej. «Modelo» o «General»).
#[derive(Debug, Clone)]
pub struct OptionGroup {
    pub title: &'static str,
    pub options: Vec<ImageOption>,
}

/// Opciones válidas para cualquier modelo (se aplican en Nexo).
fn general_options() -> OptionGroup {
    OptionGroup {
        title: "General",
        options: vec![
            ImageOption::new(
                COUNT,
                "Cantidad",
                &[("1", "1"), ("2", "2"), ("3", "3"), ("4", "4")],
            )
            .hint("Se lanzan en paralelo"),
            ImageOption::new(
                STYLE,
                "Estilo",
                &[
                    ("none", "Libre"),
                    ("photo", "Foto"),
                    ("illustration", "Ilustración"),
                    ("anime", "Anime"),
                    ("3d", "3D"),
                    ("watercolor", "Acuarela"),
                    ("pixel", "Pixel art"),
                    ("line", "Línea"),
                ],
            )
            .hint("Se añade al prompt"),
        ],
    }
}

/// Texto que el estilo añade al prompt.
pub fn style_suffix(style: &str) -> Option<&'static str> {
    Some(match style {
        "photo" => "Estilo: fotografía realista, iluminación natural, alto detalle.",
        "illustration" => "Estilo: ilustración digital limpia y colorida.",
        "anime" => "Estilo: anime, línea definida y colores planos.",
        "3d" => "Estilo: render 3D, materiales suaves e iluminación de estudio.",
        "watercolor" => "Estilo: acuarela sobre papel, bordes difusos.",
        "pixel" => "Estilo: pixel art de 16 bits.",
        "line" => "Estilo: dibujo a línea en blanco y negro.",
        _ => return None,
    })
}

fn openai_options(model: &str) -> Vec<ImageOption> {
    if model.starts_with("dall-e-3") {
        return vec![
            ImageOption::new(
                "size",
                "Tamaño",
                &[
                    ("1024x1024", "Cuadrada"),
                    ("1792x1024", "Horizontal"),
                    ("1024x1792", "Vertical"),
                ],
            ),
            ImageOption::new(
                "quality",
                "Calidad",
                &[("standard", "Estándar"), ("hd", "HD")],
            ),
            ImageOption::new(
                "style",
                "Acabado",
                &[("vivid", "Vívido"), ("natural", "Natural")],
            ),
        ];
    }
    if model.starts_with("dall-e-2") {
        return vec![ImageOption::new(
            "size",
            "Tamaño",
            &[
                ("1024x1024", "1024"),
                ("512x512", "512"),
                ("256x256", "256"),
            ],
        )];
    }

    // Modelos GPT Image.
    let mut sizes: Vec<(&str, &str)> = vec![
        ("auto", "Auto"),
        ("1024x1024", "1:1"),
        ("1536x1024", "3:2"),
        ("1024x1536", "2:3"),
    ];
    // gpt-image-2 y 2.5 admiten resoluciones arbitrarias (múltiplos de 16).
    let arbitrary = model.starts_with("gpt-image-2") && !model.starts_with("gpt-image-2.6");
    if arbitrary {
        sizes.extend([
            ("1536x864", "16:9"),
            ("864x1536", "9:16"),
            ("2048x2048", "2K"),
            ("2560x1440", "QHD"),
            ("3840x2160", "4K"),
        ]);
    }
    let mut qualities = vec![
        ("auto", "Auto"),
        ("low", "Baja"),
        ("medium", "Media"),
        ("high", "Alta"),
    ];
    if model.starts_with("gpt-image-2.5") {
        qualities.extend([("xhigh", "Muy alta"), ("max", "Máx.")]);
    }
    let mut size = ImageOption::new("size", "Tamaño", &sizes);
    size.layout = OptionLayout::Ratios;
    if arbitrary {
        size = size.hint("4K es experimental");
    }
    vec![
        size,
        ImageOption::new("quality", "Calidad", &qualities),
        ImageOption::new(
            "background",
            "Fondo",
            &[
                ("auto", "Auto"),
                ("opaque", "Opaco"),
                ("transparent", "Transparente"),
            ],
        )
        .hint("Transparente exige PNG o WebP"),
        ImageOption::new(
            "output_format",
            "Formato",
            &[("png", "PNG"), ("webp", "WebP"), ("jpeg", "JPEG")],
        ),
        ImageOption::new(
            "moderation",
            "Moderación",
            &[("auto", "Normal"), ("low", "Baja")],
        ),
    ]
}

fn gemini_options(model: &str) -> Vec<ImageOption> {
    let mut ratios = vec![
        "1:1", "3:4", "4:3", "2:3", "3:2", "4:5", "5:4", "9:16", "16:9", "21:9",
    ];
    if model.contains("3.1-flash-image") || model.contains("nano-banana-2") {
        ratios.extend(["1:4", "4:1", "1:8", "8:1"]);
    }
    let mut options = vec![ImageOption::ratios("aspect_ratio", "Proporción", &ratios)];
    let sizes = (model.contains("3-pro-image")
        || model.contains("3.1-flash-image")
        || model.contains("nano-banana"))
        && !model.contains("lite");
    if sizes {
        options.push(
            ImageOption::new(
                "image_size",
                "Resolución",
                &[("1K", "1K"), ("2K", "2K"), ("4K", "4K")],
            )
            .hint("Más resolución, más coste"),
        );
    }
    options
}

/// OpenRouter publica los parámetros que acepta cada modelo (`supported_parameters`).
fn openrouter_options(supported: Option<&[String]>) -> Vec<ImageOption> {
    let accepts = |name: &str| supported.is_none_or(|list| list.iter().any(|p| p == name));
    let mut options = Vec::new();
    if accepts("aspect_ratio") {
        options.push(
            ImageOption::ratios(
                "aspect_ratio",
                "Proporción",
                &[
                    "auto", "1:1", "3:4", "4:3", "2:3", "3:2", "9:16", "16:9", "21:9",
                ],
            )
            .default("auto"),
        );
    }
    // Sin lista conocida sólo se ofrece la proporción (el proveedor la ajusta).
    let Some(_) = supported else {
        return options;
    };
    if accepts("resolution") {
        options.push(ImageOption::new(
            "resolution",
            "Resolución",
            &[("1K", "1K"), ("2K", "2K"), ("4K", "4K")],
        ));
    }
    if accepts("quality") {
        options.push(ImageOption::new(
            "quality",
            "Calidad",
            &[
                ("auto", "Auto"),
                ("low", "Baja"),
                ("medium", "Media"),
                ("high", "Alta"),
            ],
        ));
    }
    if accepts("background") {
        options.push(
            ImageOption::new(
                "background",
                "Fondo",
                &[
                    ("auto", "Auto"),
                    ("opaque", "Opaco"),
                    ("transparent", "Transparente"),
                ],
            )
            .hint("Transparente exige PNG o WebP"),
        );
    }
    if accepts("output_format") {
        options.push(ImageOption::new(
            "output_format",
            "Formato",
            &[("png", "PNG"), ("webp", "WebP"), ("jpeg", "JPEG")],
        ));
    }
    options
}

fn codex_options() -> Vec<ImageOption> {
    vec![
        ImageOption::new(
            "orientation",
            "Orientación",
            &[
                ("square", "Cuadrada"),
                ("landscape", "Horizontal"),
                ("portrait", "Vertical"),
            ],
        )
        .hint("Se indica en las instrucciones"),
    ]
}

/// Opciones para un modelo: primero las propias del modelo, luego las generales.
pub fn image_option_groups(provider: Option<ProviderKind>, model: &str) -> Vec<OptionGroup> {
    let model_options = match provider {
        Some(ProviderKind::OpenAi) => openai_options(model),
        Some(ProviderKind::Gemini) => gemini_options(model),
        Some(ProviderKind::OpenRouter) => {
            let supported = super::openrouter::image_parameters(model);
            openrouter_options(supported.as_deref())
        }
        Some(ProviderKind::ChatGpt) => codex_options(),
        Some(ProviderKind::Anthropic | ProviderKind::GoogleAccount) | None => Vec::new(),
    };
    let mut groups = Vec::new();
    if !model_options.is_empty() {
        groups.push(OptionGroup {
            title: "Modelo",
            options: model_options,
        });
    }
    groups.push(general_options());
    groups
}

/// Lo que admite un modelo además de sus opciones.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ImageFeatures {
    /// Acepta imágenes de referencia (editar, variar, combinar).
    pub references: bool,
    /// Máximo de imágenes de referencia por petición.
    pub max_references: usize,
    /// Acepta una máscara para editar sólo una zona.
    pub mask: bool,
    /// Acepta semilla.
    pub seed: bool,
}

pub fn image_features(provider: Option<ProviderKind>, model: &str) -> ImageFeatures {
    match provider {
        Some(ProviderKind::OpenAi) if model.starts_with("dall-e-3") => ImageFeatures::default(),
        Some(ProviderKind::OpenAi) if model.starts_with("dall-e-2") => ImageFeatures {
            references: true,
            max_references: 1,
            mask: true,
            seed: false,
        },
        Some(ProviderKind::OpenAi) => ImageFeatures {
            references: true,
            max_references: 16,
            mask: true,
            seed: false,
        },
        Some(ProviderKind::Gemini) => ImageFeatures {
            references: true,
            max_references: if model.contains("2.5-flash-image") { 3 } else { 14 },
            mask: false,
            seed: true,
        },
        Some(ProviderKind::OpenRouter) => ImageFeatures {
            references: super::openrouter::accepts_image_input(model),
            max_references: 4,
            mask: false,
            seed: false,
        },
        Some(ProviderKind::ChatGpt) => ImageFeatures {
            references: true,
            max_references: 4,
            mask: false,
            seed: false,
        },
        Some(ProviderKind::Anthropic | ProviderKind::GoogleAccount) | None => {
            ImageFeatures::default()
        }
    }
}

/// Proporción ancho/alto de un valor «a:b», «WxH» u orientación.
fn ratio_of(value: &str) -> Option<f32> {
    let (w, h) = match value {
        "square" => return Some(1.),
        "landscape" => return Some(16. / 9.),
        "portrait" => return Some(9. / 16.),
        _ => value.split_once(':').or_else(|| value.split_once('x'))?,
    };
    let (w, h) = (w.trim().parse::<f32>().ok()?, h.trim().parse::<f32>().ok()?);
    (w > 0. && h > 0.).then_some(w / h)
}

/// Diferencia entre dos proporciones (simétrica: 2:1 y 1:2 distan lo mismo de 1:1).
fn ratio_distance(a: f32, b: f32) -> f32 {
    (a.ln() - b.ln()).abs()
}

/// Valores para «Ampliar»: la mayor resolución y calidad que admite el modelo,
/// con la proporción más parecida a la de la imagen original (`source_ratio`).
pub fn upscale_values(
    groups: &[OptionGroup],
    chosen: &ImageOptionValues,
    source_ratio: Option<f32>,
) -> ImageOptionValues {
    let mut values = resolve_values(groups, chosen);
    let closest = |option: &ImageOption| {
        let source = source_ratio?;
        option
            .choices
            .iter()
            .filter_map(|c| Some((c, ratio_distance(ratio_of(&c.value)?, source))))
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(c, _)| c.value.clone())
    };
    for option in groups.iter().flat_map(|g| &g.options) {
        match option.key {
            "image_size" | "resolution" | "quality" => {
                if let Some(last) = option.choices.last() {
                    values.insert(option.key.into(), last.value.clone());
                }
            }
            "aspect_ratio" | "orientation" => {
                if let Some(value) = closest(option) {
                    values.insert(option.key.into(), value);
                }
            }
            "size" => {
                // Primero la proporción más cercana; entre ésas, la de más píxeles.
                let area = |v: &str| {
                    v.split_once('x')
                        .and_then(|(w, h)| Some(w.parse::<u64>().ok()? * h.parse::<u64>().ok()?))
                };
                let best = option
                    .choices
                    .iter()
                    .filter_map(|c| {
                        let pixels = area(&c.value)?;
                        let distance = match (source_ratio, ratio_of(&c.value)) {
                            (Some(source), Some(ratio)) => ratio_distance(ratio, source),
                            _ => 0.,
                        };
                        Some((c, distance, pixels))
                    })
                    // Proporciones casi iguales cuentan como la misma (p. ej. 16:9 y 1536x864).
                    .min_by(|a, b| {
                        let close = (a.1 - b.1).abs() < 0.05;
                        if close {
                            b.2.cmp(&a.2)
                        } else {
                            a.1.total_cmp(&b.1)
                        }
                    });
                if let Some((choice, _, _)) = best {
                    values.insert("size".into(), choice.value.clone());
                }
            }
            _ => {}
        }
    }
    values
}

/// Precio aproximado por imagen en dólares según los precios públicos de cada
/// proveedor. `None` cuando no se conoce (o la cuenta de ChatGPT, que va en el plan).
pub fn estimated_cost(
    provider: Option<ProviderKind>,
    model: &str,
    values: &ImageOptionValues,
) -> Option<f64> {
    let get = |key: &str| values.get(key).map(String::as_str).unwrap_or("auto");
    let large = |size: &str| {
        size.split_once('x')
            .and_then(|(w, h)| Some(w.parse::<u32>().ok()?.max(h.parse::<u32>().ok()?)))
            .is_some_and(|side| side > 1024)
    };
    match provider? {
        ProviderKind::OpenAi => {
            if model.starts_with("dall-e-3") {
                let wide = large(get("size"));
                return Some(match (get("quality") == "hd", wide) {
                    (false, false) => 0.04,
                    (false, true) | (true, false) => 0.08,
                    (true, true) => 0.12,
                });
            }
            if model.starts_with("dall-e-2") {
                return Some(match get("size") {
                    "256x256" => 0.016,
                    "512x512" => 0.018,
                    _ => 0.02,
                });
            }
            // GPT Image: precio por calidad a 1024 px; los tamaños mayores ~1,5×.
            let (low, medium, high) = if model.contains("mini") {
                (0.005, 0.011, 0.036)
            } else {
                (0.011, 0.042, 0.167)
            };
            let base = match get("quality") {
                "low" => low,
                "high" | "xhigh" | "max" => high,
                _ => medium,
            };
            Some(if large(get("size")) { base * 1.5 } else { base })
        }
        ProviderKind::Gemini => {
            if model.contains("3-pro-image") {
                Some(if get("image_size") == "4K" { 0.24 } else { 0.134 })
            } else if model.contains("2.5-flash-image") {
                Some(0.039)
            } else {
                None
            }
        }
        ProviderKind::OpenRouter
        | ProviderKind::ChatGpt
        | ProviderKind::Anthropic
        | ProviderKind::GoogleAccount => None,
    }
}

/// Valores efectivos de todas las opciones de un modelo (sólo las suyas).
pub fn resolve_values(groups: &[OptionGroup], chosen: &ImageOptionValues) -> ImageOptionValues {
    let mut values: ImageOptionValues = groups
        .iter()
        .flat_map(|g| &g.options)
        .map(|o| (o.key.to_string(), o.resolve(chosen).to_string()))
        .collect();
    // Un fondo transparente necesita un formato con canal alfa.
    if values.get("background").map(String::as_str) == Some("transparent")
        && values.get("output_format").map(String::as_str) == Some("jpeg")
    {
        values.insert("output_format".into(), "png".into());
    }
    values
}

const ENHANCE_INSTRUCTIONS: &str = "Mejoras prompts para modelos de generación de imágenes.     Reescribe la idea del usuario como un único prompt detallado: sujeto, composición, encuadre,     luz, paleta de color, materiales y ambiente. Conserva la intención y el idioma del usuario,     no inventes texto que deba aparecer en la imagen y no añadas estilos que contradigan lo pedido.     Responde sólo con el prompt, sin comillas, títulos ni explicaciones, en un máximo de 90 palabras.";

/// Reescribe un prompt con el modelo de chat del proveedor. Devuelve el texto
/// y los tokens que costó.
pub async fn enhance_prompt(
    provider: ProviderKind,
    api_key: &str,
    model: &str,
    prompt: &str,
) -> Result<(String, super::TokenUsage), String> {
    use futures::StreamExt;
    use super::{ChatMessage, ChatRequest, ContentPart, StreamEvent, TokenUsage};
    use crate::db::models::Role;

    if provider == ProviderKind::ChatGpt {
        let (text, usage) =
            super::codex::complete_text(model, ENHANCE_INSTRUCTIONS, prompt).await?;
        return Ok((clean_enhanced(&text), usage));
    }
    if provider == ProviderKind::GoogleAccount {
        let (text, usage) = super::antigravity::complete_text_with_effort(
            model,
            Some("low"),
            ENHANCE_INSTRUCTIONS,
            prompt,
        )
        .await?;
        return Ok((clean_enhanced(&text), usage));
    }
    let llm = super::create_provider(provider, api_key);
    llm.prepare().await;
    let mut stream = llm.chat_stream(ChatRequest {
        model: model.to_string(),
        system: Some(ENHANCE_INSTRUCTIONS.to_string()),
        messages: vec![ChatMessage {
            role: Role::User,
            parts: vec![ContentPart::Text(prompt.to_string())],
            tool_calls: Vec::new(),
            tool_call_id: None,
            tool_name: None,
        }],
        tools: Vec::new(),
        effort: None,
    });
    let mut text = String::new();
    let mut usage = TokenUsage::default();
    while let Some(event) = stream.next().await {
        match event {
            StreamEvent::TextDelta(delta) => text.push_str(&delta),
            StreamEvent::Usage(spent) => usage.add(&spent),
            StreamEvent::Error(error) => return Err(error),
            StreamEvent::Done => break,
            StreamEvent::ToolCall(_) => {}
        }
    }
    let text = clean_enhanced(&text);
    if text.is_empty() {
        Err("El modelo no devolvió ningún prompt".into())
    } else {
        Ok((text, usage))
    }
}

/// Una sola línea, sin comillas envolventes.
fn clean_enhanced(text: &str) -> String {
    let joined = text.split_whitespace().collect::<Vec<_>>().join(" ");
    joined
        .trim_matches(|c| matches!(c, '"' | '«' | '»' | '“' | '”'))
        .trim()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(groups: &[OptionGroup]) -> Vec<&'static str> {
        groups
            .iter()
            .flat_map(|g| &g.options)
            .map(|o| o.key)
            .collect()
    }

    #[test]
    fn options_depend_on_model() {
        let dalle = image_option_groups(Some(ProviderKind::OpenAi), "dall-e-3");
        assert_eq!(keys(&dalle), ["size", "quality", "style", COUNT, STYLE]);
        let gpt = image_option_groups(Some(ProviderKind::OpenAi), "gpt-image-2");
        assert!(keys(&gpt).contains(&"background"));
        let nano = image_option_groups(Some(ProviderKind::Gemini), "gemini-2.5-flash-image");
        assert_eq!(keys(&nano), ["aspect_ratio", COUNT, STYLE]);
        let pro = image_option_groups(Some(ProviderKind::Gemini), "gemini-3-pro-image-preview");
        assert!(keys(&pro).contains(&"image_size"));
    }

    #[test]
    fn invalid_values_fall_back_and_transparent_forces_png() {
        let groups = image_option_groups(Some(ProviderKind::OpenAi), "gpt-image-1.5");
        let mut chosen = ImageOptionValues::new();
        chosen.insert("size".into(), "3840x2160".into());
        chosen.insert("background".into(), "transparent".into());
        chosen.insert("output_format".into(), "jpeg".into());
        let values = resolve_values(&groups, &chosen);
        assert_eq!(values["size"], "auto");
        assert_eq!(values["output_format"], "png");
    }

    #[test]
    fn upscale_picks_the_largest_size() {
        let groups = image_option_groups(Some(ProviderKind::Gemini), "gemini-3-pro-image-preview");
        let values = upscale_values(&groups, &ImageOptionValues::new(), Some(9. / 16.));
        assert_eq!(values["image_size"], "4K");
        assert_eq!(values["aspect_ratio"], "9:16");
        let groups = image_option_groups(Some(ProviderKind::OpenAi), "gpt-image-1");
        let portrait = upscale_values(&groups, &ImageOptionValues::new(), Some(1024. / 1536.));
        assert_eq!(portrait["size"], "1024x1536");
        assert_eq!(portrait["quality"], "high");
        let landscape = upscale_values(&groups, &ImageOptionValues::new(), Some(1.5));
        assert_eq!(landscape["size"], "1536x1024");
        // gpt-image-2 admite 4K: un 16:9 debe ir a 3840x2160, no a 1536x864.
        let groups = image_option_groups(Some(ProviderKind::OpenAi), "gpt-image-2");
        let wide = upscale_values(&groups, &ImageOptionValues::new(), Some(16. / 9.));
        assert_eq!(wide["size"], "3840x2160");
    }

    #[test]
    fn features_and_costs_by_model() {
        assert!(!image_features(Some(ProviderKind::OpenAi), "dall-e-3").references);
        assert!(image_features(Some(ProviderKind::OpenAi), "gpt-image-1").mask);
        assert!(image_features(Some(ProviderKind::Gemini), "gemini-2.5-flash-image").seed);
        let mut values = ImageOptionValues::new();
        values.insert("quality".into(), "high".into());
        values.insert("size".into(), "1024x1024".into());
        assert_eq!(
            estimated_cost(Some(ProviderKind::OpenAi), "gpt-image-1", &values),
            Some(0.167)
        );
        assert_eq!(estimated_cost(Some(ProviderKind::ChatGpt), "gpt-5", &values), None);
    }
}
