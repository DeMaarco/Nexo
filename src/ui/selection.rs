//! Selección de texto en los mensajes (GPUI no la trae de serie).
//!
//! Cada bloque de texto seleccionable (párrafo, título, celda, código o
//! mensaje del usuario) pertenece a un grupo (un mensaje) y tiene un índice
//! dentro de él, en orden de lectura. La selección va de un punto
//! (bloque, byte) a otro y puede cruzar bloques del mismo mensaje. Se arrastra
//! con el ratón, doble clic selecciona una palabra, triple clic el bloque, y
//! Ctrl+C copia.

use std::cell::RefCell;
use std::ops::Range;
use std::rc::Rc;

use gpui::{
    App, ClipboardItem, Context, CursorStyle, Entity, HighlightStyle, KeyBinding, MouseButton,
    MouseDownEvent, MouseMoveEvent, SharedString, StyledText, TextLayout, actions, div,
    prelude::*,
};

use crate::ui::app_shell::theme;

actions!(selection, [CopySelection]);

/// Textos de los bloques de un grupo, en orden; se rellena al dibujar.
pub type GroupTexts = Rc<RefCell<Vec<String>>>;

pub fn new_group() -> GroupTexts {
    Rc::new(RefCell::new(Vec::new()))
}

#[derive(Default)]
pub struct TextSelection {
    group: Option<SharedString>,
    texts: Vec<String>,
    anchor: (usize, usize),
    head: (usize, usize),
    dragging: bool,
}

pub struct SelectionHandle(pub Entity<TextSelection>);

impl gpui::Global for SelectionHandle {}

/// Registra el estado global y Ctrl+C (cuando ningún campo de texto tiene el foco).
pub fn init(cx: &mut App) {
    let selection = cx.new(|_| TextSelection::default());
    cx.set_global(SelectionHandle(selection));
    cx.bind_keys([KeyBinding::new("secondary-c", CopySelection, None)]);
    cx.on_action(|_: &CopySelection, cx: &mut App| {
        if let Some(text) = TextSelection::global(cx).read(cx).selected_text() {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    });
}

impl TextSelection {
    pub fn global(cx: &App) -> Entity<TextSelection> {
        cx.global::<SelectionHandle>().0.clone()
    }

    fn ordered(&self) -> ((usize, usize), (usize, usize)) {
        if self.anchor <= self.head {
            (self.anchor, self.head)
        } else {
            (self.head, self.anchor)
        }
    }

    pub fn is_empty(&self) -> bool {
        self.group.is_none() || self.anchor == self.head
    }

    /// Parte seleccionada de un bloque (bytes), si la hay.
    pub fn range_for(&self, group: &str, block: usize, len: usize) -> Option<Range<usize>> {
        if self.is_empty() || self.group.as_ref().map(|g| g.as_ref()) != Some(group) {
            return None;
        }
        let (start, end) = self.ordered();
        if block < start.0 || block > end.0 {
            return None;
        }
        let from = if block == start.0 { start.1.min(len) } else { 0 };
        let to = if block == end.0 { end.1.min(len) } else { len };
        (from < to).then_some(from..to)
    }

    /// Texto seleccionado; los bloques se separan con una línea en blanco.
    pub fn selected_text(&self) -> Option<String> {
        if self.is_empty() {
            return None;
        }
        let (start, end) = self.ordered();
        let mut parts = Vec::new();
        for block in start.0..=end.0 {
            let Some(text) = self.texts.get(block) else {
                continue;
            };
            let from = if block == start.0 { start.1.min(text.len()) } else { 0 };
            let to = if block == end.0 { end.1.min(text.len()) } else { text.len() };
            if from < to && text.is_char_boundary(from) && text.is_char_boundary(to) {
                parts.push(&text[from..to]);
            }
        }
        let text = parts.join("\n\n");
        (!text.is_empty()).then_some(text)
    }

    pub fn clear(&mut self, cx: &mut Context<Self>) {
        if self.group.is_some() {
            *self = Self::default();
            cx.notify();
        }
    }
}

/// Límites de la palabra que contiene `index`.
pub fn word_at(text: &str, index: usize) -> Range<usize> {
    let is_word = |c: char| c.is_alphanumeric() || c == '_';
    let index = index.min(text.len());
    let start = text[..index]
        .char_indices()
        .rev()
        .take_while(|(_, c)| is_word(*c))
        .last()
        .map_or(index, |(i, _)| i);
    let end = text[index..]
        .char_indices()
        .take_while(|(_, c)| is_word(*c))
        .last()
        .map_or(index, |(i, c)| index + i + c.len_utf8());
    start..end
}

/// Byte del texto bajo el ratón.
fn index_at(layout: &TextLayout, event_position: gpui::Point<gpui::Pixels>) -> usize {
    match layout.index_for_position(event_position) {
        Ok(i) | Err(i) => i,
    }
}

/// Estilo de la parte seleccionada.
pub fn selection_style() -> HighlightStyle {
    HighlightStyle {
        background_color: Some(theme::tint(theme::accent(), 0.32).into()),
        ..Default::default()
    }
}

/// Mezcla los estilos del texto con el resaltado de la selección (tramos sin solaparse).
pub fn merge_highlights(
    text_len: usize,
    styles: Vec<(Range<usize>, HighlightStyle)>,
    selected: Option<Range<usize>>,
    text: &str,
) -> Vec<(Range<usize>, HighlightStyle)> {
    let Some(selected) = selected else {
        return styles;
    };
    let mut points = vec![0, text_len, selected.start, selected.end];
    for (range, _) in &styles {
        points.push(range.start);
        points.push(range.end);
    }
    points.sort_unstable();
    points.dedup();
    let mut result = Vec::new();
    for pair in points.windows(2) {
        let (start, end) = (pair[0], pair[1]);
        if start >= end || !text.is_char_boundary(start) || !text.is_char_boundary(end) {
            continue;
        }
        let mut style = styles
            .iter()
            .find(|(r, _)| r.start <= start && r.end >= end)
            .map(|(_, s)| *s)
            .unwrap_or_default();
        let in_selection = selected.start <= start && selected.end >= end;
        if in_selection {
            style.background_color = selection_style().background_color;
        } else if style == HighlightStyle::default() {
            continue;
        }
        result.push((start..end, style));
    }
    result
}

/// Texto seleccionable. `styles` son los estilos propios del texto (negritas,
/// código, enlaces…); `wrap` permite envolver el `StyledText` (p. ej. en
/// `InteractiveText` para los enlaces).
pub fn selectable(
    group: SharedString,
    texts: &GroupTexts,
    text: String,
    styles: Vec<(Range<usize>, HighlightStyle)>,
    cx: &App,
    wrap: impl FnOnce(StyledText) -> gpui::AnyElement,
) -> impl IntoElement {
    let block = {
        let mut list = texts.borrow_mut();
        list.push(text.clone());
        list.len() - 1
    };
    let selected = TextSelection::global(cx)
        .read(cx)
        .range_for(&group, block, text.len());
    let highlights = merge_highlights(text.len(), styles, selected, &text);
    let styled = StyledText::new(SharedString::from(text.clone())).with_highlights(highlights);
    let layout = styled.layout().clone();
    let move_layout = layout.clone();
    let down_texts = texts.clone();
    let down_group = group.clone();
    let move_group = group;
    div()
        .cursor(CursorStyle::IBeam)
        .on_mouse_down(MouseButton::Left, move |event: &MouseDownEvent, window, cx| {
            // Sin foco en el compositor, Ctrl+C llega a la acción global de copiar.
            window.blur();
            cx.stop_propagation();
            let index = index_at(&layout, event.position);
            let (from, to) = match event.click_count {
                1 => (index, index),
                2 => {
                    let word = word_at(&text, index);
                    (word.start, word.end)
                }
                _ => (0, text.len()),
            };
            let texts = down_texts.borrow().clone();
            let group = down_group.clone();
            TextSelection::global(cx).update(cx, |selection, cx| {
                selection.group = Some(group);
                selection.texts = texts;
                selection.anchor = (block, from);
                selection.head = (block, to);
                selection.dragging = event.click_count == 1;
                cx.notify();
            });
        })
        .on_mouse_move(move |event: &MouseMoveEvent, _, cx| {
            let selection = TextSelection::global(cx);
            let state = selection.read(cx);
            if !state.dragging || state.group.as_ref() != Some(&move_group) {
                return;
            }
            if event.pressed_button != Some(MouseButton::Left) {
                selection.update(cx, |s, _| s.dragging = false);
                return;
            }
            let head = (block, index_at(&move_layout, event.position));
            if state.head != head {
                selection.update(cx, |s, cx| {
                    s.head = head;
                    cx.notify();
                });
            }
        })
        .on_mouse_up(MouseButton::Left, |_, _, cx| {
            TextSelection::global(cx).update(cx, |s, _| s.dragging = false);
        })
        .child(wrap(styled))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_and_ranges() {
        let text = "Hola, señor_x 42!";
        assert_eq!(&text[word_at(text, 1)], "Hola");
        assert_eq!(&text[word_at(text, 8)], "señor_x");
        let selection = TextSelection {
            group: Some("m".into()),
            texts: vec!["uno dos".into(), "tres".into(), "cuatro cinco".into()],
            anchor: (2, 6),
            head: (0, 4),
            dragging: false,
        };
        assert_eq!(selection.range_for("m", 0, 7), Some(4..7));
        assert_eq!(selection.range_for("m", 1, 4), Some(0..4));
        assert_eq!(selection.range_for("m", 2, 12), Some(0..6));
        assert_eq!(selection.range_for("otro", 0, 7), None);
        assert_eq!(selection.selected_text().unwrap(), "dos\n\ntres\n\ncuatro");
    }

    #[test]
    fn selection_overrides_background_only_inside_range() {
        let bold = HighlightStyle {
            font_weight: Some(gpui::FontWeight::BOLD),
            ..Default::default()
        };
        let merged = merge_highlights(10, vec![(0..4, bold)], Some(2..6), "abcdefghij");
        let ranges: Vec<Range<usize>> = merged.iter().map(|(r, _)| r.clone()).collect();
        assert_eq!(ranges, vec![0..2, 2..4, 4..6]);
        assert!(merged[1].1.font_weight.is_some() && merged[1].1.background_color.is_some());
        assert!(merged[0].1.background_color.is_none());
    }
}
