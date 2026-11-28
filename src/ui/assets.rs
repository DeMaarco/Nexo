//! Recursos incrustados en el binario: fuentes Geist / Geist Mono (OFL 1.1)
//! e iconos Phosphor (MIT). Licencias en `assets/`.

use std::borrow::Cow;

use gpui::{App, AssetSource, Result, SharedString};

const ICONS: &[(&str, &[u8])] = &[
    (
        "icons/weather/cloud-fog.svg",
        include_bytes!("../../assets/icons/weather/cloud-fog.svg"),
    ),
    (
        "icons/weather/cloud-moon.svg",
        include_bytes!("../../assets/icons/weather/cloud-moon.svg"),
    ),
    (
        "icons/weather/cloud-rain.svg",
        include_bytes!("../../assets/icons/weather/cloud-rain.svg"),
    ),
    (
        "icons/weather/cloud-snow.svg",
        include_bytes!("../../assets/icons/weather/cloud-snow.svg"),
    ),
    (
        "icons/weather/cloud-storm.svg",
        include_bytes!("../../assets/icons/weather/cloud-storm.svg"),
    ),
    (
        "icons/weather/cloud-sun.svg",
        include_bytes!("../../assets/icons/weather/cloud-sun.svg"),
    ),
    (
        "icons/weather/cloud.svg",
        include_bytes!("../../assets/icons/weather/cloud.svg"),
    ),
    (
        "icons/weather/moon.svg",
        include_bytes!("../../assets/icons/weather/moon.svg"),
    ),
    (
        "icons/weather/sun.svg",
        include_bytes!("../../assets/icons/weather/sun.svg"),
    ),
    (
        "icons/arrow-clockwise.svg",
        include_bytes!("../../assets/icons/arrow-clockwise.svg"),
    ),
    (
        "icons/arrow-up.svg",
        include_bytes!("../../assets/icons/arrow-up.svg"),
    ),
    (
        "icons/brain.svg",
        include_bytes!("../../assets/icons/brain.svg"),
    ),
    (
        "icons/caret-down.svg",
        include_bytes!("../../assets/icons/caret-down.svg"),
    ),
    (
        "icons/chart-bar.svg",
        include_bytes!("../../assets/icons/chart-bar.svg"),
    ),
    (
        "icons/chat-circle-dots.svg",
        include_bytes!("../../assets/icons/chat-circle-dots.svg"),
    ),
    (
        "icons/check.svg",
        include_bytes!("../../assets/icons/check.svg"),
    ),
    (
        "icons/code.svg",
        include_bytes!("../../assets/icons/code.svg"),
    ),
    (
        "icons/copy.svg",
        include_bytes!("../../assets/icons/copy.svg"),
    ),
    (
        "icons/export.svg",
        include_bytes!("../../assets/icons/export.svg"),
    ),
    (
        "icons/file.svg",
        include_bytes!("../../assets/icons/file.svg"),
    ),
    (
        "icons/file-text.svg",
        include_bytes!("../../assets/icons/file-text.svg"),
    ),
    (
        "icons/folder-open.svg",
        include_bytes!("../../assets/icons/folder-open.svg"),
    ),
    (
        "icons/folder-simple.svg",
        include_bytes!("../../assets/icons/folder-simple.svg"),
    ),
    (
        "icons/gear-six.svg",
        include_bytes!("../../assets/icons/gear-six.svg"),
    ),
    (
        "icons/image.svg",
        include_bytes!("../../assets/icons/image.svg"),
    ),
    (
        "icons/key.svg",
        include_bytes!("../../assets/icons/key.svg"),
    ),
    (
        "icons/minus.svg",
        include_bytes!("../../assets/icons/minus.svg"),
    ),
    (
        "icons/paperclip.svg",
        include_bytes!("../../assets/icons/paperclip.svg"),
    ),
    (
        "icons/plus.svg",
        include_bytes!("../../assets/icons/plus.svg"),
    ),
    (
        "icons/sign-out.svg",
        include_bytes!("../../assets/icons/sign-out.svg"),
    ),
    (
        "icons/sparkle.svg",
        include_bytes!("../../assets/icons/sparkle.svg"),
    ),
    (
        "icons/square.svg",
        include_bytes!("../../assets/icons/square.svg"),
    ),
    (
        "icons/terminal-window.svg",
        include_bytes!("../../assets/icons/terminal-window.svg"),
    ),
    (
        "icons/user-circle.svg",
        include_bytes!("../../assets/icons/user-circle.svg"),
    ),
    (
        "icons/warning-circle.svg",
        include_bytes!("../../assets/icons/warning-circle.svg"),
    ),
    (
        "icons/wrench.svg",
        include_bytes!("../../assets/icons/wrench.svg"),
    ),
    (
        "icons/circle-notch.svg",
        include_bytes!("../../assets/icons/circle-notch.svg"),
    ),
    (
        "icons/magnifying-glass.svg",
        include_bytes!("../../assets/icons/magnifying-glass.svg"),
    ),
    (
        "icons/list-bullets.svg",
        include_bytes!("../../assets/icons/list-bullets.svg"),
    ),
    ("icons/x.svg", include_bytes!("../../assets/icons/x.svg")),
    (
        "icons/star.svg",
        include_bytes!("../../assets/icons/star.svg"),
    ),
    (
        "icons/star-fill.svg",
        include_bytes!("../../assets/icons/star-fill.svg"),
    ),
    (
        "icons/caret-left.svg",
        include_bytes!("../../assets/icons/caret-left.svg"),
    ),
    (
        "icons/caret-right.svg",
        include_bytes!("../../assets/icons/caret-right.svg"),
    ),
    (
        "icons/arrows-out.svg",
        include_bytes!("../../assets/icons/arrows-out.svg"),
    ),
    (
        "icons/shuffle.svg",
        include_bytes!("../../assets/icons/shuffle.svg"),
    ),
    (
        "icons/magic-wand.svg",
        include_bytes!("../../assets/icons/magic-wand.svg"),
    ),
    (
        "icons/stop.svg",
        include_bytes!("../../assets/icons/stop.svg"),
    ),
    (
        "icons/paint-brush.svg",
        include_bytes!("../../assets/icons/paint-brush.svg"),
    ),
    (
        "icons/arrow-square-out.svg",
        include_bytes!("../../assets/icons/arrow-square-out.svg"),
    ),
    (
        "icons/pencil.svg",
        include_bytes!("../../assets/icons/pencil.svg"),
    ),
    (
        "icons/trash.svg",
        include_bytes!("../../assets/icons/trash.svg"),
    ),
    (
        "icons/folder-move.svg",
        include_bytes!("../../assets/icons/folder-move.svg"),
    ),
    (
        "icons/shield-check.svg",
        include_bytes!("../../assets/icons/shield-check.svg"),
    ),
    (
        "icons/shield-bolt.svg",
        include_bytes!("../../assets/icons/shield-bolt.svg"),
    ),
    (
        "icons/shield-slash.svg",
        include_bytes!("../../assets/icons/shield-slash.svg"),
    ),
];

const FONTS: &[&[u8]] = &[
    include_bytes!("../../assets/fonts/Geist-Bold.ttf"),
    include_bytes!("../../assets/fonts/Geist-Medium.ttf"),
    include_bytes!("../../assets/fonts/Geist-Regular.ttf"),
    include_bytes!("../../assets/fonts/Geist-SemiBold.ttf"),
    include_bytes!("../../assets/fonts/GeistMono-Medium.ttf"),
    include_bytes!("../../assets/fonts/GeistMono-Regular.ttf"),
];

/// Fuente de recursos para GPUI (`svg().path("icons/…")`).
pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        Ok(ICONS
            .iter()
            .find(|(name, _)| *name == path)
            .map(|(_, bytes)| Cow::Borrowed(*bytes)))
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        Ok(ICONS
            .iter()
            .filter(|(name, _)| name.starts_with(path))
            .map(|(name, _)| SharedString::from(*name))
            .collect())
    }
}

/// Registra Geist y Geist Mono en el sistema de texto.
pub fn load_fonts(cx: &App) {
    let fonts = FONTS.iter().map(|bytes| Cow::Borrowed(*bytes)).collect();
    if let Err(error) = cx.text_system().add_fonts(fonts) {
        eprintln!("No se pudieron cargar las fuentes: {error}");
    }
}
