//! Renderizado de Markdown (CommonMark + tablas, tachado y listas de tareas)
//! con elementos nativos de GPUI: títulos, párrafos con estilos en línea y
//! enlaces, bloques de código, listas, citas, tablas y separadores.

use std::ops::Range;

use gpui::{
    AnyElement, App, ClipboardItem, FontStyle, FontWeight, HighlightStyle, InteractiveText,
    SharedString, StrikethroughStyle, UnderlineStyle, div, prelude::*, px,
};
use pulldown_cmark::{CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};

use crate::ui::app_shell::{icon, icon_glyph, theme, tooltip};
use crate::ui::selection::{GroupTexts, new_group, selectable};
use crate::ui::weather_card;

// ------------------------------------------------------------------ modelo

#[derive(Clone, Copy, PartialEq, Eq)]
enum Span {
    Strong,
    Emphasis,
    Code,
    Strike,
    Link,
}

/// Texto con estilos en línea (rangos en bytes) y enlaces.
#[derive(Default, Clone)]
struct Inline {
    text: String,
    spans: Vec<(Range<usize>, Span)>,
    links: Vec<(Range<usize>, String)>,
}

impl Inline {
    fn is_blank(&self) -> bool {
        self.text.trim().is_empty()
    }
}

enum Block {
    Paragraph(Inline),
    Heading(u8, Inline),
    Code {
        lang: Option<String>,
        text: String,
        /// `false` si el bloque aún no se ha cerrado (respuesta en streaming).
        closed: bool,
    },
    List {
        start: Option<u64>,
        items: Vec<Item>,
    },
    Quote(Vec<Block>),
    Table {
        header: Vec<Inline>,
        rows: Vec<Vec<Inline>>,
    },
    Rule,
}

struct Item {
    checked: Option<bool>,
    blocks: Vec<Block>,
}

/// Contenedores abiertos mientras se recorre el documento.
enum Frame {
    Root(Vec<Block>),
    Quote(Vec<Block>),
    List {
        start: Option<u64>,
        items: Vec<Item>,
    },
    Item {
        checked: Option<bool>,
        blocks: Vec<Block>,
    },
}

impl Frame {
    fn blocks(&mut self) -> Option<&mut Vec<Block>> {
        match self {
            Frame::Root(blocks) | Frame::Quote(blocks) | Frame::Item { blocks, .. } => Some(blocks),
            Frame::List { .. } => None,
        }
    }
}

enum InlineTarget {
    Paragraph,
    Heading(u8),
    Cell,
}

#[derive(Default)]
struct TableState {
    header: Vec<Inline>,
    rows: Vec<Vec<Inline>>,
    row: Vec<Inline>,
    in_head: bool,
}

struct Builder {
    frames: Vec<Frame>,
    inline: Option<(InlineTarget, Inline)>,
    open_spans: Vec<(Span, usize)>,
    link_urls: Vec<String>,
    code: Option<(Option<String>, String)>,
    table: Option<TableState>,
}

impl Builder {
    fn new() -> Self {
        Self {
            frames: vec![Frame::Root(Vec::new())],
            inline: None,
            open_spans: Vec::new(),
            link_urls: Vec::new(),
            code: None,
            table: None,
        }
    }

    fn push_block(&mut self, block: Block) {
        for frame in self.frames.iter_mut().rev() {
            if let Some(blocks) = frame.blocks() {
                blocks.push(block);
                return;
            }
        }
    }

    /// Cierra el texto en línea en curso y lo convierte en bloque.
    fn flush_inline(&mut self) {
        if let Some((target, inline)) = self.inline.take() {
            match target {
                InlineTarget::Paragraph if !inline.is_blank() => {
                    self.push_block(Block::Paragraph(inline))
                }
                InlineTarget::Heading(level) => self.push_block(Block::Heading(level, inline)),
                InlineTarget::Cell => {
                    if let Some(table) = &mut self.table {
                        table.row.push(inline);
                    }
                }
                _ => {}
            }
        }
        self.open_spans.clear();
    }

    /// Texto en línea actual (crea un párrafo implícito en listas compactas).
    fn inline(&mut self) -> &mut Inline {
        if self.inline.is_none() {
            self.inline = Some((InlineTarget::Paragraph, Inline::default()));
        }
        &mut self.inline.as_mut().unwrap().1
    }

    fn push_text(&mut self, text: &str) {
        if let Some((_, code)) = &mut self.code {
            code.push_str(text);
            return;
        }
        self.inline().text.push_str(text);
    }

    fn open_span(&mut self, span: Span) {
        let start = self.inline().text.len();
        self.open_spans.push((span, start));
    }

    fn close_span(&mut self, span: Span) {
        if let Some(pos) = self.open_spans.iter().rposition(|(s, _)| *s == span) {
            let (_, start) = self.open_spans.remove(pos);
            let inline = self.inline();
            let end = inline.text.len();
            if end > start {
                inline.spans.push((start..end, span));
                if span == Span::Link
                    && let Some(url) = self.link_urls.pop()
                {
                    self.inline().links.push((start..end, url));
                }
            } else if span == Span::Link {
                self.link_urls.pop();
            }
        }
    }

    fn event(&mut self, event: Event) {
        match event {
            Event::Start(tag) => self.start(tag),
            Event::End(tag) => self.end(tag),
            Event::Text(text) => self.push_text(&text),
            Event::Code(code) => {
                let start = self.inline().text.len();
                self.inline().text.push_str(&code);
                let end = self.inline().text.len();
                self.inline().spans.push((start..end, Span::Code));
            }
            Event::SoftBreak => self.push_text(" "),
            Event::HardBreak => self.push_text("\n"),
            Event::Rule => {
                self.flush_inline();
                self.push_block(Block::Rule);
            }
            Event::TaskListMarker(checked) => {
                if let Some(Frame::Item { checked: slot, .. }) = self.frames.last_mut() {
                    *slot = Some(checked);
                }
            }
            Event::Html(html) | Event::InlineHtml(html) => self.push_text(&html),
            _ => {}
        }
    }

    fn start(&mut self, tag: Tag) {
        match tag {
            Tag::Paragraph => {
                self.flush_inline();
                self.inline = Some((InlineTarget::Paragraph, Inline::default()));
            }
            Tag::Heading { level, .. } => {
                self.flush_inline();
                let level = match level {
                    HeadingLevel::H1 => 1,
                    HeadingLevel::H2 => 2,
                    HeadingLevel::H3 => 3,
                    _ => 4,
                };
                self.inline = Some((InlineTarget::Heading(level), Inline::default()));
            }
            Tag::BlockQuote(_) => {
                self.flush_inline();
                self.frames.push(Frame::Quote(Vec::new()));
            }
            Tag::CodeBlock(kind) => {
                self.flush_inline();
                let lang = match kind {
                    CodeBlockKind::Fenced(lang) if !lang.trim().is_empty() => {
                        Some(lang.split_whitespace().next().unwrap_or("").to_string())
                    }
                    _ => None,
                };
                self.code = Some((lang, String::new()));
            }
            Tag::List(start) => {
                self.flush_inline();
                self.frames.push(Frame::List {
                    start,
                    items: Vec::new(),
                });
            }
            Tag::Item => {
                self.flush_inline();
                self.frames.push(Frame::Item {
                    checked: None,
                    blocks: Vec::new(),
                });
            }
            Tag::Table(_) => {
                self.flush_inline();
                self.table = Some(TableState::default());
            }
            Tag::TableHead => {
                if let Some(table) = &mut self.table {
                    table.in_head = true;
                    table.row.clear();
                }
            }
            Tag::TableRow => {
                if let Some(table) = &mut self.table {
                    table.row.clear();
                }
            }
            Tag::TableCell => {
                self.inline = Some((InlineTarget::Cell, Inline::default()));
            }
            Tag::Emphasis => self.open_span(Span::Emphasis),
            Tag::Strong => self.open_span(Span::Strong),
            Tag::Strikethrough => self.open_span(Span::Strike),
            Tag::Link { dest_url, .. } => {
                self.link_urls.push(dest_url.to_string());
                self.open_span(Span::Link);
            }
            Tag::Image { dest_url, .. } => {
                self.push_text(&format!("[imagen: {dest_url}]"));
            }
            _ => {}
        }
    }

    fn end(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Paragraph | TagEnd::Heading(_) => self.flush_inline(),
            TagEnd::BlockQuote(_) => {
                self.flush_inline();
                if let Some(Frame::Quote(blocks)) = self.frames.pop() {
                    self.push_block(Block::Quote(blocks));
                }
            }
            TagEnd::CodeBlock => {
                if let Some((lang, mut text)) = self.code.take() {
                    if text.ends_with('\n') {
                        text.pop();
                    }
                    self.push_block(Block::Code {
                        lang,
                        text,
                        closed: true,
                    });
                }
            }
            TagEnd::Item => {
                self.flush_inline();
                if let Some(Frame::Item { checked, blocks }) = self.frames.pop()
                    && let Some(Frame::List { items, .. }) = self.frames.last_mut()
                {
                    items.push(Item { checked, blocks });
                }
            }
            TagEnd::List(_) => {
                self.flush_inline();
                if let Some(Frame::List { start, items }) = self.frames.pop() {
                    self.push_block(Block::List { start, items });
                }
            }
            TagEnd::TableCell => self.flush_inline(),
            TagEnd::TableHead => {
                if let Some(table) = &mut self.table {
                    table.header = std::mem::take(&mut table.row);
                    table.in_head = false;
                }
            }
            TagEnd::TableRow => {
                if let Some(table) = &mut self.table
                    && !table.in_head
                {
                    let row = std::mem::take(&mut table.row);
                    table.rows.push(row);
                }
            }
            TagEnd::Table => {
                if let Some(table) = self.table.take() {
                    self.push_block(Block::Table {
                        header: table.header,
                        rows: table.rows,
                    });
                }
            }
            TagEnd::Emphasis => self.close_span(Span::Emphasis),
            TagEnd::Strong => self.close_span(Span::Strong),
            TagEnd::Strikethrough => self.close_span(Span::Strike),
            TagEnd::Link => self.close_span(Span::Link),
            _ => {}
        }
    }

    fn finish(mut self) -> Vec<Block> {
        self.flush_inline();
        if let Some((lang, text)) = self.code.take() {
            // Bloque de código sin cerrar (respuesta en streaming).
            self.push_block(Block::Code {
                lang,
                text,
                closed: false,
            });
        }
        while self.frames.len() > 1 {
            match self.frames.pop() {
                Some(Frame::Quote(blocks)) => self.push_block(Block::Quote(blocks)),
                Some(Frame::Item { checked, blocks }) => {
                    if let Some(Frame::List { items, .. }) = self.frames.last_mut() {
                        items.push(Item { checked, blocks });
                    }
                }
                Some(Frame::List { start, items }) => self.push_block(Block::List { start, items }),
                _ => {}
            }
        }
        match self.frames.pop() {
            Some(Frame::Root(blocks)) => blocks,
            _ => Vec::new(),
        }
    }
}

fn parse(source: &str) -> Vec<Block> {
    let options =
        Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    let mut builder = Builder::new();
    for event in Parser::new_ext(source, options) {
        builder.event(event);
    }
    builder.finish()
}

// ------------------------------------------------------------------ render

/// Aplana los estilos en tramos ordenados y sin solaparse (lo que exige GPUI).
fn highlights(inline: &Inline) -> Vec<(Range<usize>, HighlightStyle)> {
    let mut points: Vec<usize> = vec![0, inline.text.len()];
    for (range, _) in &inline.spans {
        points.push(range.start);
        points.push(range.end);
    }
    points.sort_unstable();
    points.dedup();
    let mut result = Vec::new();
    for pair in points.windows(2) {
        let (start, end) = (pair[0], pair[1]);
        if start >= end
            || !inline.text.is_char_boundary(start)
            || !inline.text.is_char_boundary(end)
        {
            continue;
        }
        let covering: Vec<Span> = inline
            .spans
            .iter()
            .filter(|(r, _)| r.start <= start && r.end >= end)
            .map(|(_, s)| *s)
            .collect();
        if covering.is_empty() {
            continue;
        }
        let mut style = HighlightStyle::default();
        for span in covering {
            match span {
                Span::Strong => style.font_weight = Some(FontWeight::SEMIBOLD),
                Span::Emphasis => style.font_style = Some(FontStyle::Italic),
                Span::Strike => {
                    style.strikethrough = Some(StrikethroughStyle {
                        thickness: px(1.),
                        color: Some(theme::muted().into()),
                    })
                }
                Span::Code => {
                    style.background_color = Some(theme::raised().into());
                    style.color = Some(theme::tint(theme::accent(), 0.95).into());
                }
                Span::Link => {
                    style.color = Some(theme::accent().into());
                    style.underline = Some(UnderlineStyle {
                        thickness: px(1.),
                        color: Some(theme::tint(theme::accent(), 0.5).into()),
                        wavy: false,
                    });
                }
            }
        }
        result.push((start..end, style));
    }
    result
}

fn render_inline(inline: &Inline, ids: &mut Ids) -> AnyElement {
    let id = ids.next();
    let links = inline.links.clone();
    selectable(
        ids.prefix.clone(),
        &ids.texts,
        inline.text.clone(),
        highlights(inline),
        ids.cx,
        move |text| {
            if links.is_empty() {
                return text.into_any_element();
            }
            let ranges: Vec<Range<usize>> = links.iter().map(|(r, _)| r.clone()).collect();
            let urls: Vec<String> = links.into_iter().map(|(_, u)| u).collect();
            InteractiveText::new(id, text)
                .on_click(ranges, move |index, _, cx| {
                    if let Some(url) = urls.get(index)
                        && (url.starts_with("http://") || url.starts_with("https://"))
                    {
                        cx.open_url(url);
                    }
                })
                .into_any_element()
        },
    )
    .into_any_element()
}

/// Estado del recorrido: ids únicos, textos seleccionables del mensaje y la app.
struct Ids<'a> {
    prefix: SharedString,
    next: usize,
    texts: GroupTexts,
    cx: &'a App,
}

impl Ids<'_> {
    fn next(&mut self) -> SharedString {
        self.next += 1;
        SharedString::from(format!("{}-md-{}", self.prefix, self.next))
    }
}

fn render_blocks(blocks: &[Block], ids: &mut Ids<'_>) -> Vec<AnyElement> {
    blocks
        .iter()
        .map(|block| render_block(block, ids))
        .collect()
}

fn render_block(block: &Block, ids: &mut Ids<'_>) -> AnyElement {
    match block {
        Block::Paragraph(inline) => div()
            .text_size(px(15.))
            .line_height(px(24.))
            .child(render_inline(inline, ids))
            .into_any_element(),
        Block::Heading(level, inline) => {
            let size = match level {
                1 => 22.,
                2 => 19.,
                3 => 16.5,
                _ => 15.,
            };
            div()
                .pt(px(if *level <= 2 { 10. } else { 4. }))
                .text_size(px(size))
                .line_height(px(size * 1.35))
                .font_weight(FontWeight::SEMIBOLD)
                .child(render_inline(inline, ids))
                .into_any_element()
        }
        Block::Code { lang, text, closed } if lang.as_deref() == Some("weather") => {
            match weather_card::parse(text) {
                Some(weather) => weather_card::render(&weather, ids.next()),
                None if !closed => weather_card::placeholder(),
                None => render_code(lang, text, ids),
            }
        }
        Block::Code { lang, text, .. } => render_code(lang, text, ids),
        Block::List { start, items } => div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .children(items.iter().enumerate().map(|(i, item)| {
                let marker: AnyElement = match (item.checked, start) {
                    (Some(checked), _) => icon_glyph(
                        if checked { icon::CHECK } else { icon::SQUARE },
                        14.,
                        if checked {
                            theme::success()
                        } else {
                            theme::faint()
                        },
                    )
                    .into_any_element(),
                    (None, Some(first)) => div()
                        .text_color(theme::muted())
                        .child(format!("{}.", first + i as u64))
                        .into_any_element(),
                    (None, None) => div()
                        .mt(px(10.))
                        .size(px(5.))
                        .rounded_full()
                        .bg(theme::muted())
                        .into_any_element(),
                };
                div()
                    .flex()
                    .gap(px(8.))
                    .text_size(px(15.))
                    .line_height(px(24.))
                    .child(
                        div()
                            .w(px(18.))
                            .flex_shrink_0()
                            .flex()
                            .justify_end()
                            .pt(px(if item.checked.is_some() { 5. } else { 0. }))
                            .child(marker),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(4.))
                            .children(render_blocks(&item.blocks, ids)),
                    )
            }))
            .into_any_element(),
        Block::Quote(blocks) => div()
            .pl(px(12.))
            .border_l_2()
            .border_color(theme::border_strong())
            .text_color(theme::muted())
            .flex()
            .flex_col()
            .gap(px(8.))
            .children(render_blocks(blocks, ids))
            .into_any_element(),
        Block::Table { header, rows } => render_table(header, rows, ids),
        Block::Rule => div()
            .my(px(4.))
            .h(px(1.))
            .bg(theme::border())
            .into_any_element(),
    }
}

fn render_code(lang: &Option<String>, text: &str, ids: &mut Ids<'_>) -> AnyElement {
    let copy_text = text.to_string();
    div()
        .flex()
        .flex_col()
        .rounded(px(theme::RADIUS_LG))
        .border_1()
        .border_color(theme::border())
        .bg(theme::rail())
        .overflow_hidden()
        .child(
            div()
                .flex()
                .items_center()
                .h(px(28.))
                .pl(px(10.))
                .pr(px(4.))
                .border_b_1()
                .border_color(theme::border())
                .text_size(px(11.))
                .text_color(theme::faint())
                .child(icon_glyph(icon::CODE, 13., theme::faint()))
                .child(
                    div()
                        .pl(px(6.))
                        .flex_1()
                        .child(lang.clone().unwrap_or_default()),
                )
                .child(
                    div()
                        .id(ids.next())
                        .flex()
                        .items_center()
                        .justify_center()
                        .size(px(22.))
                        .rounded(px(theme::RADIUS_SM))
                        .cursor_pointer()
                        .hover(|s| s.bg(theme::raised()))
                        .child(icon_glyph(icon::RESTORE, 13., theme::muted()))
                        .tooltip(tooltip("Copiar"))
                        .on_click(move |_, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(copy_text.clone()))
                        }),
                ),
        )
        .child(
            div()
                .id(ids.next())
                .overflow_x_scroll()
                .px(px(12.))
                .py(px(10.))
                .font_family(theme::MONO)
                .text_size(px(12.5))
                .line_height(px(19.))
                .whitespace_nowrap()
                .child(selectable(
                    ids.prefix.clone(),
                    &ids.texts,
                    text.trim_end_matches('\n').to_string(),
                    Vec::new(),
                    ids.cx,
                    |text| text.into_any_element(),
                )),
        )
        .into_any_element()
}

fn render_table(header: &[Inline], rows: &[Vec<Inline>], ids: &mut Ids<'_>) -> AnyElement {
    let columns = header
        .len()
        .max(rows.iter().map(Vec::len).max().unwrap_or(0));
    let cell = |inline: Option<&Inline>, head: bool, ids: &mut Ids<'_>| {
        div()
            .flex_1()
            .min_w_0()
            .px(px(12.))
            .py(px(8.))
            .when(head, |d| d.font_weight(FontWeight::SEMIBOLD))
            .children(inline.map(|i| render_inline(i, ids)))
    };
    let mut body: Vec<AnyElement> = Vec::new();
    if !header.is_empty() {
        body.push(
            div()
                .w_full()
                .flex()
                .bg(theme::panel())
                .border_b_1()
                .border_color(theme::border())
                .children((0..columns).map(|c| cell(header.get(c), true, ids)))
                .into_any_element(),
        );
    }
    let last = rows.len().saturating_sub(1);
    for (r, row) in rows.iter().enumerate() {
        body.push(
            div()
                .w_full()
                .flex()
                .when(r != last, |d| d.border_b_1().border_color(theme::border()))
                .children((0..columns).map(|c| cell(row.get(c), false, ids)))
                .into_any_element(),
        );
    }
    div()
        .flex()
        .flex_col()
        .rounded(px(theme::RADIUS_LG))
        .border_1()
        .border_color(theme::border())
        .overflow_hidden()
        .text_size(px(13.5))
        .line_height(px(20.))
        .children(body)
        .into_any_element()
}

/// Convierte Markdown en elementos de GPUI. `id` debe ser único por mensaje:
/// también identifica el grupo de la selección de texto.
pub fn render_markdown(source: &str, id: impl Into<SharedString>, cx: &App) -> AnyElement {
    let blocks = parse(source);
    let mut ids = Ids {
        prefix: id.into(),
        next: 0,
        texts: new_group(),
        cx,
    };
    div()
        .flex()
        .flex_col()
        .gap(px(14.))
        .children(render_blocks(&blocks, &mut ids))
        .into_any_element()
}
