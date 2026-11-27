//! Modo Imágenes: generación con proveedores compatibles, guardado en
//! `Documentos/Nexo/imagenes/` y galería local leída desde SQLite.

use std::path::PathBuf;

use gpui::{Context, Entity, ObjectFit, SharedString, Window, div, img, prelude::*, px};

use crate::AppPaths;
use crate::db::Db;
use crate::db::models::{GeneratedImage, ProviderKey, ProviderKind};
use crate::providers::{ImageRequest, ImageSize, create_provider};
use crate::tools::chat_artifacts::save_generated_image;
use crate::ui::app_shell::{TextInput, TextSubmitted, chip, section_title, styled_button, theme};

pub struct ImagesView {
    providers: Vec<ProviderKey>,
    selected: Option<ProviderKind>,
    model_input: Entity<TextInput>,
    prompt_input: Entity<TextInput>,
    size: ImageSize,
    generating: bool,
    status: Option<(bool, String)>,
    gallery: Vec<GeneratedImage>,
}

impl ImagesView {
    pub fn new(_window: &mut Window, cx: &mut Context<Self>) -> Self {
        let model_input = cx.new(|cx| TextInput::new(cx, "modelo de imágenes"));
        let prompt_input = cx.new(|cx| TextInput::new(cx, "Describe la imagen y pulsa Enter…"));
        cx.subscribe(&prompt_input, |this, _, _: &TextSubmitted, cx| {
            this.generate(cx)
        })
        .detach();
        let mut view = Self {
            providers: Vec::new(),
            selected: None,
            model_input,
            prompt_input,
            size: ImageSize::Square,
            generating: false,
            status: None,
            gallery: Vec::new(),
        };
        view.refresh(cx);
        view
    }

    /// Recarga proveedores compatibles (con API key y generación de imágenes) y galería.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let db = cx.global::<Db>().clone();
        self.providers = db
            .provider_keys()
            .unwrap_or_default()
            .into_iter()
            .filter(|k| {
                k.enabled
                    && !k.api_key.trim().is_empty()
                    && k.provider.suggested_image_model().is_some()
            })
            .collect();
        let still_valid = self
            .selected
            .is_some_and(|p| self.providers.iter().any(|k| k.provider == p));
        if !still_valid {
            match self.providers.first().cloned() {
                Some(key) => self.select(&key, cx),
                None => self.selected = None,
            }
        }
        self.gallery = db.generated_images().unwrap_or_default();
        cx.notify();
    }

    fn select(&mut self, key: &ProviderKey, cx: &mut Context<Self>) {
        self.selected = Some(key.provider);
        let model = key
            .default_image_model
            .clone()
            .or_else(|| key.provider.suggested_image_model().map(str::to_string))
            .unwrap_or_default();
        self.model_input
            .update(cx, |input, cx| input.set_text(model, cx));
        cx.notify();
    }

    fn generate(&mut self, cx: &mut Context<Self>) {
        if self.generating {
            return;
        }
        let prompt = self.prompt_input.read(cx).text().trim().to_string();
        if prompt.is_empty() {
            self.status = Some((false, "Escribe un prompt".into()));
            cx.notify();
            return;
        }
        let Some(key) = self
            .selected
            .and_then(|p| self.providers.iter().find(|k| k.provider == p).cloned())
        else {
            self.status = Some((
                false,
                "Configura un proveedor de imágenes en Ajustes".into(),
            ));
            cx.notify();
            return;
        };
        let model = self.model_input.read(cx).text().trim().to_string();
        if model.is_empty() {
            self.status = Some((false, "Indica un modelo de imágenes".into()));
            cx.notify();
            return;
        }

        let db = cx.global::<Db>().clone();
        let images_dir = cx.global::<AppPaths>().images.clone();
        let provider = create_provider(key.provider, &key.api_key);
        let size = self.size;
        let kind = key.provider;
        let task = crate::tokio_handle(cx).spawn(async move {
            let output = provider
                .generate_image(ImageRequest {
                    model: model.clone(),
                    prompt: prompt.clone(),
                    size,
                })
                .await?;
            save_generated_image(&db, &images_dir, &prompt, kind, &model, &output)
        });

        self.generating = true;
        self.status = None;
        cx.spawn(async move |this, cx| {
            let result = task.await.map_err(|e| e.to_string()).and_then(|r| r);
            this.update(cx, |this, cx| {
                this.generating = false;
                this.status = Some(match result {
                    Ok(image) => (true, format!("Guardada en {}", image.file_path)),
                    Err(e) => (false, e),
                });
                this.gallery = cx.global::<Db>().generated_images().unwrap_or_default();
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn render_card(image: &GeneratedImage) -> impl IntoElement {
        let dimensions = match (image.width, image.height) {
            (Some(w), Some(h)) => format!("{w}×{h}"),
            _ => "tamaño desconocido".to_string(),
        };
        let date = chrono::DateTime::parse_from_rfc3339(&image.created_at)
            .map(|d| d.format("%Y-%m-%d %H:%M").to_string())
            .unwrap_or_else(|_| image.created_at.clone());
        div()
            .w(px(240.))
            .p_2()
            .rounded_lg()
            .border_1()
            .border_color(theme::border())
            .bg(theme::panel())
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .w_full()
                    .h(px(220.))
                    .rounded_md()
                    .bg(theme::bg())
                    .overflow_hidden()
                    .child(
                        img(PathBuf::from(&image.file_path))
                            .size_full()
                            .object_fit(ObjectFit::Contain),
                    ),
            )
            .child(div().text_xs().line_clamp(3).child(image.prompt.clone()))
            .child(
                div()
                    .text_xs()
                    .text_color(theme::muted())
                    .child(format!("{} · {}", image.provider, image.model)),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(theme::muted())
                    .child(format!("{dimensions} · {date}")),
            )
    }
}

impl Render for ImagesView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let label = |text: &'static str| {
            div()
                .w(px(90.))
                .text_xs()
                .text_color(theme::muted())
                .child(text)
        };

        let form = div()
            .p_4()
            .flex()
            .flex_col()
            .gap_3()
            .border_b_1()
            .border_color(theme::border())
            .bg(theme::panel())
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(label("Proveedor"))
                    .when(self.providers.is_empty(), |d| {
                        d.child(
                            div()
                                .text_xs()
                                .text_color(theme::danger())
                                .child("No hay proveedores con generación de imágenes configurados (OpenAI, Gemini u OpenRouter)."),
                        )
                    })
                    .children(self.providers.clone().into_iter().map(|key| {
                        let provider = key.provider;
                        chip(
                            SharedString::from(format!("img-provider-{}", provider.as_str())),
                            provider.label(),
                            self.selected == Some(provider),
                            cx.listener(move |this, _, _, cx| this.select(&key, cx)),
                        )
                    })),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(label("Modelo"))
                    .child(div().w(px(320.)).child(self.model_input.clone()))
                    .child(div().w(px(16.)))
                    .child(label("Tamaño"))
                    .children(ImageSize::ALL.into_iter().map(|size| {
                        chip(
                            SharedString::from(format!("img-size-{}", size.as_str())),
                            size.as_str(),
                            self.size == size,
                            cx.listener(move |this, _, _, cx| {
                                this.size = size;
                                cx.notify();
                            }),
                        )
                    })),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(label("Prompt"))
                    .child(div().flex_1().child(self.prompt_input.clone()))
                    .child(styled_button(
                        "generate-image",
                        if self.generating { "Generando…" } else { "Generar" },
                        if self.generating { theme::surface() } else { theme::accent() },
                        cx.listener(|this, _, _, cx| this.generate(cx)),
                    )),
            )
            .children(self.status.clone().map(|(ok, message)| {
                div()
                    .text_xs()
                    .text_color(if ok { theme::success() } else { theme::danger() })
                    .child(message)
            }));

        let gallery = div()
            .id("gallery")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p_4()
            .flex()
            .flex_col()
            .gap_3()
            .child(section_title(format!("Galería ({})", self.gallery.len())))
            .when(self.gallery.is_empty(), |d| {
                d.child(
                    div()
                        .text_sm()
                        .text_color(theme::muted())
                        .child("Aún no hay imágenes generadas."),
                )
            })
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_3()
                    .children(self.gallery.iter().map(Self::render_card)),
            );

        div()
            .size_full()
            .flex()
            .flex_col()
            .child(form)
            .child(gallery)
    }
}
