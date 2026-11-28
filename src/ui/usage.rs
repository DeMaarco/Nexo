//! Uso del plan de ChatGPT: estado compartido y botón con desplegable que
//! aparece en los compositores de Chat, Código e Imágenes.

use std::time::{Duration, Instant};

use chrono::{Local, TimeZone};
use gpui::{
    App, Context, Entity, Hsla, PathBuilder, Rgba, Window, canvas, div, point, prelude::*, px,
    relative,
};

use crate::db::models::ProviderKind;
use crate::providers::codex::{self, LimitWindow, RateLimits};
use crate::ui::app_shell::{ModelSelection, icon, icon_glyph, popup_layer, theme, tooltip};

/// Tras este tiempo, abrir el desplegable vuelve a consultar el uso.
const STALE_AFTER: Duration = Duration::from_secs(60);

#[derive(Clone)]
pub enum UsageState {
    Unknown,
    Ready(RateLimits),
    Error(String),
}

/// Uso de la cuenta, compartido por todas las vistas.
pub struct AccountUsage {
    pub state: UsageState,
    pub loading: bool,
    fetched_at: Option<Instant>,
}

pub struct UsageHandle(pub Entity<AccountUsage>);

impl gpui::Global for UsageHandle {}

impl AccountUsage {
    pub fn new() -> Self {
        Self {
            state: UsageState::Unknown,
            loading: false,
            fetched_at: None,
        }
    }

    pub fn global(cx: &App) -> Entity<AccountUsage> {
        cx.global::<UsageHandle>().0.clone()
    }

    /// Vuelve a leer el uso si la cuenta de ChatGPT está conectada.
    pub fn refresh_global(cx: &mut App) {
        if !chatgpt_connected(cx) {
            return;
        }
        Self::global(cx).update(cx, |usage, cx| usage.refresh(cx));
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.loading {
            return;
        }
        self.loading = true;
        let task = crate::tokio_handle(cx).spawn(codex::rate_limits());
        cx.spawn(async move |this, cx| {
            let result = task.await.map_err(|e| e.to_string()).and_then(|r| r);
            this.update(cx, |this, cx| {
                this.loading = false;
                this.fetched_at = Some(Instant::now());
                this.state = match result {
                    Ok(limits) => UsageState::Ready(limits),
                    Err(error) => UsageState::Error(error),
                };
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn is_stale(&self) -> bool {
        self.fetched_at.is_none_or(|t| t.elapsed() > STALE_AFTER)
    }
}

fn chatgpt_connected(cx: &App) -> bool {
    ModelSelection::available(cx)
        .iter()
        .any(|k| k.provider == ProviderKind::ChatGpt)
}

/// Porcentaje que se muestra en el botón: la ventana más gastada.
fn headline(limits: &RateLimits) -> Option<f32> {
    limits
        .windows
        .iter()
        .map(|w| w.used_percent)
        .reduce(f32::max)
}

fn usage_color(percent: f32) -> Rgba {
    if percent >= 90. {
        theme::danger()
    } else if percent >= 70. {
        theme::provider(ProviderKind::Anthropic)
    } else {
        theme::accent()
    }
}

fn window_label(window: &LimitWindow) -> String {
    match window.window_mins {
        Some(300) => "Cada 5 horas".into(),
        Some(10_080) => "Semanal".into(),
        Some(43_200) => "Mensual".into(),
        Some(mins) if mins % 1_440 == 0 => format!("Cada {} días", mins / 1_440),
        Some(mins) if mins % 60 == 0 => format!("Cada {} horas", mins / 60),
        Some(mins) => format!("Cada {mins} min"),
        None => "Límite".into(),
    }
}

fn reset_label(resets_at: i64) -> Option<String> {
    let when = Local.timestamp_opt(resets_at, 0).single()?;
    let today = Local::now().date_naive();
    let time = when.format("%H:%M");
    Some(match (when.date_naive() - today).num_days() {
        0 => format!("Se reinicia hoy a las {time}"),
        1 => format!("Se reinicia mañana a las {time}"),
        _ => format!("Se reinicia el {} a las {time}", when.format("%d/%m")),
    })
}

pub fn plan_label(plan: &str) -> String {
    let mut chars = plan.chars();
    match chars.next() {
        Some(first) => format!("Plan {}{}", first.to_uppercase(), chars.as_str()),
        None => String::new(),
    }
}

/// Anillo de progreso de 16 px dibujado como polilínea.
pub fn progress_ring(ratio: f32, color: Rgba) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            let side = if bounds.size.width < bounds.size.height {
                bounds.size.width
            } else {
                bounds.size.height
            };
            let center = point(
                bounds.origin.x + bounds.size.width / 2.,
                bounds.origin.y + bounds.size.height / 2.,
            );
            let radius = side / 2. - px(1.5);
            let arc = |to: f32| {
                let steps = ((to * 48.).ceil() as usize).max(2);
                let mut builder = PathBuilder::stroke(px(2.));
                for i in 0..=steps {
                    let angle = -std::f32::consts::FRAC_PI_2
                        + to * std::f32::consts::TAU * i as f32 / steps as f32;
                    let p = point(
                        center.x + radius * angle.cos(),
                        center.y + radius * angle.sin(),
                    );
                    if i == 0 {
                        builder.move_to(p);
                    } else {
                        builder.line_to(p);
                    }
                }
                builder.build().ok()
            };
            if let Some(track) = arc(1.) {
                window.paint_path(track, Hsla::from(theme::border_strong()));
            }
            if ratio > 0.005
                && let Some(fill) = arc(ratio.min(1.))
            {
                window.paint_path(fill, Hsla::from(color));
            }
        },
    )
    .size(px(16.))
}

/// Botón de uso de un compositor (cada vista tiene el suyo).
pub struct UsageButton {
    id: &'static str,
    open: bool,
    closed_at: Option<Instant>,
}

impl UsageButton {
    pub fn new(id: &'static str, cx: &mut Context<Self>) -> Self {
        cx.observe(&AccountUsage::global(cx), |_, _, cx| cx.notify())
            .detach();
        Self {
            id,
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
            let usage = AccountUsage::global(cx);
            if usage.read(cx).is_stale() {
                usage.update(cx, |usage, cx| usage.refresh(cx));
            }
        }
        cx.notify();
    }

    pub fn render_window(window: &LimitWindow) -> impl IntoElement {
        let percent = window.used_percent.clamp(0., 100.);
        let color = usage_color(percent);
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(
                div()
                    .flex()
                    .items_baseline()
                    .child(
                        div()
                            .flex_1()
                            .text_size(px(12.))
                            .text_color(theme::muted())
                            .child(window_label(window)),
                    )
                    .child(
                        div()
                            .text_size(px(12.))
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(color)
                            .child(format!("{} %", percent.round() as u32)),
                    ),
            )
            .child(
                div()
                    .h(px(6.))
                    .rounded(px(3.))
                    .bg(theme::raised())
                    .overflow_hidden()
                    .child(div().h_full().w(relative(percent / 100.)).bg(color)),
            )
            .children(window.resets_at.and_then(reset_label).map(|text| {
                div()
                    .text_size(px(11.))
                    .text_color(theme::faint())
                    .child(text)
            }))
    }

    fn render_popup(&self, state: &UsageState, loading: bool, cx: &mut Context<Self>) -> gpui::Div {
        let body: gpui::AnyElement = match state {
            UsageState::Ready(limits) => div()
                .flex()
                .flex_col()
                .gap(px(12.))
                .children(limits.windows.iter().map(Self::render_window))
                .when(limits.windows.is_empty(), |d| {
                    d.child(
                        div()
                            .text_size(px(12.))
                            .text_color(theme::muted())
                            .child("Tu plan no informa de límites de uso"),
                    )
                })
                .when(limits.reached, |d| {
                    d.child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .text_size(px(12.))
                            .text_color(theme::danger())
                            .child(icon_glyph(icon::WARNING, 13., theme::danger()))
                            .child("Has alcanzado el límite"),
                    )
                })
                .when(
                    limits.credits.is_some() || limits.unlimited_credits || limits.reset_credits > 0,
                    |d| {
                        d.child(div().h(px(1.)).bg(theme::border())).child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(4.))
                                .text_size(px(12.))
                                .when_some(
                                    if limits.unlimited_credits {
                                        Some("Ilimitados".to_string())
                                    } else {
                                        limits
                                            .credits
                                            .map(|c| format!("{c:.2}").replace('.', ","))
                                    },
                                    |d, value| d.child(info_row("Créditos", value)),
                                )
                                .when(limits.reset_credits > 0, |d| {
                                    d.child(info_row(
                                        "Reinicios gratuitos",
                                        limits.reset_credits.to_string(),
                                    ))
                                }),
                        )
                    },
                )
                .into_any_element(),
            UsageState::Error(error) => div()
                .text_size(px(12.))
                .text_color(theme::danger())
                .child(error.clone())
                .into_any_element(),
            UsageState::Unknown => div()
                .text_size(px(12.))
                .text_color(theme::muted())
                .child("Consultando…")
                .into_any_element(),
        };
        let plan = match state {
            UsageState::Ready(limits) => limits.plan.as_deref().map(plan_label),
            _ => None,
        };
        div()
            .occlude()
            .w(px(270.))
            .p(px(12.))
            .flex()
            .flex_col()
            .gap(px(12.))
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
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex_1()
                            .text_size(px(13.))
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(theme::text())
                            .child("Uso de ChatGPT"),
                    )
                    .children(plan.map(|plan| {
                        div()
                            .px(px(6.))
                            .h(px(18.))
                            .flex()
                            .items_center()
                            .rounded(px(theme::RADIUS_SM))
                            .bg(theme::raised())
                            .text_size(px(11.))
                            .text_color(theme::muted())
                            .child(plan)
                    }))
                    .child(
                        div()
                            .id(gpui::SharedString::from(format!("{}-refresh", self.id)))
                            .flex()
                            .items_center()
                            .justify_center()
                            .size(px(20.))
                            .rounded(px(theme::RADIUS_SM))
                            .cursor_pointer()
                            .hover(|s| s.bg(theme::raised()))
                            .tooltip(tooltip("Actualizar"))
                            .child(icon_glyph(
                                if loading {
                                    icon::SPINNER
                                } else {
                                    icon::REFRESH
                                },
                                12.,
                                theme::muted(),
                            ))
                            .on_click(cx.listener(|_, _, _, cx| {
                                AccountUsage::global(cx).update(cx, |usage, cx| usage.refresh(cx));
                            })),
                    ),
            )
            .child(body)
    }
}

fn info_row(label: &str, value: String) -> impl IntoElement {
    div()
        .flex()
        .items_center()
        .child(
            div()
                .flex_1()
                .text_color(theme::muted())
                .child(label.to_string()),
        )
        .child(
            div()
                .font_family(theme::MONO)
                .text_size(px(11.))
                .text_color(theme::text())
                .child(value),
        )
}

impl Render for UsageButton {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !chatgpt_connected(cx) {
            return div();
        }
        let (state, loading) = {
            let usage = AccountUsage::global(cx).read(cx);
            (usage.state.clone(), usage.loading)
        };
        let percent = match &state {
            UsageState::Ready(limits) => headline(limits),
            _ => None,
        };
        let color = percent.map_or(theme::muted(), usage_color);
        let popup = self.open.then(|| self.render_popup(&state, loading, cx));
        let button = div()
            .relative()
            .flex_shrink_0()
            .child(
                div()
                    .id(gpui::SharedString::from(self.id))
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .h(px(28.))
                    .px(px(8.))
                    .rounded(px(theme::RADIUS))
                    .cursor_pointer()
                    .text_size(px(12.))
                    .text_color(theme::muted())
                    .when(self.open, |d| d.bg(theme::raised()))
                    .hover(|s| s.bg(theme::raised()))
                    .tooltip(tooltip("Uso de tu cuenta de ChatGPT"))
                    .child(progress_ring(percent.unwrap_or(0.) / 100., color))
                    .child(match percent {
                        Some(p) => format!("{} %", p.round() as u32),
                        None => "Uso".to_string(),
                    })
                    .on_click(cx.listener(|this, _, _, cx| this.toggle(cx))),
            )
            .children(popup.map(|popup| popup_layer(popup, true)));
        div()
            .flex()
            .flex_shrink_0()
            .items_center()
            .gap(px(2.))
            .child(div().w(px(1.)).h(px(14.)).mx(px(2.)).bg(theme::border()))
            .child(button)
    }
}
