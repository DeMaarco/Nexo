//! Preparación de adjuntos: imágenes (base64) y documentos (texto/código/PDF).

use std::path::{Path, PathBuf};

use base64::Engine;

use crate::db::models::{Attachment, AttachmentKind};
use crate::providers::ContentPart;

/// Límite de caracteres de texto inyectado por documento.
const MAX_DOCUMENT_CHARS: usize = 200_000;

const IMAGE_TYPES: [(&str, &str); 4] = [
    ("png", "image/png"),
    ("jpg", "image/jpeg"),
    ("jpeg", "image/jpeg"),
    ("webp", "image/webp"),
];

const DOCUMENT_TYPES: [(&str, &str); 10] = [
    ("txt", "text/plain"),
    ("md", "text/markdown"),
    ("json", "application/json"),
    ("toml", "application/toml"),
    ("rs", "text/x-rust"),
    ("js", "text/javascript"),
    ("ts", "text/typescript"),
    ("py", "text/x-python"),
    ("csv", "text/csv"),
    ("pdf", "application/pdf"),
];

/// Adjunto copiado a `Documentos/Nexo/adjuntos/`, pendiente de enviar.
#[derive(Debug, Clone)]
pub struct PreparedAttachment {
    pub kind: AttachmentKind,
    pub file_path: PathBuf,
    pub mime_type: String,
    pub file_name: String,
}

/// Clasifica un archivo por su extensión.
pub fn classify(path: &Path) -> Option<(AttachmentKind, &'static str)> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    if let Some((_, mime)) = IMAGE_TYPES.iter().find(|(e, _)| *e == ext) {
        return Some((AttachmentKind::Image, mime));
    }
    DOCUMENT_TYPES
        .iter()
        .find(|(e, _)| *e == ext)
        .map(|(_, mime)| (AttachmentKind::Document, *mime))
}

pub fn supported_extensions() -> String {
    IMAGE_TYPES
        .iter()
        .chain(DOCUMENT_TYPES.iter())
        .map(|(e, _)| *e)
        .collect::<Vec<_>>()
        .join(", ")
}

/// Copia el archivo a la carpeta de adjuntos y devuelve su descripción.
pub fn import(source: &Path, attachments_dir: &Path) -> Result<PreparedAttachment, String> {
    let (kind, mime_type) = classify(source).ok_or_else(|| {
        format!(
            "Tipo de archivo no soportado: {} (admitidos: {})",
            source.display(),
            supported_extensions()
        )
    })?;
    let file_name = source
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("adjunto")
        .to_string();
    let short_id: String = uuid::Uuid::new_v4()
        .simple()
        .to_string()
        .chars()
        .take(8)
        .collect();
    let target = attachments_dir.join(format!("{short_id}_{file_name}"));
    std::fs::copy(source, &target).map_err(|e| format!("No se pudo copiar el adjunto: {e}"))?;
    Ok(PreparedAttachment {
        kind,
        file_path: target,
        mime_type: mime_type.to_string(),
        file_name,
    })
}

pub fn display_name(path: &str) -> String {
    let name = Path::new(path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(path);
    // Quita el prefijo `xxxxxxxx_` añadido al copiar.
    match name.split_once('_') {
        Some((prefix, rest)) if prefix.len() == 8 => rest.to_string(),
        _ => name.to_string(),
    }
}

/// Lee el texto de un documento (los PDF pasan por `pdf-extract`).
pub fn read_document_text(path: &Path) -> Result<String, String> {
    let is_pdf = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("pdf"));
    let mut text = if is_pdf {
        pdf_extract::extract_text(path).map_err(|e| format!("No se pudo leer el PDF: {e}"))?
    } else {
        let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
        String::from_utf8_lossy(&bytes).into_owned()
    };
    if text.chars().count() > MAX_DOCUMENT_CHARS {
        text = text.chars().take(MAX_DOCUMENT_CHARS).collect();
        text.push_str("\n[… documento truncado …]");
    }
    Ok(text)
}

pub fn read_image_base64(path: &Path) -> Result<String, String> {
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    Ok(base64::engine::general_purpose::STANDARD.encode(bytes))
}

/// Convierte un adjunto guardado en un bloque multimodal para el proveedor.
pub fn to_content_part(attachment: &Attachment, supports_vision: bool) -> ContentPart {
    let path = Path::new(&attachment.file_path);
    let name = display_name(&attachment.file_path);
    match attachment.kind {
        AttachmentKind::Image if supports_vision => match read_image_base64(path) {
            Ok(data_base64) => ContentPart::Image {
                mime_type: attachment.mime_type.clone(),
                data_base64,
            },
            Err(e) => ContentPart::Text(format!("[Imagen adjunta '{name}' no disponible: {e}]")),
        },
        AttachmentKind::Image => ContentPart::Text(format!(
            "[Imagen adjunta '{name}' omitida: el modelo activo no admite entrada de imágenes]"
        )),
        AttachmentKind::Document => match read_document_text(path) {
            Ok(text) => ContentPart::Text(format!("[Documento adjunto: {name}]\n```\n{text}\n```")),
            Err(e) => ContentPart::Text(format!("[Documento adjunto '{name}' no legible: {e}]")),
        },
    }
}
