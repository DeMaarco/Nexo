//! Ajustes / Claves: API keys en SQLite, test de conexión y modelos por defecto.

use gpui::{Context, Entity, EventEmitter, SharedString, Window, div, prelude::*, px};

use crate::AppPaths;
use crate::db::Db;
use crate::db::models::{ProviderKey, ProviderKind};
use crate::providers::create_provider;
use crate::ui::app_shell::{TextInput, button, chip, section_title, styled_button, theme};

/// Emitido tras guardar cambios para que el resto de la app se refresque.
pub struct SettingsSaved;

struct ProviderForm {
    kind: ProviderKind,
    api_key: Entity<TextInput>,
    chat_model: Entity<TextInput>,
    image_model: Option<Entity<TextInput>>,
    enabled: bool,
    testing: bool,
    status: Option<(bool, String)>,
}

pub struct SettingsView {
    forms: Vec<ProviderForm>,
}

impl EventEmitter<SettingsSaved> for SettingsView {}

impl SettingsView {
    pub fn new(_window: &mut Window, cx: &mut Context<Self>) -> Self {
        let stored = cx.global::<Db>().provider_keys().unwrap_or_default();
        let forms = ProviderKind::ALL
            .into_iter()
            .map(|kind| {
                let existing = stored.iter().find(|k| k.provider == kind);
                let api_key = cx.new(|cx| {
                    let mut input = TextInput::new(cx, "API key");
                    if let Some(key) = existing {
                        input.set_text(key.api_key.clone(), cx);
                    }
                    input
                });
                let chat_model = cx.new(|cx| {
                    let mut input = TextInput::new(cx, kind.suggested_chat_model());
                    input.set_text(
                        existing
                            .map(|k| k.default_chat_model.clone())
                            .unwrap_or_else(|| kind.suggested_chat_model().to_string()),
                        cx,
                    );
                    input
                });
                let image_model = kind.suggested_image_model().map(|suggested| {
                    cx.new(|cx| {
                        let mut input = TextInput::new(cx, suggested);
                        let value = match existing {
                            Some(k) => k.default_image_model.clone().unwrap_or_default(),
                            None => suggested.to_string(),
                        };
                        input.set_text(value, cx);
                        input
                    })
                });
                ProviderForm {
                    kind,
                    api_key,
                    chat_model,
                    image_model,
                    enabled: existing.is_none_or(|k| k.enabled),
                    testing: false,
                    status: None,
                }
            })
            .collect();
        Self { forms }
    }

    fn save(&mut self, index: usize, cx: &mut Context<Self>) {
        let form = &self.forms[index];
        let chat_model = form.chat_model.read(cx).text().trim().to_string();
        let key = ProviderKey {
            provider: form.kind,
            api_key: form.api_key.read(cx).text().trim().to_string(),
            default_chat_model: if chat_model.is_empty() {
                form.kind.suggested_chat_model().to_string()
            } else {
                chat_model
            },
            default_image_model: form
                .image_model
                .as_ref()
                .map(|input| input.read(cx).text().trim().to_string())
                .filter(|m| !m.is_empty()),
            enabled: form.enabled,
        };
        let result = cx.global::<Db>().upsert_provider_key(&key);
        self.forms[index].status = Some(match result {
            Ok(()) => (true, "Guardado".to_string()),
            Err(e) => (false, e),
        });
        cx.emit(SettingsSaved);
        cx.notify();
    }

    fn test(&mut self, index: usize, cx: &mut Context<Self>) {
        let form = &mut self.forms[index];
        let api_key = form.api_key.read(cx).text();
        if api_key.trim().is_empty() {
            form.status = Some((false, "Introduce una API key".into()));
            cx.notify();
            return;
        }
        form.testing = true;
        form.status = None;
        let provider = create_provider(form.kind, &api_key);
        let task = crate::tokio_handle(cx).spawn(async move { provider.test_connection().await });
        cx.spawn(async move |this, cx| {
            let result = task.await.map_err(|e| e.to_string()).and_then(|r| r);
            this.update(cx, |this, cx| {
                let form = &mut this.forms[index];
                form.testing = false;
                form.status = Some(match result {
                    Ok(message) => (true, message),
                    Err(error) => (false, error),
                });
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn render_form(&self, index: usize, cx: &mut Context<Self>) -> gpui::Div {
        let form = &self.forms[index];
        let kind = form.kind;
        let label = |text: &'static str| {
            div()
                .w(px(150.))
                .text_xs()
                .text_color(theme::muted())
                .child(text)
        };
        let row = |name: &'static str, input: Entity<TextInput>| {
            div()
                .flex()
                .items_center()
                .gap_3()
                .child(label(name))
                .child(div().flex_1().child(input))
        };

        div()
            .flex()
            .flex_col()
            .gap_2()
            .p_4()
            .rounded_lg()
            .border_1()
            .border_color(theme::border())
            .bg(theme::panel())
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(section_title(kind.label()))
                    .child(div().flex_1())
                    .child(chip(
                        SharedString::from(format!("enabled-{}", kind.as_str())),
                        if form.enabled { "Habilitado" } else { "Deshabilitado" },
                        form.enabled,
                        cx.listener(move |this, _, _, cx| {
                            this.forms[index].enabled = !this.forms[index].enabled;
                            cx.notify();
                        }),
                    )),
            )
            .child(row("API key", form.api_key.clone()))
            .child(row("Modelo chat / código", form.chat_model.clone()))
            .children(
                form.image_model
                    .clone()
                    .map(|input| row("Modelo de imágenes", input)),
            )
            .when(form.image_model.is_none(), |d| {
                d.child(
                    div()
                        .text_xs()
                        .text_color(theme::muted())
                        .child("Este proveedor no genera imágenes; se redirigirá al proveedor de imágenes configurado."),
                )
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(styled_button(
                        SharedString::from(format!("save-{}", kind.as_str())),
                        "Guardar",
                        theme::accent(),
                        cx.listener(move |this, _, _, cx| this.save(index, cx)),
                    ))
                    .child(button(
                        SharedString::from(format!("test-{}", kind.as_str())),
                        if form.testing { "Probando…" } else { "Probar conexión" },
                        cx.listener(move |this, _, _, cx| {
                            if !this.forms[index].testing {
                                this.test(index, cx);
                            }
                        }),
                    ))
                    .children(form.status.clone().map(|(ok, message)| {
                        div()
                            .text_xs()
                            .text_color(if ok { theme::success() } else { theme::danger() })
                            .child(message)
                    })),
            )
    }
}

impl Render for SettingsView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let paths = cx.global::<AppPaths>().clone();
        div()
            .id("settings-scroll")
            .size_full()
            .overflow_y_scroll()
            .p_5()
            .flex()
            .flex_col()
            .gap_4()
            .children((0..self.forms.len()).map(|i| self.render_form(i, cx)).collect::<Vec<_>>())
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .text_xs()
                    .text_color(theme::muted())
                    .child("Las API keys se guardan en texto plano en la base de datos local de este usuario.")
                    .child(
                        "Generación de imágenes desde el chat: si el proveedor activo no genera imágenes, \
                         se usa el primer proveedor habilitado con modelo de imágenes (OpenAI → Gemini → OpenRouter).",
                    )
                    .child(format!("Carpeta de documentos: {}", paths.root.display()))
                    .child(format!("Base de datos: {}", paths.database.display())),
            )
    }
}
