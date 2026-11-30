//! Ventana principal: sidebar con los 4 modos, selector global de
//! proveedor/modelo y componentes de UI compartidos (tema, botones e input).

use std::collections::HashMap;
use std::ops::Range;
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, App, Bounds, ClickEvent, ClipboardItem, ContentMask, Context, Corner, CursorStyle,
    ElementId, ElementInputHandler, Entity, EntityInputHandler, EventEmitter, FocusHandle,
    Focusable, GlobalElementId, KeyBinding, LayoutId, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, PaintQuad, Pixels, Point, Rgba, ShapedLine, SharedString, Stateful, Style,
    TextRun, UTF16Selection, UnderlineStyle, Window, WindowControlArea, actions, anchored,
    deferred, div, fill, point, prelude::*, px, size,
};

use crate::db::Db;
use crate::db::models::{ProviderKey, ProviderKind};
use crate::providers::{ModelInfo, PermissionMode, create_provider, effort_label};
use crate::ui::chat_view::ChatView;
use crate::ui::code_view::CodeView;
use crate::ui::images_view::{DraggedImage, ImagesView, SendImageToChat};
use crate::ui::settings_view::{SettingsSaved, SettingsView};
use crate::ui::spending_view::SpendingView;

// ------------------------------------------------------------------ tema

/// Sistema visual de tipo editor: paneles planos separados por líneas finas,
/// radios pequeños, interfaz compacta y un color de identidad por proveedor.
pub mod theme {
    use gpui::{Rgba, rgb};

    use crate::db::models::ProviderKind;

    /// Barras de título, estado y riel lateral.
    pub fn rail() -> Rgba {
        rgb(0x15171c)
    }
    /// Área de contenido principal.
    pub fn bg() -> Rgba {
        rgb(0x1b1d23)
    }
    /// Paneles laterales y cabeceras de sección.
    pub fn panel() -> Rgba {
        rgb(0x181a1f)
    }
    /// Superficies ligeramente elevadas.
    pub fn surface() -> Rgba {
        rgb(0x21242b)
    }
    /// Hover y elementos seleccionados.
    pub fn raised() -> Rgba {
        rgb(0x2a2e37)
    }
    /// Líneas finas que separan paneles.
    pub fn border() -> Rgba {
        rgb(0x2b2f38)
    }
    pub fn border_strong() -> Rgba {
        rgb(0x3a3f4a)
    }
    pub fn text() -> Rgba {
        rgb(0xdcdfe6)
    }
    pub fn muted() -> Rgba {
        rgb(0x949aa8)
    }
    pub fn faint() -> Rgba {
        rgb(0x626876)
    }
    /// Acento neutro de la app (cuando no hay proveedor activo).
    pub fn accent() -> Rgba {
        rgb(0x8c9eff)
    }
    /// Texto sobre fondos de acento.
    pub fn on_accent() -> Rgba {
        rgb(0x111318)
    }
    pub fn success() -> Rgba {
        rgb(0x5fca8e)
    }
    pub fn danger() -> Rgba {
        rgb(0xe86671)
    }
    pub fn removed_bg() -> Rgba {
        rgb(0x3b1f25)
    }

    /// Color de identidad de cada proveedor.
    pub fn provider(kind: ProviderKind) -> Rgba {
        match kind {
            ProviderKind::OpenAi => rgb(0x4fd1a5),
            ProviderKind::Anthropic => rgb(0xe3b05c),
            ProviderKind::Gemini => rgb(0x6fa6ff),
            ProviderKind::OpenRouter => rgb(0xb38bfa),
            ProviderKind::ChatGpt => rgb(0xd5dbe5),
        }
    }

    pub fn provider_or_accent(kind: Option<ProviderKind>) -> Rgba {
        kind.map(provider).unwrap_or_else(accent)
    }

    /// Versión translúcida de un color (para fondos tintados).
    pub fn tint(color: Rgba, alpha: f32) -> Rgba {
        Rgba { a: alpha, ..color }
    }

    /// Radios: casi rectos, como en un editor.
    pub const RADIUS_SM: f32 = 3.;
    pub const RADIUS: f32 = 4.;
    pub const RADIUS_LG: f32 = 6.;

    /// Geist (interfaz) y Geist Mono (código), incrustadas en la app.
    pub const UI: &str = "Geist";
    pub const MONO: &str = "Geist Mono";
}

/// Iconos Phosphor (estilo regular) incrustados en la app.
pub mod icon {
    pub const CHAT: &str = "icons/chat-circle-dots.svg";
    pub const CODE: &str = "icons/code.svg";
    pub const IMAGE: &str = "icons/image.svg";
    pub const SETTINGS: &str = "icons/gear-six.svg";
    pub const ATTACH: &str = "icons/paperclip.svg";
    pub const ADD: &str = "icons/plus.svg";
    pub const FOLDER: &str = "icons/folder-simple.svg";
    pub const FOLDER_OPEN: &str = "icons/folder-open.svg";
    pub const FILE: &str = "icons/file.svg";
    pub const REFRESH: &str = "icons/arrow-clockwise.svg";
    pub const CHEVRON_DOWN: &str = "icons/caret-down.svg";
    pub const CHECK: &str = "icons/check.svg";
    pub const CLOSE: &str = "icons/x.svg";
    pub const MINUS: &str = "icons/minus.svg";
    pub const SQUARE: &str = "icons/square.svg";
    pub const RESTORE: &str = "icons/copy.svg";
    pub const DOCUMENT: &str = "icons/file-text.svg";
    pub const EXPORT: &str = "icons/export.svg";
    pub const TERMINAL: &str = "icons/terminal-window.svg";
    pub const TOOL: &str = "icons/wrench.svg";
    pub const SEND: &str = "icons/arrow-up.svg";
    pub const EFFORT: &str = "icons/brain.svg";
    pub const SPARKLE: &str = "icons/sparkle.svg";
    pub const USER: &str = "icons/user-circle.svg";
    pub const SIGN_OUT: &str = "icons/sign-out.svg";
    pub const WARNING: &str = "icons/warning-circle.svg";
    pub const CHART: &str = "icons/chart-bar.svg";
    pub const KEY: &str = "icons/key.svg";
    pub const TRASH: &str = "icons/trash.svg";
    pub const RENAME: &str = "icons/pencil.svg";
    pub const MOVE: &str = "icons/folder-move.svg";
    pub const PERMISSION_ASK: &str = "icons/shield-check.svg";
    pub const PERMISSION_AUTO: &str = "icons/shield-bolt.svg";
    pub const PERMISSION_FULL: &str = "icons/shield-slash.svg";
    pub const SPINNER: &str = "icons/circle-notch.svg";
    pub const SEARCH: &str = "icons/magnifying-glass.svg";
    pub const LIST: &str = "icons/list-bullets.svg";
    pub const STAR: &str = "icons/star.svg";
    pub const STAR_FILL: &str = "icons/star-fill.svg";
    pub const CARET_LEFT: &str = "icons/caret-left.svg";
    pub const CARET_RIGHT: &str = "icons/caret-right.svg";
    pub const EXPAND: &str = "icons/arrows-out.svg";
    pub const SHUFFLE: &str = "icons/shuffle.svg";
    pub const MAGIC: &str = "icons/magic-wand.svg";
    pub const STOP: &str = "icons/stop.svg";
    pub const BRUSH: &str = "icons/paint-brush.svg";
    pub const OPEN: &str = "icons/arrow-square-out.svg";
}

/// Icono SVG con tamaño y color.
pub fn icon_glyph(path: &'static str, size: f32, color: Rgba) -> gpui::Svg {
    gpui::svg()
        .path(path)
        .flex_shrink_0()
        .size(px(size))
        .text_color(color)
}

/// Texto breve que aparece al pasar el ratón sobre un control.
pub struct Tooltip(SharedString);

impl Render for Tooltip {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .font_family(theme::UI)
            .px(px(8.))
            .py(px(4.))
            .rounded(px(theme::RADIUS))
            .border_1()
            .border_color(theme::border_strong())
            .bg(theme::panel())
            .shadow_md()
            .text_size(px(12.))
            .text_color(theme::text())
            .child(self.0.clone())
    }
}

/// Constructor de tooltip para `.tooltip(...)`.
pub fn tooltip(text: impl Into<SharedString>) -> impl Fn(&mut Window, &mut App) -> gpui::AnyView {
    let text: SharedString = text.into();
    move |_, cx| cx.new(|_| Tooltip(text.clone())).into()
}

/// Botón principal relleno con un color (acento o color del proveedor).
pub fn styled_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    background: Rgba,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<gpui::Div> {
    div()
        .id(id)
        .flex()
        .flex_shrink_0()
        .items_center()
        .justify_center()
        .px(px(12.))
        .h(px(26.))
        .rounded(px(theme::RADIUS))
        .bg(background)
        .text_size(px(13.))
        .font_weight(gpui::FontWeight::MEDIUM)
        .text_color(theme::on_accent())
        .cursor_pointer()
        .hover(|s| s.opacity(0.88))
        .active(|s| s.opacity(0.75))
        .child(label.into())
        .on_click(on_click)
}

/// Botón cuadrado de sólo icono.
pub fn icon_button(
    id: impl Into<ElementId>,
    glyph: &'static str,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<gpui::Div> {
    div()
        .id(id)
        .flex()
        .flex_shrink_0()
        .items_center()
        .justify_center()
        .size(px(24.))
        .rounded(px(theme::RADIUS))
        .cursor_pointer()
        .hover(|s| s.bg(theme::raised()))
        .active(|s| s.bg(theme::surface()))
        .child(icon_glyph(glyph, 12., theme::muted()))
        .on_click(on_click)
}


/// Botón principal de sólo icono, relleno con un color.
pub fn icon_fill_button(
    id: impl Into<ElementId>,
    glyph: &'static str,
    background: Rgba,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<gpui::Div> {
    div()
        .id(id)
        .flex()
        .flex_shrink_0()
        .items_center()
        .justify_center()
        .size(px(28.))
        .rounded(px(theme::RADIUS))
        .bg(background)
        .cursor_pointer()
        .hover(|s| s.opacity(0.88))
        .active(|s| s.opacity(0.75))
        .child(icon_glyph(glyph, 15., theme::on_accent()))
        .on_click(on_click)
}

/// Casilla de verificación.
pub fn checkbox(
    id: impl Into<ElementId>,
    checked: bool,
    color: Rgba,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<gpui::Div> {
    div()
        .id(id)
        .flex()
        .flex_shrink_0()
        .items_center()
        .justify_center()
        .size(px(14.))
        .rounded(px(theme::RADIUS_SM))
        .border_1()
        .border_color(if checked {
            color
        } else {
            theme::border_strong()
        })
        .bg(if checked {
            color
        } else {
            theme::tint(color, 0.0)
        })
        .cursor_pointer()
        .when(checked, |d| {
            d.child(icon_glyph(icon::CHECK, 9., theme::on_accent()))
        })
        .on_click(on_click)
}

/// Marca cuadrada con el color de un proveedor.
pub fn provider_dot(kind: ProviderKind, size: f32) -> gpui::Div {
    div()
        .flex_shrink_0()
        .size(px(size))
        .rounded(px(2.))
        .bg(theme::provider(kind))
}

/// Título de sección.
pub fn section_title(text: impl Into<SharedString>) -> gpui::Div {
    div()
        .text_size(px(13.))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(theme::text())
        .child(text.into())
}

/// Cabecera de panel con línea inferior.
pub fn panel_header() -> gpui::Div {
    div()
        .flex()
        .flex_shrink_0()
        .items_center()
        .gap_2()
        .h(px(32.))
        .px(px(10.))
        .border_b_1()
        .border_color(theme::border())
}

// ------------------------------------------------------------------ input de texto

actions!(
    text_input,
    [
        Backspace,
        Delete,
        Left,
        Right,
        SelectLeft,
        SelectRight,
        SelectAll,
        Home,
        End,
        Paste,
        Cut,
        Copy,
        Submit,
        HistoryUp,
        HistoryDown
    ]
);

pub fn bind_text_input_keys(cx: &mut App) {
    let context = Some("TextInput");
    cx.bind_keys([
        KeyBinding::new("backspace", Backspace, context),
        KeyBinding::new("delete", Delete, context),
        KeyBinding::new("left", Left, context),
        KeyBinding::new("right", Right, context),
        KeyBinding::new("shift-left", SelectLeft, context),
        KeyBinding::new("shift-right", SelectRight, context),
        KeyBinding::new("secondary-a", SelectAll, context),
        KeyBinding::new("secondary-v", Paste, context),
        KeyBinding::new("secondary-c", Copy, context),
        KeyBinding::new("secondary-x", Cut, context),
        KeyBinding::new("home", Home, context),
        KeyBinding::new("end", End, context),
        KeyBinding::new("enter", Submit, context),
        KeyBinding::new("up", HistoryUp, context),
        KeyBinding::new("down", HistoryDown, context),
    ]);
}

/// Evento emitido al pulsar Enter.
pub struct TextSubmitted;

/// Flecha arriba (-1) o abajo (+1) en un campo de una línea (historial).
pub struct TextHistory(pub i32);

/// Lo que se pegó en un campo que admite adjuntos y no es texto.
pub enum Pasted {
    Image(gpui::Image),
    Paths(Vec<std::path::PathBuf>),
    /// El portapapeles tiene algo que GPUI no sabe leer (p. ej. una captura
    /// en formato de mapa de bits).
    Unknown,
}

/// Campo de texto de una línea con selección, portapapeles e IME.
pub struct TextInput {
    focus_handle: FocusHandle,
    content: SharedString,
    placeholder: SharedString,
    selected_range: Range<usize>,
    selection_reversed: bool,
    marked_range: Option<Range<usize>>,
    last_layout: Option<ShapedLine>,
    last_bounds: Option<Bounds<Pixels>>,
    scroll_x: Pixels,
    is_selecting: bool,
    chromeless: bool,
    accepts_files: bool,
}

impl EventEmitter<TextSubmitted> for TextInput {}
impl EventEmitter<TextHistory> for TextInput {}

/// Rutas de archivos existentes en un texto pegado: una por línea, entre
/// comillas («Copiar como ruta») o seguidas sin separar (como las da GPUI al
/// copiar archivos en el Explorador). Vacío si el texto no es sólo rutas.
pub fn pasted_paths(text: &str) -> Vec<std::path::PathBuf> {
    let mut paths = Vec::new();
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let line = line.trim_matches('"');
        let bytes = line.as_bytes();
        // Cada «X:\» abre una ruta nueva: los dos puntos sólo van tras la unidad.
        let starts: Vec<usize> = (0..bytes.len())
            .filter(|&i| {
                bytes[i].is_ascii_alphabetic()
                    && bytes.get(i + 1) == Some(&b':')
                    && matches!(bytes.get(i + 2), Some(b'\\') | Some(b'/'))
            })
            .collect();
        if starts.first() != Some(&0) {
            return Vec::new();
        }
        for (n, &start) in starts.iter().enumerate() {
            let end = starts.get(n + 1).copied().unwrap_or(line.len());
            let path = std::path::PathBuf::from(line[start..end].trim().trim_matches('"'));
            if !path.is_file() {
                return Vec::new();
            }
            paths.push(path);
        }
    }
    paths
}
impl EventEmitter<Pasted> for TextInput {}

impl TextInput {
    pub fn new(cx: &mut Context<Self>, placeholder: impl Into<SharedString>) -> Self {
        Self {
            focus_handle: cx.focus_handle(),
            content: SharedString::default(),
            placeholder: placeholder.into(),
            selected_range: 0..0,
            selection_reversed: false,
            marked_range: None,
            last_layout: None,
            last_bounds: None,
            scroll_x: px(0.),
            is_selecting: false,
            chromeless: false,
            accepts_files: false,
        }
    }

    /// Al pegar imágenes o archivos, avisa con `Pasted` en lugar de pegar texto.
    pub fn accept_files(mut self) -> Self {
        self.accepts_files = true;
        self
    }

    /// Variante sin marco ni fondo, para integrarla en compositores.
    pub fn chromeless(mut self) -> Self {
        self.chromeless = true;
        self
    }

    pub fn text(&self) -> String {
        self.content.to_string()
    }

    pub fn set_text(&mut self, text: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.content = text.into();
        let end = self.content.len();
        self.selected_range = end..end;
        self.selection_reversed = false;
        self.marked_range = None;
        cx.notify();
    }

    fn left(&mut self, _: &Left, _: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            self.move_to(self.previous_boundary(self.cursor_offset()), cx);
        } else {
            self.move_to(self.selected_range.start, cx)
        }
    }

    fn right(&mut self, _: &Right, _: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            self.move_to(self.next_boundary(self.selected_range.end), cx);
        } else {
            self.move_to(self.selected_range.end, cx)
        }
    }

    fn select_left(&mut self, _: &SelectLeft, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.previous_boundary(self.cursor_offset()), cx);
    }

    fn select_right(&mut self, _: &SelectRight, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.next_boundary(self.cursor_offset()), cx);
    }

    fn select_all(&mut self, _: &SelectAll, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(0, cx);
        self.select_to(self.content.len(), cx)
    }

    fn home(&mut self, _: &Home, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(0, cx);
    }

    fn end(&mut self, _: &End, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(self.content.len(), cx);
    }

    fn submit(&mut self, _: &Submit, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(TextSubmitted);
    }

    fn history_up(&mut self, _: &HistoryUp, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(TextHistory(-1));
    }

    fn history_down(&mut self, _: &HistoryDown, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(TextHistory(1));
    }

    /// Da el foco al campo.
    pub fn focus(&self, window: &mut Window) {
        window.focus(&self.focus_handle);
    }

    fn backspace(&mut self, _: &Backspace, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            self.select_to(self.previous_boundary(self.cursor_offset()), cx)
        }
        self.replace_text_in_range(None, "", window, cx)
    }

    fn delete(&mut self, _: &Delete, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            self.select_to(self.next_boundary(self.cursor_offset()), cx)
        }
        self.replace_text_in_range(None, "", window, cx)
    }

    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus_handle);
        self.is_selecting = true;
        if event.modifiers.shift {
            self.select_to(self.index_for_mouse_position(event.position), cx);
        } else {
            self.move_to(self.index_for_mouse_position(event.position), cx)
        }
    }

    fn on_mouse_up(&mut self, _: &MouseUpEvent, _: &mut Window, _: &mut Context<Self>) {
        self.is_selecting = false;
    }

    fn on_mouse_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.is_selecting {
            self.select_to(self.index_for_mouse_position(event.position), cx);
        }
    }

    fn paste(&mut self, _: &Paste, window: &mut Window, cx: &mut Context<Self>) {
        let item = cx.read_from_clipboard();
        if self.accepts_files {
            let image = item.as_ref().and_then(|item| {
                item.entries().iter().find_map(|entry| match entry {
                    gpui::ClipboardEntry::Image(image) => Some(image.clone()),
                    _ => None,
                })
            });
            if let Some(image) = image {
                cx.emit(Pasted::Image(image));
                return;
            }
            match item.as_ref().and_then(|item| item.text()) {
                Some(text) => {
                    let paths = pasted_paths(&text);
                    if !paths.is_empty() {
                        cx.emit(Pasted::Paths(paths));
                        return;
                    }
                }
                None => {
                    cx.emit(Pasted::Unknown);
                    return;
                }
            }
        }
        if let Some(text) = item.and_then(|item| item.text()) {
            let single_line = text.replace("\r\n", " ").replace('\n', " ");
            self.replace_text_in_range(None, &single_line, window, cx);
        }
    }

    fn copy(&mut self, _: &Copy, _: &mut Window, cx: &mut Context<Self>) {
        if !self.selected_range.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(
                self.content[self.selected_range.clone()].to_string(),
            ));
        }
    }

    fn cut(&mut self, _: &Cut, window: &mut Window, cx: &mut Context<Self>) {
        if !self.selected_range.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(
                self.content[self.selected_range.clone()].to_string(),
            ));
            self.replace_text_in_range(None, "", window, cx)
        }
    }

    fn move_to(&mut self, offset: usize, cx: &mut Context<Self>) {
        self.selected_range = offset..offset;
        cx.notify()
    }

    fn cursor_offset(&self) -> usize {
        if self.selection_reversed {
            self.selected_range.start
        } else {
            self.selected_range.end
        }
    }

    fn index_for_mouse_position(&self, position: Point<Pixels>) -> usize {
        if self.content.is_empty() {
            return 0;
        }
        let (Some(bounds), Some(line)) = (self.last_bounds.as_ref(), self.last_layout.as_ref())
        else {
            return 0;
        };
        if position.y < bounds.top() {
            return 0;
        }
        if position.y > bounds.bottom() {
            return self.content.len();
        }
        line.closest_index_for_x(position.x - bounds.left() + self.scroll_x)
    }

    fn select_to(&mut self, offset: usize, cx: &mut Context<Self>) {
        if self.selection_reversed {
            self.selected_range.start = offset
        } else {
            self.selected_range.end = offset
        };
        if self.selected_range.end < self.selected_range.start {
            self.selection_reversed = !self.selection_reversed;
            self.selected_range = self.selected_range.end..self.selected_range.start;
        }
        cx.notify()
    }

    fn offset_from_utf16(&self, offset: usize) -> usize {
        let mut utf8_offset = 0;
        let mut utf16_count = 0;
        for ch in self.content.chars() {
            if utf16_count >= offset {
                break;
            }
            utf16_count += ch.len_utf16();
            utf8_offset += ch.len_utf8();
        }
        utf8_offset
    }

    fn offset_to_utf16(&self, offset: usize) -> usize {
        let mut utf16_offset = 0;
        let mut utf8_count = 0;
        for ch in self.content.chars() {
            if utf8_count >= offset {
                break;
            }
            utf8_count += ch.len_utf8();
            utf16_offset += ch.len_utf16();
        }
        utf16_offset
    }

    fn range_to_utf16(&self, range: &Range<usize>) -> Range<usize> {
        self.offset_to_utf16(range.start)..self.offset_to_utf16(range.end)
    }

    fn range_from_utf16(&self, range_utf16: &Range<usize>) -> Range<usize> {
        self.offset_from_utf16(range_utf16.start)..self.offset_from_utf16(range_utf16.end)
    }

    fn previous_boundary(&self, offset: usize) -> usize {
        self.content
            .char_indices()
            .rev()
            .find_map(|(idx, _)| (idx < offset).then_some(idx))
            .unwrap_or(0)
    }

    fn next_boundary(&self, offset: usize) -> usize {
        self.content
            .char_indices()
            .find_map(|(idx, _)| (idx > offset).then_some(idx))
            .unwrap_or(self.content.len())
    }
}

impl EntityInputHandler for TextInput {
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        actual_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let range = self.range_from_utf16(&range_utf16);
        actual_range.replace(self.range_to_utf16(&range));
        Some(self.content[range].to_string())
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.range_to_utf16(&self.selected_range),
            reversed: self.selection_reversed,
        })
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        self.marked_range
            .as_ref()
            .map(|range| self.range_to_utf16(range))
    }

    fn unmark_text(&mut self, _window: &mut Window, _cx: &mut Context<Self>) {
        self.marked_range = None;
    }

    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = range_utf16
            .as_ref()
            .map(|range_utf16| self.range_from_utf16(range_utf16))
            .or(self.marked_range.clone())
            .unwrap_or(self.selected_range.clone());
        self.content =
            (self.content[0..range.start].to_owned() + new_text + &self.content[range.end..])
                .into();
        self.selected_range = range.start + new_text.len()..range.start + new_text.len();
        self.marked_range.take();
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_range_utf16: Option<Range<usize>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = range_utf16
            .as_ref()
            .map(|range_utf16| self.range_from_utf16(range_utf16))
            .or(self.marked_range.clone())
            .unwrap_or(self.selected_range.clone());
        self.content =
            (self.content[0..range.start].to_owned() + new_text + &self.content[range.end..])
                .into();
        self.marked_range = if new_text.is_empty() {
            None
        } else {
            Some(range.start..range.start + new_text.len())
        };
        self.selected_range = new_selected_range_utf16
            .as_ref()
            .map(|range_utf16| self.range_from_utf16(range_utf16))
            .map(|new_range| new_range.start + range.start..new_range.end + range.start)
            .unwrap_or_else(|| range.start + new_text.len()..range.start + new_text.len());
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let last_layout = self.last_layout.as_ref()?;
        let range = self.range_from_utf16(&range_utf16);
        Some(Bounds::from_corners(
            point(
                bounds.left() + last_layout.x_for_index(range.start) - self.scroll_x,
                bounds.top(),
            ),
            point(
                bounds.left() + last_layout.x_for_index(range.end) - self.scroll_x,
                bounds.bottom(),
            ),
        ))
    }

    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        let line_point = self.last_bounds?.localize(&point)?;
        let last_layout = self.last_layout.as_ref()?;
        let utf8_index = last_layout.index_for_x(line_point.x + self.scroll_x)?;
        Some(self.offset_to_utf16(utf8_index))
    }
}

struct TextElement {
    input: Entity<TextInput>,
}

struct PrepaintState {
    line: Option<ShapedLine>,
    cursor: Option<PaintQuad>,
    selection: Option<PaintQuad>,
    scroll_x: Pixels,
}

impl IntoElement for TextElement {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for TextElement {
    type RequestLayoutState = ();
    type PrepaintState = PrepaintState;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style::default();
        style.flex_grow = 1.;
        style.flex_shrink = 1.;
        style.flex_basis = gpui::Length::Definite(px(0.).into());
        style.min_size.width = px(0.).into();
        style.size.height = window.line_height().into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let input = self.input.read(cx);
        let content = input.content.clone();
        let selected_range = input.selected_range.clone();
        let cursor = input.cursor_offset();
        let style = window.text_style();

        let (display_text, text_color) = if content.is_empty() {
            (input.placeholder.clone(), theme::faint().into())
        } else {
            (content, style.color)
        };

        let run = TextRun {
            len: display_text.len(),
            font: style.font(),
            color: text_color,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let runs = if let Some(marked_range) = input.marked_range.as_ref() {
            vec![
                TextRun {
                    len: marked_range.start,
                    ..run.clone()
                },
                TextRun {
                    len: marked_range.end - marked_range.start,
                    underline: Some(UnderlineStyle {
                        color: Some(run.color),
                        thickness: px(1.0),
                        wavy: false,
                    }),
                    ..run.clone()
                },
                TextRun {
                    len: display_text.len() - marked_range.end,
                    ..run
                },
            ]
            .into_iter()
            .filter(|run| run.len > 0)
            .collect()
        } else {
            vec![run]
        };

        let font_size = style.font_size.to_pixels(window.rem_size());
        let line = window
            .text_system()
            .shape_line(display_text, font_size, &runs, None);

        // Desplazamiento horizontal para mantener el cursor visible.
        let cursor_x = if input.content.is_empty() {
            px(0.)
        } else {
            line.x_for_index(cursor)
        };
        let width = bounds.size.width;
        let mut scroll_x = input.scroll_x;
        if cursor_x - scroll_x < px(0.) {
            scroll_x = cursor_x;
        } else if cursor_x - scroll_x > width - px(2.) {
            scroll_x = cursor_x - width + px(2.);
        }
        if line.width <= width {
            scroll_x = px(0.);
        }

        let origin_x = bounds.left() - scroll_x;
        let (selection, cursor) = if selected_range.is_empty() {
            (
                None,
                Some(fill(
                    Bounds::new(
                        point(origin_x + cursor_x, bounds.top()),
                        size(px(1.5), bounds.bottom() - bounds.top()),
                    ),
                    theme::accent(),
                )),
            )
        } else {
            (
                Some(fill(
                    Bounds::from_corners(
                        point(
                            origin_x + line.x_for_index(selected_range.start),
                            bounds.top(),
                        ),
                        point(
                            origin_x + line.x_for_index(selected_range.end),
                            bounds.bottom(),
                        ),
                    ),
                    gpui::rgba(0x5b8def55),
                )),
                None,
            )
        };
        PrepaintState {
            line: Some(line),
            cursor,
            selection,
            scroll_x,
        }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let focus_handle = self.input.read(cx).focus_handle.clone();
        window.handle_input(
            &focus_handle,
            ElementInputHandler::new(bounds, self.input.clone()),
            cx,
        );
        let scroll_x = prepaint.scroll_x;
        let line = prepaint.line.take().unwrap();
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            if let Some(selection) = prepaint.selection.take() {
                window.paint_quad(selection)
            }
            line.paint(
                point(bounds.left() - scroll_x, bounds.top()),
                window.line_height(),
                window,
                cx,
            )
            .ok();
            if focus_handle.is_focused(window)
                && let Some(cursor) = prepaint.cursor.take()
            {
                window.paint_quad(cursor);
            }
        });

        self.input.update(cx, |input, _cx| {
            input.last_layout = Some(line);
            input.last_bounds = Some(bounds);
            input.scroll_x = scroll_x;
        });
    }
}

impl Render for TextInput {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let focused = self.focus_handle.is_focused(window);
        div()
            .flex()
            .flex_1()
            .w_full()
            .min_w(px(60.))
            .key_context("TextInput")
            .track_focus(&self.focus_handle(cx))
            .cursor(CursorStyle::IBeam)
            .on_action(cx.listener(Self::backspace))
            .on_action(cx.listener(Self::delete))
            .on_action(cx.listener(Self::left))
            .on_action(cx.listener(Self::right))
            .on_action(cx.listener(Self::select_left))
            .on_action(cx.listener(Self::select_right))
            .on_action(cx.listener(Self::select_all))
            .on_action(cx.listener(Self::home))
            .on_action(cx.listener(Self::end))
            .on_action(cx.listener(Self::paste))
            .on_action(cx.listener(Self::cut))
            .on_action(cx.listener(Self::copy))
            .on_action(cx.listener(Self::submit))
            .on_action(cx.listener(Self::history_up))
            .on_action(cx.listener(Self::history_down))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .line_height(px(if self.chromeless { 22. } else { 20. }))
            .text_size(px(if self.chromeless { 14. } else { 13. }))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .text_color(theme::text())
                    .overflow_hidden()
                    .when(!self.chromeless, |d| {
                        d.px(px(8.))
                            .py(px(2.))
                            .rounded(px(theme::RADIUS))
                            .border_1()
                            .border_color(if focused {
                                theme::accent()
                            } else {
                                theme::border_strong()
                            })
                            .bg(theme::rail())
                    })
                    .child(TextElement { input: cx.entity() }),
            )
    }
}

impl Focusable for TextInput {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

// ------------------------------------------------------------------ catálogo de modelos

/// Estado de la carga de modelos de un proveedor.
pub enum CatalogState {
    Loading,
    Ready(Vec<ModelInfo>),
    Failed(String),
}

/// Modelos disponibles por proveedor, obtenidos automáticamente de cada API.
#[derive(Default)]
pub struct ModelCatalog {
    states: HashMap<ProviderKind, CatalogState>,
    generation: HashMap<ProviderKind, u64>,
}

pub struct CatalogHandle(pub Entity<ModelCatalog>);

impl gpui::Global for CatalogHandle {}

impl ModelCatalog {
    pub fn global(cx: &App) -> Entity<ModelCatalog> {
        cx.global::<CatalogHandle>().0.clone()
    }

    pub fn state(&self, kind: ProviderKind) -> Option<&CatalogState> {
        self.states.get(&kind)
    }

    pub fn models(&self, kind: ProviderKind) -> &[ModelInfo] {
        match self.states.get(&kind) {
            Some(CatalogState::Ready(models)) => models,
            _ => &[],
        }
    }

    /// Descarga (en Tokio) la lista de modelos del proveedor con esa clave.
    pub fn refresh(&mut self, kind: ProviderKind, api_key: String, cx: &mut Context<Self>) {
        let generation = self.generation.entry(kind).or_default();
        *generation += 1;
        let generation = *generation;
        self.states.insert(kind, CatalogState::Loading);
        cx.notify();

        let provider = create_provider(kind, &api_key);
        let task = crate::tokio_handle(cx).spawn(async move { provider.list_models().await });
        cx.spawn(async move |this, cx| {
            let result = task.await.map_err(|e| e.to_string()).and_then(|r| r);
            this.update(cx, |this, cx| {
                if this.generation.get(&kind) == Some(&generation) {
                    let state = match result {
                        Ok(models) => CatalogState::Ready(models),
                        Err(error) => CatalogState::Failed(error),
                    };
                    this.states.insert(kind, state);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    pub fn forget(&mut self, kind: ProviderKind, cx: &mut Context<Self>) {
        *self.generation.entry(kind).or_default() += 1;
        self.states.remove(&kind);
        cx.notify();
    }
}

// ------------------------------------------------------------------ selector de modelo

/// Para qué se va a usar un modelo; filtra la lista del selector.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ModelUse {
    /// Conversación (Modo Chat).
    Chat,
    /// Programación (Modo Código).
    Code,
    /// Chat o código (modelo por defecto en Ajustes).
    Any,
    /// Generación de imágenes.
    Image,
}

impl ModelUse {
    pub fn accepts(&self, model: &ModelInfo) -> bool {
        match self {
            ModelUse::Chat => model.chat,
            ModelUse::Code => model.code,
            ModelUse::Any => model.chat || model.code,
            ModelUse::Image => model.image,
        }
    }

    /// Proveedores conectados que sirven para este uso.
    pub fn providers(&self, cx: &App) -> Vec<ProviderKey> {
        ModelSelection::available(cx)
            .into_iter()
            .filter(|k| *self != ModelUse::Image || k.provider.suggested_image_model().is_some())
            .collect()
    }
}

/// Emitido cuando el usuario elige un modelo.
pub struct ModelPicked {
    pub provider: ProviderKind,
    pub id: String,
}

/// Desplegable con buscador. Con proveedor fijo lista sus modelos; sin él,
/// agrupa los modelos de todos los proveedores conectados para ese uso.
pub struct ModelPicker {
    id: SharedString,
    usage: ModelUse,
    width: f32,
    /// Proveedor fijo (Ajustes); `None` = todos los conectados.
    fixed: Option<ProviderKind>,
    provider: Option<ProviderKind>,
    selected: Option<String>,
    open: bool,
    closed_at: Option<Instant>,
    query: Entity<TextInput>,
    /// Abre la lista hacia arriba (selectores situados abajo, en el compositor).
    pub open_up: bool,
    /// Botón sin borde y de ancho ajustado (compositor).
    pub compact: bool,
}

impl EventEmitter<ModelPicked> for ModelPicker {}

impl ModelPicker {
    /// Selector de un solo proveedor (se fija con [`ModelPicker::set`]).
    pub fn new(id: &str, usage: ModelUse, width: f32, cx: &mut Context<Self>) -> Self {
        let mut picker = Self::grouped(id, usage, width, cx);
        picker.fixed = Some(ProviderKind::OpenAi);
        picker
    }

    /// Selector con los modelos de todos los proveedores conectados.
    pub fn grouped(id: &str, usage: ModelUse, width: f32, cx: &mut Context<Self>) -> Self {
        let query = cx.new(|cx| TextInput::new(cx, "Buscar modelo…"));
        cx.subscribe(&query, |this, _, _: &TextSubmitted, cx| {
            let first = this
                .candidates(cx)
                .into_iter()
                .flat_map(|(provider, models)| models.into_iter().map(move |m| (provider, m.id)))
                .next();
            let typed = this.query.read(cx).text().trim().to_string();
            match (first, this.provider) {
                (Some((provider, id)), _) => this.pick(provider, id, cx),
                (None, Some(provider)) if !typed.is_empty() => this.pick(provider, typed, cx),
                _ => {}
            }
        })
        .detach();
        cx.observe(&query, |_, _, cx| cx.notify()).detach();
        cx.observe(&ModelCatalog::global(cx), |_, _, cx| cx.notify())
            .detach();
        Self {
            id: SharedString::from(id.to_string()),
            usage,
            width,
            fixed: None,
            provider: None,
            selected: None,
            open: false,
            closed_at: None,
            query,
            open_up: false,
            compact: false,
        }
    }

    pub fn set(
        &mut self,
        provider: Option<ProviderKind>,
        selected: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if self.fixed.is_some() {
            self.fixed = provider;
        }
        if self.provider != provider {
            self.open = false;
        }
        self.provider = provider;
        self.selected = selected.filter(|s| !s.trim().is_empty());
        cx.notify();
    }

    /// Modelos que se muestran, agrupados por proveedor.
    fn candidates(&self, cx: &App) -> Vec<(ProviderKind, Vec<ModelInfo>)> {
        let providers: Vec<ProviderKind> = match self.fixed {
            Some(provider) => vec![provider],
            None => self
                .usage
                .providers(cx)
                .into_iter()
                .map(|k| k.provider)
                .collect(),
        };
        let query = self.query.read(cx).text().trim().to_lowercase();
        let catalog = ModelCatalog::global(cx);
        let catalog = catalog.read(cx);
        providers
            .into_iter()
            .map(|provider| {
                let models = catalog
                    .models(provider)
                    .iter()
                    .filter(|m| self.usage.accepts(m))
                    .filter(|m| {
                        query.is_empty()
                            || m.id.to_lowercase().contains(&query)
                            || m.label.to_lowercase().contains(&query)
                    })
                    .cloned()
                    .collect();
                (provider, models)
            })
            .collect()
    }

    fn pick(&mut self, provider: ProviderKind, id: String, cx: &mut Context<Self>) {
        self.provider = Some(provider);
        self.selected = Some(id.clone());
        self.open = false;
        self.query.update(cx, |input, cx| input.set_text("", cx));
        cx.emit(ModelPicked { provider, id });
        cx.notify();
    }

    fn toggle(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let just_closed = self
            .closed_at
            .is_some_and(|t| t.elapsed() < Duration::from_millis(300));
        if self.open {
            self.open = false;
        } else if !just_closed {
            self.open = true;
            window.focus(&self.query.focus_handle(cx));
        }
        cx.notify();
    }

    fn render_popup(&self, cx: &mut Context<Self>) -> gpui::Div {
        let groups = self.candidates(cx);
        let grouped = self.fixed.is_none();
        let catalog = ModelCatalog::global(cx);
        let typed = self.query.read(cx).text().trim().to_string();
        let total: usize = groups.iter().map(|(_, m)| m.len()).sum();
        let exact = groups
            .iter()
            .any(|(_, models)| models.iter().any(|m| m.id == typed));
        let custom = (!typed.is_empty() && !exact)
            .then_some(typed)
            .zip(self.provider);
        let list_id = SharedString::from(format!("{}-list", self.id));

        let mut rows: Vec<AnyElement> = Vec::new();
        let mut shown = 0usize;
        if groups.is_empty() {
            rows.push(
                div()
                    .px(px(8.))
                    .py(px(6.))
                    .text_size(px(12.))
                    .text_color(theme::muted())
                    .child("Conecta un proveedor en Ajustes")
                    .into_any_element(),
            );
        }
        for (provider, models) in groups {
            let status = match catalog.read(cx).state(provider) {
                Some(CatalogState::Loading) => Some((false, "Cargando modelos…".to_string())),
                Some(CatalogState::Failed(e)) => Some((true, e.clone())),
                None => Some((
                    false,
                    "Guarda la API key para cargar los modelos".to_string(),
                )),
                Some(CatalogState::Ready(_)) if models.is_empty() && grouped => None,
                Some(CatalogState::Ready(_)) => None,
            };
            if grouped {
                if models.is_empty() && status.is_none() {
                    continue;
                }
                rows.push(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .px(px(8.))
                        .pt(px(8.))
                        .pb(px(4.))
                        .text_size(px(11.))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(theme::muted())
                        .child(provider_dot(provider, 7.))
                        .child(provider.label())
                        .into_any_element(),
                );
            }
            if let Some((is_error, text)) = status {
                rows.push(
                    div()
                        .px(px(8.))
                        .py(px(4.))
                        .text_size(px(12.))
                        .text_color(if is_error {
                            theme::danger()
                        } else {
                            theme::muted()
                        })
                        .child(text)
                        .into_any_element(),
                );
            }
            let mark = theme::provider(provider);
            for model in models {
                if shown >= 400 {
                    break;
                }
                let selected = self.provider == Some(provider)
                    && self.selected.as_deref() == Some(model.id.as_str());
                let id = model.id.clone();
                let show_id = model.label != model.id;
                rows.push(
                    div()
                        .id(SharedString::from(format!("{}-item-{shown}", self.id)))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .gap_2()
                        .h(px(26.))
                        .px(px(8.))
                        .rounded(px(theme::RADIUS_SM))
                        .cursor_pointer()
                        .text_size(px(13.))
                        .when(selected, |d| d.bg(theme::raised()))
                        .hover(|s| s.bg(theme::surface()))
                        .child(div().w(px(3.)).h(px(12.)).rounded(px(1.)).bg(if selected {
                            mark
                        } else {
                            theme::tint(mark, 0.0)
                        }))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .child(model.label.clone()),
                        )
                        .when(show_id, |d| {
                            d.child(
                                div()
                                    .max_w(px(170.))
                                    .truncate()
                                    .text_size(px(12.))
                                    .text_color(theme::faint())
                                    .child(model.id.clone()),
                            )
                        })
                        .on_click(
                            cx.listener(move |this, _, _, cx| this.pick(provider, id.clone(), cx)),
                        )
                        .into_any_element(),
                );
                shown += 1;
            }
        }
        if let Some((typed, provider)) = custom {
            let id = typed.clone();
            rows.push(
                div()
                    .id(SharedString::from(format!("{}-custom", self.id)))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .h(px(26.))
                    .px(px(8.))
                    .rounded(px(theme::RADIUS_SM))
                    .cursor_pointer()
                    .text_size(px(13.))
                    .text_color(theme::muted())
                    .hover(|s| s.bg(theme::surface()))
                    .child(format!("Usar «{typed}» con {}", provider.label()))
                    .on_click(
                        cx.listener(move |this, _, _, cx| this.pick(provider, id.clone(), cx)),
                    )
                    .into_any_element(),
            );
        }

        div()
            .occlude()
            .w(px(self.width.max(360.)))
            .flex()
            .flex_col()
            .bg(theme::panel())
            .border_1()
            .border_color(theme::border_strong())
            .rounded(px(theme::RADIUS_LG))
            .shadow_md()
            .overflow_hidden()
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                this.open = false;
                this.closed_at = Some(Instant::now());
                cx.notify();
            }))
            .child(
                div()
                    .p(px(6.))
                    .border_b_1()
                    .border_color(theme::border())
                    .child(self.query.clone()),
            )
            .child(
                div()
                    .id(list_id)
                    .max_h(px(340.))
                    .overflow_y_scroll()
                    .p(px(4.))
                    .flex()
                    .flex_col()
                    .children(rows),
            )
            .when(total > 400, |d| {
                d.child(
                    div()
                        .px(px(10.))
                        .py(px(6.))
                        .border_t_1()
                        .border_color(theme::border())
                        .text_size(px(12.))
                        .text_color(theme::faint())
                        .child(format!("Mostrando 400 de {total}. Escribe para filtrar.")),
                )
            })
    }
}

impl Render for ModelPicker {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let catalog = ModelCatalog::global(cx);
        let catalog = catalog.read(cx);
        let state = self.provider.and_then(|p| catalog.state(p));
        let text = match (&self.selected, state) {
            (Some(id), _) => self
                .provider
                .and_then(|p| catalog.models(p).iter().find(|m| &m.id == id))
                .map(|m| m.label.clone())
                .unwrap_or_else(|| id.clone()),
            (None, Some(CatalogState::Loading)) => "Cargando modelos…".to_string(),
            (None, _) => "Selecciona un modelo".to_string(),
        };
        let open = self.open;
        let popup = open.then(|| self.render_popup(cx));
        let compact = self.compact;

        div()
            .relative()
            .flex_shrink_0()
            .when(!compact, |d| d.w(px(self.width)))
            .when(compact, |d| d.max_w(px(self.width)))
            .child(
                div()
                    .id(SharedString::from(format!("{}-button", self.id)))
                    .flex()
                    .items_center()
                    .gap_2()
                    .px(px(8.))
                    .rounded(px(theme::RADIUS))
                    .text_size(px(13.))
                    .cursor_pointer()
                    .when(!compact, |d| {
                        d.h(px(26.))
                            .border_1()
                            .border_color(if open {
                                theme::provider_or_accent(self.provider)
                            } else {
                                theme::border_strong()
                            })
                            .bg(theme::rail())
                            .hover(|s| s.bg(theme::surface()))
                    })
                    .when(compact, |d| {
                        d.h(px(28.))
                            .text_color(if open { theme::text() } else { theme::muted() })
                            .when(open, |d| d.bg(theme::raised()))
                            .hover(|s| s.bg(theme::raised()).text_color(theme::text()))
                    })
                    .children(self.provider.map(|p| provider_dot(p, 8.)))
                    .child(div().flex_1().min_w_0().truncate().child(text))
                    .child(icon_glyph(icon::CHEVRON_DOWN, 9., theme::faint()))
                    .on_click(cx.listener(|this, _, window, cx| this.toggle(window, cx))),
            )
            .children(popup.map(|popup| popup_layer(popup, self.open_up)))
    }
}

// ------------------------------------------------------------------ selector de esfuerzo

/// Emitido al elegir un nivel de esfuerzo (`None` = predeterminado del modelo).
pub struct EffortPicked(pub Option<String>);

/// Deslizador escalonado con los niveles de esfuerzo que admite el modelo.
/// Clic o arrastre sobre las barras para elegir; clic en el nivel activo (o
/// en la etiqueta) vuelve a «Auto», el predeterminado del modelo.
pub struct EffortPicker {
    id: SharedString,
    options: Vec<String>,
    default: Option<String>,
    selected: Option<String>,
    dragging: bool,
}

impl EventEmitter<EffortPicked> for EffortPicker {}

impl EffortPicker {
    pub fn new(id: &str) -> Self {
        Self {
            id: SharedString::from(id.to_string()),
            options: Vec::new(),
            default: None,
            selected: None,
            dragging: false,
        }
    }

    pub fn set(
        &mut self,
        options: Vec<String>,
        default: Option<String>,
        selected: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.selected = selected.filter(|s| options.contains(s));
        self.options = options;
        self.default = default;
        self.dragging = false;
        cx.notify();
    }

    fn pick(&mut self, value: Option<String>, cx: &mut Context<Self>) {
        if self.selected != value {
            self.selected = value.clone();
            cx.emit(EffortPicked(value));
            cx.notify();
        }
    }
}

/// Etiqueta corta para el deslizador; la completa va en el tooltip.
fn effort_short(effort: &str) -> String {
    match effort {
        "none" => "Sin".into(),
        "minimal" => "Mín.".into(),
        "max" => "Máx.".into(),
        other => effort_label(other),
    }
}

impl Render for EffortPicker {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.options.is_empty() {
            return div();
        }
        let explicit = self.selected.is_some();
        let current = self.selected.clone().or_else(|| self.default.clone());
        let active = current
            .as_ref()
            .and_then(|c| self.options.iter().position(|o| o == c));
        let fill = if explicit {
            theme::accent()
        } else {
            theme::muted()
        };
        let steps = self.options.len();
        let label = match (&self.selected, &self.default) {
            (Some(value), _) => effort_short(value),
            (None, _) => "Auto".to_string(),
        };
        let label_tip = match (&self.selected, &self.default) {
            (Some(_), _) => "Volver a automático".to_string(),
            (None, Some(default)) => format!("Automático · {}", effort_label(default)),
            (None, None) => "Automático".to_string(),
        };

        let bars = self.options.iter().enumerate().map(|(i, value)| {
            let height = if steps > 1 {
                5. + 11. * i as f32 / (steps - 1) as f32
            } else {
                12.
            };
            let on = active.is_some_and(|a| i <= a);
            div()
                .id(SharedString::from(format!("{}-step-{i}", self.id)))
                .w(px(9.))
                .h(px(28.))
                .flex()
                .items_end()
                .justify_center()
                .pb(px(7.))
                .cursor_pointer()
                .tooltip(tooltip(effort_label(value)))
                .child(div().w(px(4.)).h(px(height)).rounded(px(1.5)).bg(if on {
                    fill
                } else {
                    theme::border_strong()
                }))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                        let Some(value) = this.options.get(i).cloned() else {
                            return;
                        };
                        if this.selected.as_ref() == Some(&value) {
                            this.dragging = false;
                            this.pick(None, cx);
                        } else {
                            this.dragging = true;
                            this.pick(Some(value), cx);
                        }
                    }),
                )
                .on_mouse_move(cx.listener(move |this, event: &MouseMoveEvent, _, cx| {
                    if !this.dragging {
                        return;
                    }
                    if event.pressed_button != Some(MouseButton::Left) {
                        this.dragging = false;
                        return;
                    }
                    if let Some(value) = this.options.get(i).cloned() {
                        this.pick(Some(value), cx);
                    }
                }))
        });

        div()
            .flex()
            .flex_shrink_0()
            .items_center()
            .h(px(28.))
            .pl(px(6.))
            .rounded(px(theme::RADIUS))
            .child(
                div()
                    .pr(px(4.))
                    .child(icon_glyph(icon::EFFORT, 14., theme::muted())),
            )
            .child(div().flex().items_center().children(bars))
            .child(
                div()
                    .id(SharedString::from(format!("{}-label", self.id)))
                    .w(px(58.))
                    .h(px(28.))
                    .pl(px(6.))
                    .flex()
                    .items_center()
                    .rounded(px(theme::RADIUS))
                    .text_size(px(12.))
                    .text_color(if explicit {
                        theme::text()
                    } else {
                        theme::muted()
                    })
                    .when(explicit, |d| {
                        d.cursor_pointer().hover(|s| s.text_color(theme::muted()))
                    })
                    .tooltip(tooltip(label_tip))
                    .child(label)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.dragging = false;
                        this.pick(None, cx);
                    })),
            )
    }
}

// ------------------------------------------------------------------ selector de permisos

/// Emitido al elegir un modo de permisos del Modo Código.
pub struct PermissionPicked(pub PermissionMode);

/// Desplegable compacto con los modos de permisos (Preguntar, Auto, Libre).
pub struct PermissionPicker {
    pub mode: PermissionMode,
    open: bool,
    closed_at: Option<Instant>,
}

impl EventEmitter<PermissionPicked> for PermissionPicker {}

/// Icono y color de cada modo: el color avisa de cuánto se deja hacer al agente.
pub fn permission_look(mode: PermissionMode) -> (&'static str, Rgba) {
    match mode {
        PermissionMode::Ask => (icon::PERMISSION_ASK, theme::muted()),
        PermissionMode::Auto => (icon::PERMISSION_AUTO, theme::accent()),
        PermissionMode::Full => (icon::PERMISSION_FULL, theme::provider(ProviderKind::Anthropic)),
        PermissionMode::Plan => (icon::LIST, theme::success()),
    }
}

impl PermissionPicker {
    pub fn new(mode: PermissionMode) -> Self {
        Self {
            mode,
            open: false,
            closed_at: None,
        }
    }

    fn toggle(&mut self, cx: &mut Context<Self>) {
        let just_closed = self
            .closed_at
            .is_some_and(|t| t.elapsed() < Duration::from_millis(300));
        if self.open {
            self.open = false;
        } else if !just_closed {
            self.open = true;
        }
        cx.notify();
    }

    fn pick(&mut self, mode: PermissionMode, cx: &mut Context<Self>) {
        self.open = false;
        if self.mode != mode {
            self.mode = mode;
            cx.emit(PermissionPicked(mode));
        }
        cx.notify();
    }

    fn render_popup(&self, cx: &mut Context<Self>) -> gpui::Div {
        let rows = PermissionMode::ALL.into_iter().map(|mode| {
            let (glyph, color) = permission_look(mode);
            let selected = self.mode == mode;
            div()
                .id(SharedString::from(format!("permission-{}", mode.as_str())))
                .flex()
                .items_start()
                .gap(px(10.))
                .px(px(8.))
                .py(px(7.))
                .rounded(px(theme::RADIUS_SM))
                .cursor_pointer()
                .when(selected, |d| d.bg(theme::raised()))
                .hover(|s| s.bg(theme::surface()))
                .child(div().pt(px(1.)).child(icon_glyph(glyph, 15., color)))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(
                            div()
                                .text_size(px(13.))
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .text_color(theme::text())
                                .child(mode.label()),
                        )
                        .child(
                            div()
                                .text_size(px(11.))
                                .line_height(px(15.))
                                .text_color(theme::faint())
                                .child(mode.description()),
                        ),
                )
                .when(selected, |d| {
                    d.child(div().pt(px(2.)).child(icon_glyph(icon::CHECK, 12., theme::accent())))
                })
                .on_click(cx.listener(move |this, _, _, cx| this.pick(mode, cx)))
        });
        div()
            .occlude()
            .w(px(280.))
            .p(px(4.))
            .flex()
            .flex_col()
            .bg(theme::panel())
            .border_1()
            .border_color(theme::border_strong())
            .rounded(px(theme::RADIUS_LG))
            .shadow_md()
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                this.open = false;
                this.closed_at = Some(Instant::now());
                cx.notify();
            }))
            .child(
                div()
                    .px(px(8.))
                    .pt(px(4.))
                    .pb(px(4.))
                    .text_size(px(11.))
                    .text_color(theme::faint())
                    .child("Permisos"),
            )
            .children(rows)
    }
}

impl Render for PermissionPicker {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (glyph, color) = permission_look(self.mode);
        let open = self.open;
        let popup = open.then(|| self.render_popup(cx));
        div()
            .relative()
            .flex_shrink_0()
            .child(
                div()
                    .id("permission-button")
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .h(px(28.))
                    .px(px(8.))
                    .rounded(px(theme::RADIUS))
                    .cursor_pointer()
                    .text_size(px(12.))
                    .text_color(if self.mode == PermissionMode::Ask {
                        theme::muted()
                    } else {
                        color
                    })
                    .when(open, |d| d.bg(theme::raised()))
                    .hover(|s| s.bg(theme::raised()))
                    .tooltip(tooltip(self.mode.description()))
                    .child(icon_glyph(glyph, 14., color))
                    .child(self.mode.label())
                    .child(icon_glyph(icon::CHEVRON_DOWN, 9., theme::faint()))
                    .on_click(cx.listener(|this, _, _, cx| this.toggle(cx))),
            )
            .children(popup.map(|popup| popup_layer(popup, true)))
    }
}

/// Capa flotante de un desplegable, hacia abajo o hacia arriba del botón.
pub fn popup_layer(popup: gpui::Div, open_up: bool) -> gpui::Div {
    if open_up {
        div().absolute().top(px(-4.)).left_0().child(
            deferred(
                anchored()
                    .anchor(Corner::BottomLeft)
                    .snap_to_window_with_margin(px(8.))
                    .child(popup),
            )
            .with_priority(1),
        )
    } else {
        div().absolute().top(px(30.)).left_0().child(
            deferred(anchored().snap_to_window_with_margin(px(8.)).child(popup)).with_priority(1),
        )
    }
}

// ------------------------------------------------------------------ selección por sección

/// Proveedor, modelo y esfuerzo elegidos en una sección (Chat, Código o
/// Imágenes). Cada sección tiene la suya y la muestra con sus selectores.
pub struct ModelSelection {
    pub usage: ModelUse,
    pub provider: Option<ProviderKind>,
    pub model: String,
    pub effort: Option<String>,
    model_picker: Entity<ModelPicker>,
    effort_picker: Entity<EffortPicker>,
}

impl ModelSelection {
    pub fn new(id: &str, usage: ModelUse, open_up: bool, cx: &mut Context<Self>) -> Self {
        let model_picker = cx.new(|cx| {
            let mut picker = ModelPicker::grouped(&format!("{id}-model"), usage, 240., cx);
            picker.open_up = open_up;
            picker.compact = true;
            picker
        });
        let effort_picker = cx.new(|_| EffortPicker::new(&format!("{id}-effort")));
        cx.subscribe(&model_picker, |this, _, event: &ModelPicked, cx| {
            this.provider = Some(event.provider);
            this.model = event.id.clone();
            this.effort = None;
            this.sync(cx);
        })
        .detach();
        cx.subscribe(&effort_picker, |this, _, event: &EffortPicked, cx| {
            this.effort = event.0.clone();
            cx.notify();
        })
        .detach();
        cx.observe(&ModelCatalog::global(cx), |this, _, cx| this.refresh(cx))
            .detach();
        let mut selection = Self {
            usage,
            provider: None,
            model: String::new(),
            effort: None,
            model_picker,
            effort_picker,
        };
        selection.refresh(cx);
        selection
    }

    /// Proveedores con API key (o cuenta conectada) y habilitados.
    pub fn available(cx: &App) -> Vec<ProviderKey> {
        cx.global::<Db>()
            .provider_keys()
            .unwrap_or_default()
            .into_iter()
            .filter(|k| k.enabled && (k.provider.uses_account() || !k.api_key.trim().is_empty()))
            .collect()
    }

    fn models_for(&self, provider: ProviderKind, cx: &App) -> Option<Vec<ModelInfo>> {
        match ModelCatalog::global(cx).read(cx).state(provider) {
            Some(CatalogState::Ready(models)) => Some(
                models
                    .iter()
                    .filter(|m| self.usage.accepts(m))
                    .cloned()
                    .collect(),
            ),
            _ => None,
        }
    }

    fn default_model(&self, key: &ProviderKey) -> String {
        match self.usage {
            ModelUse::Image => key.default_image_model.clone().unwrap_or_default(),
            _ => key.default_chat_model.clone(),
        }
    }

    /// Mantiene la selección válida: si el proveedor ya no está o el modelo no
    /// sirve para esta sección, elige el predeterminado del primer proveedor útil.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let providers = self.usage.providers(cx);
        let current_ok = self.provider.is_some_and(|p| {
            providers.iter().any(|k| k.provider == p)
                && match self.models_for(p, cx) {
                    Some(models) => models.iter().any(|m| m.id == self.model),
                    None => !self.model.is_empty(),
                }
        });
        if !current_ok {
            let mut choice = None;
            for key in &providers {
                let preferred = self.default_model(key);
                match self.models_for(key.provider, cx) {
                    Some(models) if !models.is_empty() => {
                        let model = if models.iter().any(|m| m.id == preferred) {
                            preferred
                        } else {
                            models[0].id.clone()
                        };
                        choice = Some((key.provider, model));
                        break;
                    }
                    Some(_) => continue,
                    None if choice.is_none() => choice = Some((key.provider, preferred)),
                    None => {}
                }
            }
            let changed = choice.as_ref().map(|(p, m)| (Some(*p), m.clone()))
                != Some((self.provider, self.model.clone()));
            if changed {
                self.effort = None;
            }
            match choice {
                Some((provider, model)) => {
                    self.provider = Some(provider);
                    self.model = model;
                }
                None => {
                    self.provider = None;
                    self.model.clear();
                }
            }
        }
        self.sync(cx);
    }

    fn sync(&mut self, cx: &mut Context<Self>) {
        let info = self.provider.and_then(|p| {
            ModelCatalog::global(cx)
                .read(cx)
                .models(p)
                .iter()
                .find(|m| m.id == self.model)
                .cloned()
        });
        let (efforts, default) = match (&info, self.usage) {
            (Some(info), usage) if usage != ModelUse::Image => {
                (info.efforts.clone(), info.default_effort.clone())
            }
            _ => (Vec::new(), None),
        };
        if !efforts.iter().any(|e| Some(e) == self.effort.as_ref()) {
            self.effort = None;
        }
        let (provider, model, effort) = (self.provider, self.model.clone(), self.effort.clone());
        self.model_picker
            .update(cx, |picker, cx| picker.set(provider, Some(model), cx));
        self.effort_picker
            .update(cx, |picker, cx| picker.set(efforts, default, effort, cx));
        cx.notify();
    }

    /// Devuelve (proveedor, api_key, modelo) listos para usar.
    pub fn resolve(&self, cx: &App) -> Result<(ProviderKind, String, String), String> {
        let provider = self
            .provider
            .ok_or("Conecta un proveedor en Ajustes y elige un modelo")?;
        let key = cx
            .global::<Db>()
            .provider_key(provider)?
            .filter(|k| k.enabled && (k.provider.uses_account() || !k.api_key.trim().is_empty()))
            .ok_or("El proveedor seleccionado no está conectado")?;
        let model = if self.model.trim().is_empty() {
            self.default_model(&key)
        } else {
            self.model.trim().to_string()
        };
        Ok((provider, key.api_key, model))
    }
}

impl Render for ModelSelection {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let has_effort = !self.effort_picker.read(cx).options.is_empty();
        div()
            .flex()
            .min_w_0()
            .items_center()
            .gap(px(2.))
            .child(self.model_picker.clone())
            .when(has_effort, |d| {
                d.child(div().w(px(1.)).h(px(14.)).mx(px(2.)).bg(theme::border()))
                    .child(self.effort_picker.clone())
            })
    }
}

// ------------------------------------------------------------------ shell

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Settings,
    Chat,
    Code,
    Images,
    Spending,
}

impl Mode {
    fn label(&self) -> &'static str {
        match self {
            Mode::Settings => "Ajustes",
            Mode::Chat => "Chat",
            Mode::Code => "Código",
            Mode::Images => "Imágenes",
            Mode::Spending => "Gasto",
        }
    }

    fn title(&self) -> &'static str {
        match self {
            Mode::Settings => "Ajustes y claves",
            Mode::Chat => "Chat",
            Mode::Code => "Código",
            Mode::Images => "Imágenes",
            Mode::Spending => "Gasto",
        }
    }

    fn icon(&self) -> &'static str {
        match self {
            Mode::Settings => icon::SETTINGS,
            Mode::Chat => icon::CHAT,
            Mode::Code => icon::CODE,
            Mode::Images => icon::IMAGE,
            Mode::Spending => icon::CHART,
        }
    }
}

pub struct AppShell {
    mode: Mode,
    settings: Entity<SettingsView>,
    chat: Entity<ChatView>,
    code: Entity<CodeView>,
    images: Entity<ImagesView>,
    spending: Entity<SpendingView>,
}

impl AppShell {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        // Carga automática de modelos para las claves ya guardadas.
        let catalog = ModelCatalog::global(cx);
        for key in ModelSelection::available(cx) {
            catalog.update(cx, |catalog, cx| {
                catalog.refresh(key.provider, key.api_key.clone(), cx)
            });
        }

        let settings = cx.new(|cx| SettingsView::new(window, cx));
        let chat = cx.new(|cx| ChatView::new(window, cx));
        let code = cx.new(|cx| CodeView::new(window, cx));
        let images = cx.new(|cx| ImagesView::new(window, cx));
        let spending = cx.new(|cx| SpendingView::new(window, cx));

        // Cada sección mantiene su propio modelo; al cambiar Ajustes se revalidan.
        cx.subscribe(&settings, |this, _, _: &SettingsSaved, cx| {
            this.chat.update(cx, |chat, cx| chat.refresh_selection(cx));
            this.code.update(cx, |code, cx| code.refresh_selection(cx));
            this.images.update(cx, |images, cx| images.refresh(cx));
            cx.notify();
        })
        .detach();

        // «Enviar al chat» desde el Modo Imágenes.
        cx.subscribe(&images, |this, _, event: &SendImageToChat, cx| {
            this.send_image_to_chat(&event.0, cx)
        })
        .detach();

        let mode = if ModelSelection::available(cx).is_empty() {
            Mode::Settings
        } else {
            Mode::Chat
        };
        Self {
            mode,
            settings,
            chat,
            code,
            images,
            spending,
        }
    }

    /// Adjunta una imagen al próximo mensaje del chat y cambia al Modo Chat.
    fn send_image_to_chat(&mut self, path: &std::path::Path, cx: &mut Context<Self>) {
        self.chat
            .update(cx, |chat, cx| chat.add_attachment_path(path, cx));
        self.mode = Mode::Chat;
        cx.notify();
    }

    fn render_sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let marks = |a: ProviderKind, b: ProviderKind| {
            div()
                .flex()
                .gap(px(2.))
                .child(provider_dot(a, 5.))
                .child(provider_dot(b, 5.))
        };
        let nav = |mode: Mode, cx: &mut Context<Self>| {
            let selected = self.mode == mode;
            div()
                .id(SharedString::from(format!("mode-{}", mode.label())))
                .relative()
                .flex()
                .items_center()
                .justify_center()
                .size(px(36.))
                .rounded(px(theme::RADIUS_LG))
                .cursor_pointer()
                .when(selected, |d| d.bg(theme::raised()))
                .hover(|s| s.bg(theme::surface()))
                .when(selected, |d| {
                    d.child(
                        div()
                            .absolute()
                            .left(px(-6.))
                            .top(px(10.))
                            .w(px(2.))
                            .h(px(16.))
                            .rounded(px(1.))
                            .bg(theme::accent()),
                    )
                })
                .child(icon_glyph(
                    mode.icon(),
                    18.,
                    if selected {
                        theme::text()
                    } else {
                        theme::muted()
                    },
                ))
                .tooltip(tooltip(mode.label()))
                // Una imagen de la galería soltada sobre el Chat se adjunta allí.
                .when(mode == Mode::Chat, |d| {
                    d.drag_over::<DraggedImage>(|s, _, _, _| {
                        s.bg(theme::tint(theme::accent(), 0.25))
                    })
                    .on_drop(cx.listener(|this, dragged: &DraggedImage, _, cx| {
                        this.send_image_to_chat(&dragged.path, cx)
                    }))
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.mode = mode;
                    if mode == Mode::Spending {
                        this.spending.update(cx, |view, cx| view.refresh(cx));
                    }
                    if mode == Mode::Settings {
                        this.settings.update(cx, |view, cx| view.refresh(cx));
                    }
                    cx.notify();
                }))
        };
        div()
            .w(px(48.))
            .h_full()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .items_center()
            .bg(theme::rail())
            .border_r_1()
            .border_color(theme::border())
            .child(
                div()
                    .h(px(36.))
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .border_b_1()
                    .border_color(theme::border())
                    .window_control_area(WindowControlArea::Drag)
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(marks(ProviderKind::OpenAi, ProviderKind::Anthropic))
                            .child(marks(ProviderKind::Gemini, ProviderKind::OpenRouter)),
                    ),
            )
            .child(
                div()
                    .pt(px(8.))
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(nav(Mode::Chat, cx))
                    .child(nav(Mode::Code, cx))
                    .child(nav(Mode::Images, cx))
                    .child(nav(Mode::Spending, cx)),
            )
            .child(
                div()
                    .flex_1()
                    .w_full()
                    .window_control_area(WindowControlArea::Drag),
            )
            .child(div().pb(px(8.)).child(nav(Mode::Settings, cx)))
    }

    fn render_top_bar(&self, window: &Window) -> impl IntoElement {
        div()
            .h(px(36.))
            .w_full()
            .flex_shrink_0()
            .flex()
            .items_center()
            .pl(px(14.))
            .bg(theme::rail())
            .border_b_1()
            .border_color(theme::border())
            .child(
                div()
                    .h_full()
                    .flex()
                    .items_center()
                    .text_size(px(13.))
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(theme::muted())
                    .window_control_area(WindowControlArea::Drag)
                    .child(self.mode.title()),
            )
            .child(
                div()
                    .flex_1()
                    .h_full()
                    .window_control_area(WindowControlArea::Drag),
            )
            .child(window_controls(window))
    }
}

impl Render for AppShell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content = match self.mode {
            Mode::Settings => self.settings.clone().into_any_element(),
            Mode::Chat => self.chat.clone().into_any_element(),
            Mode::Code => self.code.clone().into_any_element(),
            Mode::Images => self.images.clone().into_any_element(),
            Mode::Spending => self.spending.clone().into_any_element(),
        };
        div()
            .size_full()
            .flex()
            .font_family(theme::UI)
            .text_size(px(13.))
            .bg(theme::bg())
            .text_color(theme::text())
            .child(self.render_sidebar(cx))
            .child(
                div()
                    .flex_1()
                    .h_full()
                    .flex()
                    .flex_col()
                    .min_w_0()
                    .child(self.render_top_bar(window))
                    .child(div().flex_1().min_h_0().child(content)),
            )
    }
}

/// Botones de ventana (minimizar, maximizar/restaurar y cerrar) de la barra de
/// título propia. Windows gestiona el clic a través de las zonas de control.
fn window_controls(window: &Window) -> impl IntoElement {
    let control = |id: &'static str, glyph: &'static str, area: WindowControlArea, close: bool| {
        div()
            .id(id)
            .group(id)
            .flex()
            .flex_shrink_0()
            .items_center()
            .justify_center()
            .w(px(44.))
            .h_full()
            .window_control_area(area)
            .when(close, |d| d.hover(|s| s.bg(gpui::rgb(0xc42b1c))))
            .when(!close, |d| d.hover(|s| s.bg(theme::raised())))
            .child(icon_glyph(glyph, 13., theme::muted()).group_hover(id, |s| {
                s.text_color(if close {
                    gpui::rgb(0xffffff)
                } else {
                    theme::text()
                })
            }))
    };
    let maximized = window.is_maximized();
    div()
        .h_full()
        .flex()
        .child(control(
            "window-minimize",
            icon::MINUS,
            WindowControlArea::Min,
            false,
        ))
        .child(control(
            "window-maximize",
            if maximized {
                icon::RESTORE
            } else {
                icon::SQUARE
            },
            WindowControlArea::Max,
            false,
        ))
        .child(control(
            "window-close",
            icon::CLOSE,
            WindowControlArea::Close,
            true,
        ))
}
