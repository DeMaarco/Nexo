//! Renderizado nativo en GPUI de gráficos de barras, líneas y tarta.

use std::f32::consts::PI;

use gpui::{
    AnyElement, Bounds, PathBuilder, Pixels, Point, Rgba, Window, canvas, div, fill, point,
    prelude::*, px, rgb, size,
};

use crate::tools::chat_artifacts::{ChartSpec, ChartType};
use crate::ui::app_shell::theme;

const WIDTH: f32 = 560.;
const HEIGHT: f32 = 260.;
const PAD_LEFT: f32 = 52.;
const PAD_RIGHT: f32 = 16.;
const PAD_TOP: f32 = 12.;
const PAD_BOTTOM: f32 = 28.;
/// Número objetivo de divisiones del eje Y.
const TARGET_TICKS: f64 = 4.;

pub fn palette(index: usize) -> Rgba {
    const COLORS: [u32; 8] = [
        0x5b8def, 0xf2a541, 0x4caf7d, 0xe0605e, 0xa77bdb, 0x3cc4c4, 0xd9739c, 0x9aa64a,
    ];
    rgb(COLORS[index % COLORS.len()])
}

fn format_value(value: f64) -> String {
    if value.abs() >= 1_000_000.0 {
        format!("{:.1}M", value / 1_000_000.0)
    } else if value.abs() >= 10_000.0 {
        format!("{:.1}k", value / 1_000.0)
    } else if value.fract() == 0.0 {
        format!("{value:.0}")
    } else {
        format!("{value:.2}")
    }
}

/// Paso "redondo" (1, 2, 2.5 o 5 × 10^n) para las marcas del eje.
fn nice_step(raw: f64) -> f64 {
    let magnitude = 10f64.powf(raw.log10().floor());
    let normalized = raw / magnitude;
    let nice = [1.0, 2.0, 2.5, 5.0, 10.0]
        .into_iter()
        .find(|n| normalized <= *n)
        .unwrap_or(10.0);
    nice * magnitude
}

/// Rango del eje Y (incluye siempre el cero) ajustado a marcas redondas.
fn value_range(spec: &ChartSpec) -> (f64, f64, usize) {
    let values = spec.series.iter().flat_map(|s| s.values.iter().copied());
    let (lo, hi) = values.fold((0.0f64, 0.0f64), |(lo, hi), v| (lo.min(v), hi.max(v)));
    let span = if (hi - lo).abs() < f64::EPSILON {
        1.0
    } else {
        hi - lo
    };
    let step = nice_step(span / TARGET_TICKS);
    let min = (lo / step).floor() * step;
    let max = ((hi / step).ceil() * step).max(min + step);
    let ticks = ((max - min) / step).round() as usize;
    (min, max, ticks.max(1))
}

/// Elemento completo: título, lienzo y leyenda.
pub fn render_chart(spec: &ChartSpec) -> AnyElement {
    let body = match spec.chart_type {
        ChartType::Pie => render_pie(spec),
        ChartType::Bar | ChartType::Line => render_axes_chart(spec),
    };
    div()
        .flex()
        .flex_col()
        .gap_2()
        .child(
            div()
                .text_sm()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .child(spec.title.clone()),
        )
        .child(body)
        .into_any_element()
}

fn legend(items: Vec<(String, Rgba)>) -> impl IntoElement {
    div()
        .flex()
        .flex_wrap()
        .gap_3()
        .children(items.into_iter().map(|(name, color)| {
            div()
                .flex()
                .items_center()
                .gap_1()
                .text_xs()
                .text_color(theme::muted())
                .child(div().size(px(10.)).rounded_sm().bg(color))
                .child(name)
        }))
}

fn render_axes_chart(spec: &ChartSpec) -> AnyElement {
    let (min, max, ticks) = value_range(spec);
    let plot_w = WIDTH - PAD_LEFT - PAD_RIGHT;
    let plot_h = HEIGHT - PAD_TOP - PAD_BOTTOM;
    let count = spec.labels.len().max(1);
    let slot_w = plot_w / count as f32;
    let y_of = move |v: f64| PAD_TOP + plot_h * (1.0 - ((v - min) / (max - min)) as f32);

    // Etiquetas del eje Y y del eje X como texto posicionado.
    let mut labels: Vec<AnyElement> = Vec::new();
    for i in 0..=ticks {
        let value = min + (max - min) * i as f64 / ticks as f64;
        labels.push(
            div()
                .absolute()
                .left(px(0.))
                .top(px(y_of(value) - 8.))
                .w(px(PAD_LEFT - 6.))
                .text_right()
                .text_xs()
                .text_color(theme::muted())
                .child(format_value(value))
                .into_any_element(),
        );
    }
    for (i, label) in spec.labels.iter().enumerate() {
        labels.push(
            div()
                .absolute()
                .left(px(PAD_LEFT + slot_w * i as f32))
                .top(px(HEIGHT - PAD_BOTTOM + 6.))
                .w(px(slot_w))
                .text_center()
                .text_xs()
                .text_color(theme::muted())
                .truncate()
                .child(label.clone())
                .into_any_element(),
        );
    }

    let spec_paint = spec.clone();
    let lienzo = canvas(
        |_, _, _| {},
        move |bounds: Bounds<Pixels>, _, window: &mut Window, _| {
            let origin = bounds.origin;
            let at = |x: f32, y: f32| point(origin.x + px(x), origin.y + px(y));

            // Rejilla horizontal.
            for i in 0..=ticks {
                let value = min + (max - min) * i as f64 / ticks as f64;
                let y = y_of(value);
                window.paint_quad(fill(
                    Bounds::new(at(PAD_LEFT, y), size(px(plot_w), px(1.))),
                    theme::border(),
                ));
            }
            let zero_y = y_of(0.0);
            window.paint_quad(fill(
                Bounds::new(at(PAD_LEFT, zero_y), size(px(plot_w), px(1.))),
                theme::muted(),
            ));

            match spec_paint.chart_type {
                ChartType::Bar => {
                    let series_count = spec_paint.series.len().max(1) as f32;
                    let group_w = slot_w * 0.75;
                    let bar_w = group_w / series_count;
                    for (s, series) in spec_paint.series.iter().enumerate() {
                        for (i, value) in series.values.iter().enumerate() {
                            let x = PAD_LEFT
                                + slot_w * i as f32
                                + (slot_w - group_w) / 2.0
                                + bar_w * s as f32;
                            let y = y_of(*value);
                            let (top, height) = if y < zero_y {
                                (y, zero_y - y)
                            } else {
                                (zero_y, y - zero_y)
                            };
                            window.paint_quad(
                                fill(
                                    Bounds::new(
                                        at(x + 1.0, top),
                                        size(px((bar_w - 2.0).max(1.0)), px(height.max(1.0))),
                                    ),
                                    palette(s),
                                )
                                .corner_radii(px(2.)),
                            );
                        }
                    }
                }
                ChartType::Line => {
                    for (s, series) in spec_paint.series.iter().enumerate() {
                        let points: Vec<Point<Pixels>> = series
                            .values
                            .iter()
                            .enumerate()
                            .map(|(i, v)| at(PAD_LEFT + slot_w * (i as f32 + 0.5), y_of(*v)))
                            .collect();
                        if points.len() > 1 {
                            let mut builder = PathBuilder::stroke(px(2.));
                            builder.move_to(points[0]);
                            for p in &points[1..] {
                                builder.line_to(*p);
                            }
                            if let Ok(path) = builder.build() {
                                window.paint_path(path, palette(s));
                            }
                        }
                        for p in points {
                            window.paint_quad(
                                fill(
                                    Bounds::new(
                                        point(p.x - px(3.), p.y - px(3.)),
                                        size(px(6.), px(6.)),
                                    ),
                                    palette(s),
                                )
                                .corner_radii(px(3.)),
                            );
                        }
                    }
                }
                ChartType::Pie => {}
            }
        },
    )
    .size_full();

    let legend_items = spec
        .series
        .iter()
        .enumerate()
        .map(|(i, s)| (s.name.clone(), palette(i)))
        .collect();

    div()
        .flex()
        .flex_col()
        .gap_2()
        .child(
            div()
                .relative()
                .w(px(WIDTH))
                .h(px(HEIGHT))
                .child(lienzo)
                .children(labels),
        )
        .child(legend(legend_items))
        .into_any_element()
}

fn render_pie(spec: &ChartSpec) -> AnyElement {
    let values: Vec<f64> = spec.series[0].values.iter().map(|v| v.max(0.0)).collect();
    let total: f64 = values.iter().sum();
    let diameter = HEIGHT - 20.0;

    let values_paint = values.clone();
    let lienzo = canvas(
        |_, _, _| {},
        move |bounds: Bounds<Pixels>, _, window: &mut Window, _| {
            if total <= 0.0 {
                return;
            }
            let radius = diameter / 2.0;
            let center = point(
                bounds.origin.x + px(radius + 10.0),
                bounds.origin.y + px(radius + 10.0),
            );
            let on_circle = |angle: f32| {
                point(
                    center.x + px(radius * angle.cos()),
                    center.y + px(radius * angle.sin()),
                )
            };
            let mut start = -PI / 2.0;
            for (i, value) in values_paint.iter().enumerate() {
                let fraction = (*value / total) as f32;
                if fraction <= 0.0 {
                    continue;
                }
                let sweep = fraction * 2.0 * PI;
                let end = start + sweep;
                let radii = point(px(radius), px(radius));
                let mut builder = PathBuilder::fill();
                if fraction >= 0.9999 {
                    builder.move_to(on_circle(0.0));
                    builder.arc_to(radii, px(0.), false, true, on_circle(PI));
                    builder.arc_to(radii, px(0.), false, true, on_circle(0.0));
                } else {
                    builder.move_to(center);
                    builder.line_to(on_circle(start));
                    builder.arc_to(radii, px(0.), sweep > PI, true, on_circle(end));
                }
                builder.close();
                if let Ok(path) = builder.build() {
                    window.paint_path(path, palette(i));
                }
                start = end;
            }
        },
    )
    .size_full();

    let legend_items: Vec<(String, Rgba)> = spec
        .labels
        .iter()
        .zip(values.iter())
        .enumerate()
        .map(|(i, (label, value))| {
            let percent = if total > 0.0 {
                value / total * 100.0
            } else {
                0.0
            };
            (
                format!("{label}: {} ({percent:.1}%)", format_value(*value)),
                palette(i),
            )
        })
        .collect();

    div()
        .flex()
        .gap_4()
        .items_center()
        .child(
            div()
                .w(px(diameter + 20.0))
                .h(px(diameter + 20.0))
                .child(lienzo),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .children(legend_items.into_iter().map(|(text, color)| {
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .text_xs()
                        .text_color(theme::muted())
                        .child(div().size(px(10.)).rounded_sm().bg(color))
                        .child(text)
                })),
        )
        .into_any_element()
}
