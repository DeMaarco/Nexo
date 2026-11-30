#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod db;
mod providers;
mod tools {
    pub mod chat_artifacts;
    pub mod code_harness;
    pub mod command_policy;
    pub mod explore;
}
mod workspace {
    pub mod attachments;
    pub mod checkpoints;
    pub mod fs_guard;
    pub mod git;
}
mod ui {
    pub mod app_shell;
    pub mod assets;
    pub mod chart_canvas;
    pub mod chat_view;
    pub mod code_view;
    pub mod code_widgets;
    pub mod images_view;
    pub mod markdown;
    pub mod selection;
    pub mod settings_view;
    pub mod spending_view;
    pub mod usage;
    pub mod weather_card;
}

use std::path::PathBuf;
use std::sync::Arc;

use gpui::{
    App, AppContext, Application, Bounds, TitlebarOptions, WindowBounds, WindowOptions, px, size,
};

use db::Db;
use ui::app_shell::{AppShell, CatalogHandle, ModelCatalog, bind_text_input_keys};

pub const APP_NAME: &str = "Nexo";

/// Rutas locales de la aplicación (`Documentos/Nexo/...` y directorio de datos).
#[derive(Clone, Debug)]
pub struct AppPaths {
    pub root: PathBuf,
    pub images: PathBuf,
    pub artifacts: PathBuf,
    pub attachments: PathBuf,
    pub database: PathBuf,
}

impl gpui::Global for AppPaths {}

impl AppPaths {
    /// Resuelve y crea (si no existen) las carpetas de la app.
    pub fn init() -> Result<Self, String> {
        let documents = directories::UserDirs::new()
            .and_then(|dirs| dirs.document_dir().map(PathBuf::from))
            .ok_or("No se pudo resolver la carpeta Documentos")?;
        let root = documents.join(APP_NAME);
        let images = root.join("imagenes");
        let artifacts = root.join("artefactos");
        let attachments = root.join("adjuntos");
        for dir in [&root, &images, &artifacts, &attachments] {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }

        let project = directories::ProjectDirs::from("com", APP_NAME, APP_NAME)
            .ok_or("No se pudo resolver el directorio de datos local")?;
        let data_dir = project.data_local_dir().to_path_buf();
        std::fs::create_dir_all(&data_dir).map_err(|e| format!("{}: {e}", data_dir.display()))?;

        Ok(Self {
            root,
            images,
            artifacts,
            attachments,
            database: data_dir.join("app_data.db"),
        })
    }
}

/// Runtime de Tokio compartido: red, streaming y procesos se ejecutan aquí y
/// se comunican con el hilo de UI de GPUI mediante canales.
pub struct TokioRuntime(Option<Arc<tokio::runtime::Runtime>>);

impl gpui::Global for TokioRuntime {}

impl Drop for TokioRuntime {
    /// Al salir no se espera a las lecturas bloqueantes (p. ej. la tubería de Codex).
    fn drop(&mut self) {
        if let Some(runtime) = self.0.take().and_then(|rt| Arc::try_unwrap(rt).ok()) {
            runtime.shutdown_background();
        }
    }
}

pub fn tokio_handle(cx: &App) -> tokio::runtime::Handle {
    cx.global::<TokioRuntime>()
        .0
        .as_ref()
        .expect("runtime de Tokio")
        .handle()
        .clone()
}

fn main() {
    let paths = AppPaths::init().expect("inicializar carpetas en Documentos");
    let db = Db::open(&paths.database).expect("abrir la base de datos SQLite");
    // Si la app se cerró mientras sustituía una respuesta, vuelve la anterior.
    // El candado se conserva hasta salir.
    let _instance = db
        .recover_if_alone(&paths.database.with_extension("lock"))
        .inspect_err(|e| eprintln!("No se pudo recuperar una conversación: {e}"));
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("iniciar runtime de Tokio");

    Application::new()
        .with_assets(ui::assets::Assets)
        .run(move |cx: &mut App| {
            ui::assets::load_fonts(cx);
            cx.set_global(paths);
            cx.set_global(db);
            cx.set_global(TokioRuntime(Some(Arc::new(runtime))));
            bind_text_input_keys(cx);
            ui::selection::init(cx);
            let catalog = cx.new(|_| ModelCatalog::default());
            cx.set_global(CatalogHandle(catalog));
            let usage = cx.new(|_| ui::usage::AccountUsage::new());
            cx.set_global(ui::usage::UsageHandle(usage));

            let bounds = Bounds::centered(None, size(px(1440.), px(900.)), cx);
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    // Barra de título propia: se oculta la del sistema y la app dibuja
                    // la suya (zonas de arrastre y botones de ventana en `app_shell`).
                    titlebar: Some(TitlebarOptions {
                        title: Some(APP_NAME.into()),
                        appears_transparent: true,
                        ..Default::default()
                    }),
                    window_min_size: Some(size(px(900.), px(600.))),
                    ..Default::default()
                },
                |window, cx| cx.new(|cx| AppShell::new(window, cx)),
            )
            .expect("abrir ventana principal");
            ui::usage::AccountUsage::refresh_global(cx);

            cx.on_window_closed(|cx| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();
            cx.activate(true);
        });
}
