#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod db;
mod providers;
mod tools {
    pub mod chat_artifacts;
    pub mod code_harness;
}
mod workspace {
    pub mod attachments;
    pub mod fs_guard;
}
mod ui {
    pub mod app_shell;
    pub mod chart_canvas;
    pub mod chat_view;
    pub mod code_view;
    pub mod images_view;
    pub mod settings_view;
}

use std::path::PathBuf;
use std::sync::Arc;

use gpui::{
    App, AppContext, Application, Bounds, TitlebarOptions, WindowBounds, WindowOptions, px, size,
};

use db::Db;
use ui::app_shell::{AppShell, bind_text_input_keys};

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
pub struct TokioRuntime(Arc<tokio::runtime::Runtime>);

impl gpui::Global for TokioRuntime {}

pub fn tokio_handle(cx: &App) -> tokio::runtime::Handle {
    cx.global::<TokioRuntime>().0.handle().clone()
}

fn main() {
    let paths = AppPaths::init().expect("inicializar carpetas en Documentos");
    let db = Db::open(&paths.database).expect("abrir la base de datos SQLite");
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("iniciar runtime de Tokio");

    Application::new().run(move |cx: &mut App| {
        cx.set_global(paths);
        cx.set_global(db);
        cx.set_global(TokioRuntime(Arc::new(runtime)));
        bind_text_input_keys(cx);

        let bounds = Bounds::centered(None, size(px(1440.), px(900.)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some(APP_NAME.into()),
                    ..Default::default()
                }),
                window_min_size: Some(size(px(900.), px(600.))),
                ..Default::default()
            },
            |window, cx| cx.new(|cx| AppShell::new(window, cx)),
        )
        .expect("abrir ventana principal");

        cx.on_window_closed(|cx| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        cx.activate(true);
    });
}
