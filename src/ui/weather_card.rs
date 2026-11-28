//! Tarjeta del tiempo: el modelo responde con un bloque ```weather (JSON) y
//! Nexo lo muestra como una tarjeta nativa con la previsión de los próximos días.

use chrono::Timelike;
use gpui::{
    AnyElement, Hsla, PathBuilder, Rgba, SharedString, canvas, div, linear_color_stop,
    linear_gradient, point, prelude::*, px, relative, rgb,
};
use serde_json::Value;

use crate::ui::app_shell::{icon_glyph, theme, tooltip};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Sky {
    Clear,
    Partly,
    Cloudy,
    Rain,
    Storm,
    Snow,
    Fog,
}

impl Sky {
    fn parse(value: Option<&Value>) -> Self {
        let text = value.and_then(Value::as_str).unwrap_or("").to_lowercase();
        let has = |words: &[&str]| words.iter().any(|w| text.contains(w));
        if has(&["storm", "thunder", "torment"]) {
            Sky::Storm
        } else if has(&["snow", "niev", "sleet", "aguanieve"]) {
            Sky::Snow
        } else if has(&["rain", "drizzle", "shower", "lluv", "chubasc", "llovizn"]) {
            Sky::Rain
        } else if has(&["fog", "mist", "haze", "niebla", "bruma", "neblin"]) {
            Sky::Fog
        } else if has(&[
            "partly",
            "partial",
            "few",
            "scattered",
            "poco",
            "interval",
            "parcial",
        ]) {
            Sky::Partly
        } else if has(&["cloud", "overcast", "nub", "cubierto"]) {
            Sky::Cloudy
        } else {
            Sky::Clear
        }
    }

    fn icon(self, night: bool) -> &'static str {
        match self {
            Sky::Clear if night => "icons/weather/moon.svg",
            Sky::Clear => "icons/weather/sun.svg",
            Sky::Partly if night => "icons/weather/cloud-moon.svg",
            Sky::Partly => "icons/weather/cloud-sun.svg",
            Sky::Cloudy => "icons/weather/cloud.svg",
            Sky::Rain => "icons/weather/cloud-rain.svg",
            Sky::Storm => "icons/weather/cloud-storm.svg",
            Sky::Snow => "icons/weather/cloud-snow.svg",
            Sky::Fog => "icons/weather/cloud-fog.svg",
        }
    }

    fn name(self) -> &'static str {
        match self {
            Sky::Clear => "Despejado",
            Sky::Partly => "Poco nuboso",
            Sky::Cloudy => "Nublado",
            Sky::Rain => "Lluvia",
            Sky::Storm => "Tormenta",
            Sky::Snow => "Nieve",
            Sky::Fog => "Niebla",
        }
    }
}

struct Day {
    label: String,
    sky: Sky,
    text: Option<String>,
    max: Option<f64>,
    min: Option<f64>,
    rain: Option<f64>,
}

pub struct Weather {
    location: String,
    temp: Option<f64>,
    sky: Sky,
    text: Option<String>,
    night: bool,
    days: Vec<Day>,
    source: Option<String>,
}

fn number(value: Option<&Value>) -> Option<f64> {
    let value = value?;
    value.as_f64().or_else(|| {
        value
            .as_str()?
            .trim()
            .trim_end_matches(['°', 'C', '%', ' '])
            .replace(',', ".")
            .replace('−', "-")
            .parse()
            .ok()
    })
}

fn string(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Lee el JSON del bloque. Devuelve `None` si no tiene lo mínimo para dibujarse.
pub fn parse(source: &str) -> Option<Weather> {
    let json: Value = serde_json::from_str(source.trim()).ok()?;
    let now = json.get("now").unwrap_or(&Value::Null);
    let days: Vec<Day> = json
        .get("days")
        .and_then(Value::as_array)
        .map(|days| {
            days.iter()
                .take(10)
                .map(|day| Day {
                    label: string(day.get("day")).unwrap_or_default(),
                    sky: Sky::parse(day.get("sky")),
                    text: string(day.get("text")),
                    max: number(day.get("max")),
                    min: number(day.get("min")),
                    rain: number(day.get("rain")),
                })
                .collect()
        })
        .unwrap_or_default();
    let temp = number(now.get("temp"));
    if days.is_empty() && temp.is_none() {
        return None;
    }
    let hour = chrono::Local::now().hour();
    Some(Weather {
        location: string(json.get("location")).unwrap_or_default(),
        temp,
        sky: if now.get("sky").is_some() {
            Sky::parse(now.get("sky"))
        } else {
            days.first().map(|d| d.sky).unwrap_or(Sky::Clear)
        },
        text: string(now.get("text")),
        night: now
            .get("night")
            .and_then(Value::as_bool)
            .unwrap_or(!(7..20).contains(&hour)),
        days,
        source: string(json.get("source")),
    })
}

// ------------------------------------------------------------------ render

fn white(alpha: f32) -> Rgba {
    theme::tint(rgb(0xffffff), alpha)
}

fn degrees(value: f64) -> String {
    let rounded = value.round() as i64;
    if rounded < 0 {
        format!("−{}°", -rounded)
    } else {
        format!("{rounded}°")
    }
}

/// Fondo según el cielo y la hora: noche azul marino, día azul, gris si llueve.
fn palette(weather: &Weather) -> (Rgba, Rgba) {
    let wet = matches!(weather.sky, Sky::Rain | Sky::Storm | Sky::Snow | Sky::Fog);
    match (weather.night, wet || weather.sky == Sky::Cloudy) {
        (true, false) => (rgb(0x080c1a), rgb(0x0d1324)),
        (true, true) => (rgb(0x10141d), rgb(0x171c27)),
        (false, false) => (rgb(0x1f4f8f), rgb(0x3b78bf)),
        (false, true) => (rgb(0x2c3646), rgb(0x435064)),
    }
}

/// Estrellas fijas (pseudoaleatorias a partir del lugar) para el cielo nocturno.
fn stars(seed: &str) -> Vec<AnyElement> {
    let mut state: u64 = seed.bytes().fold(0xcbf29ce484222325, |h, b| {
        (h ^ b as u64).wrapping_mul(0x100000001b3)
    });
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state % 10_000) as f32 / 10_000.
    };
    (0..46)
        .map(|_| {
            let (x, y, size, alpha) = (next(), next(), next(), next());
            div()
                .absolute()
                .left(relative(x))
                .top(relative(y * 0.95))
                .size(px(if size > 0.85 { 2.5 } else { 1.5 }))
                .rounded_full()
                .bg(white(0.25 + alpha * 0.5))
                .into_any_element()
        })
        .collect()
}

const CHART_H: f32 = 92.;
const CHART_TOP: f32 = 34.;
const CHART_BOTTOM: f32 = 18.;

/// Altura (desde arriba del gráfico) de cada máxima.
fn chart_ys(days: &[Day]) -> Option<Vec<f32>> {
    let values: Vec<f64> = days
        .iter()
        .map(|d| d.max.or(d.min))
        .collect::<Option<Vec<_>>>()?;
    let low = values.iter().cloned().fold(f64::INFINITY, f64::min);
    let high = values.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
    let span = CHART_H - CHART_TOP - CHART_BOTTOM;
    Some(
        values
            .iter()
            .map(|v| {
                let t = if high > low {
                    ((v - low) / (high - low)) as f32
                } else {
                    0.5
                };
                CHART_TOP + (1. - t) * span
            })
            .collect(),
    )
}

fn curve(ys: Vec<f32>) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            let n = ys.len();
            if n == 0 {
                return;
            }
            let x = |i: usize| bounds.origin.x + bounds.size.width * ((i as f32 + 0.5) / n as f32);
            let y = |i: usize| bounds.origin.y + px(ys[i]);
            let left = bounds.origin.x;
            let right = bounds.origin.x + bounds.size.width;
            let bottom = bounds.origin.y + bounds.size.height;

            let trace = |builder: &mut PathBuilder| {
                builder.line_to(point(x(0), y(0)));
                for i in 1..n {
                    let mid = (x(i - 1) + x(i)) / 2.;
                    builder.cubic_bezier_to(
                        point(x(i), y(i)),
                        point(mid, y(i - 1)),
                        point(mid, y(i)),
                    );
                }
                builder.line_to(point(right, y(n - 1)));
            };

            let mut fill = PathBuilder::fill();
            fill.move_to(point(left, y(0)));
            trace(&mut fill);
            fill.line_to(point(right, bottom));
            fill.line_to(point(left, bottom));
            fill.close();
            if let Ok(path) = fill.build() {
                window.paint_path(
                    path,
                    linear_gradient(
                        180.,
                        linear_color_stop(Hsla::from(white(0.10)), 0.),
                        linear_color_stop(Hsla::from(white(0.0)), 1.),
                    ),
                );
            }

            let mut line = PathBuilder::stroke(px(1.5));
            line.move_to(point(left, y(0)));
            trace(&mut line);
            if let Ok(path) = line.build() {
                window.paint_path(path, white(0.55));
            }
        },
    )
    .absolute()
    .top_0()
    .left_0()
    .w_full()
    .h(px(CHART_H))
}

fn day_tooltip(day: &Day) -> String {
    let mut parts = vec![day.label.clone()];
    parts.push(
        day.text
            .clone()
            .unwrap_or_else(|| day.sky.name().to_string()),
    );
    match (day.min, day.max) {
        (Some(min), Some(max)) => parts.push(format!("{} / {}", degrees(min), degrees(max))),
        (None, Some(t)) | (Some(t), None) => parts.push(degrees(t)),
        _ => {}
    }
    if let Some(rain) = day.rain {
        parts.push(format!("lluvia {}%", rain.round() as i64));
    }
    parts.join(" · ")
}

fn forecast(weather: &Weather, id: &SharedString) -> AnyElement {
    let ys = chart_ys(&weather.days);
    let columns = weather.days.iter().enumerate().map(|(i, day)| {
        let label = day.max.or(day.min).map(degrees).unwrap_or_default();
        div()
            .id(SharedString::from(format!("{id}-day-{i}")))
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .hover(|s| s.bg(white(0.03)))
            .tooltip(tooltip(day_tooltip(day)))
            .when_some(ys.as_ref().map(|ys| ys[i]), |d, y| {
                d.child(
                    div()
                        .absolute()
                        .left_0()
                        .right_0()
                        .top(px(y - 24.))
                        .flex()
                        .justify_center()
                        .text_size(px(13.))
                        .text_color(white(0.85))
                        .child(label),
                )
            })
            .child(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .bottom(px(12.))
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(6.))
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(white(0.62))
                            .child(day.label.clone()),
                    )
                    .child(icon_glyph(day.sky.icon(false), 18., white(0.75))),
            )
    });
    div()
        .relative()
        .flex()
        .h(px(CHART_H + 50.))
        .when_some(ys.clone(), |d, ys| d.child(curve(ys)))
        .children(columns)
        .into_any_element()
}

/// Dibuja la tarjeta. `id` debe ser único dentro de la ventana.
pub fn render(weather: &Weather, id: SharedString) -> AnyElement {
    let (top, bottom) = palette(weather);
    let today = weather.days.first();
    let (temp, caption) = match weather.temp {
        Some(t) => (
            Some(t),
            weather
                .text
                .clone()
                .unwrap_or_else(|| weather.sky.name().to_string()),
        ),
        None => (
            today.and_then(|d| d.max),
            today
                .and_then(|d| d.text.clone())
                .unwrap_or_else(|| weather.sky.name().to_string()),
        ),
    };
    let starry = weather.night && matches!(weather.sky, Sky::Clear | Sky::Partly);

    div()
        .flex()
        .flex_col()
        .w_full()
        .rounded(px(12.))
        .overflow_hidden()
        .border_1()
        .border_color(white(0.06))
        .bg(linear_gradient(
            180.,
            linear_color_stop(Hsla::from(top), 0.),
            linear_color_stop(Hsla::from(bottom), 1.),
        ))
        .text_color(white(0.92))
        .child(
            div()
                .relative()
                .h(px(156.))
                .when(starry, |d| d.children(stars(&weather.location)))
                .child(
                    div()
                        .absolute()
                        .inset_0()
                        .flex()
                        .flex_col()
                        .justify_between()
                        .px(px(20.))
                        .pt(px(16.))
                        .pb(px(16.))
                        .child(
                            div()
                                .text_size(px(13.))
                                .text_color(white(0.82))
                                .child(weather.location.clone()),
                        )
                        .child(
                            div()
                                .flex()
                                .items_end()
                                .justify_between()
                                .gap(px(12.))
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .gap(px(2.))
                                        .children(temp.map(|t| {
                                            div()
                                                .text_size(px(46.))
                                                .line_height(px(52.))
                                                .child(degrees(t))
                                        }))
                                        .child(
                                            div()
                                                .flex()
                                                .items_center()
                                                .gap(px(6.))
                                                .text_size(px(13.))
                                                .text_color(white(0.8))
                                                .child(icon_glyph(
                                                    weather.sky.icon(weather.night),
                                                    14.,
                                                    white(0.8),
                                                ))
                                                .child(caption),
                                        ),
                                )
                                .children(weather.source.clone().map(|source| {
                                    div()
                                        .text_size(px(12.))
                                        .text_color(white(0.55))
                                        .child(format!("Datos de {source}"))
                                })),
                        ),
                ),
        )
        .when(!weather.days.is_empty(), |d| {
            d.child(div().h(px(1.)).bg(white(0.07)))
                .child(forecast(weather, &id))
        })
        .into_any_element()
}

/// Hueco de la tarjeta mientras el bloque llega en streaming.
pub fn placeholder() -> AnyElement {
    div()
        .flex()
        .items_center()
        .justify_center()
        .gap(px(8.))
        .w_full()
        .h(px(300.))
        .rounded(px(12.))
        .border_1()
        .border_color(theme::border())
        .bg(theme::panel())
        .text_size(px(13.))
        .text_color(theme::faint())
        .child(icon_glyph(
            "icons/weather/cloud-sun.svg",
            16.,
            theme::faint(),
        ))
        .child("Consultando el tiempo…")
        .into_any_element()
}
