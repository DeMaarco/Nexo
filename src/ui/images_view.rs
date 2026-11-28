//! Modo Imágenes: galería local (SQLite) con el compositor fijo abajo y una
//! barra lateral de opciones que cambia según lo que admite el modelo elegido.
//! Las imágenes se guardan en `Documentos/Nexo/imagenes/`.

use std::path::PathBuf;
use std::time::Duration;

use gpui::{
    Animation, AnimationExt, App, ClickEvent, Context, Entity, ObjectFit, Rgba, SharedString,
    Window, div, img, prelude::*, px, relative,
};

use crate::AppPaths;
use crate::db::Db;
use crate::db::models::{GeneratedImage, ProviderKind};
use crate::providers::image_options::{
    COUNT, ImageOption, ImageOptionValues, OptionGroup, OptionLayout, STYLE, image_option_groups,
    resolve_values, style_suffix,
};
use crate::providers::{ImageRequest, ImageSize, create_provider};
use crate::tools::chat_artifacts::save_generated_image;
use crate::ui::app_shell::{
    ModelSelection, ModelUse, TextInput, TextSubmitted, icon, icon_button, icon_glyph,
    panel_header, provider_dot, theme, tooltip,
};
use crate::ui::code_widgets::{enter, spinner};
use crate::ui::usage::{AccountUsage, UsageButton};

const OPTIONS_KEY: &str = "images.options";
const SIDEBAR_KEY: &str = "images.sidebar";
const CARD: f32 = 220.;

pub struct ImagesView {
    selection: Entity<ModelSelection>,
    prompt_input: Entity<TextInput>,
    /// Valores elegidos (se conservan entre modelos cuando siguen siendo válidos).
    chosen: ImageOptionValues,
    /// Proveedor y modelo efectivos, y sus grupos de opciones.
    target: Option<(ProviderKind, String)>,
    groups: Vec<OptionGroup>,
    sidebar_open: bool,
    /// Imágenes en curso (0 = inactivo) y etiqueta de su formato.
    generating: usize,
    generating_label: String,
    batch: u64,
    status: Option<(bool, String)>,
    gallery: Vec<GeneratedImage>,
    /// Uso de la cuenta de ChatGPT.
    usage: Entity<UsageButton>,
}

impl ImagesView {
    pub fn new(_window: &mut Window, cx: &mut Context<Self>) -> Self {
        let selection = cx.new(|cx| ModelSelection::new("images", ModelUse::Image, true, cx));
        cx.observe(&selection, |this, _, cx| {
            this.update_target(cx);
            cx.notify();
        })
        .detach();
        let prompt_input = cx.new(|cx| TextInput::new(cx, "Describe una imagen").chromeless());
        cx.observe(&prompt_input, |_, _, cx| cx.notify()).detach();
        cx.subscribe(&prompt_input, |this, _, _: &TextSubmitted, cx| {
            this.generate(cx)
        })
        .detach();
        let db = cx.global::<Db>();
        let chosen = db
            .setting(OPTIONS_KEY)
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default();
        let sidebar_open = db.setting(SIDEBAR_KEY).as_deref() != Some("closed");
        let mut view = Self {
            selection,
            prompt_input,
            chosen,
            target: None,
            groups: Vec::new(),
            sidebar_open,
            generating: 0,
            generating_label: String::new(),
            batch: 0,
            status: None,
            gallery: Vec::new(),
            usage: cx.new(|cx| UsageButton::new("usage-images", cx)),
        };
        view.refresh(cx);
        view
    }

    /// Revalida el modelo elegido y recarga la galería.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        self.selection
            .update(cx, |selection, cx| selection.refresh(cx));
        self.update_target(cx);
        self.gallery = cx.global::<Db>().generated_images().unwrap_or_default();
        cx.notify();
    }

    /// Recalcula las opciones cuando cambia el proveedor o el modelo.
    fn update_target(&mut self, cx: &mut Context<Self>) {
        let target = self
            .selection
            .read(cx)
            .resolve(cx)
            .ok()
            .filter(|(_, _, model)| !model.is_empty())
            .map(|(kind, _, model)| (kind, model));
        if target != self.target || self.groups.is_empty() {
            self.groups = image_option_groups(
                target.as_ref().map(|(k, _)| *k),
                target.as_ref().map_or("", |(_, m)| m.as_str()),
            );
            self.target = target;
        }
    }

    fn values(&self) -> ImageOptionValues {
        resolve_values(&self.groups, &self.chosen)
    }

    fn set_option(&mut self, key: &str, value: String, cx: &mut Context<Self>) {
        self.chosen.insert(key.to_string(), value);
        self.save_options(cx);
        cx.notify();
    }

    fn reset_options(&mut self, cx: &mut Context<Self>) {
        for option in self.groups.iter().flat_map(|g| &g.options) {
            self.chosen.remove(option.key);
        }
        self.save_options(cx);
        cx.notify();
    }

    fn save_options(&self, cx: &mut Context<Self>) {
        if let Ok(json) = serde_json::to_string(&self.chosen) {
            let _ = cx.global::<Db>().set_setting(OPTIONS_KEY, &json);
        }
    }

    fn toggle_sidebar(&mut self, cx: &mut Context<Self>) {
        self.sidebar_open = !self.sidebar_open;
        let _ = cx.global::<Db>().set_setting(
            SIDEBAR_KEY,
            if self.sidebar_open { "open" } else { "closed" },
        );
        cx.notify();
    }

    fn generate(&mut self, cx: &mut Context<Self>) {
        if self.generating > 0 {
            return;
        }
        let prompt = self.prompt_input.read(cx).text().trim().to_string();
        if prompt.is_empty() {
            self.status = Some((false, "Escribe un prompt".into()));
            cx.notify();
            return;
        }
        let (kind, api_key, model) = match self.selection.read(cx).resolve(cx) {
            Ok(v) => v,
            Err(e) => {
                self.status = Some((false, e));
                cx.notify();
                return;
            }
        };
        if model.is_empty() {
            self.status = Some((false, "Elige un modelo de imágenes".into()));
            cx.notify();
            return;
        }

        let mut options = self.values();
        let count: usize = options
            .remove(COUNT)
            .and_then(|c| c.parse().ok())
            .unwrap_or(1)
            .clamp(1, 4);
        let style = options.remove(STYLE).unwrap_or_default();
        let full_prompt = match style_suffix(&style) {
            Some(suffix) => format!("{prompt}\n\n{suffix}"),
            None => prompt.clone(),
        };
        self.generating_label = format_label(&options);

        let db = cx.global::<Db>().clone();
        let images_dir = cx.global::<AppPaths>().images.clone();
        let provider = std::sync::Arc::new(create_provider(kind, &api_key));
        let request = ImageRequest {
            model: model.clone(),
            prompt: full_prompt,
            size: ImageSize::Square,
            options,
        };
        let task = crate::tokio_handle(cx).spawn(async move {
            let jobs = (0..count).map(|_| {
                let provider = provider.clone();
                let request = request.clone();
                async move { provider.generate_image(request).await }
            });
            futures::future::join_all(jobs)
                .await
                .into_iter()
                .map(|output| {
                    save_generated_image(&db, &images_dir, &prompt, kind, &model, &output?)
                })
                .collect::<Vec<_>>()
        });

        self.generating = count;
        self.batch += 1;
        self.status = None;
        cx.spawn(async move |this, cx| {
            let results = task.await.unwrap_or_else(|e| vec![Err(e.to_string())]);
            this.update(cx, |this, cx| {
                this.generating = 0;
                let saved = results.iter().filter(|r| r.is_ok()).count();
                let first_error = results.into_iter().find_map(Result::err);
                this.status = Some(match (saved, first_error) {
                    (0, Some(e)) => (false, e),
                    (n, Some(e)) => (false, format!("{n} guardadas; error en el resto: {e}")),
                    (1, None) => (true, "Imagen guardada".into()),
                    (n, None) => (true, format!("{n} imágenes guardadas")),
                });
                this.gallery = cx.global::<Db>().generated_images().unwrap_or_default();
                if kind == ProviderKind::ChatGpt {
                    AccountUsage::refresh_global(cx);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    // ------------------------------------------------------------- galería

    fn render_card(image: &GeneratedImage) -> impl IntoElement {
        let dimensions = match (image.width, image.height) {
            (Some(w), Some(h)) => format!("{w}×{h}"),
            _ => String::new(),
        };
        let provider = ProviderKind::parse(&image.provider);
        let group = SharedString::from(format!("card-{}", image.id));
        enter(
            div()
                .id(SharedString::from(format!("gallery-{}", image.id)))
                .group(group.clone())
                .w(px(CARD))
                .flex()
                .flex_col()
                .rounded(px(theme::RADIUS_LG))
                .border_1()
                .border_color(theme::border())
                .bg(theme::panel())
                .overflow_hidden()
                .hover(|s| s.border_color(theme::border_strong()))
                .child(
                    div()
                        .relative()
                        .w_full()
                        .h(px(CARD))
                        .bg(theme::rail())
                        .border_b_1()
                        .border_color(theme::border())
                        .child(
                            img(PathBuf::from(&image.file_path))
                                .size_full()
                                .object_fit(ObjectFit::Cover),
                        )
                        .child(
                            div()
                                .absolute()
                                .left_0()
                                .right_0()
                                .bottom_0()
                                .px(px(10.))
                                .py(px(8.))
                                .bg(theme::tint(theme::rail(), 0.86))
                                .text_size(px(12.))
                                .line_height(px(17.))
                                .text_color(theme::text())
                                .line_clamp(4)
                                .opacity(0.)
                                .group_hover(group, |s| s.opacity(1.))
                                .child(image.prompt.clone()),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .h(px(30.))
                        .px(px(8.))
                        .text_size(px(12.))
                        .text_color(theme::muted())
                        .children(provider.map(|p| provider_dot(p, 7.)))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .child(image.model.clone()),
                        )
                        .child(
                            div()
                                .font_family(theme::MONO)
                                .text_size(px(11.))
                                .text_color(theme::faint())
                                .child(dimensions),
                        ),
                ),
            SharedString::from(format!("gallery-in-{}", image.id)),
            8.,
        )
    }

    /// Tarjeta provisional mientras se genera: brillo que recorre la tarjeta.
    fn render_placeholder(&self, index: usize, color: Rgba) -> impl IntoElement {
        let id = format!("{}-{index}", self.batch);
        div()
            .w(px(CARD))
            .flex()
            .flex_col()
            .rounded(px(theme::RADIUS_LG))
            .border_1()
            .border_color(theme::tint(color, 0.45))
            .bg(theme::panel())
            .overflow_hidden()
            .child(
                div()
                    .relative()
                    .w_full()
                    .h(px(CARD))
                    .bg(theme::rail())
                    .overflow_hidden()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(10.))
                    .child(
                        div()
                            .absolute()
                            .top_0()
                            .bottom_0()
                            .w(relative(0.45))
                            .bg(theme::tint(color, 0.09))
                            .with_animation(
                                SharedString::from(format!("shimmer-{id}")),
                                Animation::new(Duration::from_millis(1500)).repeat(),
                                |band, delta| band.left(relative(-0.45 + delta * 1.45)),
                            ),
                    )
                    .child(spinner(
                        SharedString::from(format!("ph-spin-{id}")),
                        22.,
                        color,
                    ))
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(theme::muted())
                            .child("Generando…"),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .h(px(30.))
                    .px(px(8.))
                    .font_family(theme::MONO)
                    .text_size(px(11.))
                    .text_color(theme::faint())
                    .child(self.generating_label.clone()),
            )
    }

    // ------------------------------------------------------------- compositor

    fn render_composer(&self, color: Rgba, cx: &mut Context<Self>) -> impl IntoElement {
        let has_providers = !ModelUse::Image.providers(cx).is_empty();
        let busy = self.generating > 0;
        let ready = !busy && !self.prompt_input.read(cx).text().trim().is_empty();
        let count = self
            .values()
            .get(COUNT)
            .and_then(|c| c.parse::<usize>().ok())
            .unwrap_or(1);

        let status = self.status.clone().map(|(ok, message)| {
            let tone = if ok {
                theme::success()
            } else {
                theme::danger()
            };
            enter(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .px(px(4.))
                    .text_size(px(12.))
                    .text_color(tone)
                    .child(icon_glyph(
                        if ok { icon::CHECK } else { icon::WARNING },
                        13.,
                        tone,
                    ))
                    .child(div().flex_1().min_w_0().truncate().child(message)),
                SharedString::from(format!("img-status-{}", self.batch)),
                4.,
            )
        });

        let generate = div()
            .id("generate-image")
            .flex()
            .flex_shrink_0()
            .items_center()
            .gap(px(6.))
            .h(px(30.))
            .px(px(12.))
            .rounded(px(theme::RADIUS))
            .text_size(px(12.))
            .font_weight(gpui::FontWeight::SEMIBOLD)
            .map(|d| {
                if ready {
                    d.bg(color)
                        .text_color(theme::on_accent())
                        .cursor_pointer()
                        .hover(|s| s.opacity(0.88))
                        .active(|s| s.opacity(0.75))
                } else {
                    d.bg(theme::raised()).text_color(theme::muted())
                }
            })
            .map(|d| {
                if busy {
                    d.child(spinner("generate-spin", 13., theme::muted()))
                        .child("Generando")
                } else {
                    d.child(icon_glyph(
                        icon::SPARKLE,
                        13.,
                        if ready {
                            theme::on_accent()
                        } else {
                            theme::muted()
                        },
                    ))
                    .child(if count > 1 {
                        format!("Generar ×{count}")
                    } else {
                        "Generar".to_string()
                    })
                }
            })
            .on_click(cx.listener(|this, _, _, cx| this.generate(cx)));

        div()
            .flex_shrink_0()
            .flex()
            .justify_center()
            .px(px(20.))
            .pt(px(8.))
            .pb(px(16.))
            .border_t_1()
            .border_color(theme::border())
            .bg(theme::bg())
            .child(
                div()
                    .w_full()
                    .max_w(px(820.))
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .children(status)
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .flex_col()
                            .rounded(px(10.))
                            .border_1()
                            .border_color(if busy {
                                theme::tint(color, 0.5)
                            } else {
                                theme::border()
                            })
                            .bg(theme::panel())
                            .shadow_md()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(10.))
                                    .px(px(14.))
                                    .pt(px(12.))
                                    .pb(px(8.))
                                    .child(icon_glyph(icon::SPARKLE, 16., theme::faint()))
                                    .child(
                                        div()
                                            .flex()
                                            .flex_1()
                                            .min_w_0()
                                            .child(self.prompt_input.clone()),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .h(px(42.))
                                    .px(px(8.))
                                    .child(
                                        icon_button(
                                            "toggle-image-options",
                                            icon::SETTINGS,
                                            cx.listener(|this, _, _, cx| this.toggle_sidebar(cx)),
                                        )
                                        .when(self.sidebar_open, |d| d.bg(theme::raised()))
                                        .tooltip(tooltip(
                                            if self.sidebar_open {
                                                "Ocultar opciones"
                                            } else {
                                                "Mostrar opciones"
                                            },
                                        )),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .font_family(theme::MONO)
                                            .text_size(px(11.))
                                            .text_color(theme::faint())
                                            .child(format_label(&self.values())),
                                    )
                                    .when(!has_providers, |d| {
                                        d.child(
                                            div()
                                                .flex()
                                                .items_center()
                                                .gap(px(6.))
                                                .text_size(px(12.))
                                                .text_color(theme::faint())
                                                .child(icon_glyph(
                                                    icon::WARNING,
                                                    14.,
                                                    theme::faint(),
                                                ))
                                                .child("Sin proveedor de imágenes"),
                                        )
                                    })
                                    .when(has_providers, |d| d.child(self.selection.clone()))
                                    .child(self.usage.clone())
                                    .child(generate),
                            ),
                    ),
            )
    }

    // ------------------------------------------------------------- barra lateral

    fn render_option(
        &self,
        option: &ImageOption,
        color: Rgba,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let current = option.resolve(&self.chosen).to_string();
        let current_label = option
            .choices
            .iter()
            .find(|c| c.value == current)
            .map(|c| c.label.clone())
            .unwrap_or_default();
        let key = option.key;
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(
                        div()
                            .flex_1()
                            .text_size(px(12.))
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(theme::text())
                            .child(option.label),
                    )
                    .child(
                        div()
                            .text_size(px(11.))
                            .font_family(theme::MONO)
                            .text_color(color)
                            .child(current_label),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(5.))
                    .children(option.choices.iter().map(|choice| {
                        let selected = choice.value == current;
                        let value = choice.value.clone();
                        let id = SharedString::from(format!("opt-{key}-{}", choice.value));
                        let on_click = cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.set_option(key, value.clone(), cx)
                        });
                        match option.layout {
                            OptionLayout::Ratios => ratio_tile(
                                id,
                                &choice.value,
                                &choice.label,
                                selected,
                                color,
                                on_click,
                            )
                            .into_any_element(),
                            OptionLayout::Chips => option_chip(
                                id,
                                &choice.value,
                                &choice.label,
                                selected,
                                color,
                                on_click,
                            )
                            .into_any_element(),
                        }
                    })),
            )
            .children(option.hint.map(|hint| {
                div()
                    .text_size(px(11.))
                    .text_color(theme::faint())
                    .child(hint)
            }))
    }

    fn render_sidebar(&self, color: Rgba, cx: &mut Context<Self>) -> impl IntoElement {
        let model_options = self
            .groups
            .iter()
            .find(|g| g.title == "Modelo")
            .map_or(0, |g| g.options.len());
        let model_key = self
            .target
            .as_ref()
            .map_or_else(String::new, |(k, m)| format!("{}-{m}", k.as_str()));

        div()
            .w(px(292.))
            .h_full()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .bg(theme::panel())
            .border_l_1()
            .border_color(theme::border())
            .child(
                panel_header()
                    .child(icon_glyph(icon::SETTINGS, 14., theme::faint()))
                    .child(
                        div()
                            .flex_1()
                            .text_size(px(12.))
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(theme::muted())
                            .child("Opciones"),
                    )
                    .child(
                        icon_button(
                            "reset-image-options",
                            icon::REFRESH,
                            cx.listener(|this, _, _, cx| this.reset_options(cx)),
                        )
                        .tooltip(tooltip("Restablecer")),
                    )
                    .child(
                        icon_button(
                            "close-image-options",
                            icon::CLOSE,
                            cx.listener(|this, _, _, cx| this.toggle_sidebar(cx)),
                        )
                        .tooltip(tooltip("Ocultar")),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .px(px(12.))
                    .py(px(10.))
                    .border_b_1()
                    .border_color(theme::border())
                    .bg(theme::tint(color, 0.05))
                    .map(|d| match &self.target {
                        Some((kind, model)) => d.child(provider_dot(*kind, 8.)).child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(px(12.))
                                        .font_family(theme::MONO)
                                        .text_color(theme::text())
                                        .child(model.clone()),
                                )
                                .child(div().text_size(px(11.)).text_color(theme::faint()).child(
                                    match model_options {
                                        0 => format!("{} · sin opciones propias", kind.label()),
                                        1 => format!("{} · 1 opción propia", kind.label()),
                                        n => format!("{} · {n} opciones propias", kind.label()),
                                    },
                                )),
                        ),
                        None => d.child(
                            div()
                                .text_size(px(12.))
                                .text_color(theme::faint())
                                .child("Elige un modelo para ver sus opciones"),
                        ),
                    }),
            )
            .child(
                div()
                    .id("image-options-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .children(self.groups.iter().enumerate().map(|(gi, group)| {
                        enter(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(16.))
                                .px(px(12.))
                                .py(px(14.))
                                .border_b_1()
                                .border_color(theme::border())
                                .child(
                                    div()
                                        .text_size(px(10.))
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(theme::faint())
                                        .child(group.title.to_uppercase()),
                                )
                                .children(
                                    group
                                        .options
                                        .iter()
                                        .map(|option| self.render_option(option, color, cx)),
                                ),
                            SharedString::from(format!("opt-group-{model_key}-{gi}")),
                            8.,
                        )
                    })),
            )
    }
}

/// Resumen del formato elegido (p. ej. «16:9 · 2K · ×2»).
fn format_label(values: &ImageOptionValues) -> String {
    let mut parts: Vec<String> = Vec::new();
    for key in [
        "size",
        "aspect_ratio",
        "orientation",
        "image_size",
        "resolution",
        "quality",
    ] {
        if let Some(value) = values.get(key).filter(|v| v.as_str() != "auto") {
            parts.push(match value.as_str() {
                "square" => "1:1".into(),
                "landscape" => "16:9".into(),
                "portrait" => "9:16".into(),
                other => other.into(),
            });
        }
    }
    if let Some(n) = values.get(COUNT).filter(|n| n.as_str() != "1") {
        parts.push(format!("×{n}"));
    }
    if parts.is_empty() {
        "Ajustes automáticos".into()
    } else {
        parts.join(" · ")
    }
}

/// Proporción ancho/alto de un valor «a:b», «WxH» u orientación.
fn shape_of(value: &str) -> Option<f32> {
    let (w, h) = match value {
        "square" => return Some(1.),
        "landscape" => return Some(16. / 9.),
        "portrait" => return Some(9. / 16.),
        _ => value.split_once(':').or_else(|| value.split_once('x'))?,
    };
    let (w, h) = (w.trim().parse::<f32>().ok()?, h.trim().parse::<f32>().ok()?);
    (w > 0. && h > 0.).then_some(w / h)
}

/// Rectángulo con la forma de la proporción.
fn shape_glyph(ratio: f32, max: f32, color: Rgba) -> impl IntoElement {
    let (w, h) = if ratio >= 1. {
        (max, (max / ratio).max(3.))
    } else {
        ((max * ratio).max(3.), max)
    };
    div()
        .w(px(w))
        .h(px(h))
        .rounded(px(1.5))
        .border_1()
        .border_color(color)
        .bg(theme::tint(color, 0.18))
}

fn option_chip(
    id: SharedString,
    value: &str,
    label: &str,
    selected: bool,
    color: Rgba,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let shape = shape_of(value);
    div()
        .id(id)
        .flex()
        .items_center()
        .gap(px(6.))
        .h(px(26.))
        .px(px(9.))
        .rounded(px(theme::RADIUS))
        .border_1()
        .text_size(px(12.))
        .cursor_pointer()
        .map(|d| {
            if selected {
                d.border_color(theme::tint(color, 0.7))
                    .bg(theme::tint(color, 0.14))
                    .text_color(theme::text())
            } else {
                d.border_color(theme::border())
                    .text_color(theme::muted())
                    .hover(|s| s.bg(theme::raised()).text_color(theme::text()))
            }
        })
        .children(shape.map(|r| shape_glyph(r, 12., if selected { color } else { theme::faint() })))
        .child(label.to_string())
        .on_click(on_click)
}

fn ratio_tile(
    id: SharedString,
    value: &str,
    label: &str,
    selected: bool,
    color: Rgba,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let tone = if selected { color } else { theme::faint() };
    div()
        .id(id)
        .w(px(50.))
        .h(px(52.))
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(5.))
        .rounded(px(theme::RADIUS))
        .border_1()
        .cursor_pointer()
        .map(|d| {
            if selected {
                d.border_color(theme::tint(color, 0.7))
                    .bg(theme::tint(color, 0.12))
            } else {
                d.border_color(theme::border())
                    .hover(|s| s.bg(theme::raised()))
            }
        })
        .child(
            div()
                .h(px(20.))
                .flex()
                .items_center()
                .justify_center()
                .map(|d| match shape_of(value) {
                    Some(ratio) => d.child(shape_glyph(ratio, 20., tone)),
                    None => d.child(icon_glyph(icon::SPARKLE, 14., tone)),
                }),
        )
        .child(
            div()
                .text_size(px(10.))
                .font_family(theme::MONO)
                .text_color(if selected {
                    theme::text()
                } else {
                    theme::muted()
                })
                .child(label.to_string()),
        )
        .on_click(on_click)
}

impl Render for ImagesView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let color = theme::provider_or_accent(self.selection.read(cx).provider);
        let empty = self.gallery.is_empty() && self.generating == 0;

        let gallery = div()
            .id("images-scroll")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .child(
                div()
                    .w_full()
                    .px(px(20.))
                    .py(px(20.))
                    .flex()
                    .flex_col()
                    .gap(px(14.))
                    .when(!empty, |d| {
                        d.child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.))
                                .text_size(px(12.))
                                .text_color(theme::faint())
                                .child(icon_glyph(icon::IMAGE, 13., theme::faint()))
                                .child(match self.gallery.len() {
                                    1 => "1 imagen".to_string(),
                                    n => format!("{n} imágenes"),
                                }),
                        )
                    })
                    .when(empty, |d| {
                        d.child(
                            div()
                                .w_full()
                                .pt(px(140.))
                                .flex()
                                .flex_col()
                                .items_center()
                                .gap(px(10.))
                                .child(icon_glyph(icon::IMAGE, 30., theme::border_strong()))
                                .child(
                                    div()
                                        .text_size(px(13.))
                                        .text_color(theme::muted())
                                        .child("Sin imágenes todavía"),
                                )
                                .child(
                                    div().text_size(px(12.)).text_color(theme::faint()).child(
                                        "Describe una abajo y ajusta el formato a la derecha",
                                    ),
                                ),
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap(px(12.))
                            .children(
                                (0..self.generating)
                                    .map(|i| self.render_placeholder(i, color).into_any_element()),
                            )
                            .children(
                                self.gallery
                                    .iter()
                                    .map(|image| Self::render_card(image).into_any_element()),
                            ),
                    ),
            );

        div()
            .size_full()
            .flex()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .flex_col()
                    .child(gallery)
                    .child(self.render_composer(color, cx)),
            )
            .when(self.sidebar_open, |d| {
                d.child(self.render_sidebar(color, cx))
            })
    }
}
