//! Herramientas del Modo Chat: `generate_image` y `render_native_chart`.

use std::path::Path;

use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::AppPaths;
use crate::db::models::{ArtifactKind, GeneratedImage, ProviderKind};
use crate::db::{Db, new_id, now};
use crate::providers::{
    AgentEvent, ImageOutput, ImageRequest, ImageSize, ToolCall, ToolExecutor, ToolSpec,
    resolve_image_target,
};

/// Especificación de un gráfico nativo (contrato de `render_native_chart`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChartSpec {
    pub chart_type: ChartType,
    pub title: String,
    pub labels: Vec<String>,
    pub series: Vec<ChartSeries>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChartType {
    Bar,
    Line,
    Pie,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChartSeries {
    pub name: String,
    pub values: Vec<f64>,
}

impl ChartSpec {
    pub fn validate(&self) -> Result<(), String> {
        if self.labels.is_empty() {
            return Err("`labels` no puede estar vacío".into());
        }
        if self.series.is_empty() {
            return Err("`series` no puede estar vacío".into());
        }
        for series in &self.series {
            if series.values.len() != self.labels.len() {
                return Err(format!(
                    "La serie '{}' tiene {} valores pero hay {} etiquetas",
                    series.name,
                    series.values.len(),
                    self.labels.len()
                ));
            }
            if series.values.iter().any(|v| !v.is_finite()) {
                return Err(format!(
                    "La serie '{}' contiene valores no numéricos",
                    series.name
                ));
            }
        }
        if self.chart_type == ChartType::Pie && self.series[0].values.iter().any(|v| *v < 0.0) {
            return Err("Un gráfico de tarta no admite valores negativos".into());
        }
        Ok(())
    }
}

pub fn tool_specs() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            name: "generate_image",
            description: "Genera una imagen a partir de un prompt descriptivo y la muestra directamente al usuario en el chat.",
            parameters: json!({
                "type": "object",
                "properties": {
                    "prompt": { "type": "string", "description": "Descripción detallada de la imagen a generar." },
                    "size": { "type": "string", "enum": ["1024x1024", "1792x1024", "1024x1792"], "description": "Tamaño de la imagen." }
                },
                "required": ["prompt"]
            }),
        },
        ToolSpec {
            name: "render_native_chart",
            description: "Renderiza un gráfico nativo (barras, líneas o tarta) dentro del chat. Cada serie debe tener un valor por etiqueta. En tarta se usa la primera serie.",
            parameters: json!({
                "type": "object",
                "properties": {
                    "chart_type": { "type": "string", "enum": ["bar", "line", "pie"] },
                    "title": { "type": "string" },
                    "labels": { "type": "array", "items": { "type": "string" } },
                    "series": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "name": { "type": "string" },
                                "values": { "type": "array", "items": { "type": "number" } }
                            },
                            "required": ["name", "values"]
                        }
                    }
                },
                "required": ["chart_type", "title", "labels", "series"]
            }),
        },
    ]
}

/// Lee ancho y alto de cabeceras PNG, JPEG o WebP.
pub fn image_dimensions(bytes: &[u8]) -> Option<(i64, i64)> {
    if bytes.len() > 24 && bytes.starts_with(&[0x89, b'P', b'N', b'G']) {
        let w = u32::from_be_bytes(bytes[16..20].try_into().ok()?);
        let h = u32::from_be_bytes(bytes[20..24].try_into().ok()?);
        return Some((w as i64, h as i64));
    }
    if bytes.starts_with(&[0xFF, 0xD8]) {
        let mut i = 2;
        while i + 9 < bytes.len() {
            if bytes[i] != 0xFF {
                i += 1;
                continue;
            }
            let marker = bytes[i + 1];
            let len = u16::from_be_bytes([bytes[i + 2], bytes[i + 3]]) as usize;
            if matches!(marker, 0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF) {
                let h = u16::from_be_bytes([bytes[i + 5], bytes[i + 6]]);
                let w = u16::from_be_bytes([bytes[i + 7], bytes[i + 8]]);
                return Some((w as i64, h as i64));
            }
            i += 2 + len;
        }
        return None;
    }
    if bytes.len() > 30 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        match &bytes[12..16] {
            b"VP8X" => {
                let w = 1 + u32::from_le_bytes([bytes[24], bytes[25], bytes[26], 0]);
                let h = 1 + u32::from_le_bytes([bytes[27], bytes[28], bytes[29], 0]);
                return Some((w as i64, h as i64));
            }
            b"VP8 " => {
                let w = u16::from_le_bytes([bytes[26], bytes[27]]) & 0x3FFF;
                let h = u16::from_le_bytes([bytes[28], bytes[29]]) & 0x3FFF;
                return Some((w as i64, h as i64));
            }
            b"VP8L" => {
                let b = &bytes[21..25];
                let w = 1 + (((b[1] as u32 & 0x3F) << 8) | b[0] as u32);
                let h = 1
                    + (((b[3] as u32 & 0x0F) << 10) | ((b[2] as u32) << 2) | ((b[1] as u32) >> 6));
                return Some((w as i64, h as i64));
            }
            _ => {}
        }
    }
    None
}

fn extension_for(mime_type: &str) -> &'static str {
    match mime_type {
        "image/jpeg" | "image/jpg" => "jpg",
        "image/webp" => "webp",
        "image/gif" => "gif",
        _ => "png",
    }
}

/// Guarda una imagen generada en `Documentos/Nexo/imagenes/` y la registra en
/// `generated_images`. Compartido por el Modo Chat y el Modo Imágenes.
pub fn save_generated_image(
    db: &Db,
    images_dir: &Path,
    prompt: &str,
    provider: ProviderKind,
    model: &str,
    output: &ImageOutput,
) -> Result<GeneratedImage, String> {
    save_generated_image_with(
        db,
        images_dir,
        prompt,
        provider,
        model,
        output,
        &ImageLineage::default(),
    )
}

/// Datos extra de una imagen del Modo Imágenes: opciones, tanda y origen.
#[derive(Debug, Clone, Default)]
pub struct ImageLineage {
    pub options_json: Option<String>,
    pub batch_id: Option<String>,
    pub parent_id: Option<String>,
}

pub fn save_generated_image_with(
    db: &Db,
    images_dir: &Path,
    prompt: &str,
    provider: ProviderKind,
    model: &str,
    output: &ImageOutput,
    lineage: &ImageLineage,
) -> Result<GeneratedImage, String> {
    let id = new_id();
    let file_name = format!(
        "{}_{}.{}",
        chrono::Local::now().format("%Y%m%d_%H%M%S"),
        &id[..8],
        extension_for(&output.mime_type)
    );
    let path = images_dir.join(file_name);
    std::fs::write(&path, &output.bytes)
        .map_err(|e| format!("No se pudo guardar la imagen: {e}"))?;
    let dimensions = image_dimensions(&output.bytes);
    let image = GeneratedImage {
        id,
        prompt: prompt.to_string(),
        provider: provider.as_str().to_string(),
        model: model.to_string(),
        file_path: path.to_string_lossy().into_owned(),
        width: dimensions.map(|d| d.0),
        height: dimensions.map(|d| d.1),
        created_at: now(),
        options_json: lineage.options_json.clone(),
        batch_id: lineage.batch_id.clone(),
        parent_id: lineage.parent_id.clone(),
        favorite: false,
    };
    db.insert_generated_image(&image)?;
    Ok(image)
}

/// Pautas de formato: Nexo muestra las respuestas con Markdown.
const RESPONSE_STYLE: &str = "Estilo de la respuesta (se muestra como Markdown):\n\
    - Escribe de forma natural y cercana, como lo contaría una persona que sabe del tema: \
    ve directo a lo que importa, sin preámbulos ni frases de relleno.\n\
    - Prefiere párrafos cortos y bien escritos a esquemas. Usa negrita sólo para algún dato \
    clave, listas sólo para enumeraciones reales y títulos (##) sólo en respuestas largas.\n\
    - Usa tablas sólo cuando compares varias cosas en varias columnas.\n\
    - Bloques de código sólo para código.\n\
    - Si consultaste la web, puedes terminar con la fuente como enlace Markdown, en una línea discreta.\n\n\
    Tiempo meteorológico: si el usuario pregunta por el tiempo o la previsión de un lugar y \
    tienes datos reales, empieza la respuesta con un bloque de código con lenguaje `weather` \
    que contenga sólo este JSON (Nexo lo muestra como una tarjeta visual):\n\
    ```weather\n\
    {\"location\": \"Granada, España\", \"now\": {\"temp\": 7, \"sky\": \"clear\", \"text\": \"Despejado\", \
    \"night\": true}, \"days\": [{\"day\": \"Vie\", \"sky\": \"clear\", \"text\": \"Despejado\", \
    \"max\": 14, \"min\": -2, \"rain\": 0}], \"source\": \"AEMET\"}\n\
    ```\n\
    `sky` es uno de: clear, partly, cloudy, rain, storm, snow, fog. `days` va desde hoy, un \
    elemento por día (hasta 8), con el día abreviado (Hoy, Sáb, Dom…). Omite `now` si no \
    conoces la temperatura actual y `night` si no sabes si allí es de noche. Después de la \
    tarjeta, en lugar de una tabla, resume en uno o dos párrafos lo que se nota: tendencia, \
    días de lluvia o frío, y un consejo práctico.";

/// Ejecutor de herramientas del Modo Chat.
pub struct ChatToolExecutor {
    pub db: Db,
    pub paths: AppPaths,
    pub active_provider: ProviderKind,
}

impl ToolExecutor for ChatToolExecutor {
    fn system_prompt(&self) -> String {
        format!(
            "Eres un asistente útil dentro de una aplicación de escritorio. Responde en el idioma \
             del usuario. Cuando el usuario pida crear o dibujar una imagen, usa la herramienta \
             `generate_image`. Cuando pida visualizar datos (gráfico de barras, líneas o tarta), \
             usa `render_native_chart`. Tras usar una herramienta, comenta brevemente el \
             resultado.\n\n{RESPONSE_STYLE}"
        )
    }

    fn tools(&self) -> Vec<ToolSpec> {
        tool_specs()
    }

    fn codex_settings(&self) -> crate::providers::codex::CodexTurnSettings {
        crate::providers::codex::CodexTurnSettings {
            cwd: self.paths.root.clone(),
            permissions: None,
            instructions: Some(format!(
                "Estás respondiendo dentro de Nexo, una aplicación de chat. Responde en el \
                     idioma del usuario. No modifiques archivos ni ejecutes comandos. No dibujes \
                     gráficos con texto o ASCII.\
                     \n\n{RESPONSE_STYLE}"
            )),
        }
    }

    fn execute(
        &self,
        call: ToolCall,
        assistant_message_id: String,
        _events: async_channel::Sender<AgentEvent>,
    ) -> BoxFuture<'static, String> {
        let db = self.db.clone();
        let paths = self.paths.clone();
        let active = self.active_provider;
        Box::pin(async move {
            match call.name.as_str() {
                "generate_image" => generate_image(db, paths, active, call, assistant_message_id)
                    .await
                    .unwrap_or_else(|e| format!("Error al generar la imagen: {e}")),
                "render_native_chart" => render_native_chart(&db, call, &assistant_message_id)
                    .unwrap_or_else(|e| format!("Error al renderizar el gráfico: {e}")),
                other => format!("Herramienta desconocida: {other}"),
            }
        })
    }
}

async fn generate_image(
    db: Db,
    paths: AppPaths,
    active: ProviderKind,
    call: ToolCall,
    message_id: String,
) -> Result<String, String> {
    let prompt = call
        .arguments
        .get("prompt")
        .and_then(|v| v.as_str())
        .filter(|p| !p.trim().is_empty())
        .ok_or("Falta el parámetro `prompt`")?
        .to_string();
    let size = ImageSize::parse(
        call.arguments
            .get("size")
            .and_then(|v| v.as_str())
            .unwrap_or(""),
    );
    // Regla de enrutamiento: si el proveedor activo no genera imágenes, se redirige.
    let target = resolve_image_target(&db, Some(active))?;
    let output = target
        .provider
        .generate_image(ImageRequest {
            model: target.model.clone(),
            prompt: prompt.clone(),
            size,
            options: Default::default(),
            references: Vec::new(),
            mask: None,
        })
        .await?;
    let kind = target.provider.kind();
    let image = save_generated_image(&db, &paths.images, &prompt, kind, &target.model, &output)?;
    let title: String = prompt.chars().take(80).collect();
    db.insert_artifact(
        &message_id,
        ArtifactKind::Image,
        &title,
        None,
        Some(&image.file_path),
    )?;
    Ok(format!(
        "Imagen generada con {} ({}) y mostrada al usuario en el chat. Archivo: {}",
        kind.label(),
        target.model,
        image.file_path
    ))
}

fn render_native_chart(db: &Db, call: ToolCall, message_id: &str) -> Result<String, String> {
    let spec: ChartSpec =
        serde_json::from_value(call.arguments).map_err(|e| format!("Parámetros inválidos: {e}"))?;
    spec.validate()?;
    let payload = serde_json::to_string(&spec).map_err(|e| e.to_string())?;
    db.insert_artifact(
        message_id,
        ArtifactKind::Chart,
        &spec.title,
        Some(&payload),
        None,
    )?;
    Ok(format!(
        "Gráfico '{}' renderizado de forma nativa en el chat.",
        spec.title
    ))
}

/// Exporta la especificación de un gráfico a `Documentos/Nexo/artefactos/`.
pub fn export_chart(
    artifacts_dir: &Path,
    title: &str,
    payload_json: &str,
) -> Result<String, String> {
    let safe: String = title
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(60)
        .collect();
    let path = artifacts_dir.join(format!(
        "{}_{}.json",
        if safe.is_empty() {
            "grafico".to_string()
        } else {
            safe
        },
        chrono::Local::now().format("%Y%m%d_%H%M%S")
    ));
    let pretty = serde_json::from_str::<serde_json::Value>(payload_json)
        .and_then(|v| serde_json::to_string_pretty(&v))
        .unwrap_or_else(|_| payload_json.to_string());
    std::fs::write(&path, pretty).map_err(|e| e.to_string())?;
    Ok(path.to_string_lossy().into_owned())
}
