//! Piezas visuales del Modo Código: tarjetas de herramientas, visor de diff con
//! números de línea y signos +/− en color, y pequeñas animaciones (spinner,
//! pulso y entrada suave).

use std::rc::Rc;
use std::time::Duration;

use gpui::{
    Animation, AnimationExt, AnyElement, App, ClickEvent, ElementId, Rgba, SharedString,
    Transformation, Window, div, ease_out_quint, percentage, prelude::*, pulsating_between, px,
    rgb,
};
use serde_json::Value;
use similar::ChangeTag;

use crate::providers::{DiffLine, ToolCall};
use crate::ui::app_shell::{icon, icon_glyph, theme};

/// Líneas de diff visibles en una tarjeta plegada.
const DIFF_PREVIEW_LINES: usize = 10;
/// Líneas de resultado visibles al desplegar una tarjeta.
const RESULT_PREVIEW_LINES: usize = 60;

// ------------------------------------------------------------------ animaciones

/// Icono girando: herramienta en curso.
pub fn spinner(id: impl Into<ElementId>, size: f32, color: Rgba) -> impl IntoElement {
    icon_glyph(icon::SPINNER, size, color).with_animation(
        id,
        Animation::new(Duration::from_millis(850)).repeat(),
        |svg, delta| svg.with_transformation(Transformation::rotate(percentage(delta))),
    )
}

/// Punto que late: algo espera al usuario.
pub fn pulse_dot(id: impl Into<ElementId>, color: Rgba) -> impl IntoElement {
    div()
        .flex_shrink_0()
        .size(px(7.))
        .rounded_full()
        .bg(color)
        .with_animation(
            id,
            Animation::new(Duration::from_millis(1300))
                .repeat()
                .with_easing(pulsating_between(0.25, 1.0)),
            |dot, delta| dot.opacity(delta),
        )
}

/// Texto que «respira»: indica que el trabajo sigue en marcha.
pub fn shimmer(id: impl Into<ElementId>, text: impl Into<SharedString>) -> impl IntoElement {
    div().child(text.into()).with_animation(
        id,
        Animation::new(Duration::from_millis(1600))
            .repeat()
            .with_easing(pulsating_between(0.45, 1.0)),
        |el, delta| el.opacity(delta),
    )
}

/// Entrada suave: aparece desde abajo con un fundido.
pub fn enter<E: Styled + IntoElement + 'static>(
    element: E,
    id: impl Into<ElementId>,
    distance: f32,
) -> impl IntoElement {
    element.with_animation(
        id,
        Animation::new(Duration::from_millis(320)).with_easing(ease_out_quint()),
        move |el, delta| {
            el.relative()
                .top(px((1. - delta) * distance))
                .opacity(delta)
        },
    )
}

// ------------------------------------------------------------------ herramientas

/// Icono, nombre legible y color de cada herramienta.
pub struct ToolMeta {
    pub glyph: &'static str,
    pub label: &'static str,
    pub color: Rgba,
}

pub fn tool_meta(name: &str) -> ToolMeta {
    let (glyph, label, color) = match name {
        "list_files" => (icon::LIST, "Listar", rgb(0x6fb8ff)),
        "search_files" => (icon::SEARCH, "Buscar", rgb(0xc49bff)),
        "read_file" => (icon::DOCUMENT, "Leer", rgb(0x8c9eff)),
        "edit_file" => (icon::RENAME, "Editar", rgb(0xe3b05c)),
        "write_file" | "propose_edit" => (icon::FILE, "Escribir", rgb(0xe3b05c)),
        "update_todos" => (icon::LIST, "Tareas", rgb(0x5fca8e)),
        "run_command" => (icon::TERMINAL, "Ejecutar", rgb(0x4fd1a5)),
        "find_symbol" => (icon::SEARCH, "Definición", rgb(0xc49bff)),
        "diagnostics" => (icon::WARNING, "Diagnóstico", rgb(0x4fd1a5)),
        "web_fetch" => (icon::EXPORT, "Web", rgb(0x6fb8ff)),
        "explore" => (icon::SPARKLE, "Subagente", rgb(0xb59bff)),
        "present_plan" => (icon::LIST, "Plan", rgb(0x5fca8e)),
        "generate_image" => (icon::IMAGE, "Imagen", rgb(0xf08fc0)),
        "render_native_chart" => (icon::CHART, "Gráfico", rgb(0x6fa6ff)),
        _ => (icon::TOOL, "Herramienta", theme::muted()),
    };
    ToolMeta {
        glyph,
        label,
        color,
    }
}

fn arg<'a>(call: &'a ToolCall, name: &str) -> Option<&'a str> {
    call.arguments
        .get(name)
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
}

fn arg_num(call: &ToolCall, name: &str) -> Option<u64> {
    call.arguments
        .get(name)
        .and_then(|v| v.as_u64().or_else(|| v.as_f64().map(|f| f as u64)))
}

/// Lo que la herramienta toca: ruta, búsqueda o comando.
pub fn tool_subject(call: &ToolCall) -> String {
    match call.name.as_str() {
        "list_files" => match (arg(call, "pattern"), arg(call, "path")) {
            (Some(pattern), _) => pattern.to_string(),
            (None, None | Some(".") | Some("./")) => "raíz del proyecto".into(),
            (None, Some(path)) => path.to_string(),
        },
        "search_files" => {
            let query = arg(call, "query").unwrap_or("");
            match arg(call, "glob") {
                Some(glob) => format!("\"{query}\" en {glob}"),
                None => format!("\"{query}\""),
            }
        }
        "read_file" if call.arguments.get("paths").is_some_and(Value::is_array) => {
            let paths: Vec<&str> = call.arguments["paths"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            paths.join(", ")
        }
        "read_file" => {
            let path = arg(call, "path").unwrap_or("?").to_string();
            match (arg_num(call, "start_line"), arg_num(call, "end_line")) {
                (Some(a), Some(b)) => format!("{path}:{a}-{b}"),
                (Some(a), None) => format!("{path}:{a}-"),
                _ => path,
            }
        }
        "edit_file" | "write_file" | "propose_edit" => arg(call, "path").unwrap_or("?").to_string(),
        "update_todos" => {
            let todos = crate::tools::code_harness::parse_todos(&call.arguments);
            let done = todos
                .iter()
                .filter(|t| t.status == crate::providers::PlanStatus::Completed)
                .count();
            format!("{done} de {} completadas", todos.len())
        }
        "run_command" => arg(call, "command").unwrap_or("").to_string(),
        "find_symbol" => arg(call, "name").unwrap_or("?").to_string(),
        "diagnostics" => "errores y avisos del proyecto".to_string(),
        "web_fetch" => arg(call, "url").unwrap_or("?").to_string(),
        "explore" => arg(call, "task").unwrap_or("").to_string(),
        "present_plan" => arg(call, "plan")
            .and_then(|p| p.lines().find(|l| !l.trim().is_empty()))
            .unwrap_or("")
            .trim_start_matches(['#', ' '])
            .to_string(),
        "generate_image" => arg(call, "prompt").unwrap_or("").to_string(),
        _ => call
            .arguments
            .as_object()
            .and_then(|o| o.values().find_map(Value::as_str))
            .map(str::to_string)
            .unwrap_or_else(|| call.arguments.to_string()),
    }
    .lines()
    .next()
    .unwrap_or("")
    .chars()
    .take(200)
    .collect()
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ToolStatus {
    /// Ejecutándose ahora.
    Running,
    /// Esperando que el usuario apruebe o rechace.
    Awaiting,
    Done,
    Rejected,
    Failed,
    /// La conversación terminó sin resultado.
    Interrupted,
}

/// Código de salida de `run_command` («Código de salida: N»).
pub fn exit_code(result: &str) -> Option<i64> {
    result
        .lines()
        .next()?
        .strip_prefix("Código de salida: ")?
        .trim()
        .parse()
        .ok()
}

pub fn classify_result(name: &str, result: &str) -> ToolStatus {
    let head = result.trim_start();
    if head.starts_with("Error")
        || head.starts_with("Tiempo agotado")
        || head.starts_with("Detenido por el usuario")
    {
        ToolStatus::Failed
    } else if head.starts_with("El usuario rechazó") {
        ToolStatus::Rejected
    } else if name == "run_command" && exit_code(result).is_some_and(|c| c != 0) {
        ToolStatus::Failed
    } else {
        ToolStatus::Done
    }
}

/// `(+N -M)` al final del resultado de `propose_edit`.
pub fn parse_edit_stats(result: &str) -> Option<(usize, usize)> {
    let start = result.rfind("(+")?;
    let inner = result[start + 2..].split(')').next()?;
    let (added, removed) = inner.split_once(" -")?;
    Some((added.trim().parse().ok()?, removed.trim().parse().ok()?))
}

pub fn diff_stats(lines: &[DiffLine]) -> (usize, usize) {
    let added = lines.iter().filter(|l| l.tag == ChangeTag::Insert).count();
    let removed = lines.iter().filter(|l| l.tag == ChangeTag::Delete).count();
    (added, removed)
}

/// Resumen breve del resultado para la cabecera de la tarjeta.
fn result_summary(name: &str, result: &str) -> Option<String> {
    let content = || {
        result
            .lines()
            .filter(|l| !l.trim().is_empty() && !l.starts_with("[…"))
    };
    let plural = |n: usize, one: &str, many: &str| {
        if n == 1 {
            format!("1 {one}")
        } else {
            format!("{n} {many}")
        }
    };
    match name {
        "list_files" if result.starts_with("(carpeta vacía)") => Some("vacía".into()),
        "list_files" if result.starts_with("Ningún archivo") => Some("sin coincidencias".into()),
        "list_files" => Some(plural(content().count(), "entrada", "entradas")),
        "search_files" if result.starts_with("Sin coincidencias") => {
            Some("sin coincidencias".into())
        }
        "search_files" => {
            let hits: Vec<&str> = content().collect();
            let mut files: Vec<&str> = hits.iter().filter_map(|l| l.split(':').next()).collect();
            files.dedup();
            Some(format!(
                "{} · {}",
                plural(hits.len(), "coincidencia", "coincidencias"),
                plural(files.len(), "archivo", "archivos")
            ))
        }
        "read_file" => {
            let lines = result
                .lines()
                .filter(|l| {
                    l.split_once(" | ")
                        .is_some_and(|(n, _)| n.trim().parse::<usize>().is_ok())
                })
                .count();
            (lines > 0).then(|| plural(lines, "línea", "líneas"))
        }
        "edit_file" | "write_file" | "propose_edit" if result.starts_with("Sin cambios") => {
            Some("sin cambios".into())
        }
        "find_symbol" if result.starts_with("No se encontró") => Some("no encontrada".into()),
        "find_symbol" => Some(plural(content().count(), "definición", "definiciones")),
        "diagnostics" => {
            let first = result.lines().next().unwrap_or("");
            if first.contains("sin errores") {
                Some("sin errores".into())
            } else {
                first.rsplit_once("): ").map(|(_, s)| s.to_string())
            }
        }
        "present_plan" if result.starts_with("El usuario aprobó") => Some("aprobado".into()),
        _ => None,
    }
}

/// Barra de 5 bloques al estilo GitHub con la proporción añadida/eliminada.
pub fn stat_blocks(added: usize, removed: usize) -> impl IntoElement {
    let total = (added + removed).max(1) as f32;
    let green = ((added as f32 / total) * 5.).round() as usize;
    let red = if removed > 0 {
        (((removed as f32 / total) * 5.).round() as usize).clamp(1, 5 - green.min(4))
    } else {
        0
    };
    let green = green.min(5 - red);
    div().flex().gap(px(2.)).children((0..5).map(move |i| {
        let color = if i < green {
            theme::success()
        } else if i < green + red {
            theme::danger()
        } else {
            theme::border_strong()
        };
        div().size(px(7.)).rounded(px(1.5)).bg(color)
    }))
}

/// `+N −M` en verde y rojo.
pub fn stat_counts(added: usize, removed: usize, size: f32) -> impl IntoElement {
    div()
        .flex()
        .flex_shrink_0()
        .items_center()
        .gap(px(6.))
        .font_family(theme::MONO)
        .text_size(px(size))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .child(
            div()
                .text_color(theme::success())
                .child(format!("+{added}")),
        )
        .child(
            div()
                .text_color(theme::danger())
                .child(format!("−{removed}")),
        )
}

// ------------------------------------------------------------------ diff

/// Visor de diff: dos columnas de números de línea, signo +/− en color,
/// fondo tintado y barra lateral en las líneas cambiadas.
pub fn render_diff(lines: &[DiffLine], limit: Option<usize>) -> gpui::Div {
    let shown = limit.map_or(lines.len(), |l| l.min(lines.len()));
    let digits = lines
        .iter()
        .filter_map(|l| l.old_line.max(l.new_line))
        .max()
        .unwrap_or(1)
        .to_string()
        .len()
        .max(2);
    let gutter = px(digits as f32 * 7.5 + 10.);
    div()
        .flex()
        .flex_col()
        .py(px(2.))
        .font_family(theme::MONO)
        .text_size(px(12.))
        .line_height(px(19.))
        .children(lines[..shown].iter().map(move |line| {
            if line.is_separator() {
                return diff_separator(&line.text).into_any_element();
            }
            let (sign, sign_color, row_bg, gutter_bg, bar) = match line.tag {
                ChangeTag::Insert => (
                    "+",
                    theme::success(),
                    Some(theme::tint(theme::success(), 0.09)),
                    Some(theme::tint(theme::success(), 0.16)),
                    theme::success(),
                ),
                ChangeTag::Delete => (
                    "−",
                    theme::danger(),
                    Some(theme::tint(theme::danger(), 0.09)),
                    Some(theme::tint(theme::danger(), 0.16)),
                    theme::danger(),
                ),
                ChangeTag::Equal => (
                    " ",
                    theme::faint(),
                    None,
                    None,
                    theme::tint(theme::text(), 0.),
                ),
            };
            let number = |n: Option<usize>| {
                div()
                    .w(gutter)
                    .flex_shrink_0()
                    .flex()
                    .justify_end()
                    .pr(px(6.))
                    .text_color(theme::faint())
                    .children(n.map(|n| n.to_string()))
            };
            div()
                .flex()
                .w_full()
                .whitespace_nowrap()
                .when_some(row_bg, |d, bg| d.bg(bg))
                .child(div().w(px(2.)).flex_shrink_0().bg(bar))
                .child(
                    div()
                        .flex()
                        .flex_shrink_0()
                        .when_some(gutter_bg, |d, bg| d.bg(bg))
                        .child(number(line.old_line))
                        .child(number(line.new_line)),
                )
                .child(
                    div()
                        .w(px(18.))
                        .flex_shrink_0()
                        .flex()
                        .justify_center()
                        .font_weight(gpui::FontWeight::BOLD)
                        .text_color(sign_color)
                        .child(sign),
                )
                .child(
                    div()
                        .pr(px(12.))
                        .text_color(if line.tag == ChangeTag::Equal {
                            theme::muted()
                        } else {
                            theme::text()
                        })
                        .child(if line.text.is_empty() {
                            " ".to_string()
                        } else {
                            line.text.replace('\t', "    ")
                        }),
                )
                .into_any_element()
        }))
}

fn diff_separator(text: &str) -> impl IntoElement {
    let header = text.strip_prefix("── ");
    div()
        .flex()
        .items_center()
        .gap(px(8.))
        .w_full()
        .h(px(22.))
        .px(px(10.))
        .my(px(2.))
        .bg(theme::tint(
            theme::accent(),
            if header.is_some() { 0.10 } else { 0.05 },
        ))
        .text_color(theme::faint())
        .text_size(px(11.))
        .map(|d| match header {
            Some(path) => d.child(icon_glyph(icon::FILE, 12., theme::accent())).child(
                div()
                    .text_color(theme::text())
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .child(path.to_string()),
            ),
            None if text.is_empty() => d.h(px(6.)).bg(theme::tint(theme::text(), 0.)),
            None => d
                .child(div().flex_1().h(px(1.)).bg(theme::border()))
                .child(text.to_string())
                .child(div().flex_1().h(px(1.)).bg(theme::border())),
        })
}

// ------------------------------------------------------------------ tarjeta

thread_local! {
    /// Errores al revertir una edición, por id de llamada (se muestran en su tarjeta).
    static REVERT_ERRORS: std::cell::RefCell<std::collections::HashMap<String, String>> =
        Default::default();
}

pub struct ToolCard<'a> {
    pub call: &'a ToolCall,
    pub status: ToolStatus,
    pub result: Option<&'a str>,
    pub diff: Option<&'a [DiffLine]>,
    pub expanded: bool,
}

fn status_indicator(id: &str, status: ToolStatus, color: Rgba) -> AnyElement {
    let label = |text: &'static str, c: Rgba| div().text_size(px(11.)).text_color(c).child(text);
    let row = || div().flex().flex_shrink_0().items_center().gap(px(5.));
    match status {
        ToolStatus::Running => row()
            .child(spinner(
                SharedString::from(format!("spin-{id}")),
                13.,
                color,
            ))
            .into_any_element(),
        ToolStatus::Awaiting => row()
            .child(pulse_dot(
                SharedString::from(format!("pulse-{id}")),
                theme::provider(crate::db::models::ProviderKind::Anthropic),
            ))
            .child(label(
                "Esperando aprobación",
                theme::provider(crate::db::models::ProviderKind::Anthropic),
            ))
            .into_any_element(),
        ToolStatus::Done => row()
            .child(icon_glyph(icon::CHECK, 13., theme::success()))
            .into_any_element(),
        ToolStatus::Rejected => row()
            .child(icon_glyph(icon::CLOSE, 12., theme::danger()))
            .child(label("Rechazado", theme::danger()))
            .into_any_element(),
        ToolStatus::Failed => row()
            .child(icon_glyph(icon::WARNING, 13., theme::danger()))
            .into_any_element(),
        ToolStatus::Interrupted => row()
            .child(label("sin resultado", theme::faint()))
            .into_any_element(),
    }
}

/// Tarjeta de una llamada a herramienta: icono y color propios, lo que toca,
/// estado animado, resumen del resultado y, para ediciones, el diff.
pub fn render_tool_card(
    card: ToolCard<'_>,
    on_toggle: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let ToolCard {
        call,
        status,
        result,
        diff,
        expanded,
    } = card;
    let meta = tool_meta(&call.name);
    let id = call.id.clone();
    let on_toggle = Rc::new(on_toggle);
    let toggle_footer = on_toggle.clone();
    let subject = tool_subject(call);
    let is_edit = matches!(call.name.as_str(), "edit_file" | "write_file" | "propose_edit");
    let is_command = call.name == "run_command";

    // Las ediciones con checkpoint se pueden revertir; su diff también sirve
    // para conversaciones antiguas (los diffs en memoria se pierden al cerrar).
    let checkpoint = is_edit
        .then(|| crate::workspace::checkpoints::cached(&id))
        .flatten();
    let diff = diff.or_else(|| checkpoint.as_ref().map(|c| c.diff.as_slice()));
    let reverted = checkpoint.as_ref().is_some_and(|c| c.checkpoint.reverted);
    let can_revert = checkpoint.is_some() && !reverted && status == ToolStatus::Done;
    let revert_error = REVERT_ERRORS.with(|e| e.borrow().get(&id).cloned());

    let stats = diff
        .map(diff_stats)
        .or_else(|| result.and_then(parse_edit_stats))
        .filter(|_| is_edit);
    let summary = result.and_then(|r| result_summary(&call.name, r));
    let code = result.filter(|_| is_command).and_then(exit_code);
    let reason = arg(call, "reason").filter(|_| is_edit).map(str::to_string);

    let diff_lines = diff.filter(|d| !d.is_empty());
    let hidden_diff = diff_lines.map_or(0, |d| d.len().saturating_sub(DIFF_PREVIEW_LINES));
    let has_result_body = result.is_some_and(|r| !r.trim().is_empty()) && !is_edit;
    let expandable = has_result_body || hidden_diff > 0;

    let header = div()
        .id(SharedString::from(format!("tool-head-{id}")))
        .flex()
        .items_center()
        .gap(px(8.))
        .h(px(34.))
        .px(px(8.))
        .when(expandable, |d| {
            d.cursor_pointer()
                .hover(|s| s.bg(theme::surface()))
                .on_click(move |e, w, cx| on_toggle(e, w, cx))
        })
        .child(
            div()
                .flex()
                .flex_shrink_0()
                .items_center()
                .justify_center()
                .size(px(22.))
                .rounded(px(theme::RADIUS))
                .bg(theme::tint(meta.color, 0.14))
                .child(icon_glyph(meta.glyph, 13., meta.color)),
        )
        .child(
            div()
                .flex_shrink_0()
                .text_size(px(12.))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(theme::text())
                .child(meta.label),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .font_family(theme::MONO)
                .text_size(px(12.))
                .text_color(if is_command {
                    theme::text()
                } else {
                    theme::muted()
                })
                .when(is_command, |d| d.child(format!("$ {subject}")))
                .when(!is_command, |d| d.child(subject)),
        )
        .children(summary.map(|s| {
            div()
                .flex_shrink_0()
                .text_size(px(11.))
                .text_color(theme::faint())
                .child(s)
        }))
        .children(stats.map(|(a, r)| {
            div()
                .flex()
                .flex_shrink_0()
                .items_center()
                .gap(px(8.))
                .child(stat_counts(a, r, 11.))
                .child(stat_blocks(a, r))
        }))
        .children(code.map(|c| {
            let color = if c == 0 {
                theme::success()
            } else {
                theme::danger()
            };
            div()
                .flex_shrink_0()
                .px(px(6.))
                .h(px(18.))
                .flex()
                .items_center()
                .rounded(px(theme::RADIUS_SM))
                .bg(theme::tint(color, 0.14))
                .font_family(theme::MONO)
                .text_size(px(11.))
                .text_color(color)
                .child(format!("exit {c}"))
        }))
        .when(reverted, |d| {
            d.child(
                div()
                    .flex_shrink_0()
                    .text_size(px(11.))
                    .text_color(theme::faint())
                    .child("revertido"),
            )
        })
        .when(can_revert, |d| {
            let revert_id = id.clone();
            d.child(
                div()
                    .id(SharedString::from(format!("tool-revert-{id}")))
                    .flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap(px(4.))
                    .h(px(20.))
                    .px(px(6.))
                    .rounded(px(theme::RADIUS_SM))
                    .cursor_pointer()
                    .text_size(px(11.))
                    .text_color(theme::muted())
                    .hover(|s| s.bg(theme::removed_bg()).text_color(theme::text()))
                    .child(icon_glyph(icon::REFRESH, 11., theme::muted()))
                    .child("Revertir")
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        let result = crate::workspace::checkpoints::revert(&revert_id);
                        REVERT_ERRORS.with(|errors| {
                            let mut errors = errors.borrow_mut();
                            match result {
                                Ok(_) => errors.remove(&revert_id),
                                Err(e) => errors.insert(revert_id.clone(), e),
                            };
                        });
                        window.refresh();
                    }),
            )
        })
        .child(status_indicator(&id, status, meta.color))
        .when(expandable, |d| {
            d.child(
                icon_glyph(icon::CHEVRON_DOWN, 11., theme::faint()).with_transformation(
                    Transformation::rotate(percentage(if expanded { 0.5 } else { 0. })),
                ),
            )
        });

    let body: Option<AnyElement> = if let Some(lines) = diff_lines {
        let limit = (!expanded).then_some(DIFF_PREVIEW_LINES);
        Some(
            div()
                .flex()
                .flex_col()
                .border_t_1()
                .border_color(theme::border())
                .bg(theme::rail())
                .child(
                    div()
                        .id(SharedString::from(format!("tool-diff-{id}")))
                        .max_h(px(380.))
                        .overflow_scroll()
                        .child(render_diff(lines, limit)),
                )
                .when(hidden_diff > 0, |d| {
                    d.child(
                        div()
                            .id(SharedString::from(format!("tool-more-{id}")))
                            .cursor_pointer()
                            .hover(|s| s.bg(theme::surface()).text_color(theme::text()))
                            .on_click(move |e, w, cx| toggle_footer(e, w, cx))
                            .h(px(24.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .border_t_1()
                            .border_color(theme::border())
                            .text_size(px(11.))
                            .text_color(theme::faint())
                            .child(if expanded {
                                "Mostrar menos".to_string()
                            } else {
                                format!("Mostrar {hidden_diff} líneas más")
                            }),
                    )
                })
                .into_any_element(),
        )
    } else if expanded && has_result_body {
        let text = result.unwrap_or_default();
        let total = text.lines().count();
        let mut preview: String = text
            .lines()
            .take(RESULT_PREVIEW_LINES)
            .collect::<Vec<_>>()
            .join("\n");
        if total > RESULT_PREVIEW_LINES {
            preview.push_str(&format!("\n… {} líneas más", total - RESULT_PREVIEW_LINES));
        }
        Some(
            enter(
                div()
                    .id(SharedString::from(format!("tool-out-{id}")))
                    .max_h(px(280.))
                    .overflow_y_scroll()
                    .px(px(12.))
                    .py(px(8.))
                    .border_t_1()
                    .border_color(theme::border())
                    .bg(theme::rail())
                    .font_family(theme::MONO)
                    .text_size(px(12.))
                    .line_height(px(18.))
                    .text_color(theme::muted())
                    .child(preview),
                SharedString::from(format!("tool-out-in-{id}")),
                4.,
            )
            .into_any_element(),
        )
    } else {
        None
    };

    let border = match status {
        ToolStatus::Awaiting => theme::tint(meta.color, 0.55),
        ToolStatus::Failed | ToolStatus::Rejected => theme::tint(theme::danger(), 0.35),
        _ => theme::border(),
    };

    enter(
        div()
            .flex()
            .rounded(px(theme::RADIUS_LG))
            .border_1()
            .border_color(border)
            .bg(theme::panel())
            .overflow_hidden()
            .child(div().w(px(3.)).flex_shrink_0().bg(meta.color))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(header)
                    .children(revert_error.map(|e| {
                        div()
                            .px(px(10.))
                            .pb(px(8.))
                            .text_size(px(12.))
                            .text_color(theme::danger())
                            .child(e)
                    }))
                    .children(reason.map(|r| {
                        div()
                            .px(px(10.))
                            .pb(px(8.))
                            .mt(px(-2.))
                            .text_size(px(12.))
                            .text_color(theme::muted())
                            .child(r)
                    }))
                    .children(body),
            ),
        SharedString::from(format!("tool-card-{id}")),
        6.,
    )
    .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_edit_stats() {
        let text = "El usuario aprobó la edición. Cambios aplicados en src/a.rs (+12 -3).";
        assert_eq!(parse_edit_stats(text), Some((12, 3)));
        assert_eq!(
            parse_edit_stats("El usuario rechazó la edición de x."),
            None
        );
    }

    #[test]
    fn classifies_results() {
        assert!(classify_result("read_file", "Error: no existe") == ToolStatus::Failed);
        assert!(
            classify_result("run_command", "El usuario rechazó ejecutar: ls")
                == ToolStatus::Rejected
        );
        assert!(classify_result("run_command", "Código de salida: 1\nboom") == ToolStatus::Failed);
        assert!(classify_result("run_command", "Código de salida: 0\nok") == ToolStatus::Done);
        assert_eq!(exit_code("Código de salida: 0\nok"), Some(0));
    }

    #[test]
    fn summarizes_search() {
        let result = "src/a.rs:1: foo\nsrc/a.rs:9: foo\nsrc/b.rs:2: foo";
        assert_eq!(
            result_summary("search_files", result).as_deref(),
            Some("3 coincidencias · 2 archivos")
        );
        assert_eq!(
            result_summary("read_file", "    1 | a\n    2 | b").as_deref(),
            Some("2 líneas")
        );
    }
}
