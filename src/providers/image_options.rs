//! Opciones de generación de imágenes que admite cada modelo. La barra lateral
//! del Modo Imágenes se construye a partir de este catálogo y el proveedor
//! traduce los valores elegidos a los parámetros nativos de su API.

use std::collections::BTreeMap;

use crate::db::models::ProviderKind;

/// Claves comunes (independientes del proveedor).
pub const COUNT: &str = "count";
pub const STYLE: &str = "preset";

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
        Some(ProviderKind::Anthropic) | None => Vec::new(),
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
}
