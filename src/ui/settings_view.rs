//! Ajustes / Claves: el usuario sólo introduce las API keys; los modelos se
//! cargan automáticamente de cada proveedor (lo que sirve de test de conexión)
//! y los modelos por defecto se eligen de esa lista.

use gpui::{App, Context, Entity, EventEmitter, SharedString, Window, div, prelude::*, px};

use crate::db::Db;
use crate::db::models::{ProviderKey, ProviderKind};
use crate::providers::{Cancel, chatgpt_auth};
use crate::ui::app_shell::{
    CatalogState, ModelCatalog, ModelPicked, ModelPicker, ModelUse, TextInput, TextSubmitted,
    checkbox, icon, icon_button, icon_fill_button, icon_glyph, provider_dot, section_title,
    styled_button, theme, tooltip,
};
use crate::ui::usage::manage_usage_link;

/// Ajuste que recuerda que ya se avisó de que se gasta el plan de ChatGPT.
const WELCOME_SEEN: &str = "chatgpt.welcome_seen";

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
    chatgpt: ChatGptState,
    chatgpt_picker: Entity<ModelPicker>,
    /// Aviso de la primera vez que Nexo puede gastar el plan.
    chatgpt_welcome: bool,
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
            this.apply_chatgpt_default(cx);
        })
        .detach();

        let chatgpt_model = stored_key(cx, ProviderKind::ChatGpt).map(|k| k.default_chat_model);
        let chatgpt_picker = cx.new(|cx| {
            let mut picker = ModelPicker::new("settings-chat-chatgpt", ModelUse::Any, 380., cx);
            picker.set(Some(ProviderKind::ChatGpt), chatgpt_model, cx);
            picker
        });
        cx.subscribe(&chatgpt_picker, |this, _, event: &ModelPicked, cx| {
            this.save_chatgpt_model(event.id.clone(), cx)
        })
        .detach();

        let chatgpt = ChatGptState::local(None);
        let chatgpt_welcome =
            chatgpt.uses_plan() && cx.global::<Db>().setting(WELCOME_SEEN).is_none();
        Self {
            forms,
            chatgpt,
            chatgpt_picker,
            chatgpt_welcome,
        }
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
            .child(self.render_chatgpt(cx))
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
            .relative()
            .size_full()
            .child(
                div()
                    .id("settings-scroll")
                    .size_full()
                    .overflow_y_scroll()
                    .child(column),
            )
            .when(self.chatgpt_welcome, |d| {
                d.child(self.render_chatgpt_welcome(cx))
            })
    }
}

// ------------------------------------------------------------------ cuenta de ChatGPT

/// Estado de la sesión con la cuenta de ChatGPT.
enum ChatGptState {
    SignedOut {
        error: Option<String>,
        /// Correo de la cuenta con la que se entró la última vez.
        remembered: Option<String>,
    },
    LoggingIn(Cancel),
    SigningOut,
    SignedIn(chatgpt_auth::AccountInfo),
}

impl ChatGptState {
    /// Lo que dice la sesión guardada; no usa la red.
    fn local(error: Option<String>) -> Self {
        let signed_out = |error| ChatGptState::SignedOut {
            error,
            remembered: chatgpt_auth::remembered_account(),
        };
        match chatgpt_auth::account() {
            Ok(Some(account)) => ChatGptState::SignedIn(account),
            Ok(None) => signed_out(error),
            Err(read) => signed_out(Some(error.unwrap_or(read))),
        }
    }

    fn uses_plan(&self) -> bool {
        matches!(self, ChatGptState::SignedIn(account) if account.plan_enabled)
    }
}

/// Activa la cuenta de ChatGPT como proveedor sólo si la sesión permite gastar el
/// plan.
fn set_chatgpt_row(cx: &App, usable: bool) -> Result<(), String> {
    let kind = ProviderKind::ChatGpt;
    let existing = stored_key(cx, kind);
    if existing.as_ref().map_or(!usable, |k| k.enabled == usable) {
        return Ok(());
    }
    let key = ProviderKey {
        provider: kind,
        api_key: String::new(),
        default_chat_model: existing.map_or_else(
            || kind.suggested_chat_model().to_string(),
            |k| k.default_chat_model,
        ),
        default_image_model: None,
        enabled: usable,
    };
    cx.global::<Db>().upsert_provider_key(&key)
}

/// Al arrancar, antes de cargar modelos. Una cuenta conectada con Codex en una
/// versión anterior no tiene sesión propia y queda desactivada.
pub fn sync_chatgpt_row(cx: &App) {
    let usable = ChatGptState::local(None).uses_plan();
    if let Err(error) = set_chatgpt_row(cx, usable) {
        eprintln!("No se pudo actualizar la cuenta de ChatGPT: {error}");
    }
}

impl SettingsView {
    /// La sesión puede haber caducado mientras se usaba: se vuelve a leer al
    /// entrar en Ajustes.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        if matches!(
            self.chatgpt,
            ChatGptState::LoggingIn(_) | ChatGptState::SigningOut
        ) {
            return;
        }
        let previous = match &mut self.chatgpt {
            ChatGptState::SignedOut { error, .. } => error.take(),
            _ => None,
        };
        let state = ChatGptState::local(previous);
        let was_active = stored_key(cx, ProviderKind::ChatGpt).is_some_and(|k| k.enabled);
        if was_active == state.uses_plan() {
            self.chatgpt = state;
            cx.notify();
        } else {
            self.apply_chatgpt_state(state, cx);
        }
    }

    /// Muestra el estado y deja el proveedor, sus modelos y el aviso a juego.
    fn apply_chatgpt_state(&mut self, state: ChatGptState, cx: &mut Context<Self>) {
        let usable = state.uses_plan();
        self.chatgpt = state;
        if let Err(error) = set_chatgpt_row(cx, usable) {
            self.chatgpt = ChatGptState::SignedOut {
                error: Some(error),
                remembered: chatgpt_auth::remembered_account(),
            };
            cx.notify();
            return;
        }
        ModelCatalog::global(cx).update(cx, |catalog, cx| {
            if usable {
                catalog.refresh(ProviderKind::ChatGpt, String::new(), cx);
            } else {
                catalog.forget(ProviderKind::ChatGpt, cx);
            }
        });
        let model = stored_key(cx, ProviderKind::ChatGpt).map(|k| k.default_chat_model);
        self.chatgpt_picker.update(cx, |picker, cx| {
            picker.set(Some(ProviderKind::ChatGpt), model, cx)
        });
        self.chatgpt_welcome = usable && cx.global::<Db>().setting(WELCOME_SEEN).is_none();
        cx.emit(SettingsSaved);
        cx.notify();
    }

    /// Abre la página de OpenAI para iniciar sesión y espera a que el navegador
    /// vuelva.
    fn connect_chatgpt(&mut self, ask_consent: bool, cx: &mut Context<Self>) {
        let cancel = Cancel::default();
        self.chatgpt = ChatGptState::LoggingIn(cancel.clone());
        let tokio = crate::tokio_handle(cx);
        let prepare = tokio.spawn(chatgpt_auth::prepare_login(ask_consent));
        cx.spawn(async move |this, cx| {
            let failed = match prepare.await.map_err(|e| e.to_string()).and_then(|r| r) {
                Ok(pending) => {
                    let opened = this.update(cx, |_, cx| {
                        let open = !cancel.is_cancelled();
                        if open {
                            cx.open_url(&pending.url);
                        }
                        open
                    });
                    if !matches!(opened, Ok(true)) {
                        return;
                    }
                    tokio
                        .spawn(pending.wait(cancel.clone()))
                        .await
                        .map_err(|e| e.to_string())
                        .and_then(|r| r)
                        .err()
                }
                Err(error) => Some(error),
            };
            this.update(cx, |this, cx| {
                // Si se canceló, la pantalla ya se actualizó entonces.
                if !cancel.is_cancelled() {
                    this.apply_chatgpt_state(ChatGptState::local(failed), cx);
                }
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn cancel_chatgpt_login(&mut self, cx: &mut Context<Self>) {
        if let ChatGptState::LoggingIn(cancel) = &self.chatgpt {
            cancel.cancel();
        }
        self.apply_chatgpt_state(ChatGptState::local(None), cx);
    }

    fn disconnect_chatgpt(&mut self, cx: &mut Context<Self>) {
        self.chatgpt = ChatGptState::SigningOut;
        let task = crate::tokio_handle(cx).spawn(chatgpt_auth::sign_out());
        cx.spawn(async move |this, cx| {
            let result = task.await.map_err(|e| e.to_string()).and_then(|r| r);
            this.update(cx, |this, cx| {
                // El aviso (revocación sin confirmar) o el fallo se muestran.
                let message = result.unwrap_or_else(Some);
                this.apply_chatgpt_state(ChatGptState::local(message), cx);
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// Olvida la cuenta anterior y abre el inicio de sesión desde cero.
    fn use_other_chatgpt_account(&mut self, cx: &mut Context<Self>) {
        let task = crate::tokio_handle(cx).spawn(chatgpt_auth::forget_account());
        cx.spawn(async move |this, cx| {
            let result = task.await.map_err(|e| e.to_string()).and_then(|r| r);
            this.update(cx, |this, cx| match result {
                Ok(()) => this.connect_chatgpt(false, cx),
                Err(error) => this.apply_chatgpt_state(ChatGptState::local(Some(error)), cx),
            })
            .ok();
        })
        .detach();
    }

    fn save_chatgpt_model(&mut self, model: String, cx: &mut Context<Self>) {
        if let Some(mut key) = stored_key(cx, ProviderKind::ChatGpt) {
            key.default_chat_model = model;
            self.persist(&key, cx);
        }
    }

    /// Cuando llega la lista de modelos de la cuenta, sustituye un modelo por
    /// defecto que no esté en ella.
    fn apply_chatgpt_default(&mut self, cx: &mut Context<Self>) {
        let kind = ProviderKind::ChatGpt;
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
            self.chatgpt_picker
                .update(cx, |picker, cx| picker.set(Some(kind), model, cx));
        }
    }

    fn dismiss_chatgpt_welcome(&mut self, cx: &mut Context<Self>) {
        if let Err(error) = cx.global::<Db>().set_setting(WELCOME_SEEN, "1") {
            eprintln!("No se pudo guardar el ajuste: {error}");
        }
        self.chatgpt_welcome = false;
        cx.notify();
    }

    fn render_chatgpt(&self, cx: &mut Context<Self>) -> gpui::Div {
        let kind = ProviderKind::ChatGpt;
        let color = theme::provider(kind);
        let (models_error, loading) = match ModelCatalog::global(cx).read(cx).state(kind) {
            Some(CatalogState::Failed(error)) => (Some(error.clone()), false),
            Some(CatalogState::Loading) => (None, true),
            _ => (None, false),
        };
        let status = match &self.chatgpt {
            ChatGptState::SignedOut { .. } => None,
            ChatGptState::LoggingIn(_) => Some((theme::accent(), "Esperando al navegador…")),
            ChatGptState::SigningOut => Some((theme::muted(), "Cerrando la sesión…")),
            ChatGptState::SignedIn(account) if !account.plan_enabled => {
                Some((theme::danger(), "Falta autorizar el plan"))
            }
            ChatGptState::SignedIn(_) if loading => Some((theme::muted(), "Cargando modelos…")),
            ChatGptState::SignedIn(_) if models_error.is_some() => Some((theme::danger(), "Error")),
            ChatGptState::SignedIn(_) => Some((theme::success(), "Conectado")),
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

        let note = |text: String, color: gpui::Rgba| {
            div()
                .flex_1()
                .min_w_0()
                .text_size(px(12.))
                .line_height(px(18.))
                .text_color(color)
                .child(text)
        };
        let email = |account: &chatgpt_auth::AccountInfo| {
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(px(13.))
                .child(account.email.clone().unwrap_or_else(|| "ChatGPT".into()))
        };
        let disconnect = |cx: &mut Context<Self>| {
            icon_button(
                "chatgpt-disconnect",
                icon::SIGN_OUT,
                cx.listener(|this, _, _, cx| this.disconnect_chatgpt(cx)),
            )
            .tooltip(tooltip("Cerrar sesión"))
        };
        let account = settings_row(icon::USER, "Cuenta");
        let account = match &self.chatgpt {
            ChatGptState::SignedOut { error, remembered } => account
                .child(match (error, remembered) {
                    (Some(error), _) => note(error.clone(), theme::danger()),
                    (None, Some(email)) => note(email.clone(), theme::muted()),
                    (None, None) => note(
                        "Usa tu plan de ChatGPT en Chat y Código, sin API key".into(),
                        theme::muted(),
                    ),
                })
                .when(remembered.is_some(), |d| {
                    d.child(
                        div()
                            .id("chatgpt-other")
                            .flex_shrink_0()
                            .cursor_pointer()
                            .text_size(px(12.))
                            .text_color(theme::accent())
                            .child("Usar otra cuenta")
                            .on_click(
                                cx.listener(|this, _, _, cx| this.use_other_chatgpt_account(cx)),
                            ),
                    )
                })
                .child(styled_button(
                    "chatgpt-connect",
                    "Continuar con ChatGPT",
                    color,
                    cx.listener(|this, _, _, cx| this.connect_chatgpt(false, cx)),
                )),
            ChatGptState::LoggingIn(_) => account
                .child(note(
                    "Termina de iniciar sesión en el navegador".into(),
                    theme::muted(),
                ))
                .child(
                    icon_button(
                        "chatgpt-cancel",
                        icon::CLOSE,
                        cx.listener(|this, _, _, cx| this.cancel_chatgpt_login(cx)),
                    )
                    .tooltip(tooltip("Cancelar")),
                ),
            ChatGptState::SigningOut => account,
            ChatGptState::SignedIn(info) if info.plan_enabled => {
                account.child(email(info)).child(disconnect(cx))
            }
            ChatGptState::SignedIn(info) => account
                .child(email(info))
                .child(
                    styled_button(
                        "chatgpt-authorize",
                        "Autorizar el plan",
                        color,
                        cx.listener(|this, _, _, cx| this.connect_chatgpt(true, cx)),
                    )
                    .tooltip(tooltip("Vuelve a abrir OpenAI para dar el permiso")),
                )
                .child(disconnect(cx)),
        };

        let active = self.chatgpt.uses_plan();
        div()
            .flex()
            .flex_col()
            .rounded(px(theme::RADIUS_LG))
            .border_1()
            .border_color(theme::border())
            .bg(theme::bg())
            .overflow_hidden()
            .child(header)
            .children(models_error.filter(|_| active).map(error_row))
            .child(account)
            .when(active, |d| {
                d.child(
                    settings_row(icon::CHAT, "Chat y código").child(self.chatgpt_picker.clone()),
                )
                .child(
                    settings_row(icon::CHART, "Uso")
                        .child(note("Usando tu plan de ChatGPT".into(), theme::muted()))
                        .child(manage_usage_link("plan-settings")),
                )
            })
            .child(settings_row(icon::KEY, "Credenciales").child(note(
                if cfg!(windows) {
                    "La sesión se guarda en este equipo, cifrada por Windows".into()
                } else {
                    "La sesión se guarda en este equipo, legible sólo por tu usuario".into()
                },
                theme::faint(),
            )))
    }

    fn render_chatgpt_welcome(&self, cx: &mut Context<Self>) -> gpui::Div {
        div()
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .occlude()
            .flex()
            .items_center()
            .justify_center()
            .bg(theme::tint(theme::bg(), 0.85))
            .child(
                div()
                    .w(px(400.))
                    .flex()
                    .flex_col()
                    .gap(px(12.))
                    .p(px(20.))
                    .rounded(px(theme::RADIUS_LG))
                    .border_1()
                    .border_color(theme::border_strong())
                    .bg(theme::panel())
                    .shadow_lg()
                    .child(section_title("Estás usando tu plan de ChatGPT"))
                    .child(
                        div()
                            .text_size(px(13.))
                            .line_height(px(20.))
                            .text_color(theme::muted())
                            .child(
                                "Las respuestas de Chat y Código con ChatGPT cuentan contra el \
                                 uso de tu plan. Puedes revisarlo cuando quieras en ChatGPT.",
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(manage_usage_link("plan-welcome"))
                            .child(styled_button(
                                "chatgpt-welcome-ok",
                                "Entendido",
                                theme::accent(),
                                cx.listener(|this, _, _, cx| this.dismiss_chatgpt_welcome(cx)),
                            )),
                    ),
            )
    }
}
