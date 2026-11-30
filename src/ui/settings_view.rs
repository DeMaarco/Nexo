//! Ajustes / Claves: el usuario sólo introduce las API keys; los modelos se
//! cargan automáticamente de cada proveedor (lo que sirve de test de conexión)
//! y los modelos por defecto se eligen de esa lista.

use gpui::{App, Context, Entity, EventEmitter, SharedString, Window, div, prelude::*, px};

use crate::db::Db;
use crate::db::models::{ProviderKey, ProviderKind};
use crate::providers::{antigravity, codex};
use crate::ui::app_shell::{
    CatalogState, ModelCatalog, ModelPicked, ModelPicker, ModelUse, TextInput, TextSubmitted,
    checkbox, icon, icon_button, icon_fill_button, icon_glyph, provider_dot, section_title,
    styled_button, theme, tooltip,
};

/// Emitido tras guardar cambios para que el resto de la app se refresque.
pub struct SettingsSaved;

struct ProviderForm {
    kind: ProviderKind,
    api_key: Entity<TextInput>,
    chat_picker: Entity<ModelPicker>,
    image_picker: Option<Entity<ModelPicker>>,
    enabled: bool,
    notice: Option<(bool, String)>,
}

pub struct SettingsView {
    forms: Vec<ProviderForm>,
    codex: CodexState,
    codex_picker: Entity<ModelPicker>,
    google: GoogleState,
    google_picker: Entity<ModelPicker>,
}

impl EventEmitter<SettingsSaved> for SettingsView {}

fn stored_key(cx: &App, kind: ProviderKind) -> Option<ProviderKey> {
    cx.global::<Db>().provider_key(kind).ok().flatten()
}

impl SettingsView {
    pub fn new(_window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut forms = Vec::new();
        for (index, kind) in ProviderKind::WITH_API_KEY.into_iter().enumerate() {
            let existing = stored_key(cx, kind);
            let api_key = cx.new(|cx| {
                let mut input = TextInput::new(cx, "Pega la clave y pulsa Enter");
                if let Some(key) = &existing {
                    input.set_text(key.api_key.clone(), cx);
                }
                input
            });
            cx.subscribe(&api_key, move |this, _, _: &TextSubmitted, cx| {
                this.save_key(index, cx)
            })
            .detach();

            let chat_picker = cx.new(|cx| {
                let mut picker = ModelPicker::new(
                    &format!("settings-chat-{}", kind.as_str()),
                    ModelUse::Any,
                    380.,
                    cx,
                );
                picker.set(
                    Some(kind),
                    existing.as_ref().map(|k| k.default_chat_model.clone()),
                    cx,
                );
                picker
            });
            cx.subscribe(&chat_picker, move |this, _, event: &ModelPicked, cx| {
                this.save_model(index, ModelUse::Any, event.id.clone(), cx)
            })
            .detach();

            let image_picker = kind.suggested_image_model().map(|_| {
                let picker = cx.new(|cx| {
                    let mut picker = ModelPicker::new(
                        &format!("settings-image-{}", kind.as_str()),
                        ModelUse::Image,
                        380.,
                        cx,
                    );
                    picker.set(
                        Some(kind),
                        existing
                            .as_ref()
                            .and_then(|k| k.default_image_model.clone()),
                        cx,
                    );
                    picker
                });
                cx.subscribe(&picker, move |this, _, event: &ModelPicked, cx| {
                    this.save_model(index, ModelUse::Image, event.id.clone(), cx)
                })
                .detach();
                picker
            });

            forms.push(ProviderForm {
                kind,
                api_key,
                chat_picker,
                image_picker,
                enabled: existing.as_ref().is_none_or(|k| k.enabled),
                notice: None,
            });
        }

        cx.observe(&ModelCatalog::global(cx), |this, _, cx| {
            this.apply_default_models(cx);
            this.apply_codex_default(cx);
            this.apply_google_default(cx);
        })
        .detach();

        let codex_model = stored_key(cx, ProviderKind::ChatGpt).map(|k| k.default_chat_model);
        let codex_picker = cx.new(|cx| {
            let mut picker = ModelPicker::new("settings-chat-chatgpt", ModelUse::Any, 380., cx);
            picker.set(Some(ProviderKind::ChatGpt), codex_model, cx);
            picker
        });
        cx.subscribe(&codex_picker, |this, _, event: &ModelPicked, cx| {
            this.save_codex_model(event.id.clone(), cx)
        })
        .detach();

        let google_model =
            stored_key(cx, ProviderKind::GoogleAccount).map(|k| k.default_chat_model);
        let google_picker = cx.new(|cx| {
            let mut picker = ModelPicker::new("settings-chat-google", ModelUse::Any, 380., cx);
            picker.set(Some(ProviderKind::GoogleAccount), google_model, cx);
            picker
        });
        cx.subscribe(&google_picker, |this, _, event: &ModelPicked, cx| {
            this.save_google_model(event.id.clone(), cx)
        })
        .detach();

        let mut view = Self {
            forms,
            codex: CodexState::Checking,
            codex_picker,
            google: GoogleState::Checking,
            google_picker,
        };
        view.check_codex(cx);
        view.check_google(cx);
        view
    }

    fn persist(&mut self, key: &ProviderKey, cx: &mut Context<Self>) -> bool {
        match cx.global::<Db>().upsert_provider_key(key) {
            Ok(()) => {
                cx.emit(SettingsSaved);
                true
            }
            Err(e) => {
                if let Some(form) = self.forms.iter_mut().find(|f| f.kind == key.provider) {
                    form.notice = Some((false, e));
                }
                false
            }
        }
    }

    /// Guarda la clave y lanza la carga automática de modelos.
    fn save_key(&mut self, index: usize, cx: &mut Context<Self>) {
        let kind = self.forms[index].kind;
        let api_key = self.forms[index].api_key.read(cx).text().trim().to_string();
        let existing = stored_key(cx, kind);
        let key = ProviderKey {
            provider: kind,
            api_key: api_key.clone(),
            default_chat_model: existing
                .as_ref()
                .map(|k| k.default_chat_model.clone())
                .unwrap_or_else(|| kind.suggested_chat_model().to_string()),
            default_image_model: match &existing {
                Some(k) => k.default_image_model.clone(),
                None => kind.suggested_image_model().map(str::to_string),
            },
            enabled: self.forms[index].enabled,
        };
        if !self.persist(&key, cx) {
            cx.notify();
            return;
        }
        let catalog = ModelCatalog::global(cx);
        catalog.update(cx, |catalog, cx| {
            if api_key.is_empty() {
                catalog.forget(kind, cx);
            } else {
                catalog.refresh(kind, api_key, cx);
            }
        });
        self.forms[index].notice = None;
        self.sync_pickers(index, cx);
        cx.notify();
    }

    fn save_model(&mut self, index: usize, usage: ModelUse, model: String, cx: &mut Context<Self>) {
        let Some(mut key) = stored_key(cx, self.forms[index].kind) else {
            self.forms[index].notice = Some((false, "Guarda primero la API key".into()));
            cx.notify();
            return;
        };
        match usage {
            ModelUse::Image => key.default_image_model = Some(model),
            _ => key.default_chat_model = model,
        }
        self.persist(&key, cx);
        cx.notify();
    }

    fn toggle_enabled(&mut self, index: usize, cx: &mut Context<Self>) {
        self.forms[index].enabled = !self.forms[index].enabled;
        if let Some(mut key) = stored_key(cx, self.forms[index].kind) {
            key.enabled = self.forms[index].enabled;
            self.persist(&key, cx);
        }
        cx.notify();
    }

    fn sync_pickers(&self, index: usize, cx: &mut Context<Self>) {
        let form = &self.forms[index];
        let key = stored_key(cx, form.kind);
        let kind = form.kind;
        let chat = key.as_ref().map(|k| k.default_chat_model.clone());
        form.chat_picker
            .update(cx, |picker, cx| picker.set(Some(kind), chat, cx));
        if let Some(picker) = &form.image_picker {
            let image = key.as_ref().and_then(|k| k.default_image_model.clone());
            picker.update(cx, |picker, cx| picker.set(Some(kind), image, cx));
        }
    }

    /// Cuando llegan los modelos, sustituye los valores sugeridos de fábrica que no
    /// existan en la cuenta por un modelo real de la lista.
    fn apply_default_models(&mut self, cx: &mut Context<Self>) {
        for index in 0..self.forms.len() {
            let kind = self.forms[index].kind;
            let Some(mut key) = stored_key(cx, kind) else {
                continue;
            };
            let (chat_ids, image_ids): (Vec<String>, Vec<String>) = {
                let catalog = ModelCatalog::global(cx);
                let catalog = catalog.read(cx);
                let models = catalog.models(kind);
                (
                    models
                        .iter()
                        .filter(|m| m.chat)
                        .map(|m| m.id.clone())
                        .collect(),
                    models
                        .iter()
                        .filter(|m| m.image)
                        .map(|m| m.id.clone())
                        .collect(),
                )
            };
            let mut changed = false;

            let is_placeholder = key.default_chat_model == kind.suggested_chat_model();
            if !chat_ids.is_empty() && is_placeholder && !chat_ids.contains(&key.default_chat_model)
            {
                key.default_chat_model = chat_ids[0].clone();
                changed = true;
            }
            if self.forms[index].image_picker.is_some() && !image_ids.is_empty() {
                let current = key.default_image_model.clone();
                let is_placeholder =
                    current.is_none() || current.as_deref() == kind.suggested_image_model();
                if is_placeholder && !current.as_ref().is_some_and(|c| image_ids.contains(c)) {
                    key.default_image_model = Some(image_ids[0].clone());
                    changed = true;
                }
            }
            if changed {
                self.persist(&key, cx);
            }
            self.sync_pickers(index, cx);
        }
        cx.notify();
    }

    fn render_form(&self, index: usize, cx: &mut Context<Self>) -> gpui::Div {
        let form = &self.forms[index];
        let kind = form.kind;
        let color = theme::provider(kind);
        let saved = stored_key(cx, kind).is_some_and(|k| !k.api_key.trim().is_empty());
        let (status, error) = {
            let catalog = ModelCatalog::global(cx);
            let catalog = catalog.read(cx);
            match catalog.state(kind) {
                Some(CatalogState::Loading) => {
                    (Some((theme::muted(), "Cargando…".to_string())), None)
                }
                Some(CatalogState::Ready(models)) => (
                    Some((theme::success(), format!("{} modelos", models.len()))),
                    None,
                ),
                Some(CatalogState::Failed(error)) => (
                    Some((theme::danger(), "Error".to_string())),
                    Some(error.clone()),
                ),
                _ => (None, None),
            }
        };

        settings_section(
            kind,
            status,
            cx.listener(move |this, _, _, cx| this.toggle_enabled(index, cx)),
            form.enabled,
        )
        .children(error.map(error_row))
        .child(
            settings_row(icon::KEY, "API key")
                .child(div().flex().flex_1().min_w_0().child(form.api_key.clone()))
                .child(
                    icon_fill_button(
                        SharedString::from(format!("save-{}", kind.as_str())),
                        icon::CHECK,
                        color,
                        cx.listener(move |this, _, _, cx| this.save_key(index, cx)),
                    )
                    .tooltip(tooltip("Guardar")),
                ),
        )
        .when(saved, |d| {
            d.child(settings_row(icon::CHAT, "Chat y código").child(form.chat_picker.clone()))
                .children(
                    form.image_picker
                        .clone()
                        .map(|picker| settings_row(icon::IMAGE, "Imágenes").child(picker)),
                )
        })
        .children(form.notice.clone().map(|(ok, message)| {
            if ok {
                settings_row(icon::CHECK, "").child(
                    div()
                        .text_size(px(12.))
                        .text_color(theme::success())
                        .child(message),
                )
            } else {
                error_row(message)
            }
        }))
    }
}

/// Cabecera de la sección de un proveedor: marca, nombre, estado y casilla.
fn settings_section(
    kind: ProviderKind,
    status: Option<(gpui::Rgba, String)>,
    on_toggle: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
    enabled: bool,
) -> gpui::Div {
    div()
        .flex()
        .flex_col()
        .rounded(px(theme::RADIUS_LG))
        .border_1()
        .border_color(theme::border())
        .bg(theme::bg())
        .overflow_hidden()
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .h(px(36.))
                .px(px(12.))
                .bg(theme::panel())
                .child(provider_dot(kind, 9.))
                .child(section_title(kind.label()))
                .children(status.map(|(color, text)| {
                    div()
                        .ml(px(6.))
                        .flex()
                        .items_center()
                        .gap(px(5.))
                        .text_size(px(12.))
                        .text_color(color)
                        .child(div().size(px(6.)).rounded_full().bg(color))
                        .child(text)
                }))
                .child(div().flex_1())
                .child(
                    checkbox(
                        SharedString::from(format!("enabled-{}", kind.as_str())),
                        enabled,
                        theme::provider(kind),
                        on_toggle,
                    )
                    .tooltip(tooltip(if enabled {
                        "Activo"
                    } else {
                        "Inactivo"
                    })),
                ),
        )
}

/// Fila de ajustes con icono y etiqueta corta.
fn settings_row(glyph: &'static str, label: &'static str) -> gpui::Div {
    div()
        .flex()
        .items_center()
        .gap_3()
        .min_h(px(40.))
        .px(px(12.))
        .py(px(6.))
        .border_t_1()
        .border_color(theme::border())
        .child(
            div()
                .w(px(150.))
                .flex_shrink_0()
                .flex()
                .items_center()
                .gap(px(8.))
                .text_size(px(13.))
                .text_color(theme::muted())
                .child(icon_glyph(glyph, 14., theme::faint()))
                .child(label),
        )
}

/// Fila con un error de la API.
fn error_row(message: String) -> gpui::Div {
    div()
        .flex()
        .items_center()
        .gap(px(8.))
        .px(px(12.))
        .py(px(6.))
        .border_t_1()
        .border_color(theme::tint(theme::danger(), 0.3))
        .bg(theme::tint(theme::danger(), 0.06))
        .text_size(px(12.))
        .line_height(px(18.))
        .text_color(theme::danger())
        .child(icon_glyph(icon::WARNING, 14., theme::danger()))
        .child(div().flex_1().min_w_0().max_w(px(720.)).child(message))
}

impl Render for SettingsView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let column = div()
            .w_full()
            .max_w(px(820.))
            .px(px(16.))
            .py(px(16.))
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(self.render_codex(cx))
            .child(self.render_google(cx))
            .children(
                (0..self.forms.len())
                    .map(|i| self.render_form(i, cx))
                    .collect::<Vec<_>>(),
            )
            .child(
                div()
                    .pt(px(4.))
                    .text_size(px(11.))
                    .text_color(theme::faint())
                    .child(concat!("Nexo ", env!("CARGO_PKG_VERSION"))),
            );
        div()
            .id("settings-scroll")
            .size_full()
            .overflow_y_scroll()
            .child(column)
    }
}

// ------------------------------------------------------------------ cuenta de ChatGPT

/// Estado de la conexión con la cuenta de ChatGPT (a través de Codex).
enum CodexState {
    Checking,
    Unavailable(String),
    SignedOut(Option<String>),
    LoggingIn(String),
    SignedIn(codex::AccountInfo),
}

impl SettingsView {
    fn set_codex_row(&mut self, enabled: bool, cx: &mut Context<Self>) {
        let existing = stored_key(cx, ProviderKind::ChatGpt);
        if existing.is_none() && !enabled {
            return;
        }
        let key = ProviderKey {
            provider: ProviderKind::ChatGpt,
            api_key: String::new(),
            default_chat_model: existing
                .as_ref()
                .map(|k| k.default_chat_model.clone())
                .unwrap_or_else(|| ProviderKind::ChatGpt.suggested_chat_model().to_string()),
            default_image_model: existing
                .as_ref()
                .and_then(|k| k.default_image_model.clone())
                .or_else(|| {
                    ProviderKind::ChatGpt
                        .suggested_image_model()
                        .map(str::to_string)
                }),
            enabled,
        };
        if existing.as_ref().map(|k| k.enabled) != Some(enabled) || existing.is_none() {
            self.persist(&key, cx);
        }
        let catalog = ModelCatalog::global(cx);
        catalog.update(cx, |catalog, cx| {
            if enabled {
                catalog.refresh(ProviderKind::ChatGpt, String::new(), cx);
            } else {
                catalog.forget(ProviderKind::ChatGpt, cx);
            }
        });
        let model = stored_key(cx, ProviderKind::ChatGpt).map(|k| k.default_chat_model);
        self.codex_picker.update(cx, |picker, cx| {
            picker.set(Some(ProviderKind::ChatGpt), model, cx)
        });
    }

    fn apply_codex_state(&mut self, state: CodexState, cx: &mut Context<Self>) {
        match &state {
            CodexState::SignedIn(_) => self.set_codex_row(true, cx),
            CodexState::SignedOut(_) => self.set_codex_row(false, cx),
            _ => {}
        }
        self.codex = state;
        cx.notify();
    }

    /// Comprueba si Codex tiene una sesión de ChatGPT iniciada.
    fn check_codex(&mut self, cx: &mut Context<Self>) {
        self.codex = CodexState::Checking;
        let task = crate::tokio_handle(cx).spawn(codex::account());
        cx.spawn(async move |this, cx| {
            let result = task.await.map_err(|e| e.to_string()).and_then(|r| r);
            this.update(cx, |this, cx| {
                let state = match result {
                    Ok(Some(account)) => CodexState::SignedIn(account),
                    Ok(None) => CodexState::SignedOut(None),
                    Err(error) => CodexState::Unavailable(error),
                };
                this.apply_codex_state(state, cx);
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// Abre la página oficial de OpenAI para iniciar sesión y espera el resultado.
    fn connect_codex(&mut self, cx: &mut Context<Self>) {
        let tokio = crate::tokio_handle(cx);
        let start = tokio.spawn(codex::start_login());
        self.codex = CodexState::LoggingIn(String::new());
        cx.spawn(async move |this, cx| {
            let started = start.await.map_err(|e| e.to_string()).and_then(|r| r);
            let login_id = match started {
                Ok((login_id, url)) => {
                    let ok = this
                        .update(cx, |this, cx| {
                            cx.open_url(&url);
                            this.codex = CodexState::LoggingIn(login_id.clone());
                            cx.notify();
                        })
                        .is_ok();
                    if !ok {
                        return;
                    }
                    login_id
                }
                Err(error) => {
                    this.update(cx, |this, cx| {
                        this.apply_codex_state(CodexState::SignedOut(Some(error)), cx)
                    })
                    .ok();
                    return;
                }
            };
            let waited = tokio
                .spawn(codex::wait_login(login_id))
                .await
                .map_err(|e| e.to_string())
                .and_then(|r| r);
            this.update(cx, |this, cx| {
                // Si el usuario canceló mientras tanto, se ignora el resultado.
                if !matches!(this.codex, CodexState::LoggingIn(_)) {
                    return;
                }
                let state = match waited {
                    Ok(account) => CodexState::SignedIn(account),
                    Err(error) => CodexState::SignedOut(Some(error)),
                };
                this.apply_codex_state(state, cx);
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn cancel_codex_login(&mut self, cx: &mut Context<Self>) {
        if let CodexState::LoggingIn(login_id) = &self.codex
            && !login_id.is_empty()
        {
            crate::tokio_handle(cx).spawn(codex::cancel_login(login_id.clone()));
        }
        self.apply_codex_state(CodexState::SignedOut(None), cx);
    }

    fn disconnect_codex(&mut self, cx: &mut Context<Self>) {
        let task = crate::tokio_handle(cx).spawn(codex::logout());
        cx.spawn(async move |this, cx| {
            let result = task.await.map_err(|e| e.to_string()).and_then(|r| r);
            this.update(cx, |this, cx| {
                let error = result.err();
                this.apply_codex_state(CodexState::SignedOut(error), cx);
            })
            .ok();
        })
        .detach();
    }

    fn save_codex_model(&mut self, model: String, cx: &mut Context<Self>) {
        if let Some(mut key) = stored_key(cx, ProviderKind::ChatGpt) {
            key.default_chat_model = model;
            self.persist(&key, cx);
        }
    }

    /// Ajusta el modelo por defecto de la cuenta cuando llega la lista de modelos.
    fn apply_codex_default(&mut self, cx: &mut Context<Self>) {
        let Some(mut key) = stored_key(cx, ProviderKind::ChatGpt) else {
            return;
        };
        let ids: Vec<String> = ModelCatalog::global(cx)
            .read(cx)
            .models(ProviderKind::ChatGpt)
            .iter()
            .map(|m| m.id.clone())
            .collect();
        let image_ok = key
            .default_image_model
            .as_ref()
            .is_some_and(|m| ids.contains(m));
        if !ids.is_empty() && !image_ok {
            key.default_image_model = Some(ids[0].clone());
            self.persist(&key, cx);
        }
        if !ids.is_empty() && !ids.contains(&key.default_chat_model) {
            key.default_chat_model = ids[0].clone();
            self.persist(&key, cx);
            let model = Some(key.default_chat_model.clone());
            self.codex_picker.update(cx, |picker, cx| {
                picker.set(Some(ProviderKind::ChatGpt), model, cx)
            });
        }
    }

    fn render_codex(&self, cx: &mut Context<Self>) -> gpui::Div {
        let kind = ProviderKind::ChatGpt;
        let color = theme::provider(kind);
        let status = match &self.codex {
            CodexState::Checking => Some((theme::muted(), "Comprobando…".to_string())),
            CodexState::Unavailable(_) => {
                Some((theme::danger(), "Codex no disponible".to_string()))
            }
            CodexState::SignedOut(_) => None,
            CodexState::LoggingIn(_) => {
                Some((theme::accent(), "Esperando al navegador…".to_string()))
            }
            CodexState::SignedIn(_) => Some((theme::success(), "Conectado".to_string())),
        };
        let header = div()
            .flex()
            .items_center()
            .gap_2()
            .h(px(36.))
            .px(px(12.))
            .bg(theme::panel())
            .child(provider_dot(kind, 9.))
            .child(section_title(kind.label()))
            .children(status.map(|(color, text)| {
                div()
                    .ml(px(6.))
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .text_size(px(12.))
                    .text_color(color)
                    .child(div().size(px(6.)).rounded_full().bg(color))
                    .child(text)
            }));

        let account = match &self.codex {
            CodexState::Checking => settings_row(icon::USER, "Cuenta"),
            CodexState::Unavailable(error) => settings_row(icon::USER, "Cuenta")
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(12.))
                        .text_color(theme::danger())
                        .child(error.clone()),
                )
                .child(
                    icon_button(
                        "codex-retry",
                        icon::REFRESH,
                        cx.listener(|this, _, _, cx| this.check_codex(cx)),
                    )
                    .tooltip(tooltip("Reintentar")),
                ),
            CodexState::SignedOut(error) => settings_row(icon::USER, "Cuenta")
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(12.))
                        .text_color(theme::danger())
                        .children(error.clone()),
                )
                .child(
                    styled_button(
                        "codex-connect",
                        "Conectar",
                        color,
                        cx.listener(|this, _, _, cx| this.connect_codex(cx)),
                    )
                    .tooltip(tooltip("Iniciar sesión con ChatGPT en el navegador")),
                ),
            CodexState::LoggingIn(_) => settings_row(icon::USER, "Cuenta")
                .child(div().flex_1())
                .child(
                    icon_button(
                        "codex-cancel",
                        icon::CLOSE,
                        cx.listener(|this, _, _, cx| this.cancel_codex_login(cx)),
                    )
                    .tooltip(tooltip("Cancelar")),
                ),
            CodexState::SignedIn(info) => settings_row(icon::USER, "Cuenta")
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .gap_2()
                        .text_size(px(13.))
                        .child(
                            div()
                                .truncate()
                                .child(info.email.clone().unwrap_or_else(|| "ChatGPT".into())),
                        )
                        .child(
                            div()
                                .px(px(6.))
                                .h(px(18.))
                                .flex()
                                .items_center()
                                .rounded(px(theme::RADIUS_SM))
                                .border_1()
                                .border_color(theme::border_strong())
                                .text_size(px(11.))
                                .text_color(theme::muted())
                                .child(info.plan.clone()),
                        ),
                )
                .child(
                    icon_button(
                        "codex-disconnect",
                        icon::SIGN_OUT,
                        cx.listener(|this, _, _, cx| this.disconnect_codex(cx)),
                    )
                    .tooltip(tooltip("Desconectar")),
                ),
        };

        div()
            .flex()
            .flex_col()
            .rounded(px(theme::RADIUS_LG))
            .border_1()
            .border_color(theme::border())
            .bg(theme::bg())
            .overflow_hidden()
            .child(header)
            .child(account)
            .when(matches!(self.codex, CodexState::SignedIn(_)), |d| {
                let extensions = cx
                    .global::<crate::db::Db>()
                    .setting(crate::providers::codex::EXTENSIONS_KEY)
                    .as_deref()
                    == Some("on");
                d.child(settings_row(icon::CHAT, "Chat y código").child(self.codex_picker.clone()))
                    .child(
                        settings_row(icon::TOOL, "Extensiones")
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(px(12.))
                                    .text_color(theme::faint())
                                    .truncate()
                                    .child(if extensions {
                                        "Con skills, plugins y MCP de tu Codex (más lento)"
                                    } else {
                                        "Sin skills, plugins ni MCP de tu Codex (más rápido)"
                                    }),
                            )
                            .child(
                                checkbox(
                                    "codex-extensions",
                                    extensions,
                                    theme::provider(ProviderKind::ChatGpt),
                                    cx.listener(move |_, _, _, cx| {
                                        let _ = cx.global::<crate::db::Db>().set_setting(
                                            crate::providers::codex::EXTENSIONS_KEY,
                                            if extensions { "off" } else { "on" },
                                        );
                                        cx.notify();
                                    }),
                                )
                                .tooltip(tooltip(if extensions {
                                    "Activadas: cada turno carga tus skills, plugins y servidores MCP"
                                } else {
                                    "Desactivadas: las skills del propio proyecto sí se usan"
                                })),
                            ),
                    )
            })
            .child(
                settings_row(icon::KEY, "Credenciales").child(
                    div()
                        .flex_1()
                        .text_size(px(12.))
                        .text_color(theme::faint())
                        .child("Las gestiona Codex; Nexo no las guarda."),
                ),
            )
    }
}

// ------------------------------------------------------------------ cuenta de Google

/// Estado de la cuenta de Google (a través de Antigravity CLI).
enum GoogleState {
    Checking,
    Unavailable(String),
    SignedOut(Option<String>),
    LoggingIn,
    /// Antigravity tiene sesión pero el usuario la desconectó de Nexo.
    Paused(antigravity::AccountInfo),
    SignedIn(antigravity::AccountInfo),
}

impl SettingsView {
    fn set_google_row(&mut self, enabled: bool, cx: &mut Context<Self>) {
        let kind = ProviderKind::GoogleAccount;
        let existing = stored_key(cx, kind);
        if existing.is_none() && !enabled {
            return;
        }
        let key = ProviderKey {
            provider: kind,
            api_key: String::new(),
            default_chat_model: existing
                .as_ref()
                .map(|k| k.default_chat_model.clone())
                .unwrap_or_else(|| kind.suggested_chat_model().to_string()),
            default_image_model: None,
            enabled,
        };
        if existing.as_ref().map(|k| k.enabled) != Some(enabled) {
            self.persist(&key, cx);
        }
        ModelCatalog::global(cx).update(cx, |catalog, cx| {
            if enabled {
                catalog.refresh(kind, String::new(), cx);
            } else {
                catalog.forget(kind, cx);
            }
        });
        let model = stored_key(cx, kind).map(|k| k.default_chat_model);
        self.google_picker
            .update(cx, |picker, cx| picker.set(Some(kind), model, cx));
    }

    fn apply_google_state(&mut self, state: GoogleState, cx: &mut Context<Self>) {
        // Con sesión en Antigravity se conecta sola, salvo que el usuario la
        // hubiera desconectado de Nexo.
        let state = match state {
            GoogleState::SignedIn(info)
                if stored_key(cx, ProviderKind::GoogleAccount).is_some_and(|k| !k.enabled) =>
            {
                GoogleState::Paused(info)
            }
            other => other,
        };
        match &state {
            GoogleState::SignedIn(_) => self.set_google_row(true, cx),
            GoogleState::SignedOut(_) => self.set_google_row(false, cx),
            _ => {}
        }
        self.google = state;
        cx.notify();
    }

    /// Comprueba si Antigravity tiene una sesión de Google iniciada.
    fn check_google(&mut self, cx: &mut Context<Self>) {
        self.google = GoogleState::Checking;
        let task = crate::tokio_handle(cx).spawn(antigravity::account());
        cx.spawn(async move |this, cx| {
            let result = task.await.map_err(|e| e.to_string()).and_then(|r| r);
            this.update(cx, |this, cx| {
                let state = match result {
                    Ok(antigravity::AccountStatus::SignedIn(info)) => GoogleState::SignedIn(info),
                    Ok(antigravity::AccountStatus::SignedOut(_)) => GoogleState::SignedOut(None),
                    Err(error) => GoogleState::Unavailable(error),
                };
                this.apply_google_state(state, cx);
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// Antigravity abre la página oficial de Google y espera a que termine el login.
    fn connect_google(&mut self, cx: &mut Context<Self>) {
        if let GoogleState::Paused(info) = &self.google {
            let info = info.clone();
            self.google = GoogleState::SignedIn(info);
            self.set_google_row(true, cx);
            cx.notify();
            return;
        }
        self.google = GoogleState::LoggingIn;
        let task = crate::tokio_handle(cx).spawn(antigravity::login());
        cx.spawn(async move |this, cx| {
            let result = task.await.map_err(|e| e.to_string()).and_then(|r| r);
            this.update(cx, |this, cx| {
                // Si el usuario canceló mientras tanto, se ignora el resultado.
                if !matches!(this.google, GoogleState::LoggingIn) {
                    return;
                }
                let state = match result {
                    Ok(info) => GoogleState::SignedIn(info),
                    Err(error) => GoogleState::SignedOut(Some(error)),
                };
                this.apply_google_state(state, cx);
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn cancel_google_login(&mut self, cx: &mut Context<Self>) {
        crate::tokio_handle(cx).spawn(antigravity::cancel_login());
        self.apply_google_state(GoogleState::SignedOut(None), cx);
    }

    /// Desconecta la cuenta de Nexo; la sesión de Antigravity sigue abierta.
    fn disconnect_google(&mut self, cx: &mut Context<Self>) {
        if let GoogleState::SignedIn(info) = &self.google {
            let info = info.clone();
            self.set_google_row(false, cx);
            self.google = GoogleState::Paused(info);
            cx.notify();
        }
    }

    fn save_google_model(&mut self, model: String, cx: &mut Context<Self>) {
        if let Some(mut key) = stored_key(cx, ProviderKind::GoogleAccount) {
            key.default_chat_model = model;
            self.persist(&key, cx);
        }
    }

    /// Ajusta el modelo por defecto cuando llega la lista de modelos de la cuenta.
    fn apply_google_default(&mut self, cx: &mut Context<Self>) {
        let kind = ProviderKind::GoogleAccount;
        let Some(mut key) = stored_key(cx, kind) else {
            return;
        };
        let ids: Vec<String> = ModelCatalog::global(cx)
            .read(cx)
            .models(kind)
            .iter()
            .map(|m| m.id.clone())
            .collect();
        if !ids.is_empty() && !ids.contains(&key.default_chat_model) {
            key.default_chat_model = ids[0].clone();
            self.persist(&key, cx);
            let model = Some(key.default_chat_model.clone());
            self.google_picker
                .update(cx, |picker, cx| picker.set(Some(kind), model, cx));
        }
    }

    fn render_google(&self, cx: &mut Context<Self>) -> gpui::Div {
        let kind = ProviderKind::GoogleAccount;
        let color = theme::provider(kind);
        let status = match &self.google {
            GoogleState::Checking => Some((theme::muted(), "Comprobando…")),
            GoogleState::Unavailable(_) => Some((theme::danger(), "Antigravity no disponible")),
            GoogleState::SignedOut(_) => None,
            GoogleState::LoggingIn => Some((theme::accent(), "Esperando al navegador…")),
            GoogleState::Paused(_) => Some((theme::muted(), "Desconectada de Nexo")),
            GoogleState::SignedIn(_) => Some((theme::success(), "Conectado")),
        };
        let header = div()
            .flex()
            .items_center()
            .gap_2()
            .h(px(36.))
            .px(px(12.))
            .bg(theme::panel())
            .child(provider_dot(kind, 9.))
            .child(section_title(kind.label()))
            .children(status.map(|(color, text)| {
                div()
                    .ml(px(6.))
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .text_size(px(12.))
                    .text_color(color)
                    .child(div().size(px(6.)).rounded_full().bg(color))
                    .child(text)
            }));

        let note = |text: String, color| {
            div()
                .flex_1()
                .min_w_0()
                .text_size(px(12.))
                .text_color(color)
                .child(text)
        };
        let plan_badge = |info: &antigravity::AccountInfo| {
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .gap_2()
                .text_size(px(13.))
                .child(div().truncate().child("Cuenta de Google"))
                .children(info.plan.clone().map(|plan| {
                    div()
                        .px(px(6.))
                        .h(px(18.))
                        .flex()
                        .items_center()
                        .rounded(px(theme::RADIUS_SM))
                        .border_1()
                        .border_color(theme::border_strong())
                        .text_size(px(11.))
                        .text_color(theme::muted())
                        .child(plan)
                }))
        };
        let connect = |label: &'static str, hint: &'static str, cx: &mut Context<Self>| {
            styled_button(
                "google-connect",
                label,
                color,
                cx.listener(|this, _, _, cx| this.connect_google(cx)),
            )
            .tooltip(tooltip(hint))
        };
        let account = settings_row(icon::USER, "Cuenta");
        let account = match &self.google {
            GoogleState::Checking => account,
            GoogleState::Unavailable(error) => account
                .child(note(error.clone(), theme::danger()))
                .child(
                    icon_button(
                        "google-retry",
                        icon::REFRESH,
                        cx.listener(|this, _, _, cx| this.check_google(cx)),
                    )
                    .tooltip(tooltip("Reintentar")),
                ),
            GoogleState::SignedOut(error) => account
                .child(note(error.clone().unwrap_or_default(), theme::danger()))
                .child(connect(
                    "Conectar",
                    "Iniciar sesión con Google en el navegador (lo hace Antigravity)",
                    cx,
                )),
            GoogleState::LoggingIn => account.child(div().flex_1()).child(
                icon_button(
                    "google-cancel",
                    icon::CLOSE,
                    cx.listener(|this, _, _, cx| this.cancel_google_login(cx)),
                )
                .tooltip(tooltip("Cancelar")),
            ),
            GoogleState::Paused(info) => account.child(plan_badge(info)).child(connect(
                "Conectar",
                "Volver a usar la cuenta de Google en Nexo",
                cx,
            )),
            GoogleState::SignedIn(info) => account.child(plan_badge(info)).child(
                icon_button(
                    "google-disconnect",
                    icon::SIGN_OUT,
                    cx.listener(|this, _, _, cx| this.disconnect_google(cx)),
                )
                .tooltip(tooltip(
                    "Desconectar de Nexo (la sesión de Antigravity sigue abierta)",
                )),
            ),
        };

        div()
            .flex()
            .flex_col()
            .rounded(px(theme::RADIUS_LG))
            .border_1()
            .border_color(theme::border())
            .bg(theme::bg())
            .overflow_hidden()
            .child(header)
            .child(account)
            .when(matches!(self.google, GoogleState::SignedIn(_)), |d| {
                d.child(
                    settings_row(icon::CHAT, "Chat y código").child(self.google_picker.clone()),
                )
            })
            .child(
                settings_row(icon::KEY, "Credenciales").child(
                    div()
                        .flex_1()
                        .text_size(px(12.))
                        .text_color(theme::faint())
                        .child("Las gestiona Antigravity CLI de Google; Nexo no las guarda."),
                ),
            )
    }
}
