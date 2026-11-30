//! Modo Imágenes: galería local (SQLite) con el compositor fijo abajo, una
//! barra lateral de opciones que cambia según el modelo elegido y un visor con
//! acciones sobre cada imagen (reutilizar, editar, variar, ampliar…).
//! Las imágenes se guardan en `Documentos/Nexo/imagenes/`.

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use gpui::{
    Animation, AnimationExt, AnyElement, App, Bounds, ClickEvent, ClipboardItem, Context,
    CursorStyle, Entity, EventEmitter, ExternalPaths, FocusHandle, KeyDownEvent, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, ObjectFit, PathPromptOptions, Pixels, Point,
    Rgba, SharedString, Window, canvas, div, img, prelude::*, px, relative,
};

use crate::AppPaths;
use crate::db::models::{GeneratedImage, ProviderKind};
use crate::db::{Db, new_id};
use crate::providers::image_options::{
    COUNT, ImageFeatures, ImageOption, ImageOptionValues, NEGATIVE, OptionGroup, OptionLayout,
    SEED, STYLE, enhance_prompt, estimated_cost, image_features, image_option_groups,
    resolve_values, style_suffix, upscale_values,
};
use crate::providers::{ImageOutput, ImageRequest, ImageSize, create_provider};
use crate::tools::chat_artifacts::{ImageLineage, save_generated_image_with};
use crate::ui::app_shell::{
    ModelSelection, ModelUse, TextHistory, TextInput, TextSubmitted, icon, icon_button,
    icon_glyph, panel_header, provider_dot, theme, tooltip,
};
use crate::ui::code_widgets::{enter, spinner};
use crate::ui::usage::{AccountUsage, UsageButton};

const OPTIONS_KEY: &str = "images.options";
const SIDEBAR_KEY: &str = "images.sidebar";
const CARD_KEY: &str = "images.card";
const HISTORY_KEY: &str = "images.history";
const MAX_HISTORY: usize = 50;
const IMAGE_EXTENSIONS: [&str; 4] = ["png", "jpg", "jpeg", "webp"];

/// La vista pide al shell que adjunte una imagen al próximo mensaje del chat.
pub struct SendImageToChat(pub PathBuf);

/// Imagen arrastrada desde la galería (al chat o al compositor).
#[derive(Clone)]
pub struct DraggedImage {
    pub id: String,
    pub path: PathBuf,
}

impl Render for DraggedImage {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size(px(72.))
            .rounded(px(theme::RADIUS_LG))
            .border_1()
            .border_color(theme::border_strong())
            .bg(theme::panel())
            .shadow_lg()
            .overflow_hidden()
            .opacity(0.9)
            .child(
                img(self.path.clone())
                    .size_full()
                    .object_fit(ObjectFit::Cover),
            )
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CardSize {
    Small,
    Medium,
    Large,
}

impl CardSize {
    const ALL: [CardSize; 3] = [CardSize::Small, CardSize::Medium, CardSize::Large];

    fn width(self) -> f32 {
        match self {
            CardSize::Small => 160.,
            CardSize::Medium => 220.,
            CardSize::Large => 300.,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            CardSize::Small => "s",
            CardSize::Medium => "m",
            CardSize::Large => "l",
        }
    }

    fn label(self) -> &'static str {
        match self {
            CardSize::Small => "S",
            CardSize::Medium => "M",
            CardSize::Large => "L",
        }
    }

    fn parse(value: &str) -> Self {
        match value {
            "s" => CardSize::Small,
            "l" => CardSize::Large,
            _ => CardSize::Medium,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum GalleryFilter {
    All,
    Favorites,
    Provider(ProviderKind),
}

/// Imagen de referencia del próximo envío.
struct Reference {
    path: PathBuf,
    /// Imagen de la galería de la que viene (para registrar el origen).
    gallery_id: Option<String>,
    /// Máscara PNG (zona a cambiar) pintada en el visor.
    mask: Option<Vec<u8>>,
}

/// Zona pintada sobre la imagen del visor (coordenadas normalizadas 0..1).
struct Paint {
    strokes: Vec<Vec<(f32, f32)>>,
    /// Radio del pincel como fracción del ancho de la imagen.
    brush: f32,
    drawing: bool,
}

const BRUSHES: [(f32, &str); 3] = [(0.025, "Fino"), (0.05, "Medio"), (0.09, "Grueso")];

struct Viewer {
    id: String,
    confirm_delete: bool,
    paint: Option<Paint>,
}

enum Status {
    Ok(String),
    Info(String),
    Error(String),
}

/// Quita una imagen de la galería. El archivo sólo se borra si nada más lo usa
/// (devuelve `true` si se conserva) y, si no se puede borrar, la imagen sigue en
/// la galería.
fn delete_gallery_image(db: &Db, id: &str, path: &str) -> Result<bool, String> {
    let kept = db.image_file_used_elsewhere(path, id)?;
    if !kept
        && let Err(e) = std::fs::remove_file(path)
        && e.kind() != std::io::ErrorKind::NotFound
    {
        return Err(format!("No se pudo borrar el archivo de la imagen: {e}"));
    }
    db.delete_generated_image(id)?;
    Ok(kept)
}

/// Trabajo de generación: desde el compositor, una variación o una ampliación.
struct Job {
    /// Prompt que se guarda con la imagen.
    prompt: String,
    /// Prompt que se envía al modelo.
    full_prompt: String,
    /// Opciones propias del modelo.
    options: ImageOptionValues,
    /// Opciones que se guardan para reutilizarlas.
    record: ImageOptionValues,
    count: usize,
    references: Vec<PathBuf>,
    mask: Option<Vec<u8>>,
    parent_id: Option<String>,
}

pub struct ImagesView {
    selection: Entity<ModelSelection>,
    prompt_input: Entity<TextInput>,
    negative_input: Entity<TextInput>,
    seed_input: Entity<TextInput>,
    search_input: Entity<TextInput>,
    /// Valores elegidos (se conservan entre modelos cuando siguen siendo válidos).
    chosen: ImageOptionValues,
    /// Proveedor y modelo efectivos, sus grupos de opciones y lo que admiten.
    target: Option<(ProviderKind, String)>,
    groups: Vec<OptionGroup>,
    features: ImageFeatures,
    sidebar_open: bool,
    /// Imágenes en curso (0 = inactivo) y etiqueta de su formato.
    generating: usize,
    generating_label: String,
    batch: u64,
    job: Option<tokio::task::AbortHandle>,
    enhancing: bool,
    status: Option<Status>,
    references: Vec<Reference>,
    history: Vec<String>,
    history_pos: Option<usize>,
    history_draft: String,
    gallery: Vec<GeneratedImage>,
    filter: GalleryFilter,
    card_size: CardSize,
    viewer: Option<Viewer>,
    viewer_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    focus: FocusHandle,
    /// Uso de la cuenta de ChatGPT.
    usage: Entity<UsageButton>,
}

impl EventEmitter<SendImageToChat> for ImagesView {}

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
        cx.subscribe(&prompt_input, |this, _, event: &TextHistory, cx| {
            this.browse_history(event.0, cx)
        })
        .detach();
        let negative_input = cx.new(|cx| TextInput::new(cx, "p. ej. texto, marcas de agua"));
        let seed_input = cx.new(|cx| TextInput::new(cx, "Aleatoria"));
        let search_input = cx.new(|cx| TextInput::new(cx, "Buscar por prompt o modelo"));
        cx.observe(&search_input, |_, _, cx| cx.notify()).detach();

        let db = cx.global::<Db>();
        let chosen = db
            .setting(OPTIONS_KEY)
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default();
        let sidebar_open = db.setting(SIDEBAR_KEY).as_deref() != Some("closed");
        let card_size = CardSize::parse(&db.setting(CARD_KEY).unwrap_or_default());
        let history = db
            .setting(HISTORY_KEY)
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default();
        let mut view = Self {
            selection,
            prompt_input,
            negative_input,
            seed_input,
            search_input,
            chosen,
            target: None,
            groups: Vec::new(),
            features: ImageFeatures::default(),
            sidebar_open,
            generating: 0,
            generating_label: String::new(),
            batch: 0,
            job: None,
            enhancing: false,
            status: None,
            references: Vec::new(),
            history,
            history_pos: None,
            history_draft: String::new(),
            gallery: Vec::new(),
            filter: GalleryFilter::All,
            card_size,
            viewer: None,
            viewer_bounds: Rc::new(Cell::new(None)),
            focus: cx.focus_handle(),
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
        self.reload_gallery(cx);
        cx.notify();
    }

    fn reload_gallery(&mut self, cx: &mut Context<Self>) {
        self.gallery = cx.global::<Db>().generated_images().unwrap_or_default();
        if let GalleryFilter::Provider(kind) = self.filter
            && !self.gallery.iter().any(|i| i.provider == kind.as_str())
        {
            self.filter = GalleryFilter::All;
        }
        if self
            .viewer
            .as_ref()
            .is_some_and(|v| !self.gallery.iter().any(|i| i.id == v.id))
        {
            self.viewer = None;
        }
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
            let kind = target.as_ref().map(|(k, _)| *k);
            let model = target.as_ref().map_or("", |(_, m)| m.as_str());
            self.groups = image_option_groups(kind, model);
            self.features = image_features(kind, model);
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
        self.negative_input.update(cx, |i, cx| i.set_text("", cx));
        self.seed_input.update(cx, |i, cx| i.set_text("", cx));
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

    fn set_status(&mut self, status: Status, cx: &mut Context<Self>) {
        self.status = Some(status);
        cx.notify();
    }

    // ------------------------------------------------------------- historial

    fn remember_prompt(&mut self, prompt: &str, cx: &mut Context<Self>) {
        self.history_pos = None;
        if self.history.last().map(String::as_str) == Some(prompt) {
            return;
        }
        self.history.retain(|p| p != prompt);
        self.history.push(prompt.to_string());
        if self.history.len() > MAX_HISTORY {
            self.history.remove(0);
        }
        if let Ok(json) = serde_json::to_string(&self.history) {
            let _ = cx.global::<Db>().set_setting(HISTORY_KEY, &json);
        }
    }

    /// ↑ recorre los prompts anteriores; ↓ vuelve hacia el texto que se escribía.
    fn browse_history(&mut self, step: i32, cx: &mut Context<Self>) {
        if self.history.is_empty() {
            return;
        }
        let next = match (self.history_pos, step < 0) {
            (None, true) => {
                self.history_draft = self.prompt_input.read(cx).text();
                Some(self.history.len() - 1)
            }
            (None, false) => return,
            (Some(pos), true) => Some(pos.saturating_sub(1)),
            (Some(pos), false) if pos + 1 < self.history.len() => Some(pos + 1),
            (Some(_), false) => None,
        };
        self.history_pos = next;
        let text = match next {
            Some(pos) => self.history[pos].clone(),
            None => std::mem::take(&mut self.history_draft),
        };
        self.prompt_input.update(cx, |input, cx| input.set_text(text, cx));
    }

    // ------------------------------------------------------------- generación

    fn generate(&mut self, cx: &mut Context<Self>) {
        if self.generating > 0 {
            return;
        }
        let prompt = self.prompt_input.read(cx).text().trim().to_string();
        if prompt.is_empty() {
            let message = if self.references.is_empty() {
                "Escribe un prompt"
            } else {
                "Escribe qué hacer con las imágenes de referencia"
            };
            self.set_status(Status::Error(message.into()), cx);
            return;
        }

        let mut options = self.values();
        let record = self.record_values(cx);
        let count = take_count(&mut options);
        let style = options.remove(STYLE).unwrap_or_default();
        let mut full_prompt = match style_suffix(&style) {
            Some(suffix) => format!("{prompt}\n\n{suffix}"),
            None => prompt.clone(),
        };
        if let Some(negative) = record.get(NEGATIVE) {
            full_prompt.push_str(&format!("\n\nEvita: {negative}."));
        }
        if let Some(seed) = record.get(SEED) {
            options.insert(SEED.into(), seed.clone());
        }
        let mask = self
            .references
            .first()
            .and_then(|r| r.mask.clone())
            .filter(|_| self.features.mask);
        self.remember_prompt(&prompt, cx);
        self.start(
            Job {
                prompt,
                full_prompt,
                options,
                record,
                count,
                references: self.references.iter().map(|r| r.path.clone()).collect(),
                mask,
                parent_id: self.references.first().and_then(|r| r.gallery_id.clone()),
            },
            cx,
        );
    }

    /// Opciones que se guardan con la imagen: las del modelo, las generales,
    /// lo que se pide evitar y la semilla.
    fn record_values(&self, cx: &App) -> ImageOptionValues {
        let mut record = self.values();
        let negative = self.negative_input.read(cx).text().trim().to_string();
        if !negative.is_empty() {
            record.insert(NEGATIVE.into(), negative);
        }
        let seed = self.seed_input.read(cx).text().trim().to_string();
        if self.features.seed && seed.parse::<i64>().is_ok() {
            record.insert(SEED.into(), seed);
        }
        record
    }

    /// Variaciones de una imagen de la galería con el modelo actual.
    fn variations(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(image) = self.image(id).cloned() else {
            return;
        };
        let mut options = self.values();
        let count = take_count(&mut options);
        options.remove(STYLE);
        let mut record = options.clone();
        record.insert(COUNT.into(), count.to_string());
        record.insert("action".into(), "variation".into());
        self.start(
            Job {
                full_prompt: format!(
                    "Crea una variación de la imagen adjunta: mantén el tema, el estilo y la \
                     paleta, pero cambia la composición, el encuadre o los detalles. Idea \
                     original: {}",
                    image.prompt
                ),
                prompt: image.prompt.clone(),
                options,
                record,
                count,
                references: vec![PathBuf::from(&image.file_path)],
                mask: None,
                parent_id: Some(image.id.clone()),
            },
            cx,
        );
    }

    /// Recrea la imagen a la mayor resolución que admite el modelo actual.
    fn upscale(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(image) = self.image(id).cloned() else {
            return;
        };
        let source_ratio = match (image.width, image.height) {
            (Some(w), Some(h)) if h > 0 => Some(w as f32 / h as f32),
            _ => None,
        };
        let mut options = upscale_values(&self.groups, &self.chosen, source_ratio);
        options.remove(COUNT);
        options.remove(STYLE);
        let mut record = options.clone();
        record.insert("action".into(), "upscale".into());
        self.start(
            Job {
                full_prompt: "Recrea exactamente la imagen adjunta con más resolución, nitidez \
                     y detalle fino. No cambies la composición, los colores, las personas, el \
                     texto ni ningún elemento."
                    .into(),
                prompt: image.prompt.clone(),
                options,
                record,
                count: 1,
                references: vec![PathBuf::from(&image.file_path)],
                mask: None,
                parent_id: Some(image.id.clone()),
            },
            cx,
        );
    }

    fn start(&mut self, job: Job, cx: &mut Context<Self>) {
        if self.generating > 0 {
            self.set_status(Status::Info("Espera a que termine la generación en curso".into()), cx);
            return;
        }
        let (kind, api_key, model) = match self.selection.read(cx).resolve(cx) {
            Ok(v) => v,
            Err(e) => return self.set_status(Status::Error(e), cx),
        };
        if model.is_empty() {
            return self.set_status(Status::Error("Elige un modelo de imágenes".into()), cx);
        }
        let mut note = None;
        let mut references = Vec::new();
        if !job.references.is_empty() {
            if !self.features.references {
                return self.set_status(
                    Status::Error(format!("{model} no admite imágenes de referencia")),
                    cx,
                );
            }
            let max = self.features.max_references.max(1);
            if job.references.len() > max {
                note = Some(format!("{model} admite {max} referencia(s); se usan las primeras"));
            }
            for path in job.references.iter().take(max) {
                match ImageOutput::from_path(path) {
                    Ok(reference) => references.push(reference),
                    Err(e) => return self.set_status(Status::Error(e), cx),
                }
            }
        }

        let mut label_values = job.options.clone();
        label_values.insert(COUNT.into(), job.count.to_string());
        self.generating_label = format_label(&label_values);

        let db = cx.global::<Db>().clone();
        let images_dir = cx.global::<AppPaths>().images.clone();
        let provider = create_provider(kind, &api_key);
        let lineage = ImageLineage {
            options_json: serde_json::to_string(&job.record).ok(),
            batch_id: Some(new_id()),
            parent_id: job.parent_id.clone(),
        };
        let request = ImageRequest {
            model: model.clone(),
            prompt: job.full_prompt,
            size: ImageSize::Square,
            options: job.options,
            references,
            mask: job.mask,
        };
        let prompt = job.prompt;
        let count = job.count;
        // Cada imagen se guarda en cuanto llega: si se cancela, las ya hechas se conservan.
        let handle = crate::tokio_handle(cx).spawn(async move {
            let jobs = (0..count).map(|_| {
                let provider = provider.clone();
                let request = request.clone();
                let db = db.clone();
                let images_dir = images_dir.clone();
                let prompt = prompt.clone();
                let model = model.clone();
                let lineage = lineage.clone();
                async move {
                    let output = provider.generate_image(request).await?;
                    save_generated_image_with(
                        &db, &images_dir, &prompt, kind, &model, &output, &lineage,
                    )
                }
            });
            futures::future::join_all(jobs).await
        });

        self.job = Some(handle.abort_handle());
        self.generating = count;
        self.batch += 1;
        let batch = self.batch;
        self.status = note.map(Status::Info);
        cx.spawn(async move |this, cx| {
            let results = handle.await;
            this.update(cx, |this, cx| {
                if this.batch != batch || this.generating == 0 {
                    return;
                }
                this.generating = 0;
                this.job = None;
                let results = results.unwrap_or_else(|e| vec![Err(e.to_string())]);
                let saved = results.iter().filter(|r| r.is_ok()).count();
                let first_error = results.into_iter().find_map(Result::err);
                this.status = Some(match (saved, first_error) {
                    (0, Some(e)) => Status::Error(e),
                    (n, Some(e)) => Status::Error(format!("{n} guardadas; error en el resto: {e}")),
                    (1, None) => Status::Ok("Imagen guardada".into()),
                    (n, None) => Status::Ok(format!("{n} imágenes guardadas")),
                });
                this.reload_gallery(cx);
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

    fn cancel(&mut self, cx: &mut Context<Self>) {
        if let Some(job) = self.job.take() {
            job.abort();
        }
        if self.generating > 0 {
            self.generating = 0;
            self.batch += 1;
            self.status = Some(Status::Info("Generación cancelada".into()));
            self.reload_gallery(cx);
        }
        cx.notify();
    }

    /// Reescribe el prompt con el modelo de chat del proveedor de imágenes.
    fn enhance(&mut self, cx: &mut Context<Self>) {
        if self.enhancing {
            return;
        }
        let prompt = self.prompt_input.read(cx).text().trim().to_string();
        if prompt.is_empty() {
            return self.set_status(Status::Error("Escribe una idea para mejorarla".into()), cx);
        }
        let (kind, api_key, _) = match self.selection.read(cx).resolve(cx) {
            Ok(v) => v,
            Err(e) => return self.set_status(Status::Error(e), cx),
        };
        let db = cx.global::<Db>().clone();
        let chat_model = db
            .provider_key(kind)
            .ok()
            .flatten()
            .map(|k| k.default_chat_model.trim().to_string())
            .filter(|m| !m.is_empty());
        let Some(chat_model) = chat_model else {
            return self.set_status(
                Status::Error(format!(
                    "Elige un modelo de chat para {} en Ajustes",
                    kind.label()
                )),
                cx,
            );
        };
        self.enhancing = true;
        self.status = None;
        let task = crate::tokio_handle(cx).spawn({
            let model = chat_model.clone();
            async move { enhance_prompt(kind, &api_key, &model, &prompt).await }
        });
        cx.spawn(async move |this, cx| {
            let result = task.await.unwrap_or_else(|e| Err(e.to_string()));
            this.update(cx, |this, cx| {
                this.enhancing = false;
                match result {
                    Ok((text, usage)) => {
                        let previous = this.prompt_input.read(cx).text();
                        this.remember_prompt(previous.trim(), cx);
                        this.prompt_input
                            .update(cx, |input, cx| input.set_text(text, cx));
                        let _ = db.record_usage(kind, &chat_model, "images", None, &usage);
                        this.status = Some(Status::Info(
                            "Prompt mejorado · ↑ recupera el anterior".into(),
                        ));
                    }
                    Err(e) => this.status = Some(Status::Error(e)),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    // ------------------------------------------------------------- referencias

    fn add_reference(&mut self, path: PathBuf, gallery_id: Option<String>, cx: &mut Context<Self>) {
        if !is_image_path(&path) {
            return self.set_status(
                Status::Error(format!(
                    "{} no es una imagen PNG, JPG o WebP",
                    file_name(&path)
                )),
                cx,
            );
        }
        if self.references.iter().any(|r| r.path == path) {
            return;
        }
        self.references.push(Reference {
            path,
            gallery_id,
            mask: None,
        });
        if !self.features.references {
            self.status = Some(Status::Info(
                "El modelo elegido no admite referencias; cambia de modelo para usarlas".into(),
            ));
        }
        cx.notify();
    }

    fn pick_references(&mut self, cx: &mut Context<Self>) {
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("Usar como referencia".into()),
        });
        cx.spawn(async move |this, cx| {
            let paths = receiver
                .await
                .ok()
                .and_then(|r| r.ok())
                .flatten()
                .unwrap_or_default();
            this.update(cx, |this, cx| {
                for path in paths {
                    this.add_reference(path, None, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    // ------------------------------------------------------------- galería

    fn image(&self, id: &str) -> Option<&GeneratedImage> {
        self.gallery.iter().find(|i| i.id == id)
    }

    /// Imágenes que pasan la búsqueda y el filtro, en orden de la galería.
    fn visible(&self, cx: &App) -> Vec<&GeneratedImage> {
        let query = self.search_input.read(cx).text().to_lowercase();
        let terms: Vec<&str> = query.split_whitespace().collect();
        self.gallery
            .iter()
            .filter(|image| match self.filter {
                GalleryFilter::All => true,
                GalleryFilter::Favorites => image.favorite,
                GalleryFilter::Provider(kind) => image.provider == kind.as_str(),
            })
            .filter(|image| {
                if terms.is_empty() {
                    return true;
                }
                let haystack = format!("{} {}", image.prompt, image.model).to_lowercase();
                terms.iter().all(|t| haystack.contains(t))
            })
            .collect()
    }

    fn set_filter(&mut self, filter: GalleryFilter, cx: &mut Context<Self>) {
        self.filter = filter;
        cx.notify();
    }

    fn set_card_size(&mut self, size: CardSize, cx: &mut Context<Self>) {
        self.card_size = size;
        let _ = cx.global::<Db>().set_setting(CARD_KEY, size.as_str());
        cx.notify();
    }

    fn toggle_favorite(&mut self, id: &str, cx: &mut Context<Self>) {
        if let Some(image) = self.gallery.iter_mut().find(|i| i.id == id) {
            image.favorite = !image.favorite;
            let _ = cx.global::<Db>().set_image_favorite(id, image.favorite);
        }
        cx.notify();
    }

    // ------------------------------------------------------------- visor

    fn open_viewer(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        self.viewer = Some(Viewer {
            id,
            confirm_delete: false,
            paint: None,
        });
        window.focus(&self.focus);
        cx.notify();
    }

    fn close_viewer(&mut self, cx: &mut Context<Self>) {
        self.viewer = None;
        cx.notify();
    }

    fn step_viewer(&mut self, step: i32, cx: &mut Context<Self>) {
        let Some(current) = self.viewer.as_ref().map(|v| v.id.clone()) else {
            return;
        };
        let ids: Vec<String> = self.visible(cx).iter().map(|i| i.id.clone()).collect();
        let Some(pos) = ids.iter().position(|id| *id == current) else {
            return;
        };
        let next = pos as i32 + step;
        if next >= 0 && (next as usize) < ids.len() {
            self.viewer = Some(Viewer {
                id: ids[next as usize].clone(),
                confirm_delete: false,
                paint: None,
            });
            cx.notify();
        }
    }

    fn on_viewer_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        match event.keystroke.key.as_str() {
            "escape" => {
                if let Some(viewer) = self.viewer.as_mut().filter(|v| v.paint.is_some()) {
                    viewer.paint = None;
                    cx.notify();
                } else {
                    self.close_viewer(cx);
                }
            }
            "left" => self.step_viewer(-1, cx),
            "right" => self.step_viewer(1, cx),
            _ => {}
        }
    }

    /// Carga en el compositor el prompt y las opciones con que se hizo la imagen.
    fn reuse(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(image) = self.image(id).cloned() else {
            return;
        };
        let options: ImageOptionValues = image
            .options_json
            .as_deref()
            .and_then(|json| serde_json::from_str(json).ok())
            .unwrap_or_default();
        for (key, value) in &options {
            if key != NEGATIVE && key != SEED && key != "action" {
                self.chosen.insert(key.clone(), value.clone());
            }
        }
        self.save_options(cx);
        let negative = options.get(NEGATIVE).cloned().unwrap_or_default();
        let seed = options.get(SEED).cloned().unwrap_or_default();
        self.negative_input.update(cx, |i, cx| i.set_text(negative, cx));
        self.seed_input.update(cx, |i, cx| i.set_text(seed, cx));
        self.prompt_input
            .update(cx, |input, cx| input.set_text(image.prompt.clone(), cx));
        let current = self.target.as_ref().map(|(_, m)| m.as_str());
        self.status = Some(Status::Info(if current == Some(image.model.as_str()) {
            "Prompt y opciones cargados".into()
        } else {
            format!(
                "Prompt y opciones cargados · se hizo con {}; elige ese modelo para repetirla",
                image.model
            )
        }));
        self.viewer = None;
        self.prompt_input.read(cx).focus(window);
        cx.notify();
    }

    fn use_as_reference(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(image) = self.image(id).cloned() else {
            return;
        };
        self.add_reference(PathBuf::from(&image.file_path), Some(image.id), cx);
        self.viewer = None;
        self.prompt_input.read(cx).focus(window);
        cx.notify();
    }

    fn copy_image(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(image) = self.image(id).cloned() else {
            return;
        };
        let path = PathBuf::from(&image.file_path);
        match std::fs::read(&path) {
            Ok(bytes) => {
                let format = match extension(&path).as_str() {
                    "jpg" | "jpeg" => gpui::ImageFormat::Jpeg,
                    "webp" => gpui::ImageFormat::Webp,
                    "gif" => gpui::ImageFormat::Gif,
                    _ => gpui::ImageFormat::Png,
                };
                cx.write_to_clipboard(ClipboardItem::new_image(&gpui::Image::from_bytes(
                    format, bytes,
                )));
                self.set_status(Status::Ok("Imagen copiada".into()), cx);
            }
            Err(e) => self.set_status(Status::Error(format!("No se pudo leer la imagen: {e}")), cx),
        }
    }

    fn copy_prompt(&mut self, id: &str, cx: &mut Context<Self>) {
        if let Some(image) = self.image(id) {
            cx.write_to_clipboard(ClipboardItem::new_string(image.prompt.clone()));
            self.set_status(Status::Ok("Prompt copiado".into()), cx);
        }
    }

    fn send_to_chat(&mut self, id: &str, cx: &mut Context<Self>) {
        if let Some(image) = self.image(id) {
            let path = PathBuf::from(&image.file_path);
            self.viewer = None;
            cx.emit(SendImageToChat(path));
            cx.notify();
        }
    }

    fn delete(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(viewer) = self.viewer.as_mut() else {
            return;
        };
        if !viewer.confirm_delete {
            viewer.confirm_delete = true;
            cx.notify();
            return;
        }
        let Some(image) = self.image(id).cloned() else {
            return;
        };
        // Pasa a la siguiente imagen (o a la anterior si era la última).
        let ids: Vec<String> = self.visible(cx).iter().map(|i| i.id.clone()).collect();
        let pos = ids.iter().position(|i| *i == image.id);
        let next = pos.and_then(|p| ids.get(p + 1).or_else(|| p.checked_sub(1).and_then(|q| ids.get(q))));
        let next = next.cloned();
        let kept = match delete_gallery_image(cx.global::<Db>(), &image.id, &image.file_path) {
            Ok(kept) => kept,
            Err(e) => return self.set_status(Status::Error(e), cx),
        };
        self.references.retain(|r| r.gallery_id.as_deref() != Some(image.id.as_str()));
        self.reload_gallery(cx);
        self.viewer = next.map(|id| Viewer {
            id,
            confirm_delete: false,
            paint: None,
        });
        self.status = Some(if kept {
            Status::Info("Quitada de la galería. El archivo se conserva porque un chat lo usa".into())
        } else {
            Status::Ok("Imagen borrada".into())
        });
        cx.notify();
    }

    // ------------------------------------------------------------- máscara

    /// Rectángulo (x, y, ancho, alto) en la ventana donde se dibuja la imagen.
    fn image_rect(&self, image: &GeneratedImage) -> Option<(f32, f32, f32, f32)> {
        let bounds = self.viewer_bounds.get()?;
        let (w, h) = (image.width? as f32, image.height? as f32);
        let (bx, by) = (f32::from(bounds.origin.x), f32::from(bounds.origin.y));
        let (bw, bh) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
        if w <= 0. || h <= 0. || bw <= 0. || bh <= 0. {
            return None;
        }
        let scale = (bw / w).min(bh / h);
        let (dw, dh) = (w * scale, h * scale);
        Some((bx + (bw - dw) / 2., by + (bh - dh) / 2., dw, dh))
    }

    fn paint_at(&mut self, position: Point<Pixels>, start: bool, cx: &mut Context<Self>) {
        let Some(image) = self
            .viewer
            .as_ref()
            .and_then(|v| self.image(&v.id))
            .cloned()
        else {
            return;
        };
        let Some((x0, y0, w, h)) = self.image_rect(&image) else {
            return;
        };
        let x = (f32::from(position.x) - x0) / w;
        let y = (f32::from(position.y) - y0) / h;
        let Some(paint) = self.viewer.as_mut().and_then(|v| v.paint.as_mut()) else {
            return;
        };
        if start {
            if !(0. ..=1.).contains(&x) || !(0. ..=1.).contains(&y) {
                return;
            }
            paint.drawing = true;
            paint.strokes.push(Vec::new());
        } else if !paint.drawing {
            return;
        }
        let (x, y) = (x.clamp(0., 1.), y.clamp(0., 1.));
        let radius = paint.brush * w;
        let Some(stroke) = paint.strokes.last_mut() else {
            return;
        };
        // Rellena los huecos de un movimiento rápido.
        if let Some(&(lx, ly)) = stroke.last() {
            let (dx, dy) = ((x - lx) * w, (y - ly) * h);
            let distance = (dx * dx + dy * dy).sqrt();
            let step = (radius * 0.5).max(1.);
            let n = (distance / step) as usize;
            if n == 0 && distance < step * 0.5 {
                return;
            }
            for i in 1..n {
                let t = i as f32 / n as f32;
                stroke.push((lx + (x - lx) * t, ly + (y - ly) * t));
            }
        }
        stroke.push((x, y));
        cx.notify();
    }

    fn stop_painting(&mut self, cx: &mut Context<Self>) {
        if let Some(paint) = self.viewer.as_mut().and_then(|v| v.paint.as_mut())
            && paint.drawing
        {
            paint.drawing = false;
            cx.notify();
        }
    }

    /// Convierte lo pintado en máscara y deja la imagen como referencia.
    fn apply_mask(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(viewer) = self.viewer.as_ref() else {
            return;
        };
        let Some(image) = self.image(&viewer.id).cloned() else {
            return;
        };
        let Some(paint) = viewer.paint.as_ref() else {
            return;
        };
        let points: Vec<(f32, f32)> = paint.strokes.iter().flatten().copied().collect();
        if points.is_empty() {
            return self.set_status(Status::Error("Pinta primero la zona que quieres cambiar".into()), cx);
        }
        let (Some(w), Some(h)) = (image.width, image.height) else {
            return;
        };
        match build_mask(w as u32, h as u32, &points, paint.brush) {
            Ok(mask) => {
                let path = PathBuf::from(&image.file_path);
                self.references.retain(|r| r.path != path);
                // La máscara se aplica a la primera referencia.
                self.references.insert(
                    0,
                    Reference {
                        path,
                        gallery_id: Some(image.id.clone()),
                        mask: Some(mask),
                    },
                );
                self.viewer = None;
                self.status = Some(Status::Info(
                    "Zona marcada · describe qué quieres poner en ella".into(),
                ));
                self.prompt_input.update(cx, |i, cx| i.set_text("", cx));
                self.prompt_input.read(cx).focus(window);
            }
            Err(e) => self.status = Some(Status::Error(e)),
        }
        cx.notify();
    }

    // ------------------------------------------------------------- tarjetas

    fn render_card(&self, image: &GeneratedImage, size: f32, cx: &mut Context<Self>) -> AnyElement {
        let dimensions = match (image.width, image.height) {
            (Some(w), Some(h)) => format!("{w}×{h}"),
            _ => String::new(),
        };
        let provider = ProviderKind::parse(&image.provider);
        let group = SharedString::from(format!("card-{}", image.id));
        let id = image.id.clone();
        let favorite_id = image.id.clone();
        let badge = action_badge(image);
        enter(
            div()
                .id(SharedString::from(format!("gallery-{}", image.id)))
                .group(group.clone())
                .w(px(size))
                .flex()
                .flex_col()
                .rounded(px(theme::RADIUS_LG))
                .border_1()
                .border_color(theme::border())
                .bg(theme::panel())
                .overflow_hidden()
                .cursor_pointer()
                .hover(|s| s.border_color(theme::border_strong()))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.open_viewer(id.clone(), window, cx)
                }))
                .on_drag(
                    DraggedImage {
                        id: image.id.clone(),
                        path: PathBuf::from(&image.file_path),
                    },
                    |dragged, _, _, cx| cx.new(|_| dragged.clone()),
                )
                .child(
                    div()
                        .relative()
                        .w_full()
                        .h(px(size))
                        .flex_shrink_0()
                        .overflow_hidden()
                        .bg(theme::rail())
                        .border_b_1()
                        .border_color(theme::border())
                        .child(
                            img(PathBuf::from(&image.file_path))
                                .w(px(size))
                                .h(px(size))
                                .object_fit(ObjectFit::Cover),
                        )
                        .children(badge.map(|label| {
                            div()
                                .absolute()
                                .top(px(6.))
                                .left(px(6.))
                                .px(px(6.))
                                .py(px(2.))
                                .rounded(px(theme::RADIUS))
                                .bg(theme::tint(theme::rail(), 0.85))
                                .text_size(px(10.))
                                .text_color(theme::muted())
                                .child(label)
                        }))
                        .child(
                            div()
                                .id(SharedString::from(format!("fav-{}", image.id)))
                                .absolute()
                                .top(px(6.))
                                .right(px(6.))
                                .size(px(24.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded(px(theme::RADIUS))
                                .bg(theme::tint(theme::rail(), 0.8))
                                .when(!image.favorite, |d| {
                                    d.opacity(0.).group_hover(group.clone(), |s| s.opacity(1.))
                                })
                                .hover(|s| s.bg(theme::raised()))
                                .child(icon_glyph(
                                    if image.favorite {
                                        icon::STAR_FILL
                                    } else {
                                        icon::STAR
                                    },
                                    13.,
                                    if image.favorite {
                                        theme::accent()
                                    } else {
                                        theme::muted()
                                    },
                                ))
                                .tooltip(tooltip(if image.favorite {
                                    "Quitar de favoritas"
                                } else {
                                    "Marcar como favorita"
                                }))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.toggle_favorite(&favorite_id, cx)
                                })),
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
                        .when(size >= 200., |d| {
                            d.child(
                                div()
                                    .font_family(theme::MONO)
                                    .text_size(px(11.))
                                    .text_color(theme::faint())
                                    .child(dimensions),
                            )
                        }),
                ),
            SharedString::from(format!("gallery-in-{}", image.id)),
            8.,
        )
        .into_any_element()
    }

    /// Tarjeta provisional mientras se genera: brillo que recorre la tarjeta.
    fn render_placeholder(&self, index: usize, size: f32, color: Rgba) -> AnyElement {
        let id = format!("{}-{index}", self.batch);
        div()
            .w(px(size))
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
                    .h(px(size))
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
                    .truncate()
                    .child(self.generating_label.clone()),
            )
            .into_any_element()
    }

    // ------------------------------------------------------------- barra de la galería

    fn render_toolbar(&self, visible: usize, cx: &mut Context<Self>) -> impl IntoElement {
        let mut providers: Vec<ProviderKind> = Vec::new();
        for image in &self.gallery {
            if let Some(kind) = ProviderKind::parse(&image.provider)
                && !providers.contains(&kind)
            {
                providers.push(kind);
            }
        }
        let favorites = self.gallery.iter().filter(|i| i.favorite).count();
        let filter_chip = |id: &str, label: String, filter: GalleryFilter, dot: Option<ProviderKind>, cx: &mut Context<Self>| {
            let selected = self.filter == filter;
            div()
                .id(SharedString::from(format!("filter-{id}")))
                .flex()
                .items_center()
                .gap(px(5.))
                .h(px(24.))
                .px(px(8.))
                .rounded(px(theme::RADIUS))
                .text_size(px(12.))
                .cursor_pointer()
                .map(|d| {
                    if selected {
                        d.bg(theme::raised()).text_color(theme::text())
                    } else {
                        d.text_color(theme::muted())
                            .hover(|s| s.bg(theme::surface()).text_color(theme::text()))
                    }
                })
                .children(dot.map(|k| provider_dot(k, 7.)))
                .when(filter == GalleryFilter::Favorites, |d| {
                    d.child(icon_glyph(icon::STAR_FILL, 11., if selected { theme::accent() } else { theme::faint() }))
                })
                .child(label)
                .on_click(cx.listener(move |this, _, _, cx| this.set_filter(filter, cx)))
        };

        div()
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap(px(10.))
            .h(px(44.))
            .px(px(20.))
            .border_b_1()
            .border_color(theme::border())
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .w(px(240.))
                    .flex_shrink_0()
                    .child(icon_glyph(icon::SEARCH, 13., theme::faint()))
                    .child(div().flex_1().min_w_0().child(self.search_input.clone())),
            )
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap(px(2.))
                    .overflow_hidden()
                    .child(filter_chip("all", "Todas".into(), GalleryFilter::All, None, cx))
                    .child(filter_chip(
                        "fav",
                        format!("Favoritas {favorites}"),
                        GalleryFilter::Favorites,
                        None,
                        cx,
                    ))
                    .when(providers.len() > 1, |d| {
                        d.children(providers.into_iter().map(|kind| {
                            filter_chip(
                                kind.as_str(),
                                kind.label().to_string(),
                                GalleryFilter::Provider(kind),
                                Some(kind),
                                cx,
                            )
                        }))
                    }),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .text_size(px(12.))
                    .text_color(theme::faint())
                    .child(match (visible, self.gallery.len()) {
                        (v, t) if v == t => match t {
                            1 => "1 imagen".to_string(),
                            n => format!("{n} imágenes"),
                        },
                        (v, t) => format!("{v} de {t}"),
                    }),
            )
            .child(
                div()
                    .flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap(px(1.))
                    .p(px(2.))
                    .rounded(px(theme::RADIUS))
                    .border_1()
                    .border_color(theme::border())
                    .children(CardSize::ALL.into_iter().map(|size| {
                        let selected = self.card_size == size;
                        div()
                            .id(SharedString::from(format!("card-size-{}", size.as_str())))
                            .w(px(22.))
                            .h(px(20.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(theme::RADIUS_SM))
                            .font_family(theme::MONO)
                            .text_size(px(10.))
                            .cursor_pointer()
                            .map(|d| {
                                if selected {
                                    d.bg(theme::raised()).text_color(theme::text())
                                } else {
                                    d.text_color(theme::faint())
                                        .hover(|s| s.text_color(theme::text()))
                                }
                            })
                            .child(size.label())
                            .tooltip(tooltip("Tamaño de las miniaturas"))
                            .on_click(cx.listener(move |this, _, _, cx| this.set_card_size(size, cx)))
                    })),
            )
    }

    /// Secciones por fecha; dentro, las imágenes de una misma tanda van juntas.
    fn render_sections(&self, images: &[&GeneratedImage], size: f32, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let today = chrono::Local::now().date_naive();
        let mut sections: Vec<(String, Vec<Vec<&GeneratedImage>>)> = Vec::new();
        for image in images {
            let label = date_label(&image.created_at, today);
            if sections.last().map(|(l, _)| l != &label).unwrap_or(true) {
                sections.push((label, Vec::new()));
            }
            let clusters = &mut sections.last_mut().expect("sección").1;
            let same_batch = clusters.last().and_then(|c| c.last()).is_some_and(|last| {
                last.batch_id.is_some() && last.batch_id == image.batch_id
            });
            if same_batch {
                clusters.last_mut().expect("tanda").push(image);
            } else {
                clusters.push(vec![image]);
            }
        }

        sections
            .into_iter()
            .enumerate()
            .map(|(si, (label, clusters))| {
                div()
                    .flex()
                    .flex_col()
                    .gap(px(10.))
                    .child(
                        div()
                            .text_size(px(11.))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(theme::faint())
                            .child(label.to_uppercase()),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_start()
                            .gap(px(12.))
                            .children(clusters.into_iter().enumerate().map(|(ci, cluster)| {
                                if cluster.len() == 1 {
                                    return self.render_card(cluster[0], size, cx);
                                }
                                let time = time_label(&cluster[0].created_at);
                                div()
                                    .id(SharedString::from(format!("batch-{si}-{ci}")))
                                    .flex()
                                    .flex_col()
                                    .gap(px(6.))
                                    .p(px(6.))
                                    .rounded(px(theme::RADIUS_LG + 4.))
                                    .bg(theme::tint(theme::raised(), 0.45))
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(6.))
                                            .px(px(2.))
                                            .text_size(px(11.))
                                            .text_color(theme::faint())
                                            .child(format!("Tanda ×{}", cluster.len()))
                                            .child(div().child("·"))
                                            .child(time),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .gap(px(6.))
                                            .children(cluster.into_iter().map(|image| {
                                                self.render_card(image, size, cx)
                                            })),
                                    )
                                    .into_any_element()
                            })),
                    )
                    .into_any_element()
            })
            .collect()
    }

    // ------------------------------------------------------------- compositor

    fn render_references(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        if self.references.is_empty() {
            return None;
        }
        let unsupported = !self.features.references;
        Some(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(6.))
                .px(px(12.))
                .pt(px(10.))
                .children(self.references.iter().enumerate().map(|(i, reference)| {
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .h(px(36.))
                        .pl(px(3.))
                        .pr(px(4.))
                        .rounded(px(theme::RADIUS))
                        .border_1()
                        .border_color(if unsupported {
                            theme::tint(theme::danger(), 0.5)
                        } else {
                            theme::border()
                        })
                        .bg(theme::surface())
                        .child(
                            div()
                                .size(px(28.))
                                .rounded(px(theme::RADIUS_SM))
                                .overflow_hidden()
                                .child(
                                    img(reference.path.clone())
                                        .size_full()
                                        .object_fit(ObjectFit::Cover),
                                ),
                        )
                        .child(
                            div()
                                .max_w(px(140.))
                                .truncate()
                                .text_size(px(12.))
                                .text_color(theme::muted())
                                .child(file_name(&reference.path)),
                        )
                        .when(reference.mask.is_some(), |d| {
                            d.child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(3.))
                                    .px(px(5.))
                                    .rounded(px(theme::RADIUS_SM))
                                    .bg(theme::tint(theme::accent(), 0.16))
                                    .text_size(px(10.))
                                    .text_color(theme::text())
                                    .child(icon_glyph(icon::BRUSH, 10., theme::accent()))
                                    .child("Zona"),
                            )
                        })
                        .child(
                            icon_button(
                                SharedString::from(format!("remove-ref-{i}")),
                                icon::CLOSE,
                                cx.listener(move |this, _, _, cx| {
                                    if i < this.references.len() {
                                        this.references.remove(i);
                                    }
                                    cx.notify();
                                }),
                            )
                            .tooltip(tooltip("Quitar")),
                        )
                }))
                .when(unsupported, |d| {
                    d.child(
                        div()
                            .text_size(px(11.))
                            .text_color(theme::danger())
                            .child("Este modelo no admite referencias"),
                    )
                }),
        )
    }

    fn render_composer(&self, color: Rgba, cx: &mut Context<Self>) -> impl IntoElement {
        let has_providers = !ModelUse::Image.providers(cx).is_empty();
        let busy = self.generating > 0;
        let ready = !busy && !self.prompt_input.read(cx).text().trim().is_empty();
        let values = self.values();
        let count = values
            .get(COUNT)
            .and_then(|c| c.parse::<usize>().ok())
            .unwrap_or(1);
        let cost = estimated_cost(
            self.target.as_ref().map(|(k, _)| *k),
            self.target.as_ref().map_or("", |(_, m)| m.as_str()),
            &values,
        )
        .map(|each| each * count as f64);

        let status = self.status.as_ref().map(|status| {
            let (tone, glyph, message) = match status {
                Status::Ok(m) => (theme::success(), icon::CHECK, m.clone()),
                Status::Info(m) => (theme::muted(), icon::SPARKLE, m.clone()),
                Status::Error(m) => (theme::danger(), icon::WARNING, m.clone()),
            };
            enter(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .px(px(4.))
                    .text_size(px(12.))
                    .text_color(tone)
                    .child(icon_glyph(glyph, 13., tone))
                    .child(div().flex_1().min_w_0().truncate().child(message)),
                SharedString::from(format!("img-status-{}-{}", self.batch, status_key(status))),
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
                if busy {
                    d.bg(theme::raised())
                        .text_color(theme::text())
                        .cursor_pointer()
                        .hover(|s| s.bg(theme::surface()))
                        .child(spinner("generate-spin", 13., theme::muted()))
                        .child("Cancelar")
                        .tooltip(tooltip("Detener la generación"))
                        .on_click(cx.listener(|this, _, _, cx| this.cancel(cx)))
                } else {
                    let tone = if ready { theme::on_accent() } else { theme::muted() };
                    d.map(|d| {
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
                    .child(icon_glyph(icon::SPARKLE, 13., tone))
                    .child(if count > 1 {
                        format!("Generar ×{count}")
                    } else {
                        "Generar".to_string()
                    })
                    .on_click(cx.listener(|this, _, _, cx| this.generate(cx)))
                }
            });

        let enhance = div()
            .id("enhance-prompt")
            .flex()
            .flex_shrink_0()
            .items_center()
            .justify_center()
            .size(px(26.))
            .rounded(px(theme::RADIUS))
            .cursor_pointer()
            .hover(|s| s.bg(theme::raised()))
            .map(|d| {
                if self.enhancing {
                    d.child(spinner("enhance-spin", 13., color))
                } else {
                    d.child(icon_glyph(icon::MAGIC, 14., theme::muted()))
                }
            })
            .tooltip(tooltip("Mejorar prompt con IA"))
            .on_click(cx.listener(|this, _, _, cx| this.enhance(cx)));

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
                            .id("image-composer")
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
                            .drag_over::<ExternalPaths>(move |s, _, _, _| {
                                s.border_color(color).bg(theme::tint(color, 0.06))
                            })
                            .drag_over::<DraggedImage>(move |s, _, _, _| {
                                s.border_color(color).bg(theme::tint(color, 0.06))
                            })
                            .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| {
                                for path in paths.paths() {
                                    this.add_reference(path.clone(), None, cx);
                                }
                            }))
                            .on_drop(cx.listener(|this, dragged: &DraggedImage, _, cx| {
                                this.add_reference(dragged.path.clone(), Some(dragged.id.clone()), cx);
                            }))
                            .children(self.render_references(cx))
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
                                    )
                                    .child(enhance),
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
                                        icon_button(
                                            "add-image-reference",
                                            icon::ATTACH,
                                            cx.listener(|this, _, _, cx| this.pick_references(cx)),
                                        )
                                        .tooltip(tooltip(
                                            "Añadir imágenes de referencia (también puedes arrastrarlas)",
                                        )),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .flex()
                                            .items_center()
                                            .gap(px(8.))
                                            .child(
                                                div()
                                                    .min_w_0()
                                                    .truncate()
                                                    .font_family(theme::MONO)
                                                    .text_size(px(11.))
                                                    .text_color(theme::faint())
                                                    .child(format_label(&values)),
                                            )
                                            .children(cost.map(|cost| {
                                                div()
                                                    .id("image-cost")
                                                    .flex_shrink_0()
                                                    .font_family(theme::MONO)
                                                    .text_size(px(11.))
                                                    .text_color(theme::muted())
                                                    .child(format!("≈ {}", format_usd(cost)))
                                                    .tooltip(tooltip(
                                                        "Estimación con los precios públicos del proveedor",
                                                    ))
                                            }))
                                            .when(
                                                self.target.as_ref().is_some_and(|(k, _)| {
                                                    *k == ProviderKind::ChatGpt
                                                }),
                                                |d| {
                                                    d.child(
                                                        div()
                                                            .flex_shrink_0()
                                                            .text_size(px(11.))
                                                            .text_color(theme::faint())
                                                            .child("Incluido en tu plan"),
                                                    )
                                                },
                                            ),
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

    /// Campo de texto de la barra lateral con título y pista.
    fn render_text_option(
        &self,
        label: &'static str,
        hint: &'static str,
        input: &Entity<TextInput>,
    ) -> gpui::Div {
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(
                div()
                    .text_size(px(12.))
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(theme::text())
                    .child(label),
            )
            .child(input.clone())
            .child(div().text_size(px(11.)).text_color(theme::faint()).child(hint))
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
        let features = self.features;
        let abilities: Vec<&str> = [
            (features.references, "referencias"),
            (features.mask, "zonas"),
            (features.seed, "semilla"),
        ]
        .into_iter()
        .filter_map(|(on, label)| on.then_some(label))
        .collect();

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
                                ))
                                .when(!abilities.is_empty(), |d| {
                                    d.child(
                                        div()
                                            .text_size(px(11.))
                                            .text_color(theme::faint())
                                            .child(format!("Admite {}", abilities.join(", "))),
                                    )
                                }),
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
                    }))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(16.))
                            .px(px(12.))
                            .py(px(14.))
                            .child(
                                div()
                                    .text_size(px(10.))
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(theme::faint())
                                    .child("AVANZADO"),
                            )
                            .child(self.render_text_option(
                                "Evitar",
                                "Se añade al prompt como «Evita: …»",
                                &self.negative_input,
                            ))
                            .when(features.seed, |d| {
                                d.child(self.render_text_option(
                                    "Semilla",
                                    "Un número; con la misma semilla y prompt el resultado se parece",
                                    &self.seed_input,
                                ))
                            }),
                    ),
            )
    }

    // ------------------------------------------------------------- visor

    fn render_viewer(&self, viewer: &Viewer, color: Rgba, cx: &mut Context<Self>) -> Option<AnyElement> {
        let image = self.image(&viewer.id)?.clone();
        let visible = self.visible(cx);
        let pos = visible.iter().position(|i| i.id == image.id);
        let has_prev = pos.is_some_and(|p| p > 0);
        let has_next = pos.is_some_and(|p| p + 1 < visible.len());
        let position_label = pos.map(|p| format!("{} / {}", p + 1, visible.len()));
        let painting = viewer.paint.is_some();
        let bounds_cell = self.viewer_bounds.clone();
        let image_rect = self.image_rect(&image);

        let nav_button = |id: &'static str, glyph: &'static str, enabled: bool, step: i32, cx: &mut Context<Self>| {
            div()
                .id(id)
                .absolute()
                .top(relative(0.5))
                .mt(px(-18.))
                .when(step < 0, |d| d.left(px(12.)))
                .when(step > 0, |d| d.right(px(12.)))
                .size(px(36.))
                .flex()
                .items_center()
                .justify_center()
                .rounded_full()
                .bg(theme::tint(theme::panel(), 0.85))
                .border_1()
                .border_color(theme::border())
                .when(!enabled, |d| d.opacity(0.))
                .when(enabled, |d| {
                    d.cursor_pointer()
                        .hover(|s| s.bg(theme::raised()))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.step_viewer(step, cx)
                        }))
                })
                .child(icon_glyph(glyph, 16., theme::text()))
        };

        // Capa con lo pintado, encima de la imagen y con su mismo tamaño.
        let paint_layer = viewer.paint.as_ref().zip(image_rect).zip(self.viewer_bounds.get()).map(
            |((paint, (x, y, w, h)), bounds)| {
                let radius = paint.brush * w;
                let left = x - f32::from(bounds.origin.x);
                let top = y - f32::from(bounds.origin.y);
                div()
                    .absolute()
                    .left(px(left))
                    .top(px(top))
                    .w(px(w))
                    .h(px(h))
                    .overflow_hidden()
                    .children(paint.strokes.iter().flatten().map(|(px_, py_)| {
                        div()
                            .absolute()
                            .left(px(px_ * w - radius))
                            .top(px(py_ * h - radius))
                            .size(px(radius * 2.))
                            .rounded_full()
                            .bg(theme::tint(color, 0.28))
                    }))
            },
        );

        let stage = div()
            .id("viewer-stage")
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .child(
                // Las capas se colocan con márgenes absolutos y tamaños en píxeles:
                // los porcentajes no se resuelven dentro de la capa absoluta del visor.
                div()
                    .absolute()
                    .top(px(24.))
                    .left(px(24.))
                    .right(px(24.))
                    .bottom(px(24.))
                    .child(
                        canvas(
                            move |bounds, window, _| {
                                if bounds_cell.get() != Some(bounds) {
                                    bounds_cell.set(Some(bounds));
                                    // Se vuelve a pintar con las medidas nuevas.
                                    window.request_animation_frame();
                                }
                            },
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .top_0()
                        .left_0()
                        .right_0()
                        .bottom_0(),
                    )
                    .map(|d| match image_rect.zip(self.viewer_bounds.get()) {
                        // Imagen ajustada al escenario (sus medidas son las de la máscara).
                        Some(((x, y, w, h), bounds)) => d.child(
                            img(PathBuf::from(&image.file_path))
                                .absolute()
                                .left(px(x - f32::from(bounds.origin.x)))
                                .top(px(y - f32::from(bounds.origin.y)))
                                .w(px(w))
                                .h(px(h))
                                .rounded(px(theme::RADIUS))
                                .object_fit(ObjectFit::Contain),
                        ),
                        // Sin medidas todavía (primer fotograma) o sin tamaño conocido.
                        None => d.when(image.width.is_none() || image.height.is_none(), |d| {
                            d.child(
                                img(PathBuf::from(&image.file_path))
                                    .max_w_full()
                                    .max_h_full()
                                    .object_fit(ObjectFit::Contain),
                            )
                        }),
                    })
                    .children(paint_layer)
                    .when(painting, |d| {
                        d.cursor(CursorStyle::Crosshair)
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, event: &MouseDownEvent, _, cx| {
                                    this.paint_at(event.position, true, cx)
                                }),
                            )
                            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                                if event.pressed_button == Some(MouseButton::Left) {
                                    this.paint_at(event.position, false, cx)
                                } else {
                                    this.stop_painting(cx)
                                }
                            }))
                            .on_mouse_up(
                                MouseButton::Left,
                                cx.listener(|this, _: &MouseUpEvent, _, cx| this.stop_painting(cx)),
                            )
                    }),
            )
            .when(!painting, |d| {
                d.child(nav_button("viewer-prev", icon::CARET_LEFT, has_prev, -1, cx))
                    .child(nav_button("viewer-next", icon::CARET_RIGHT, has_next, 1, cx))
            })
            .children(viewer.paint.as_ref().map(|paint| self.render_paint_bar(paint, color, cx)));

        Some(
            div()
                .id("image-viewer")
                .track_focus(&self.focus)
                .absolute()
                .inset_0()
                .flex()
                .bg(theme::tint(theme::bg(), 0.97))
                .occlude()
                .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                    this.on_viewer_key(event, cx)
                }))
                .child(stage)
                .child(self.render_viewer_panel(&image, viewer, position_label, cx))
                .into_any_element(),
        )
    }

    fn render_paint_bar(&self, paint: &Paint, color: Rgba, cx: &mut Context<Self>) -> impl IntoElement {
        let has_strokes = !paint.strokes.is_empty();
        let button = |id: &'static str, label: &'static str, primary: bool| {
            div()
                .id(id)
                .flex()
                .items_center()
                .h(px(26.))
                .px(px(10.))
                .rounded(px(theme::RADIUS))
                .text_size(px(12.))
                .cursor_pointer()
                .map(|d| {
                    if primary {
                        d.bg(color)
                            .text_color(theme::on_accent())
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .hover(|s| s.opacity(0.88))
                    } else {
                        d.text_color(theme::muted())
                            .hover(|s| s.bg(theme::raised()).text_color(theme::text()))
                    }
                })
                .child(label)
        };
        div()
            .absolute()
            .bottom(px(16.))
            .left_0()
            .right_0()
            .flex()
            .justify_center()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .px(px(8.))
                    .py(px(6.))
                    .rounded(px(10.))
                    .border_1()
                    .border_color(theme::border())
                    .bg(theme::panel())
                    .shadow_lg()
                    .child(
                        div()
                            .px(px(4.))
                            .text_size(px(12.))
                            .text_color(theme::faint())
                            .child("Pinta la zona a cambiar"),
                    )
                    .children(BRUSHES.iter().enumerate().map(|(i, (size, label))| {
                        let size = *size;
                        let selected = (paint.brush - size).abs() < f32::EPSILON;
                        div()
                            .id(SharedString::from(format!("brush-{i}")))
                            .flex()
                            .items_center()
                            .gap(px(5.))
                            .h(px(26.))
                            .px(px(8.))
                            .rounded(px(theme::RADIUS))
                            .text_size(px(12.))
                            .cursor_pointer()
                            .map(|d| {
                                if selected {
                                    d.bg(theme::raised()).text_color(theme::text())
                                } else {
                                    d.text_color(theme::muted()).hover(|s| s.bg(theme::surface()))
                                }
                            })
                            .child(
                                div()
                                    .size(px(4. + i as f32 * 3.))
                                    .rounded_full()
                                    .bg(if selected { color } else { theme::faint() }),
                            )
                            .child(*label)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(paint) = this.viewer.as_mut().and_then(|v| v.paint.as_mut()) {
                                    paint.brush = size;
                                }
                                cx.notify();
                            }))
                    }))
                    .child(div().w(px(1.)).h(px(16.)).bg(theme::border()))
                    .when(has_strokes, |d| {
                        d.child(button("paint-undo", "Deshacer", false).on_click(cx.listener(
                            |this, _, _, cx| {
                                if let Some(paint) = this.viewer.as_mut().and_then(|v| v.paint.as_mut()) {
                                    paint.strokes.pop();
                                }
                                cx.notify();
                            },
                        )))
                        .child(button("paint-clear", "Limpiar", false).on_click(cx.listener(
                            |this, _, _, cx| {
                                if let Some(paint) = this.viewer.as_mut().and_then(|v| v.paint.as_mut()) {
                                    paint.strokes.clear();
                                }
                                cx.notify();
                            },
                        )))
                    })
                    .child(button("paint-cancel", "Cancelar", false).on_click(cx.listener(
                        |this, _, _, cx| {
                            if let Some(viewer) = this.viewer.as_mut() {
                                viewer.paint = None;
                            }
                            cx.notify();
                        },
                    )))
                    .child(button("paint-apply", "Usar zona", true).on_click(cx.listener(
                        |this, _, window, cx| this.apply_mask(window, cx),
                    ))),
            )
    }

    /// Clic que ejecuta una acción sobre una imagen concreta.
    fn image_listener(
        id: &str,
        action: fn(&mut Self, &str, &mut Window, &mut Context<Self>),
        cx: &mut Context<Self>,
    ) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
        let id = id.to_string();
        cx.listener(move |this, _: &ClickEvent, window, cx| action(this, &id, window, cx))
    }

    fn render_viewer_panel(
        &self,
        image: &GeneratedImage,
        viewer: &Viewer,
        position: Option<String>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let provider = ProviderKind::parse(&image.provider);
        let options: ImageOptionValues = image
            .options_json
            .as_deref()
            .and_then(|json| serde_json::from_str(json).ok())
            .unwrap_or_default();
        let features = self.features;
        let current_model = self.target.as_ref().map_or_else(String::new, |(_, m)| m.clone());
        let parent = image
            .parent_id
            .as_ref()
            .and_then(|id| self.image(id))
            .map(|p| p.id.clone());
        let busy = self.generating > 0;
        let can_paint = features.mask && image.width.is_some() && image.height.is_some();

        let action = |id: &'static str,
                      glyph: &'static str,
                      label: String,
                      hint: Option<String>,
                      enabled: bool|
         -> gpui::Stateful<gpui::Div> {
            div()
                .id(id)
                .flex()
                .items_center()
                .gap(px(10.))
                .px(px(8.))
                .py(px(6.))
                .rounded(px(theme::RADIUS))
                .map(|d| {
                    if enabled {
                        d.cursor_pointer().hover(|s| s.bg(theme::raised()))
                    } else {
                        d.opacity(0.45)
                    }
                })
                .child(icon_glyph(glyph, 14., theme::muted()))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .child(div().text_size(px(12.)).text_color(theme::text()).child(label))
                        .children(hint.map(|h| {
                            div()
                                .text_size(px(11.))
                                .text_color(theme::faint())
                                .truncate()
                                .child(h)
                        })),
                )
        };

        let generation_hint = |what: &str| {
            if busy {
                Some("Espera a que termine la generación".to_string())
            } else if !features.references {
                Some(format!("{current_model} no admite referencias"))
            } else {
                Some(format!("{what} con {current_model}"))
            }
        };
        let can_generate = !busy && features.references;

        div()
            .w(px(320.))
            .h_full()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .bg(theme::panel())
            .border_l_1()
            .border_color(theme::border())
            .child(
                panel_header()
                    .children(provider.map(|p| provider_dot(p, 8.)))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(12.))
                            .font_family(theme::MONO)
                            .text_color(theme::muted())
                            .child(image.model.clone()),
                    )
                    .children(position.map(|p| {
                        div()
                            .text_size(px(11.))
                            .font_family(theme::MONO)
                            .text_color(theme::faint())
                            .child(p)
                    }))
                    .child(
                        icon_button(
                            "viewer-favorite",
                            if image.favorite { icon::STAR_FILL } else { icon::STAR },
                            Self::image_listener(&image.id, |this, id, _, cx| this.toggle_favorite(id, cx), cx),
                        )
                        .tooltip(tooltip("Favorita")),
                    )
                    .child(
                        icon_button(
                            "viewer-close",
                            icon::CLOSE,
                            cx.listener(|this, _, _, cx| this.close_viewer(cx)),
                        )
                        .tooltip(tooltip("Cerrar (Esc)")),
                    ),
            )
            .child(
                div()
                    .id("viewer-info")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(10.))
                            .px(px(14.))
                            .py(px(14.))
                            .border_b_1()
                            .border_color(theme::border())
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .line_height(px(19.))
                                    .text_color(theme::text())
                                    .child(image.prompt.clone()),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .gap(px(4.))
                                    .children(action_badge(image).map(|b| meta_chip(b, true)))
                                    .children(match (image.width, image.height) {
                                        (Some(w), Some(h)) => Some(meta_chip(format!("{w}×{h}"), false)),
                                        _ => None,
                                    })
                                    .children(options.iter().filter_map(|(k, v)| option_chip_label(k, v)).map(|l| meta_chip(l, false))),
                            )
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(theme::faint())
                                    .child(format!(
                                        "{} · {}",
                                        provider.map_or(image.provider.clone(), |p| p.label().to_string()),
                                        full_date(&image.created_at)
                                    )),
                            )
                            .children(parent.map(|parent_id| {
                                div()
                                    .id("viewer-parent")
                                    .text_size(px(11.))
                                    .text_color(theme::accent())
                                    .cursor_pointer()
                                    .hover(|s| s.underline())
                                    .child("Ver la imagen de origen")
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.open_viewer(parent_id.clone(), window, cx)
                                    }))
                            })),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(1.))
                            .p(px(6.))
                            .child(section_label("Crear a partir de esta"))
                            .child(
                                action("act-reuse", icon::REFRESH, "Reutilizar prompt y opciones".into(), None, true)
                                    .on_click(Self::image_listener(&image.id, |this, id, window, cx| this.reuse(id, window, cx), cx)),
                            )
                            .child(
                                action(
                                    "act-edit",
                                    icon::ATTACH,
                                    "Editar con esta imagen".into(),
                                    Some("La añade como referencia del prompt".into()),
                                    true,
                                )
                                .on_click(Self::image_listener(&image.id, |this, id, window, cx| this.use_as_reference(id, window, cx), cx)),
                            )
                            .when(can_paint, |d| {
                                d.child(
                                    action(
                                        "act-paint",
                                        icon::BRUSH,
                                        "Editar una zona".into(),
                                        Some("Pinta lo que quieres cambiar".into()),
                                        !viewer_painting(viewer),
                                    )
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        if let Some(viewer) = this.viewer.as_mut() {
                                            viewer.paint = Some(Paint {
                                                strokes: Vec::new(),
                                                brush: BRUSHES[1].0,
                                                drawing: false,
                                            });
                                        }
                                        cx.notify();
                                    })),
                                )
                            })
                            .child(
                                action(
                                    "act-variations",
                                    icon::SHUFFLE,
                                    "Variaciones".into(),
                                    generation_hint("Mismo tema"),
                                    can_generate,
                                )
                                .when(can_generate, |d| {
                                    d.on_click(Self::image_listener(&image.id, |this, id, _, cx| this.variations(id, cx), cx))
                                }),
                            )
                            .child(
                                action(
                                    "act-upscale",
                                    icon::EXPAND,
                                    "Ampliar".into(),
                                    generation_hint("Más resolución"),
                                    can_generate,
                                )
                                .when(can_generate, |d| {
                                    d.on_click(Self::image_listener(&image.id, |this, id, _, cx| this.upscale(id, cx), cx))
                                }),
                            )
                            .child(section_label("Compartir"))
                            .child(
                                action(
                                    "act-chat",
                                    icon::CHAT,
                                    "Enviar al chat".into(),
                                    Some("O arrástrala al icono del Chat".into()),
                                    true,
                                )
                                .on_click(Self::image_listener(&image.id, |this, id, _, cx| this.send_to_chat(id, cx), cx)),
                            )
                            .child(
                                action("act-copy-image", icon::IMAGE, "Copiar imagen".into(), None, true)
                                    .on_click(Self::image_listener(&image.id, |this, id, _, cx| this.copy_image(id, cx), cx)),
                            )
                            .child(
                                action("act-copy-prompt", icon::RESTORE, "Copiar prompt".into(), None, true)
                                    .on_click(Self::image_listener(&image.id, |this, id, _, cx| this.copy_prompt(id, cx), cx)),
                            )
                            .child(section_label("Archivo"))
                            .child(
                                action("act-open", icon::OPEN, "Abrir con la app predeterminada".into(), None, true)
                                    .on_click({
                                        let path = PathBuf::from(&image.file_path);
                                        move |_, _, cx: &mut App| cx.open_with_system(&path)
                                    }),
                            )
                            .child(
                                action("act-reveal", icon::FOLDER_OPEN, "Mostrar en la carpeta".into(), None, true)
                                    .on_click({
                                        let path = PathBuf::from(&image.file_path);
                                        move |_, _, cx: &mut App| cx.reveal_path(&path)
                                    }),
                            )
                            .child(
                                action(
                                    "act-delete",
                                    icon::TRASH,
                                    if viewer.confirm_delete {
                                        "Pulsa otra vez para borrar".into()
                                    } else {
                                        "Borrar".into()
                                    },
                                    viewer
                                        .confirm_delete
                                        .then(|| "Se borra también el archivo".to_string()),
                                    true,
                                )
                                .when(viewer.confirm_delete, |d| {
                                    d.bg(theme::tint(theme::danger(), 0.12))
                                })
                                .on_click(Self::image_listener(&image.id, |this, id, _, cx| this.delete(id, cx), cx)),
                            ),
                    ),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .px(px(14.))
                    .py(px(8.))
                    .border_t_1()
                    .border_color(theme::border())
                    .text_size(px(11.))
                    .text_color(theme::faint())
                    .child("← → para navegar · Esc para cerrar"),
            )
    }
}

fn viewer_painting(viewer: &Viewer) -> bool {
    viewer.paint.is_some()
}

fn take_count(options: &mut ImageOptionValues) -> usize {
    options
        .remove(COUNT)
        .and_then(|c| c.parse().ok())
        .unwrap_or(1)
        .clamp(1, 4)
}

fn status_key(status: &Status) -> &'static str {
    match status {
        Status::Ok(_) => "ok",
        Status::Info(_) => "info",
        Status::Error(_) => "error",
    }
}

fn section_label(text: &'static str) -> impl IntoElement {
    div()
        .px(px(8.))
        .pt(px(10.))
        .pb(px(4.))
        .text_size(px(10.))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(theme::faint())
        .child(text.to_uppercase())
}

fn meta_chip(label: impl Into<SharedString>, accent: bool) -> impl IntoElement {
    div()
        .px(px(6.))
        .py(px(2.))
        .rounded(px(theme::RADIUS_SM))
        .font_family(theme::MONO)
        .text_size(px(10.))
        .map(|d| {
            if accent {
                d.bg(theme::tint(theme::accent(), 0.16)).text_color(theme::text())
            } else {
                d.bg(theme::raised()).text_color(theme::muted())
            }
        })
        .child(label.into())
}

/// Etiqueta legible de una opción guardada (`None` = no se muestra).
fn option_chip_label(key: &str, value: &str) -> Option<String> {
    if value == "auto" || value.is_empty() {
        return None;
    }
    Some(match key {
        COUNT | "action" => return None,
        STYLE if value == "none" => return None,
        STYLE => format!("estilo {value}"),
        NEGATIVE => format!("evita «{value}»"),
        SEED => format!("semilla {value}"),
        "quality" => format!("calidad {value}"),
        "background" => format!("fondo {value}"),
        "output_format" => value.to_uppercase(),
        "moderation" => return None,
        _ => value.to_string(),
    })
}

/// Distintivo de imágenes derivadas de otra.
fn action_badge(image: &GeneratedImage) -> Option<&'static str> {
    let options: ImageOptionValues = image
        .options_json
        .as_deref()
        .and_then(|json| serde_json::from_str(json).ok())?;
    match options.get("action").map(String::as_str) {
        Some("variation") => Some("Variación"),
        Some("upscale") => Some("Ampliada"),
        _ if image.parent_id.is_some() => Some("Editada"),
        _ => None,
    }
}

const MONTHS: [&str; 12] = [
    "enero", "febrero", "marzo", "abril", "mayo", "junio", "julio", "agosto", "septiembre",
    "octubre", "noviembre", "diciembre",
];

fn local_time(created_at: &str) -> Option<chrono::DateTime<chrono::Local>> {
    chrono::DateTime::parse_from_rfc3339(created_at)
        .ok()
        .map(|d| d.with_timezone(&chrono::Local))
}

/// Sección de la galería: Hoy, Ayer, Esta semana o el mes.
fn date_label(created_at: &str, today: chrono::NaiveDate) -> String {
    use chrono::Datelike;
    let Some(date) = local_time(created_at).map(|d| d.date_naive()) else {
        return "Sin fecha".into();
    };
    let days = (today - date).num_days();
    match days {
        ..=0 => "Hoy".into(),
        1 => "Ayer".into(),
        2..=6 => "Esta semana".into(),
        _ => {
            let month = MONTHS[date.month0() as usize];
            if date.year() == today.year() {
                capitalize(month)
            } else {
                format!("{} de {}", capitalize(month), date.year())
            }
        }
    }
}

fn time_label(created_at: &str) -> String {
    local_time(created_at).map_or_else(String::new, |d| d.format("%H:%M").to_string())
}

fn full_date(created_at: &str) -> String {
    local_time(created_at).map_or_else(String::new, |d| d.format("%d/%m/%Y %H:%M").to_string())
}

fn capitalize(text: &str) -> String {
    let mut chars = text.chars();
    chars
        .next()
        .map_or_else(String::new, |c| c.to_uppercase().chain(chars).collect())
}

fn format_usd(value: f64) -> String {
    let text = if value < 0.1 {
        format!("{value:.3}")
    } else {
        format!("{value:.2}")
    };
    format!("{} $", text.replace('.', ","))
}

fn extension(path: &Path) -> String {
    path.extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
}

fn is_image_path(path: &Path) -> bool {
    IMAGE_EXTENSIONS.contains(&extension(path).as_str())
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("imagen")
        .to_string()
}

/// Máscara PNG del tamaño de la imagen: opaca donde se conserva y
/// transparente en la zona pintada (la que el modelo debe cambiar).
fn build_mask(width: u32, height: u32, points: &[(f32, f32)], brush: f32) -> Result<Vec<u8>, String> {
    if width == 0 || height == 0 {
        return Err("La imagen no tiene tamaño conocido".into());
    }
    let mut data = vec![0u8; (width * height * 4) as usize];
    for pixel in data.chunks_exact_mut(4) {
        pixel[3] = 255;
    }
    let radius = (brush * width as f32).max(1.);
    let r2 = radius * radius;
    for &(nx, ny) in points {
        let (cx, cy) = (nx * width as f32, ny * height as f32);
        let x0 = (cx - radius).floor().max(0.) as u32;
        let x1 = ((cx + radius).ceil() as u32).min(width - 1);
        let y0 = (cy - radius).floor().max(0.) as u32;
        let y1 = ((cy + radius).ceil() as u32).min(height - 1);
        for y in y0..=y1 {
            let dy = y as f32 + 0.5 - cy;
            for x in x0..=x1 {
                let dx = x as f32 + 0.5 - cx;
                if dx * dx + dy * dy <= r2 {
                    data[((y * width + x) * 4 + 3) as usize] = 0;
                }
            }
        }
    }
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().map_err(|e| e.to_string())?;
        writer.write_image_data(&data).map_err(|e| e.to_string())?;
    }
    Ok(out)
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
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let color = theme::provider_or_accent(self.selection.read(cx).provider);
        let size = self.card_size.width();
        let visible: Vec<GeneratedImage> = self.visible(cx).into_iter().cloned().collect();
        let refs: Vec<&GeneratedImage> = visible.iter().collect();
        let empty_gallery = self.gallery.is_empty() && self.generating == 0;
        let no_matches = !self.gallery.is_empty() && visible.is_empty();
        if self.viewer.is_some() && !self.focus.contains_focused(window, cx) {
            window.focus(&self.focus);
        }

        let gallery = div()
            .id("images-scroll")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .child(
                div()
                    .w_full()
                    .px(px(20.))
                    .py(px(18.))
                    .flex()
                    .flex_col()
                    .gap(px(22.))
                    .when(self.generating > 0, |d| {
                        d.child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(10.))
                                .child(
                                    div()
                                        .text_size(px(11.))
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(theme::faint())
                                        .child("GENERANDO"),
                                )
                                .child(
                                    div().flex().flex_wrap().gap(px(12.)).children(
                                        (0..self.generating)
                                            .map(|i| self.render_placeholder(i, size, color)),
                                    ),
                                ),
                        )
                    })
                    .when(empty_gallery, |d| {
                        d.child(
                            div()
                                .w_full()
                                .pt(px(120.))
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
                    .when(no_matches, |d| {
                        d.child(
                            div()
                                .w_full()
                                .pt(px(80.))
                                .flex()
                                .flex_col()
                                .items_center()
                                .gap(px(8.))
                                .child(icon_glyph(icon::SEARCH, 24., theme::border_strong()))
                                .child(
                                    div()
                                        .text_size(px(13.))
                                        .text_color(theme::muted())
                                        .child("Ninguna imagen coincide"),
                                ),
                        )
                    })
                    .children(self.render_sections(&refs, size, cx)),
            );

        let viewer = self
            .viewer
            .as_ref()
            .and_then(|viewer| self.render_viewer(viewer, color, cx));

        div()
            .relative()
            .size_full()
            .flex()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .flex_col()
                    .when(!self.gallery.is_empty(), |d| {
                        d.child(self.render_toolbar(visible.len(), cx))
                    })
                    .child(gallery)
                    .child(self.render_composer(color, cx)),
            )
            .when(self.sidebar_open, |d| {
                d.child(self.render_sidebar(color, cx))
            })
            .children(viewer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deleting_an_image_keeps_what_a_chat_uses() {
        use crate::db::models::{ArtifactKind, MessageBody, Role};

        let dir = std::env::temp_dir().join(format!("nexo-gallery-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = Db::open(&dir.join("test.db")).unwrap();
        let add = |id: &str, path: &std::path::Path| {
            db.insert_generated_image(&GeneratedImage {
                id: id.into(),
                prompt: "p".into(),
                provider: "openai".into(),
                model: "m".into(),
                file_path: path.to_string_lossy().into_owned(),
                width: None,
                height: None,
                created_at: crate::db::now(),
                options_json: None,
                batch_id: None,
                parent_id: None,
                favorite: false,
            })
            .unwrap();
        };
        let left = || db.generated_images().unwrap().len();

        // La usa un chat: sale de la galería, pero el archivo sigue.
        let shared = dir.join("compartida.png");
        std::fs::write(&shared, "x").unwrap();
        add("a", &shared);
        let chat = db
            .create_conversation(crate::db::models::ConversationMode::Chat, "t", None)
            .unwrap()
            .id;
        let message = |role| {
            db.insert_message(&chat, role, &MessageBody::text("x"), None, None)
                .unwrap()
                .id
        };
        let user = message(Role::User);
        let reply = message(Role::Assistant);
        let path = shared.to_string_lossy().into_owned();
        db.insert_artifact(&reply, ArtifactKind::Image, "foto", None, Some(&path))
            .unwrap();
        assert!(delete_gallery_image(&db, "a", &path).unwrap());
        assert!(shared.exists());
        assert_eq!(left(), 0);

        // También si el mensaje está apartado a la espera de una respuesta.
        add("a", &shared);
        db.begin_rewind(&chat, &user, None, None).unwrap();
        assert!(delete_gallery_image(&db, "a", &path).unwrap());
        assert!(shared.exists());

        // Sólo la usa la galería: se borra.
        let alone = dir.join("sola.png");
        std::fs::write(&alone, "x").unwrap();
        add("b", &alone);
        assert!(!delete_gallery_image(&db, "b", &alone.to_string_lossy()).unwrap());
        assert!(!alone.exists());
        assert_eq!(left(), 0);

        // Ya no estaba en el disco: se quita igualmente.
        add("c", &alone);
        assert!(!delete_gallery_image(&db, "c", &alone.to_string_lossy()).unwrap());

        // No se puede borrar: la imagen no desaparece de la galería.
        let stuck = dir.join("carpeta.png");
        std::fs::create_dir_all(&stuck).unwrap();
        add("d", &stuck);
        assert!(delete_gallery_image(&db, "d", &stuck.to_string_lossy()).is_err());
        assert_eq!(left(), 1);
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn mask_is_transparent_only_where_painted() {
        let png_bytes = build_mask(10, 10, &[(0.5, 0.5)], 0.1).unwrap();
        let decoder = png::Decoder::new(std::io::Cursor::new(png_bytes));
        let mut reader = decoder.read_info().unwrap();
        let mut buf = vec![0; reader.output_buffer_size()];
        reader.next_frame(&mut buf).unwrap();
        let alpha = |x: usize, y: usize| buf[(y * 10 + x) * 4 + 3];
        assert_eq!(alpha(5, 5), 0);
        assert_eq!(alpha(0, 0), 255);
        assert_eq!(alpha(9, 9), 255);
    }

    #[test]
    fn date_sections() {
        let today = chrono::NaiveDate::from_ymd_opt(2026, 11, 28).unwrap();
        let at = |d: &str| format!("{d}T12:00:00+01:00");
        assert_eq!(date_label(&at("2026-11-28"), today), "Hoy");
        assert_eq!(date_label(&at("2026-11-27"), today), "Ayer");
        assert_eq!(date_label(&at("2026-11-24"), today), "Esta semana");
        assert_eq!(date_label(&at("2026-03-02"), today), "Marzo");
        assert_eq!(date_label(&at("2025-03-02"), today), "Marzo de 2025");
    }

    #[test]
    fn usd_format_and_option_labels() {
        assert_eq!(format_usd(0.042), "0,042 $");
        assert_eq!(format_usd(0.668), "0,67 $");
        assert_eq!(option_chip_label("quality", "high").as_deref(), Some("calidad high"));
        assert_eq!(option_chip_label(COUNT, "2"), None);
        assert_eq!(option_chip_label("size", "auto"), None);
    }
}
