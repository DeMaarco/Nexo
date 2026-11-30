//! Modo Gasto: tokens y coste estimado por día, proveedor, modelo y modo.
//!
//! Los datos salen de `usage_events` (una fila por respuesta de un modelo) y
//! de `generated_images`. El coste es el que informa el proveedor o una
//! estimación con el precio del modelo (manual o del catálogo de OpenRouter).

use std::collections::HashMap;

use chrono::{DateTime, Datelike, Duration, Local, NaiveDate};
use gpui::{
    AnyElement, Context, Entity, Rgba, SharedString, Window, div, prelude::*, px, relative, rgb,
};

use crate::db::Db;
use crate::db::models::{ModelPrice, ProviderKind, UsageEvent};
use crate::providers::pricing::{self, PriceSource};
use crate::ui::app_shell::{TextInput, TextSubmitted, icon, icon_button, icon_glyph, theme, tooltip};
use crate::ui::usage::{AccountUsage, UsageButton, UsageState, plan_label};

/// Orden fijo de proveedores: cada uno conserva su color aunque falten otros.
const PROVIDERS: [ProviderKind; 6] = [
    ProviderKind::OpenAi,
    ProviderKind::Anthropic,
    ProviderKind::Gemini,
    ProviderKind::OpenRouter,
    ProviderKind::ChatGpt,
    ProviderKind::GoogleAccount,
];
const CHART_HEIGHT: f32 = 200.;
const TOP_MODELS: usize = 8;

/// Paleta categórica validada para el fondo oscuro (6 colores, CVD ΔE ≥ 8,4).
fn provider_color(kind: ProviderKind) -> Rgba {
    match kind {
        ProviderKind::OpenAi => rgb(0x3987e5),
        ProviderKind::Anthropic => rgb(0xd95926),
        ProviderKind::Gemini => rgb(0x199e70),
        ProviderKind::OpenRouter => rgb(0xc98500),
        ProviderKind::ChatGpt => rgb(0xd55181),
        ProviderKind::GoogleAccount => rgb(0x0ca30c),
    }
}

/// Tipos de token: entrada sin caché, caché y salida (validada aparte).
const TOKEN_COLORS: [u32; 3] = [0x3987e5, 0x199e70, 0xd95926];

fn provider_index(kind: ProviderKind) -> usize {
    PROVIDERS.iter().position(|p| *p == kind).unwrap_or(0)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Period {
    Week,
    Month,
    Quarter,
    All,
}

impl Period {
    const ALL: [Period; 4] = [Period::Week, Period::Month, Period::Quarter, Period::All];

    fn days(self) -> Option<i64> {
        match self {
            Period::Week => Some(7),
            Period::Month => Some(30),
            Period::Quarter => Some(90),
            Period::All => None,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Period::Week => "7 días",
            Period::Month => "30 días",
            Period::Quarter => "90 días",
            Period::All => "Todo",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Metric {
    Cost,
    Tokens,
}

/// Una barra del gráfico: valores por proveedor (en el orden de `PROVIDERS`).
#[derive(Clone)]
struct Bucket {
    label: String,
    cost: [f64; 6],
    tokens: [f64; 6],
}

#[derive(Clone)]
struct Row {
    provider: Option<ProviderKind>,
    model: String,
    label: String,
    tokens: u64,
    cost: f64,
    requests: usize,
    /// Respuestas sin precio conocido y respuestas de la cuenta de ChatGPT.
    unpriced: usize,
    plan: usize,
}

#[derive(Default)]
struct Report {
    cost: f64,
    /// Peticiones sin precio conocido (fuera de la cuenta de ChatGPT).
    unpriced: usize,
    input: u64,
    cached: u64,
    output: u64,
    reasoning: u64,
    requests: usize,
    images: usize,
    chatgpt_tokens: u64,
    weekly: bool,
    buckets: Vec<Bucket>,
    models: Vec<Row>,
    modes: Vec<Row>,
}

enum CatalogStatus {
    Loading,
    Ready,
    Failed(String),
}

pub struct SpendingView {
    period: Period,
    metric: Metric,
    report: Report,
    manual: Vec<ModelPrice>,
    catalog: CatalogStatus,
    /// Modelo cuyo precio se está editando.
    editing: Option<(ProviderKind, String)>,
    price_inputs: [Entity<TextInput>; 3],
    price_error: Option<String>,
}

fn parse_time(rfc3339: &str) -> Option<DateTime<Local>> {
    DateTime::parse_from_rfc3339(rfc3339)
        .ok()
        .map(|d| d.with_timezone(&Local))
}

fn mode_label(mode: &str) -> String {
    match mode {
        "chat" => "Chat".into(),
        "code" => "Código".into(),
        "compact" => "Compactado".into(),
        "images" => "Imágenes".into(),
        other => other.into(),
    }
}

pub fn short_tokens(tokens: u64) -> String {
    let short = |value: f64, decimals: usize, unit: &str| {
        let number = format!("{value:.decimals$}");
        let number = if number.contains('.') {
            number.trim_end_matches('0').trim_end_matches('.').to_string()
        } else {
            number
        };
        format!("{} {unit}", number.replace('.', ","))
    };
    if tokens < 1_000 {
        tokens.to_string()
    } else if tokens < 999_500 {
        short(tokens as f64 / 1_000., 1, "k")
    } else {
        short(tokens as f64 / 1_000_000., 2, "M")
    }
}

pub fn money(usd: f64) -> String {
    if usd <= 0. {
        "$0".into()
    } else if usd < 0.01 {
        "<$0,01".into()
    } else if usd < 100. {
        format!("${usd:.2}").replace('.', ",")
    } else {
        format!("${usd:.0}")
    }
}

fn parse_price(text: &str) -> Option<f64> {
    let value: f64 = text.trim().replace(',', ".").parse().ok()?;
    (value >= 0.).then_some(value)
}

/// Máximo del eje redondeado (1, 2, 2,5 o 5 × 10^n) para 4 divisiones.
fn nice_top(max: f64) -> f64 {
    if max <= 0. {
        return 1.;
    }
    let raw = max / 4.;
    let magnitude = 10f64.powf(raw.log10().floor());
    let step = [1., 2., 2.5, 5., 10.]
        .into_iter()
        .map(|n| n * magnitude)
        .find(|s| *s >= raw)
        .unwrap_or(10. * magnitude);
    step * 4.
}

impl SpendingView {
    pub fn new(_window: &mut Window, cx: &mut Context<Self>) -> Self {
        let make_input = |placeholder: &'static str, cx: &mut Context<Self>| {
            let input = cx.new(|cx| TextInput::new(cx, placeholder));
            cx.subscribe(&input, |this, _, _: &TextSubmitted, cx| this.save_price(cx))
                .detach();
            input
        };
        let price_inputs = [
            make_input("Entrada", cx),
            make_input("Caché", cx),
            make_input("Salida", cx),
        ];
        cx.observe(&AccountUsage::global(cx), |_, _, cx| cx.notify())
            .detach();
        let mut view = Self {
            period: Period::Month,
            metric: Metric::Cost,
            report: Report::default(),
            manual: Vec::new(),
            catalog: CatalogStatus::Loading,
            editing: None,
            price_inputs,
            price_error: None,
        };
        view.refresh(cx);
        view.load_catalog(cx);
        view
    }

    /// Descarga los precios públicos de OpenRouter (una vez por sesión).
    fn load_catalog(&mut self, cx: &mut Context<Self>) {
        if pricing::catalog_loaded() {
            self.catalog = CatalogStatus::Ready;
            return;
        }
        self.catalog = CatalogStatus::Loading;
        let task = crate::tokio_handle(cx).spawn(pricing::refresh_catalog());
        cx.spawn(async move |this, cx| {
            let result = task.await.map_err(|e| e.to_string()).and_then(|r| r);
            this.update(cx, |this, cx| {
                this.catalog = match result {
                    Ok(_) => CatalogStatus::Ready,
                    Err(e) => CatalogStatus::Failed(e),
                };
                this.refresh(cx);
            })
            .ok();
        })
        .detach();
    }

    /// Vuelve a leer el registro y recalcula el informe.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let db = cx.global::<Db>().clone();
        self.manual = db.model_prices().unwrap_or_default();
        let today = Local::now().date_naive();
        let start = self.period.days().map(|d| today - Duration::days(d - 1));
        let since = start.and_then(|d| {
            d.and_hms_opt(0, 0, 0)
                .and_then(|t| t.and_local_timezone(Local).single())
                .map(|t| t.to_rfc3339())
        });
        let events = db.usage_events(since.as_deref()).unwrap_or_default();
        let images = db.image_counts(since.as_deref()).unwrap_or_default();
        self.report = build_report(&events, images.len(), start, today, &self.manual);
        cx.notify();
    }

    fn set_period(&mut self, period: Period, cx: &mut Context<Self>) {
        self.period = period;
        self.refresh(cx);
    }

    fn start_editing(&mut self, provider: ProviderKind, model: String, cx: &mut Context<Self>) {
        let current = pricing::price_for(provider, &model, &self.manual).map(|(p, _)| p);
        let values = current.map_or([String::new(), String::new(), String::new()], |p| {
            [p.input, p.cached, p.output].map(|v| format!("{v}").replace('.', ","))
        });
        for (input, value) in self.price_inputs.iter().zip(values) {
            input.update(cx, |input, cx| input.set_text(value, cx));
        }
        self.editing = Some((provider, model));
        self.price_error = None;
        cx.notify();
    }

    fn save_price(&mut self, cx: &mut Context<Self>) {
        let Some((provider, model)) = self.editing.clone() else {
            return;
        };
        let texts: Vec<String> = self
            .price_inputs
            .iter()
            .map(|input| input.read(cx).text())
            .collect();
        let (Some(input), Some(output)) = (parse_price(&texts[0]), parse_price(&texts[2])) else {
            self.price_error = Some("Escribe el precio de entrada y de salida, p. ej. 2,5".into());
            cx.notify();
            return;
        };
        let cached = parse_price(&texts[1]).unwrap_or(input);
        let price = ModelPrice {
            provider: provider.as_str().to_string(),
            model,
            input,
            cached,
            output,
        };
        match cx.global::<Db>().set_model_price(&price) {
            Ok(()) => {
                self.editing = None;
                self.price_error = None;
                self.refresh(cx);
            }
            Err(e) => {
                self.price_error = Some(e);
                cx.notify();
            }
        }
    }

    fn remove_price(&mut self, provider: ProviderKind, model: String, cx: &mut Context<Self>) {
        let _ = cx
            .global::<Db>()
            .delete_model_price(provider.as_str(), &model);
        self.editing = None;
        self.refresh(cx);
    }
}

fn build_report(
    events: &[UsageEvent],
    images: usize,
    start: Option<NaiveDate>,
    today: NaiveDate,
    manual: &[ModelPrice],
) -> Report {
    let first = events
        .iter()
        .filter_map(|e| parse_time(&e.created_at))
        .map(|t| t.date_naive())
        .min()
        .unwrap_or(today);
    let start = start.unwrap_or(first.min(today));
    let span = (today - start).num_days().max(0) + 1;
    // Más de 92 días: barras semanales.
    let weekly = span > 92;
    let bucket_days = if weekly { 7 } else { 1 };
    let count = ((span + bucket_days - 1) / bucket_days).max(1) as usize;
    let mut buckets: Vec<Bucket> = (0..count)
        .map(|i| {
            let date = start + Duration::days(i as i64 * bucket_days);
            Bucket {
                label: if weekly {
                    format!("Semana del {}", date.format("%d/%m"))
                } else {
                    format!("{} {}", weekday(date), date.format("%d/%m"))
                },
                cost: [0.; 6],
                tokens: [0.; 6],
            }
        })
        .collect();

    let mut report = Report {
        images,
        weekly,
        ..Default::default()
    };
    let mut models: HashMap<(String, String), Row> = HashMap::new();
    let mut modes: HashMap<String, Row> = HashMap::new();
    for event in events {
        let Some(provider) = ProviderKind::parse(&event.provider) else {
            continue;
        };
        let tokens = event.input + event.output;
        let cost = pricing::event_cost(event, manual);
        // Some(false): debería tener precio y no lo tiene (la cuenta de ChatGPT no cuenta).
        let priced = (!provider.uses_account()).then_some(cost.is_some());
        if priced == Some(false) {
            report.unpriced += 1;
        }
        let cost = cost.unwrap_or(0.);
        report.cost += cost;
        report.input += event.input;
        report.cached += event.cached;
        report.output += event.output;
        report.reasoning += event.reasoning;
        report.requests += 1;
        if provider == ProviderKind::ChatGpt {
            report.chatgpt_tokens += tokens;
        }
        if let Some(date) = parse_time(&event.created_at).map(|t| t.date_naive()) {
            let index = ((date - start).num_days() / bucket_days).clamp(0, count as i64 - 1) as usize;
            let slot = provider_index(provider);
            buckets[index].cost[slot] += cost;
            buckets[index].tokens[slot] += tokens as f64;
        }
        let model = models
            .entry((event.provider.clone(), event.model.clone()))
            .or_insert_with(|| Row {
                provider: Some(provider),
                model: event.model.clone(),
                label: event.model.clone(),
                tokens: 0,
                cost: 0.,
                requests: 0,
                unpriced: 0,
                plan: 0,
            });
        model.tokens += tokens;
        model.cost += cost;
        model.requests += 1;
        model.unpriced += usize::from(priced == Some(false));
        model.plan += usize::from(provider.uses_account());
        let mode = modes.entry(event.mode.clone()).or_insert_with(|| Row {
            provider: None,
            model: String::new(),
            label: mode_label(&event.mode),
            tokens: 0,
            cost: 0.,
            requests: 0,
            unpriced: 0,
            plan: 0,
        });
        mode.tokens += tokens;
        mode.cost += cost;
        mode.requests += 1;
        mode.unpriced += usize::from(priced == Some(false));
        mode.plan += usize::from(provider.uses_account());
    }
    report.buckets = buckets;
    report.models = models.into_values().collect();
    report.modes = modes.into_values().collect();
    report
}

fn weekday(date: NaiveDate) -> &'static str {
    ["lun", "mar", "mié", "jue", "vie", "sáb", "dom"][date.weekday().num_days_from_monday() as usize]
}

/// Tarjeta con título.
fn card(title: &str, extra: Option<AnyElement>) -> gpui::Div {
    div()
        .flex()
        .flex_col()
        .gap(px(14.))
        .p(px(16.))
        .rounded(px(10.))
        .border_1()
        .border_color(theme::border())
        .bg(theme::panel())
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(10.))
                .child(
                    div()
                        .flex_1()
                        .text_size(px(13.))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(theme::text())
                        .child(title.to_string()),
                )
                .children(extra),
        )
}

fn tile(label: &str, value: String, detail: String) -> impl IntoElement {
    div()
        .flex_1()
        .min_w(px(170.))
        .flex()
        .flex_col()
        .gap(px(4.))
        .p(px(16.))
        .rounded(px(10.))
        .border_1()
        .border_color(theme::border())
        .bg(theme::panel())
        .child(
            div()
                .text_size(px(12.))
                .text_color(theme::muted())
                .child(label.to_string()),
        )
        .child(
            div()
                .text_size(px(26.))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(theme::text())
                .child(value),
        )
        .child(
            div()
                .text_size(px(11.))
                .text_color(theme::faint())
                .child(detail),
        )
}

fn legend_item(color: Rgba, label: String) -> impl IntoElement {
    div()
        .flex()
        .items_center()
        .gap(px(6.))
        .text_size(px(12.))
        .text_color(theme::muted())
        .child(div().size(px(9.)).rounded(px(2.)).bg(color))
        .child(label)
}

impl SpendingView {
    fn value(&self, row: &Row) -> f64 {
        match self.metric {
            Metric::Cost => row.cost,
            Metric::Tokens => row.tokens as f64,
        }
    }

    /// Valor de una fila; en coste, dice por qué no hay cifra en vez de «$0».
    fn row_value(&self, row: &Row, value: f64) -> String {
        if self.metric == Metric::Cost && value <= 0. {
            if row.plan == row.requests && row.requests > 0 {
                return "en el plan".into();
            }
            if row.unpriced + row.plan == row.requests && row.unpriced > 0 {
                return "sin precio".into();
            }
        }
        self.format(value)
    }

    fn format(&self, value: f64) -> String {
        match self.metric {
            Metric::Cost => money(value),
            Metric::Tokens => short_tokens(value.round() as u64),
        }
    }

    fn segmented<T: Copy + PartialEq + 'static>(
        &self,
        id: &'static str,
        options: Vec<(T, &'static str)>,
        selected: T,
        on_pick: impl Fn(&mut Self, T, &mut Context<Self>) + Copy + 'static,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div()
            .flex()
            .p(px(2.))
            .gap(px(2.))
            .rounded(px(theme::RADIUS))
            .bg(theme::rail())
            .border_1()
            .border_color(theme::border())
            .children(options.into_iter().enumerate().map(|(i, (value, label))| {
                let active = value == selected;
                div()
                    .id(SharedString::from(format!("{id}-{i}")))
                    .px(px(10.))
                    .h(px(24.))
                    .flex()
                    .items_center()
                    .rounded(px(theme::RADIUS_SM))
                    .cursor_pointer()
                    .text_size(px(12.))
                    .text_color(if active { theme::text() } else { theme::muted() })
                    .when(active, |d| d.bg(theme::raised()))
                    .hover(|s| s.text_color(theme::text()))
                    .child(label)
                    .on_click(cx.listener(move |this, _, _, cx| on_pick(this, value, cx)))
            }))
    }

    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(12.))
            .child(
                div()
                    .flex_1()
                    .min_w(px(220.))
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(
                        div()
                            .text_size(px(20.))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(theme::text())
                            .child("Gasto"),
                    )
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(theme::faint())
                            .child("Tokens de cada respuesta y coste estimado en dólares"),
                    ),
            )
            .child(self.segmented(
                "period",
                Period::ALL.iter().map(|p| (*p, p.label())).collect(),
                self.period,
                |this, period, cx| this.set_period(period, cx),
                cx,
            ))
            .child(self.segmented(
                "metric",
                vec![(Metric::Cost, "Coste"), (Metric::Tokens, "Tokens")],
                self.metric,
                |this, metric, cx| {
                    this.metric = metric;
                    cx.notify();
                },
                cx,
            ))
            .child(
                icon_button(
                    "spending-refresh",
                    icon::REFRESH,
                    cx.listener(|this, _, _, cx| this.refresh(cx)),
                )
                .tooltip(tooltip("Actualizar")),
            )
    }

    fn render_tiles(&self) -> impl IntoElement {
        let r = &self.report;
        let cost_detail = if r.unpriced > 0 {
            format!(
                "{} {} sin precio conocido",
                r.unpriced,
                if r.unpriced == 1 { "petición" } else { "peticiones" }
            )
        } else if r.chatgpt_tokens > 0 {
            "La cuenta de ChatGPT va aparte, en su plan".to_string()
        } else {
            "Estimado con el precio de cada modelo".to_string()
        };
        div()
            .flex()
            .flex_wrap()
            .gap(px(12.))
            .child(tile("Coste estimado", money(r.cost), cost_detail))
            .child(tile(
                "Tokens",
                short_tokens(r.input + r.output),
                format!(
                    "{} de entrada · {} de salida",
                    short_tokens(r.input),
                    short_tokens(r.output)
                ),
            ))
            .child(tile(
                "Respuestas",
                r.requests.to_string(),
                format!("en {}", self.period.label().to_lowercase()),
            ))
            .child(tile(
                "Imágenes",
                r.images.to_string(),
                "Generadas en Chat, Código e Imágenes".to_string(),
            ))
    }

    fn render_chart(&self) -> impl IntoElement {
        let buckets = &self.report.buckets;
        let pick = |b: &Bucket| match self.metric {
            Metric::Cost => b.cost,
            Metric::Tokens => b.tokens,
        };
        let max = buckets
            .iter()
            .map(|b| pick(b).iter().sum::<f64>())
            .fold(0., f64::max);
        let top = nice_top(max);
        let present: Vec<ProviderKind> = PROVIDERS
            .iter()
            .copied()
            .filter(|p| buckets.iter().any(|b| pick(b)[provider_index(*p)] > 0.))
            .collect();
        let legend = div()
            .flex()
            .flex_wrap()
            .gap(px(14.))
            .children(present.iter().map(|p| legend_item(provider_color(*p), p.label().to_string())));
        let gap = if buckets.len() > 45 { 1. } else { 3. };
        let columns = buckets.iter().enumerate().map(|(i, bucket)| {
            let values = pick(bucket);
            let total: f64 = values.iter().sum();
            let mut lines = vec![bucket.label.clone()];
            for p in PROVIDERS {
                let v = values[provider_index(p)];
                if v > 0. {
                    lines.push(format!("{} · {}", p.label(), self.format(v)));
                }
            }
            if total <= 0. {
                lines.push("Sin uso".into());
            } else if present.len() > 1 {
                lines.push(format!("Total · {}", self.format(total)));
            }
            // Segmentos de abajo arriba con 2 px de separación.
            let segments: Vec<(f32, Rgba)> = PROVIDERS
                .iter()
                .filter(|p| values[provider_index(**p)] > 0.)
                .map(|p| {
                    let h = (values[provider_index(*p)] / top) as f32 * CHART_HEIGHT;
                    (h.max(1.5), provider_color(*p))
                })
                .collect();
            div()
                .id(SharedString::from(format!("day-{i}")))
                .flex_1()
                .h_full()
                .flex()
                .flex_col()
                .justify_end()
                .rounded(px(3.))
                .hover(|s| s.bg(theme::tint(theme::raised(), 0.5)))
                .tooltip(tooltip(lines.join("\n")))
                .child(
                    div()
                        .flex()
                        .flex_col_reverse()
                        .gap(px(2.))
                        .rounded_t(px(4.))
                        .overflow_hidden()
                        .children(
                            segments
                                .into_iter()
                                .map(|(h, color)| div().w_full().h(px(h)).bg(color)),
                        ),
                )
        });
        let grid = (0..=4).map(|i| {
            div()
                .absolute()
                .left_0()
                .right_0()
                .top(relative(1. - i as f32 / 4.))
                .h(px(1.))
                .bg(theme::tint(theme::border(), 0.6))
        });
        let axis = (0..=4).rev().map(|i| {
            div()
                .text_size(px(10.))
                .text_color(theme::faint())
                .child(self.format(top * i as f64 / 4.))
        });
        let labels = {
            let n = buckets.len();
            let pick_label = |i: usize| {
                buckets
                    .get(i)
                    .map(|b| b.label.rsplit(' ').next().unwrap_or("").to_string())
                    .unwrap_or_default()
            };
            let mut items = vec![pick_label(0)];
            if n > 2 {
                items.push(pick_label(n / 2));
            }
            if n > 1 {
                items.push(pick_label(n - 1));
            }
            div()
                .flex()
                .justify_between()
                .pl(px(62.))
                .text_size(px(10.))
                .text_color(theme::faint())
                .children(items.into_iter().map(|t| div().child(t)))
        };
        card(
            if self.report.weekly { "Por semana" } else { "Por día" },
            Some(legend.into_any_element()),
        )
        .child(
            div()
                .flex()
                .gap(px(8.))
                .child(
                    div()
                        .w(px(54.))
                        .h(px(CHART_HEIGHT))
                        .flex()
                        .flex_col()
                        .justify_between()
                        .items_end()
                        .children(axis),
                )
                .child(
                    div()
                        .relative()
                        .flex_1()
                        .h(px(CHART_HEIGHT))
                        .children(grid)
                        .child(
                            div()
                                .absolute()
                                .top_0()
                                .bottom_0()
                                .left_0()
                                .right_0()
                                .flex()
                                .items_end()
                                .gap(px(gap))
                                .children(columns),
                        ),
                ),
        )
        .child(labels)
    }

    /// Filas con barra horizontal proporcional al mayor valor.
    fn bar_rows(&self, rows: &[Row], fallback: Rgba) -> Vec<AnyElement> {
        let max = rows.iter().map(|r| self.value(r)).fold(0., f64::max).max(f64::MIN_POSITIVE);
        rows.iter()
            .map(|row| {
                let value = self.value(row);
                let color = row.provider.map_or(fallback, provider_color);
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .h(px(26.))
                    .child(div().flex_shrink_0().size(px(8.)).rounded(px(2.)).bg(color))
                    .child(
                        div()
                            .w(px(190.))
                            .flex_shrink_0()
                            .truncate()
                            .text_size(px(12.))
                            .text_color(theme::text())
                            .child(row.label.clone()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(40.))
                            .h(px(8.))
                            .rounded(px(4.))
                            .bg(theme::raised())
                            .child(
                                div()
                                    .h_full()
                                    .w(relative((value / max) as f32))
                                    .rounded(px(4.))
                                    .bg(color),
                            ),
                    )
                    .child(
                        div()
                            .w(px(74.))
                            .flex_shrink_0()
                            .flex()
                            .justify_end()
                            .font_family(theme::MONO)
                            .text_size(px(11.))
                            .text_color(theme::muted())
                            .child(self.row_value(row, value)),
                    )
                    .into_any_element()
            })
            .collect()
    }

    fn render_breakdowns(&self) -> impl IntoElement {
        let mut models = self.report.models.clone();
        models.sort_by(|a, b| self.value(b).total_cmp(&self.value(a)));
        if models.len() > TOP_MODELS {
            let rest: Vec<Row> = models.split_off(TOP_MODELS - 1);
            models.push(Row {
                provider: None,
                model: String::new(),
                label: format!("Otros ({})", rest.len()),
                tokens: rest.iter().map(|r| r.tokens).sum(),
                cost: rest.iter().map(|r| r.cost).sum(),
                requests: rest.iter().map(|r| r.requests).sum(),
                unpriced: rest.iter().map(|r| r.unpriced).sum(),
                plan: rest.iter().map(|r| r.plan).sum(),
            });
        }
        let mut modes = self.report.modes.clone();
        modes.sort_by(|a, b| self.value(b).total_cmp(&self.value(a)));
        div()
            .flex()
            .flex_wrap()
            .gap(px(12.))
            .child(
                card("Por modelo", None)
                    .flex_1()
                    .min_w(px(360.))
                    .children(self.bar_rows(&models, theme::muted())),
            )
            .child(
                card("Por modo", None)
                    .flex_1()
                    .min_w(px(300.))
                    .children(self.bar_rows(&modes, theme::accent())),
            )
    }

    fn render_tokens(&self) -> impl IntoElement {
        let r = &self.report;
        let total = (r.input + r.output).max(1) as f32;
        let parts = [
            ("Entrada", r.input.saturating_sub(r.cached)),
            ("Entrada en caché", r.cached),
            ("Salida", r.output),
        ];
        card("Tipos de token", None)
            .child(
                div()
                    .flex()
                    .gap(px(2.))
                    .h(px(10.))
                    .rounded(px(5.))
                    .overflow_hidden()
                    .bg(theme::raised())
                    .children(parts.iter().enumerate().filter(|(_, (_, v))| *v > 0).map(
                        |(i, (_, v))| {
                            div()
                                .h_full()
                                .w(relative(*v as f32 / total))
                                .bg(rgb(TOKEN_COLORS[i]))
                        },
                    )),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(18.))
                    .children(parts.iter().enumerate().map(|(i, (label, v))| {
                        legend_item(rgb(TOKEN_COLORS[i]), format!("{label} · {}", short_tokens(*v)))
                    }))
                    .when(r.reasoning > 0, |d| {
                        d.child(
                            div()
                                .text_size(px(12.))
                                .text_color(theme::faint())
                                .child(format!(
                                    "De la salida, {} de razonamiento",
                                    short_tokens(r.reasoning)
                                )),
                        )
                    }),
            )
    }

    fn render_chatgpt(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let state = AccountUsage::global(cx).read(cx).state.clone();
        let UsageState::Ready(limits) = state else {
            return (self.report.chatgpt_tokens > 0).then(|| {
                card("Cuenta de ChatGPT", None)
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(theme::muted())
                            .child(format!(
                                "{} tokens en el periodo. No tienen coste por token: entran en tu plan.",
                                short_tokens(self.report.chatgpt_tokens)
                            )),
                    )
                    .into_any_element()
            });
        };
        let plan = limits.plan.as_deref().map(plan_label);
        Some(
            card(
                "Cuenta de ChatGPT",
                plan.map(|p| {
                    div()
                        .px(px(6.))
                        .h(px(18.))
                        .flex()
                        .items_center()
                        .rounded(px(theme::RADIUS_SM))
                        .bg(theme::raised())
                        .text_size(px(11.))
                        .text_color(theme::muted())
                        .child(p)
                        .into_any_element()
                }),
            )
            .children(limits.windows.iter().map(UsageButton::render_window))
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(theme::faint())
                    .child(format!(
                        "{} tokens en el periodo. Con la cuenta no hay coste por token: el uso cuenta contra tu plan.",
                        short_tokens(self.report.chatgpt_tokens)
                    )),
            )
            .into_any_element(),
        )
    }

    fn render_prices(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut used: Vec<(ProviderKind, String)> = self
            .report
            .models
            .iter()
            .filter_map(|r| r.provider.map(|p| (p, r.model.clone())))
            .filter(|(p, _)| !p.uses_account())
            .collect();
        for price in &self.manual {
            if let Some(p) = ProviderKind::parse(&price.provider)
                && !used.iter().any(|(q, m)| *q == p && *m == price.model)
            {
                used.push((p, price.model.clone()));
            }
        }
        used.sort_by(|a, b| a.1.cmp(&b.1));
        let status = match &self.catalog {
            CatalogStatus::Loading => "Cargando precios de OpenRouter…".to_string(),
            CatalogStatus::Ready => "Precios públicos de OpenRouter; puedes fijar los tuyos".to_string(),
            CatalogStatus::Failed(e) => format!("No se pudieron cargar los precios de OpenRouter: {e}"),
        };
        let header = || {
            div()
                .flex()
                .items_center()
                .gap(px(10.))
                .h(px(22.))
                .text_size(px(11.))
                .text_color(theme::faint())
                .child(div().flex_1().min_w_0().child("Modelo"))
                .child(div().w(px(70.)).flex().justify_end().child("Entrada"))
                .child(div().w(px(70.)).flex().justify_end().child("Caché"))
                .child(div().w(px(70.)).flex().justify_end().child("Salida"))
                .child(div().w(px(84.)).child("Fuente"))
                .child(div().w(px(56.)))
        };
        let rows: Vec<AnyElement> = used
            .into_iter()
            .enumerate()
            .map(|(i, (provider, model))| {
                let editing = self
                    .editing
                    .as_ref()
                    .is_some_and(|(p, m)| *p == provider && *m == model);
                let price = pricing::price_for(provider, &model, &self.manual);
                let name = div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(div().flex_shrink_0().size(px(8.)).rounded(px(2.)).bg(provider_color(provider)))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(px(12.))
                            .text_color(theme::text())
                            .child(model.clone()),
                    );
                if editing {
                    let model_save = model.clone();
                    let has_manual = matches!(price, Some((_, PriceSource::Manual)));
                    return div()
                        .flex()
                        .items_center()
                        .gap(px(10.))
                        .h(px(34.))
                        .child(name)
                        .children(self.price_inputs.iter().map(|input| {
                            div().w(px(70.)).text_size(px(12.)).child(input.clone())
                        }))
                        .child(div().w(px(84.)).text_size(px(11.)).text_color(theme::faint()).child("$ / 1 M"))
                        .child(
                            div()
                                .w(px(56.))
                                .flex()
                                .justify_end()
                                .gap(px(2.))
                                .child(
                                    icon_button(
                                        SharedString::from(format!("price-save-{i}")),
                                        icon::CHECK,
                                        cx.listener(|this, _, _, cx| this.save_price(cx)),
                                    )
                                    .tooltip(tooltip("Guardar")),
                                )
                                .child(if has_manual {
                                    icon_button(
                                        SharedString::from(format!("price-remove-{i}")),
                                        icon::TRASH,
                                        cx.listener(move |this, _, _, cx| {
                                            this.remove_price(provider, model_save.clone(), cx)
                                        }),
                                    )
                                    .tooltip(tooltip("Volver al precio de OpenRouter"))
                                    .into_any_element()
                                } else {
                                    icon_button(
                                        SharedString::from(format!("price-cancel-{i}")),
                                        icon::CLOSE,
                                        cx.listener(|this, _, _, cx| {
                                            this.editing = None;
                                            cx.notify();
                                        }),
                                    )
                                    .tooltip(tooltip("Cancelar"))
                                    .into_any_element()
                                }),
                        )
                        .into_any_element();
                }
                let cell = |value: Option<f64>| {
                    div()
                        .w(px(70.))
                        .flex()
                        .justify_end()
                        .font_family(theme::MONO)
                        .text_size(px(11.))
                        .text_color(if value.is_some() { theme::muted() } else { theme::faint() })
                        .child(value.map_or("—".to_string(), |v| format!("{v:.2}").replace('.', ",")))
                };
                let model_edit = model.clone();
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .h(px(30.))
                    .child(name)
                    .child(cell(price.map(|(p, _)| p.input)))
                    .child(cell(price.map(|(p, _)| p.cached)))
                    .child(cell(price.map(|(p, _)| p.output)))
                    .child(
                        div()
                            .w(px(84.))
                            .text_size(px(11.))
                            .text_color(if price.is_some() { theme::muted() } else { theme::danger() })
                            .child(price.map_or("Sin precio", |(_, source)| source.label())),
                    )
                    .child(
                        div().w(px(56.)).flex().justify_end().child(
                            icon_button(
                                SharedString::from(format!("price-edit-{i}")),
                                icon::RENAME,
                                cx.listener(move |this, _, _, cx| {
                                    this.start_editing(provider, model_edit.clone(), cx)
                                }),
                            )
                            .tooltip(tooltip("Fijar precio")),
                        ),
                    )
                    .into_any_element()
            })
            .collect();
        let empty = rows.is_empty();
        card(
            "Precios por millón de tokens",
            Some(
                div()
                    .text_size(px(11.))
                    .text_color(theme::faint())
                    .child(status)
                    .into_any_element(),
            ),
        )
        .when(empty, |d| {
            d.child(
                div()
                    .text_size(px(12.))
                    .text_color(theme::muted())
                    .child("Aquí aparecerán los modelos de API que uses."),
            )
        })
        .when(!empty, |d| d.child(header()).children(rows))
        .children(self.price_error.clone().map(|e| {
            div()
                .text_size(px(12.))
                .text_color(theme::danger())
                .child(e)
        }))
    }
}

impl Render for SpendingView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let empty = self.report.requests == 0 && self.report.images == 0;
        let column = div()
            .w_full()
            .max_w(px(1080.))
            .px(px(24.))
            .py(px(24.))
            .flex()
            .flex_col()
            .gap(px(14.))
            .child(self.render_header(cx))
            .when(empty, |d| {
                d.child(
                    div()
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap(px(8.))
                        .py(px(48.))
                        .child(icon_glyph(icon::CHART, 22., theme::faint()))
                        .child(
                            div()
                                .text_size(px(13.))
                                .text_color(theme::muted())
                                .child("Aún no hay gasto en este periodo"),
                        )
                        .child(
                            div()
                                .text_size(px(12.))
                                .text_color(theme::faint())
                                .child("Nexo registra los tokens de cada respuesta desde que existe este panel"),
                        ),
                )
            })
            .when(!empty, |d| {
                d.child(self.render_tiles())
                    .child(self.render_chart())
                    .child(self.render_breakdowns())
                    .child(self.render_tokens())
            })
            .children(self.render_chatgpt(cx))
            .child(self.render_prices(cx));
        div()
            .id("spending-scroll")
            .size_full()
            .overflow_y_scroll()
            .child(div().w_full().flex().justify_center().child(column))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(day: NaiveDate, provider: &str, model: &str, input: u64, output: u64) -> UsageEvent {
        UsageEvent {
            created_at: day
                .and_hms_opt(12, 0, 0)
                .unwrap()
                .and_local_timezone(Local)
                .single()
                .unwrap()
                .to_rfc3339(),
            provider: provider.into(),
            model: model.into(),
            mode: "code".into(),
            input,
            cached: 0,
            output,
            reasoning: 0,
            cost_usd: None,
        }
    }

    #[test]
    fn report_groups_by_day_model_and_prices() {
        let today = Local::now().date_naive();
        let manual = vec![ModelPrice {
            provider: "openai".into(),
            model: "gpt-x".into(),
            input: 1.,
            cached: 1.,
            output: 2.,
        }];
        let events = vec![
            event(today, "openai", "gpt-x", 1_000_000, 500_000),
            event(today - Duration::days(1), "chatgpt", "gpt-5.6-terra", 10_000, 2_000),
            event(today - Duration::days(1), "anthropic", "sin-precio", 100, 100),
        ];
        let start = today - Duration::days(6);
        let report = build_report(&events, 2, Some(start), today, &manual);
        assert_eq!(report.buckets.len(), 7);
        assert!((report.cost - 2.0).abs() < 1e-9);
        assert_eq!(report.unpriced, 1);
        assert_eq!(report.chatgpt_tokens, 12_000);
        assert_eq!(report.buckets[6].tokens[provider_index(ProviderKind::OpenAi)], 1_500_000.);
        assert_eq!(report.models.len(), 3);
        assert_eq!(report.images, 2);
    }

    #[test]
    fn axis_and_money_formats() {
        assert_eq!(nice_top(7.3), 8.);
        assert_eq!(nice_top(0.), 1.);
        assert_eq!(money(0.004), "<$0,01");
        assert_eq!(money(1.234), "$1,23");
        assert_eq!(short_tokens(1_500_000), "1,5 M");
    }
}
