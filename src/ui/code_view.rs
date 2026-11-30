//! Modo Código: árbol de archivos, conversación con el mini harness y un panel
//! lateral con la aprobación en curso (diff por bloques, comandos con «Permitir
//! siempre», planes) y tres pestañas: Terminal (salida en vivo), Cambios (git y
//! deshacer turno) y el visor del archivo abierto.

use std::ops::Range;
use std::path::PathBuf;

use gpui::{
    AnyElement, App, ClickEvent, Context, Entity, HighlightStyle, PathPromptOptions, Rgba,
    ScrollHandle, SharedString, StyledText, Window, div, prelude::*, px, relative, rgb,
};
use similar::ChangeTag;

use crate::db::Db;
use crate::db::models::{ConversationMode, ProviderKind};
use crate::providers::{ApprovalKind, ApprovalRequest, DiffLine};
use crate::tools::code_harness::{self, hunk_count};
use crate::ui::app_shell::{
    TextInput, TextSubmitted, checkbox, icon, icon_button, icon_glyph, panel_header, theme,
    tooltip,
};
use crate::ui::chat_view::{ChatView, ChatViewEvent};
use crate::ui::code_widgets::{
    diff_stats, enter, exit_code, pulse_dot, render_diff, spinner, stat_blocks, stat_counts,
};
use crate::ui::markdown::render_markdown;
use crate::workspace::attachments;
use crate::workspace::checkpoints::{self, Checkpoint};
use crate::workspace::fs_guard::{FsGuard, WalkEntry};
use crate::workspace::git::{self, GitStatus};

const MAX_TREE_ENTRIES: usize = 3000;
/// Líneas que muestra el visor de archivos.
const MAX_VIEW_LINES: usize = 3000;
/// Líneas visibles de un comando mientras se ejecuta (las últimas).
const LIVE_TAIL_LINES: usize = 80;
/// Lo que se guarda de la salida en vivo de cada comando.
const MAX_LIVE_BYTES: usize = 200_000;

struct CommandRecord {
    /// Llamada del harness (los comandos de Codex no tienen).
    id: Option<String>,
    command: String,
    output: String,
    running: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SideTab {
    Terminal,
    Changes,
    File,
}

struct OpenFile {
    relative: String,
    absolute: PathBuf,
    lines: Vec<String>,
    total: usize,
    error: Option<String>,
}

pub struct CodeView {
    chat: Entity<ChatView>,
    guard: Option<FsGuard>,
    tree: Vec<WalkEntry>,
    pending: Option<ApprovalRequest>,
    /// Contador de solicitudes: da a cada una su propia animación de entrada.
    approval_seq: u64,
    /// Bloques marcados de la edición pendiente.
    hunks: Vec<bool>,
    commands: Vec<CommandRecord>,
    terminal_scroll: ScrollHandle,
    status: Option<String>,
    /// Panel lateral: abierto, pestaña y si flota (ventana estrecha).
    side_open: bool,
    side_tab: SideTab,
    side_overlay: bool,
    file: Option<OpenFile>,
    /// Pestaña Cambios: estado de git, archivo elegido y su diff.
    git: Option<GitStatus>,
    git_loaded: bool,
    git_error: Option<String>,
    git_selected: Option<String>,
    git_diff: Vec<DiffLine>,
    commit_input: Entity<TextInput>,
    commit_busy: bool,
    commit_note: Option<(String, bool)>,
    /// Ediciones sin revertir del último turno y si se ocultó el aviso.
    last_turn: Vec<Checkpoint>,
    undo_dismissed: bool,
    undo_note: Option<String>,
    /// Último valor visto de `checkpoints::generation()`.
    generation: u64,
    /// Reglas «Permitir siempre» del proyecto y si se muestran.
    allow_rules: Vec<String>,
    rules_open: bool,
    /// El turno en curso empezó con la ventana sin foco (para avisar al acabar).
    running: bool,
}

/// Ancho mínimo que se reserva a la conversación antes de mostrar el panel al lado.
const MIN_CHAT_WIDTH: f32 = 420.;
/// Ancho del riel de modos y de la lista de conversaciones (por defecto).
const RAIL_WIDTH: f32 = 48.;
const LIST_WIDTH: f32 = 190.;

/// Color de «esperando al usuario».
fn waiting_color() -> Rgba {
    theme::provider(ProviderKind::Anthropic)
}

/// Aviso del sistema (Windows/macOS) cuando la ventana no tiene el foco.
fn notify(body: String) {
    std::thread::spawn(move || {
        let _ = notify_rust::Notification::new()
            .summary("Nexo · Modo Código")
            .body(&body)
            .show();
    });
}

impl CodeView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        if let Some(data) = cx.global::<crate::AppPaths>().database.parent() {
            checkpoints::init(data.join("checkpoints"));
        }
        let chat = cx.new(|cx| ChatView::with_mode(ConversationMode::Code, cx));
        cx.subscribe_in(&chat, window, |this, _, event: &ChatViewEvent, window, cx| {
            match event {
                ChatViewEvent::Approval(request) => {
                    // Si quedaba una solicitud anterior sin responder, se rechaza.
                    if let Some(previous) = this.pending.replace(request.clone()) {
                        previous.respond(false);
                    }
                    this.hunks = match &request.kind {
                        ApprovalKind::Edit { diff, .. } => vec![true; hunk_count(diff)],
                        _ => Vec::new(),
                    };
                    this.approval_seq += 1;
                    if !window.is_window_active() {
                        let what = match &request.kind {
                            ApprovalKind::Edit { path, .. } => format!("editar {path}"),
                            ApprovalKind::Command { command, .. } => format!("ejecutar {command}"),
                            ApprovalKind::Plan { .. } => "aprobar el plan".to_string(),
                        };
                        notify(format!("El agente espera tu aprobación para {what}"));
                    }
                }
                // El turno terminó (o falló): una solicitud que siga abierta ya no
                // tiene a nadie esperando, así que se retira.
                ChatViewEvent::Finished => {
                    if let Some(stale) = this.pending.take() {
                        stale.respond(false);
                    }
                    for record in this.commands.iter_mut().filter(|r| r.running) {
                        record.running = false;
                    }
                    // En Auto y Libre los cambios se aplican sin aprobación: refresca.
                    this.refresh_tree();
                    this.refresh_last_turn(true);
                    this.reload_file();
                    if this.side_open && this.side_tab == SideTab::Changes {
                        this.refresh_git(cx);
                    }
                    if !window.is_window_active() {
                        let changed = this.last_turn.len();
                        notify(if changed > 0 {
                            format!(
                                "El agente terminó · {changed} archivo{} cambiado{}",
                                if changed == 1 { "" } else { "s" },
                                if changed == 1 { "" } else { "s" }
                            )
                        } else {
                            "El agente terminó su respuesta".to_string()
                        });
                    }
                    this.running = false;
                }
                ChatViewEvent::CommandOutput { command, output } => {
                    this.commands.push(CommandRecord {
                        id: None,
                        command: command.clone(),
                        output: output.clone(),
                        running: false,
                    });
                    this.terminal_scroll.scroll_to_bottom();
                }
                ChatViewEvent::CommandStarted { id, command } => {
                    this.running = true;
                    this.commands.push(CommandRecord {
                        id: Some(id.clone()),
                        command: command.clone(),
                        output: String::new(),
                        running: true,
                    });
                    this.side_open = true;
                    this.side_tab = SideTab::Terminal;
                    this.terminal_scroll.scroll_to_bottom();
                }
                ChatViewEvent::CommandChunk { id, text } => {
                    if let Some(record) = this.record_mut(id)
                        && record.output.len() < MAX_LIVE_BYTES
                    {
                        record.output.push_str(text);
                    }
                    this.terminal_scroll.scroll_to_bottom();
                }
                ChatViewEvent::CommandFinished { id, output } => {
                    if let Some(record) = this.record_mut(id) {
                        record.output = output.clone();
                        record.running = false;
                    }
                    this.terminal_scroll.scroll_to_bottom();
                }
            }
            cx.notify();
        })
        .detach();
        let commit_input = cx.new(|cx| TextInput::new(cx, "Mensaje del commit").chromeless());
        cx.subscribe(&commit_input, |this, _, _: &TextSubmitted, cx| this.commit(cx))
            .detach();
        Self {
            chat,
            guard: None,
            tree: Vec::new(),
            pending: None,
            approval_seq: 0,
            hunks: Vec::new(),
            commands: Vec::new(),
            terminal_scroll: ScrollHandle::new(),
            status: None,
            side_open: false,
            side_tab: SideTab::Terminal,
            side_overlay: false,
            file: None,
            git: None,
            git_loaded: false,
            git_error: None,
            git_selected: None,
            git_diff: Vec::new(),
            commit_input,
            commit_busy: false,
            commit_note: None,
            last_turn: Vec::new(),
            undo_dismissed: true,
            undo_note: None,
            generation: checkpoints::generation(),
            allow_rules: Vec::new(),
            rules_open: false,
            running: false,
        }
    }

    fn record_mut(&mut self, id: &str) -> Option<&mut CommandRecord> {
        self.commands
            .iter_mut()
            .rev()
            .find(|r| r.id.as_deref() == Some(id))
    }

    /// Revalida el modelo elegido en el chat de código.
    pub fn refresh_selection(&mut self, cx: &mut Context<Self>) {
        self.chat.update(cx, |chat, cx| chat.refresh_selection(cx));
    }

    fn open_folder(&mut self, cx: &mut Context<Self>) {
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Abrir carpeta".into()),
        });
        cx.spawn(async move |this, cx| {
            let Some(path) = receiver
                .await
                .ok()
                .and_then(|r| r.ok())
                .flatten()
                .and_then(|paths| paths.into_iter().next())
            else {
                return;
            };
            this.update(cx, |this, cx| match FsGuard::new(&path) {
                Ok(guard) => {
                    let root = guard.root().to_path_buf();
                    this.allow_rules = code_harness::allow_rules(cx.global::<Db>(), &root);
                    this.guard = Some(guard);
                    this.commands.clear();
                    this.status = None;
                    this.file = None;
                    this.git = None;
                    this.git_loaded = false;
                    this.git_selected = None;
                    this.git_diff.clear();
                    this.commit_note = None;
                    this.undo_note = None;
                    if this.side_tab == SideTab::File {
                        this.side_tab = SideTab::Terminal;
                    }
                    if let Some(pending) = this.pending.take() {
                        pending.respond(false);
                    }
                    this.refresh_tree();
                    this.refresh_last_turn(false);
                    if this.side_open && this.side_tab == SideTab::Changes {
                        this.refresh_git(cx);
                    }
                    this.chat
                        .update(cx, |chat, cx| chat.set_workspace(Some(root), cx));
                    cx.notify();
                }
                Err(e) => {
                    this.status = Some(e);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    fn refresh_tree(&mut self) {
        self.tree = match &self.guard {
            Some(guard) => guard.walk(guard.root(), MAX_TREE_ENTRIES),
            None => Vec::new(),
        };
    }

    /// Recalcula las ediciones del último turno (`show`: volver a mostrar el aviso).
    fn refresh_last_turn(&mut self, show: bool) {
        let previous: Vec<String> = self.last_turn.iter().map(|c| c.call_id.clone()).collect();
        self.last_turn = match &self.guard {
            Some(guard) => checkpoints::last_turn(guard.root()),
            None => Vec::new(),
        };
        let changed = self
            .last_turn
            .iter()
            .any(|c| !previous.contains(&c.call_id));
        if show && changed {
            self.undo_dismissed = false;
            self.undo_note = None;
        }
    }

    fn undo_last_turn(&mut self, cx: &mut Context<Self>) {
        let (done, errors) = checkpoints::revert_all(&self.last_turn);
        self.undo_note = Some(if errors.is_empty() {
            format!(
                "{done} cambio{} deshecho{}",
                if done == 1 { "" } else { "s" },
                if done == 1 { "" } else { "s" }
            )
        } else {
            format!("Deshechos {done}; no se pudo con {}: {}", errors.len(), errors[0])
        });
        self.after_revert(cx);
    }

    /// Tras revertir (aquí o desde una tarjeta): todo lo que muestra archivos.
    fn after_revert(&mut self, cx: &mut Context<Self>) {
        self.generation = checkpoints::generation();
        self.refresh_tree();
        self.refresh_last_turn(false);
        self.reload_file();
        if self.git_loaded {
            self.refresh_git(cx);
        }
        cx.notify();
    }

    fn respond(&mut self, approved: bool, cx: &mut Context<Self>) {
        if let Some(request) = self.pending.take() {
            let partial = approved
                && request.partial
                && self.hunks.len() > 1
                && self.hunks.iter().any(|h| !h);
            if partial {
                request.respond_hunks(self.hunks.clone());
            } else {
                request.respond(approved);
            }
            self.after_response(&request, approved, cx);
        }
        cx.notify();
    }

    /// Ejecuta el comando pendiente y guarda la regla para el proyecto.
    fn respond_always(&mut self, cx: &mut Context<Self>) {
        let Some(request) = self.pending.take() else {
            return;
        };
        if let (Some(rule), Some(guard)) = (request.always_rule.clone(), &self.guard)
            && !self.allow_rules.contains(&rule)
        {
            self.allow_rules.push(rule);
            code_harness::save_allow_rules(cx.global::<Db>(), guard.root(), &self.allow_rules);
        }
        request.respond_always();
        self.after_response(&request, true, cx);
        cx.notify();
    }

    fn after_response(&mut self, request: &ApprovalRequest, approved: bool, cx: &mut Context<Self>) {
        if approved && matches!(request.kind, ApprovalKind::Edit { .. }) {
            self.refresh_tree();
        }
        self.hunks.clear();
        self.chat.update(cx, |chat, cx| chat.approval_resolved(cx));
    }

    fn remove_rule(&mut self, rule: &str, cx: &mut Context<Self>) {
        self.allow_rules.retain(|r| r != rule);
        if let Some(guard) = &self.guard {
            code_harness::save_allow_rules(cx.global::<Db>(), guard.root(), &self.allow_rules);
        }
        cx.notify();
    }

    // ------------------------------------------------------------- visor

    fn open_file(&mut self, entry: &WalkEntry, cx: &mut Context<Self>) {
        self.file = Some(OpenFile {
            relative: entry.relative.clone(),
            absolute: entry.absolute.clone(),
            lines: Vec::new(),
            total: 0,
            error: None,
        });
        self.reload_file();
        self.side_open = true;
        self.side_tab = SideTab::File;
        self.side_overlay = true;
        cx.notify();
    }

    fn reload_file(&mut self) {
        let Some(file) = &mut self.file else {
            return;
        };
        match std::fs::read(&file.absolute) {
            Ok(bytes) => {
                let text = String::from_utf8_lossy(&bytes);
                file.total = text.lines().count();
                file.lines = text
                    .lines()
                    .take(MAX_VIEW_LINES)
                    .map(|l| l.replace('\t', "    "))
                    .collect();
                file.error = None;
            }
            Err(e) => {
                file.lines.clear();
                file.total = 0;
                file.error = Some(format!("No se pudo leer: {e}"));
            }
        }
    }

    // ------------------------------------------------------------- git

    fn show_changes(&mut self, cx: &mut Context<Self>) {
        self.side_open = true;
        self.side_tab = SideTab::Changes;
        self.side_overlay = true;
        self.refresh_last_turn(false);
        self.refresh_git(cx);
        cx.notify();
    }

    fn refresh_git(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.guard.as_ref().map(|g| g.root().to_path_buf()) else {
            return;
        };
        let task = crate::tokio_handle(cx).spawn_blocking(move || git::status(&root));
        cx.spawn(async move |this, cx| {
            let result = task.await.map_err(|e| e.to_string()).and_then(|r| r);
            this.update(cx, |this, cx| {
                this.git_loaded = true;
                match result {
                    Ok(status) => {
                        this.git_error = None;
                        if let (Some(selected), Some(status)) = (&this.git_selected, &status)
                            && !status.files.iter().any(|f| &f.path == selected)
                        {
                            this.git_selected = None;
                            this.git_diff.clear();
                        }
                        this.git = status;
                        if let Some(path) = this.git_selected.clone() {
                            this.select_git_file(path, cx);
                        }
                    }
                    Err(e) => this.git_error = Some(e),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn select_git_file(&mut self, path: String, cx: &mut Context<Self>) {
        let Some(top) = self.git.as_ref().map(|g| g.top.clone()) else {
            return;
        };
        self.git_selected = Some(path.clone());
        let task = crate::tokio_handle(cx).spawn_blocking(move || {
            let (old, new) = git::versions(&top, &path);
            code_harness::compute_diff(&old, &new)
        });
        cx.spawn(async move |this, cx| {
            if let Ok(diff) = task.await {
                this.update(cx, |this, cx| {
                    this.git_diff = diff;
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
        cx.notify();
    }

    fn commit(&mut self, cx: &mut Context<Self>) {
        if self.commit_busy {
            return;
        }
        let Some(top) = self.git.as_ref().map(|g| g.top.clone()) else {
            return;
        };
        let message = self.commit_input.read(cx).text();
        if message.trim().is_empty() {
            self.commit_note = Some(("Escribe un mensaje o pulsa Sugerir".into(), false));
            cx.notify();
            return;
        }
        self.commit_busy = true;
        let task =
            crate::tokio_handle(cx).spawn_blocking(move || git::commit_all(&top, &message));
        cx.spawn(async move |this, cx| {
            let result = task.await.map_err(|e| e.to_string()).and_then(|r| r);
            this.update(cx, |this, cx| {
                this.commit_busy = false;
                match result {
                    Ok(summary) => {
                        this.commit_note = Some((summary, true));
                        this.commit_input.update(cx, |input, cx| input.set_text("", cx));
                        this.git_selected = None;
                        this.git_diff.clear();
                    }
                    Err(e) => this.commit_note = Some((e, false)),
                }
                this.refresh_git(cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// Pide al modelo elegido un mensaje de commit para los cambios.
    fn suggest_commit(&mut self, cx: &mut Context<Self>) {
        if self.commit_busy {
            return;
        }
        let Some(top) = self.git.as_ref().map(|g| g.top.clone()) else {
            return;
        };
        let Some(access) = self.chat.read(cx).model_access(cx) else {
            self.commit_note = Some(("Elige un modelo para sugerir el mensaje".into(), false));
            cx.notify();
            return;
        };
        self.commit_busy = true;
        self.commit_note = Some(("Pensando un mensaje…".into(), true));
        let task = crate::tokio_handle(cx).spawn(async move {
            let diff = tokio::task::spawn_blocking(move || git::diff_for_message(&top, 24_000))
                .await
                .map_err(|e| e.to_string())?;
            crate::tools::explore::complete_once(
                &access,
                "Escribes mensajes de commit. Responde sólo con el mensaje, sin comillas ni \
                 explicaciones: una primera línea en imperativo de menos de 72 caracteres y, si \
                 hace falta, una línea en blanco y viñetas breves. Usa el idioma de los commits \
                 recientes si se nota; si no, español.",
                &format!("Cambios a confirmar:\n\n{diff}"),
            )
            .await
        });
        cx.spawn(async move |this, cx| {
            let result = task.await.map_err(|e| e.to_string()).and_then(|r| r);
            this.update(cx, |this, cx| {
                this.commit_busy = false;
                match result {
                    Ok(message) => {
                        let message = message.trim().trim_matches('`').trim().to_string();
                        // El campo es de una línea: el resumen va arriba, el resto se une.
                        let single = message
                            .lines()
                            .map(str::trim)
                            .filter(|l| !l.is_empty())
                            .collect::<Vec<_>>()
                            .join(" · ");
                        this.commit_input
                            .update(cx, |input, cx| input.set_text(single, cx));
                        this.commit_note = None;
                    }
                    Err(e) => this.commit_note = Some((format!("No se pudo sugerir: {e}"), false)),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    // ------------------------------------------------------------- árbol

    fn render_tree(&self, cx: &mut Context<Self>) -> gpui::Div {
        let root = self.guard.as_ref().map(|guard| {
            let full = guard
                .root()
                .to_string_lossy()
                .trim_start_matches(r"\\?\")
                .to_string();
            let name = guard
                .root()
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| full.clone());
            (name, full)
        });
        let open = self
            .file
            .as_ref()
            .filter(|_| self.side_open && self.side_tab == SideTab::File)
            .map(|f| f.relative.clone());
        div()
            .w(px(240.))
            .h_full()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .bg(theme::panel())
            .border_r_1()
            .border_color(theme::border())
            .child(
                panel_header()
                    .child(icon_glyph(icon::FOLDER, 14., theme::faint()))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(12.))
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(theme::muted())
                            .children(root.as_ref().map(|(name, _)| name.clone())),
                    )
                    .when(self.guard.is_some(), |d| {
                        d.child(
                            icon_button(
                                "show-changes",
                                icon::LIST,
                                cx.listener(|this, _, _, cx| this.show_changes(cx)),
                            )
                            .tooltip(tooltip("Cambios (git)")),
                        )
                        .child(
                            icon_button(
                                "refresh-tree",
                                icon::REFRESH,
                                cx.listener(|this, _, _, cx| {
                                    this.refresh_tree();
                                    this.reload_file();
                                    cx.notify();
                                }),
                            )
                            .tooltip(tooltip("Refrescar")),
                        )
                    })
                    .child(
                        icon_button(
                            "open-folder",
                            icon::FOLDER_OPEN,
                            cx.listener(|this, _, _, cx| this.open_folder(cx)),
                        )
                        .tooltip(tooltip("Abrir carpeta")),
                    ),
            )
            .children(self.status.clone().map(|s| {
                div()
                    .px(px(10.))
                    .py(px(6.))
                    .text_size(px(12.))
                    .text_color(theme::danger())
                    .child(s)
            }))
            .when(self.guard.is_none(), |d| {
                d.child(
                    div().w_full().pt(px(40.)).flex().justify_center().child(
                        div()
                            .id("open-folder-empty")
                            .flex()
                            .flex_col()
                            .items_center()
                            .gap(px(8.))
                            .p(px(14.))
                            .rounded(px(theme::RADIUS_LG))
                            .cursor_pointer()
                            .hover(|s| s.bg(theme::surface()))
                            .child(icon_glyph(icon::FOLDER_OPEN, 26., theme::muted()))
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .text_color(theme::muted())
                                    .child("Abrir carpeta"),
                            )
                            .on_click(cx.listener(|this, _, _, cx| this.open_folder(cx))),
                    ),
                )
            })
            .child(
                div()
                    .id("file-tree")
                    .flex_1()
                    .overflow_y_scroll()
                    .p(px(4.))
                    .text_size(px(13.))
                    .children(self.tree.iter().enumerate().map(|(i, entry)| {
                        let name = entry
                            .relative
                            .rsplit('/')
                            .next()
                            .unwrap_or(&entry.relative)
                            .to_string();
                        let selected = open.as_deref() == Some(entry.relative.as_str());
                        let clicked = entry.clone();
                        div()
                            .id(("tree-entry", i))
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .pl(px(6. + entry.depth as f32 * 12.))
                            .pr(px(6.))
                            .h(px(22.))
                            .rounded(px(theme::RADIUS_SM))
                            .when(selected, |d| d.bg(theme::raised()))
                            .text_color(if entry.is_dir || selected {
                                theme::text()
                            } else {
                                theme::muted()
                            })
                            .child(icon_glyph(
                                if entry.is_dir {
                                    icon::FOLDER
                                } else {
                                    icon::FILE
                                },
                                13.,
                                theme::faint(),
                            ))
                            .child(div().truncate().child(name))
                            .when(!entry.is_dir, |d| {
                                d.cursor_pointer()
                                    .hover(|s| s.bg(theme::surface()).text_color(theme::text()))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.open_file(&clicked, cx)
                                    }))
                            })
                    })),
            )
            .children(root.map(|(_, full)| {
                div()
                    .px(px(10.))
                    .py(px(5.))
                    .border_t_1()
                    .border_color(theme::border())
                    .text_size(px(11.))
                    .text_color(theme::faint())
                    .truncate()
                    .child(full)
            }))
    }

    // ------------------------------------------------------------- aprobación

    /// Diff de la edición pendiente, por bloques con su casilla.
    fn render_hunks(&self, diff: &[DiffLine], cx: &mut Context<Self>) -> gpui::Div {
        let hunks = split_hunks(diff);
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .children(hunks.into_iter().enumerate().map(|(i, lines)| {
                let accepted = self.hunks.get(i).copied().unwrap_or(true);
                let (added, removed) = diff_stats(&lines);
                let first = lines
                    .iter()
                    .find_map(|l| l.new_line.or(l.old_line))
                    .unwrap_or(1);
                let toggle = move |this: &mut Self, cx: &mut Context<Self>| {
                    if let Some(h) = this.hunks.get_mut(i) {
                        *h = !*h;
                    }
                    cx.notify();
                };
                div()
                    .rounded(px(theme::RADIUS))
                    .border_1()
                    .border_color(if accepted {
                        theme::border()
                    } else {
                        theme::tint(theme::danger(), 0.3)
                    })
                    .bg(theme::rail())
                    .overflow_hidden()
                    .child(
                        div()
                            .id(SharedString::from(format!("hunk-head-{i}")))
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .h(px(28.))
                            .px(px(8.))
                            .bg(theme::panel())
                            .border_b_1()
                            .border_color(theme::border())
                            .cursor_pointer()
                            .hover(|s| s.bg(theme::surface()))
                            .on_click(cx.listener(move |this, _, _, cx| toggle(this, cx)))
                            .child(checkbox(
                                SharedString::from(format!("hunk-check-{i}")),
                                accepted,
                                theme::success(),
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    toggle(this, cx)
                                }),
                            ))
                            .child(
                                div()
                                    .flex_1()
                                    .text_size(px(12.))
                                    .text_color(if accepted {
                                        theme::text()
                                    } else {
                                        theme::faint()
                                    })
                                    .child(format!("Bloque {} · línea {first}", i + 1)),
                            )
                            .child(stat_counts(added, removed, 11.)),
                    )
                    .when(accepted, |d| {
                        d.child(
                            div()
                                .id(SharedString::from(format!("hunk-diff-{i}")))
                                .overflow_x_scroll()
                                .child(render_diff(&lines, None)),
                        )
                    })
            }))
    }

    /// Tarjeta de aprobación: cabecera que late, detalle de la edición, del
    /// comando o del plan, y sus botones.
    fn render_approval(&self, request: &ApprovalRequest, cx: &mut Context<Self>) -> AnyElement {
        let waiting = waiting_color();
        let mut buttons: Vec<AnyElement> = vec![
            action_button(
                "reject",
                icon::CLOSE,
                "Rechazar".into(),
                None,
                cx.listener(|this, _, _, cx| this.respond(false, cx)),
            )
            .into_any_element(),
        ];
        let (kind_label, approve_label, body): (&str, SharedString, gpui::Div) = match &request.kind {
            ApprovalKind::Edit {
                path, reason, diff, ..
            } => {
                let (added, removed) = diff_stats(diff);
                let is_new = !diff
                    .iter()
                    .any(|l| l.tag != ChangeTag::Insert && !l.is_separator());
                let (dir, name) = match path.rsplit_once(['/', '\\']) {
                    Some((dir, name)) => (Some(format!("{dir}/")), name.to_string()),
                    None => (None, path.clone()),
                };
                let by_hunks = request.partial && self.hunks.len() > 1;
                let chosen = self.hunks.iter().filter(|h| **h).count();
                let body = div()
                    .flex()
                    .flex_col()
                    .gap(px(10.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(icon_glyph(icon::FILE, 15., theme::accent()))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .items_baseline()
                                    .gap(px(6.))
                                    .overflow_hidden()
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .text_size(px(13.))
                                            .font_weight(gpui::FontWeight::SEMIBOLD)
                                            .child(name),
                                    )
                                    .children(dir.map(|dir| {
                                        div()
                                            .min_w_0()
                                            .truncate()
                                            .text_size(px(11.))
                                            .text_color(theme::faint())
                                            .child(dir)
                                    })),
                            )
                            .when(is_new, |d| d.child(badge("nuevo", theme::success()))),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(10.))
                            .child(stat_counts(added, removed, 12.))
                            .child(stat_blocks(added, removed))
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(theme::faint())
                                    .child(if by_hunks {
                                        format!(
                                            "{} bloques · marca los que quieras aplicar",
                                            self.hunks.len()
                                        )
                                    } else {
                                        format!("{} líneas cambiadas", added + removed)
                                    }),
                            ),
                    )
                    .when(!reason.is_empty(), |d| {
                        d.child(
                            div()
                                .pl(px(10.))
                                .border_l_2()
                                .border_color(theme::tint(theme::accent(), 0.4))
                                .text_size(px(12.))
                                .line_height(px(18.))
                                .text_color(theme::muted())
                                .child(reason.clone()),
                        )
                    })
                    .child(if by_hunks {
                        self.render_hunks(diff, cx)
                    } else {
                        div().child(
                            div()
                                .id("diff-view")
                                .overflow_x_scroll()
                                .rounded(px(theme::RADIUS))
                                .border_1()
                                .border_color(theme::border())
                                .bg(theme::rail())
                                .child(render_diff(diff, None)),
                        )
                    });
                let label = if by_hunks && chosen < self.hunks.len() {
                    format!("Aplicar {chosen} de {}", self.hunks.len())
                } else {
                    "Aplicar cambios".to_string()
                };
                ("Edición de archivo", label.into(), body)
            }
            ApprovalKind::Command { command, .. } => {
                if let Some(rule) = request.always_rule.clone() {
                    // La regla es el comando exacto: el botón recorta los largos.
                    let shown = if rule.chars().count() > 40 {
                        format!("{}…", rule.chars().take(40).collect::<String>())
                    } else {
                        rule
                    };
                    buttons.push(
                        action_button(
                            "approve-always",
                            icon::CHECK,
                            format!("Permitir siempre «{shown}»").into(),
                            None,
                            cx.listener(|this, _, _, cx| this.respond_always(cx)),
                        )
                        .into_any_element(),
                    );
                }
                let body = div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .child(
                        div()
                            .rounded(px(theme::RADIUS))
                            .border_1()
                            .border_color(theme::border())
                            .bg(theme::rail())
                            .overflow_hidden()
                            .child(terminal_dots())
                            .child(
                                div()
                                    .flex()
                                    .gap(px(8.))
                                    .px(px(10.))
                                    .py(px(8.))
                                    .font_family(theme::MONO)
                                    .text_size(px(12.))
                                    .line_height(px(18.))
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .text_color(theme::success())
                                            .font_weight(gpui::FontWeight::BOLD)
                                            .child("$"),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .text_color(theme::text())
                                            .child(command.clone()),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .text_size(px(11.))
                            .text_color(theme::faint())
                            .child(icon_glyph(icon::FOLDER, 12., theme::faint()))
                            .child("Raíz del proyecto · la salida se verá en vivo en la terminal"),
                    );
                ("Comando de terminal", "Ejecutar".into(), body)
            }
            ApprovalKind::Plan { plan, .. } => {
                let body = div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(theme::faint())
                            .child("Si lo apruebas, el agente pasa a modo Supervisado y empieza a hacer los cambios."),
                    )
                    .child(
                        div()
                            .p(px(10.))
                            .rounded(px(theme::RADIUS))
                            .border_1()
                            .border_color(theme::border())
                            .bg(theme::rail())
                            .text_size(px(13.))
                            .child(render_markdown(
                                plan,
                                format!("plan-{}", self.approval_seq),
                                cx,
                            )),
                    );
                ("Plan propuesto", "Aprobar y ejecutar".into(), body)
            }
        };
        buttons.push(
            action_button(
                "approve",
                icon::CHECK,
                approve_label,
                Some(theme::success()),
                cx.listener(|this, _, _, cx| this.respond(true, cx)),
            )
            .into_any_element(),
        );

        // La cabecera y los botones quedan fijos; sólo el contenido se desplaza, así
        // un diff o un comando largo nunca empuja los botones fuera de la ventana.
        enter(
            div()
                .flex()
                .flex_col()
                .min_h_0()
                .max_h(relative(0.8))
                .border_b_1()
                .border_color(theme::border())
                .bg(theme::tint(waiting, 0.03))
                .child(
                    panel_header()
                        .flex_shrink_0()
                        .bg(theme::tint(waiting, 0.08))
                        .border_color(theme::tint(waiting, 0.25))
                        .child(pulse_dot(
                            SharedString::from(format!("approval-pulse-{}", self.approval_seq)),
                            waiting,
                        ))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(px(12.))
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .text_color(waiting)
                                .child("Esperando tu aprobación"),
                        )
                        .child(
                            div()
                                .text_size(px(11.))
                                .text_color(theme::faint())
                                .child(kind_label),
                        ),
                )
                .child(
                    div()
                        .id(SharedString::from(format!("approval-body-{}", self.approval_seq)))
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .p(px(12.))
                        .child(body),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .flex()
                        .flex_wrap()
                        .justify_end()
                        .gap(px(8.))
                        .px(px(12.))
                        .py(px(10.))
                        .border_t_1()
                        .border_color(theme::tint(waiting, 0.15))
                        .children(buttons),
                ),
            SharedString::from(format!("approval-{}", self.approval_seq)),
            10.,
        )
        .into_any_element()
    }

    // ------------------------------------------------------------- terminal

    /// Entrada del registro de terminal: comando, estado y salida (en vivo).
    fn render_command(i: usize, record: &CommandRecord, cx: &mut Context<Self>) -> AnyElement {
        let code = (!record.running).then(|| exit_code(&record.output)).flatten();
        let finished_header = !record.running
            && (code.is_some()
                || record.output.starts_with("Tiempo agotado")
                || record.output.starts_with("Detenido")
                || record.output.starts_with("Error"));
        let output = if record.running {
            let lines: Vec<&str> = record.output.lines().collect();
            let skip = lines.len().saturating_sub(LIVE_TAIL_LINES);
            let mut tail = lines[skip..].join("\n");
            if skip > 0 {
                tail = format!("… {skip} líneas antes\n{tail}");
            }
            tail
        } else if finished_header {
            record
                .output
                .split_once('\n')
                .map_or("", |(_, rest)| rest)
                .trim_end()
                .to_string()
        } else {
            record.output.trim_end().to_string()
        };
        let headline = (finished_header && code.is_none())
            .then(|| record.output.lines().next().unwrap_or("").to_string());
        let color = match code {
            _ if record.running => theme::accent(),
            Some(0) => theme::success(),
            Some(_) => theme::danger(),
            None if headline.is_some() => theme::danger(),
            None => theme::faint(),
        };
        let stop = record.id.clone().filter(|_| record.running);
        enter(
            div()
                .flex_shrink_0()
                .flex()
                .flex_col()
                .rounded(px(theme::RADIUS))
                .border_1()
                .border_color(theme::border())
                .bg(theme::rail())
                .overflow_hidden()
                .font_family(theme::MONO)
                .text_size(px(12.))
                .line_height(px(18.))
                .child(div().h(px(2.)).bg(theme::tint(color, 0.8)))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .px(px(10.))
                        .py(px(6.))
                        .border_b_1()
                        .border_color(theme::border())
                        .bg(theme::panel())
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_color(theme::success())
                                .font_weight(gpui::FontWeight::BOLD)
                                .child("$"),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_color(theme::text())
                                .child(record.command.clone()),
                        )
                        .when(record.running, |d| {
                            d.child(spinner(
                                SharedString::from(format!("cmd-spin-{i}")),
                                12.,
                                theme::accent(),
                            ))
                        })
                        .children(stop.map(|id| {
                            div()
                                .id(SharedString::from(format!("cmd-stop-{i}")))
                                .flex()
                                .flex_shrink_0()
                                .items_center()
                                .gap(px(4.))
                                .h(px(20.))
                                .px(px(6.))
                                .rounded(px(theme::RADIUS_SM))
                                .cursor_pointer()
                                .font_family(theme::UI)
                                .text_size(px(11.))
                                .text_color(theme::danger())
                                .hover(|s| s.bg(theme::removed_bg()))
                                .child(div().size(px(8.)).rounded(px(1.)).bg(theme::danger()))
                                .child("Detener")
                                .on_click(cx.listener(move |_, _, _, cx| {
                                    code_harness::stop_command(&id);
                                    cx.notify();
                                }))
                        }))
                        .children(code.map(|c| badge(format!("exit {c}"), color))),
                )
                .children(headline.map(|h| {
                    div()
                        .px(px(10.))
                        .pt(px(6.))
                        .font_family(theme::UI)
                        .text_color(theme::danger())
                        .child(h)
                }))
                .child(
                    div()
                        .id(SharedString::from(format!("cmd-out-{i}")))
                        .max_h(px(if record.running { 420. } else { 260. }))
                        .overflow_y_scroll()
                        .px(px(10.))
                        .py(px(8.))
                        .text_color(theme::muted())
                        .child(if output.trim().is_empty() {
                            if record.running {
                                "Esperando salida…".to_string()
                            } else {
                                "(sin salida)".to_string()
                            }
                        } else {
                            output
                        }),
                ),
            SharedString::from(format!("cmd-{i}")),
            8.,
        )
        .into_any_element()
    }

    fn render_terminal(&self, cx: &mut Context<Self>) -> gpui::Div {
        let mut rows: Vec<AnyElement> = Vec::new();
        if self.rules_open {
            rows.push(
                div()
                    .flex_shrink_0()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .p(px(10.))
                    .rounded(px(theme::RADIUS))
                    .border_1()
                    .border_color(theme::border())
                    .bg(theme::rail())
                    .text_size(px(12.))
                    .child(
                        div()
                            .text_color(theme::muted())
                            .child("Comandos que se ejecutan sin preguntar en este proyecto"),
                    )
                    .when(self.allow_rules.is_empty(), |d| {
                        d.child(
                            div()
                                .text_color(theme::faint())
                                .child("Ninguno todavía. Usa «Permitir siempre» al aprobar un comando."),
                        )
                    })
                    .children(self.allow_rules.iter().enumerate().map(|(i, rule)| {
                        let rule_owned = rule.clone();
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .h(px(24.))
                            .child(
                                div()
                                    .flex_1()
                                    .font_family(theme::MONO)
                                    .text_color(theme::text())
                                    .child(rule.clone()),
                            )
                            .child(
                                icon_button(
                                    SharedString::from(format!("rule-remove-{i}")),
                                    icon::CLOSE,
                                    cx.listener(move |this, _, _, cx| {
                                        this.remove_rule(&rule_owned, cx)
                                    }),
                                )
                                .tooltip(tooltip("Quitar")),
                            )
                    }))
                    .into_any_element(),
            );
        }
        if self.commands.is_empty() {
            rows.push(
                div()
                    .pt(px(24.))
                    .flex()
                    .justify_center()
                    .text_size(px(12.))
                    .text_color(theme::faint())
                    .child("Los comandos ejecutados aparecerán aquí")
                    .into_any_element(),
            );
        }
        for (i, record) in self.commands.iter().enumerate() {
            rows.push(Self::render_command(i, record, cx));
        }
        div().flex_1().min_h_0().flex().flex_col().child(
            div()
                .id("command-log")
                .flex_1()
                .overflow_y_scroll()
                .track_scroll(&self.terminal_scroll)
                .p(px(8.))
                .flex()
                .flex_col()
                .gap(px(8.))
                .children(rows),
        )
    }

    // ------------------------------------------------------------- cambios

    fn render_changes(&self, cx: &mut Context<Self>) -> gpui::Div {
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .child(self.render_changes_list(cx))
    }

    fn render_changes_list(&self, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        let mut content = div()
            .id("changes")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p(px(8.))
            .flex()
            .flex_col()
            .gap(px(8.))
            .text_size(px(12.));

        // Deshacer el último turno del agente.
        if !self.last_turn.is_empty() || self.undo_note.is_some() {
            let mut files: Vec<&str> = self.last_turn.iter().map(|c| c.relative.as_str()).collect();
            files.dedup();
            content = content.child(
                div()
                    .flex_shrink_0()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .p(px(10.))
                    .rounded(px(theme::RADIUS))
                    .border_1()
                    .border_color(theme::border())
                    .bg(theme::rail())
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(icon_glyph(icon::REFRESH, 13., theme::muted()))
                            .child(
                                div()
                                    .flex_1()
                                    .text_color(theme::text())
                                    .child(if self.last_turn.is_empty() {
                                        "Último turno del agente".to_string()
                                    } else {
                                        format!(
                                            "Último turno del agente · {} edicion{}",
                                            self.last_turn.len(),
                                            if self.last_turn.len() == 1 { "" } else { "es" }
                                        )
                                    }),
                            )
                            .when(!self.last_turn.is_empty(), |d| {
                                d.child(small_action(
                                    "undo-turn-panel",
                                    "Deshacer turno",
                                    theme::danger(),
                                    cx.listener(|this, _, _, cx| this.undo_last_turn(cx)),
                                ))
                            }),
                    )
                    .children(files.into_iter().map(|f| {
                        div()
                            .pl(px(21.))
                            .font_family(theme::MONO)
                            .text_color(theme::muted())
                            .truncate()
                            .child(f.to_string())
                    }))
                    .children(self.undo_note.clone().map(|n| {
                        div().pl(px(21.)).text_color(theme::faint()).child(n)
                    })),
            );
        }

        if !self.git_loaded {
            return content.child(
                div()
                    .pt(px(24.))
                    .flex()
                    .justify_center()
                    .text_color(theme::faint())
                    .child("Leyendo git…"),
            );
        }
        if let Some(error) = &self.git_error {
            return content.child(div().text_color(theme::danger()).child(error.clone()));
        }
        let Some(status) = &self.git else {
            return content.child(
                div()
                    .pt(px(24.))
                    .flex()
                    .justify_center()
                    .text_color(theme::faint())
                    .child("Esta carpeta no es un repositorio git"),
            );
        };
        let (added, removed) = status
            .files
            .iter()
            .fold((0, 0), |(a, r), f| (a + f.added, r + f.removed));
        content = content.child(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .px(px(2.))
                .child(
                    div()
                        .px(px(6.))
                        .h(px(20.))
                        .flex()
                        .items_center()
                        .rounded(px(theme::RADIUS_SM))
                        .bg(theme::raised())
                        .font_family(theme::MONO)
                        .text_size(px(11.))
                        .child(status.branch.clone()),
                )
                .child(
                    div()
                        .flex_1()
                        .text_color(theme::muted())
                        .child(match status.files.len() {
                            0 => "Sin cambios".to_string(),
                            1 => "1 archivo cambiado".to_string(),
                            n => format!("{n} archivos cambiados"),
                        }),
                )
                .when(!status.files.is_empty(), |d| d.child(stat_counts(added, removed, 11.)))
                .child(
                    icon_button(
                        "refresh-git",
                        icon::REFRESH,
                        cx.listener(|this, _, _, cx| this.refresh_git(cx)),
                    )
                    .tooltip(tooltip("Refrescar")),
                ),
        );

        content = content.child(
            div()
                .flex_shrink_0()
                .flex()
                .flex_col()
                .rounded(px(theme::RADIUS))
                .border_1()
                .border_color(theme::border())
                .overflow_hidden()
                .children(status.files.iter().enumerate().map(|(i, file)| {
                    let selected = self.git_selected.as_deref() == Some(file.path.as_str());
                    let path = file.path.clone();
                    let letter_color = match file.letter() {
                        'U' | 'A' => theme::success(),
                        'D' => theme::danger(),
                        _ => rgb(0xe3b05c),
                    };
                    div()
                        .id(("git-file", i))
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .h(px(26.))
                        .px(px(8.))
                        .when(i > 0, |d| d.border_t_1().border_color(theme::border()))
                        .bg(if selected {
                            theme::raised()
                        } else {
                            theme::rail()
                        })
                        .cursor_pointer()
                        .hover(|s| s.bg(theme::surface()))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if this.git_selected.as_deref() == Some(path.as_str()) {
                                this.git_selected = None;
                                this.git_diff.clear();
                                cx.notify();
                            } else {
                                this.select_git_file(path.clone(), cx)
                            }
                        }))
                        .child(
                            div()
                                .w(px(12.))
                                .font_family(theme::MONO)
                                .font_weight(gpui::FontWeight::BOLD)
                                .text_color(letter_color)
                                .child(file.letter().to_string()),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .font_family(theme::MONO)
                                .text_color(if file.is_deleted() {
                                    theme::faint()
                                } else {
                                    theme::text()
                                })
                                .child(file.path.clone()),
                        )
                        .child(stat_counts(file.added, file.removed, 11.))
                })),
        );

        if self.git_selected.is_some() {
            content = content.child(
                div()
                    .id("git-diff")
                    .flex_shrink_0()
                    .overflow_x_scroll()
                    .rounded(px(theme::RADIUS))
                    .border_1()
                    .border_color(theme::border())
                    .bg(theme::rail())
                    .child(if self.git_diff.is_empty() {
                        div()
                            .p(px(10.))
                            .text_color(theme::faint())
                            .child("Sin diferencias de texto")
                    } else {
                        render_diff(&self.git_diff, Some(400))
                    }),
            );
        }

        if !status.files.is_empty() {
            content = content.child(
                div()
                    .flex_shrink_0()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .pt(px(4.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .h(px(28.))
                                    .px(px(8.))
                                    .flex()
                                    .items_center()
                                    .rounded(px(theme::RADIUS))
                                    .border_1()
                                    .border_color(theme::border())
                                    .bg(theme::rail())
                                    .child(self.commit_input.clone()),
                            )
                            .child(small_action(
                                "commit-suggest",
                                "Sugerir",
                                theme::accent(),
                                cx.listener(|this, _, _, cx| this.suggest_commit(cx)),
                            ))
                            .child(small_action(
                                "commit-do",
                                "Commit",
                                theme::success(),
                                cx.listener(|this, _, _, cx| this.commit(cx)),
                            )),
                    )
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(theme::faint())
                            .child("El commit incluye todos los archivos de la lista (git add -A)."),
                    )
                    .children(self.commit_note.clone().map(|(note, ok)| {
                        div()
                            .text_size(px(11.))
                            .text_color(if ok { theme::muted() } else { theme::danger() })
                            .child(note)
                    })),
            );
        } else if let Some((note, ok)) = self.commit_note.clone() {
            content = content.child(
                div()
                    .text_size(px(11.))
                    .text_color(if ok { theme::muted() } else { theme::danger() })
                    .child(note),
            );
        }
        content
    }

    // ------------------------------------------------------------- visor

    fn render_file(&self, cx: &mut Context<Self>) -> gpui::Div {
        let Some(file) = &self.file else {
            return div();
        };
        let attachable = attachments::classify(&file.absolute).is_some();
        let relative = file.relative.clone();
        let absolute = file.absolute.clone();
        let lang = Lang::from_path(&file.relative);
        let digits = file.lines.len().max(1).to_string().len();
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .px(px(10.))
                    .py(px(6.))
                    .border_b_1()
                    .border_color(theme::border())
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_family(theme::MONO)
                            .text_size(px(11.))
                            .text_color(theme::muted())
                            .child(format!("{} · {} líneas", file.relative, file.total)),
                    )
                    .child(small_action(
                        "file-mention",
                        "Citar @",
                        theme::accent(),
                        cx.listener(move |this, _, _, cx| {
                            this.chat
                                .update(cx, |chat, cx| chat.insert_mention(&relative, cx));
                        }),
                    ))
                    .when(attachable, |d| {
                        d.child(small_action(
                            "file-attach",
                            "Adjuntar",
                            theme::muted(),
                            cx.listener(move |this, _, _, cx| {
                                this.chat
                                    .update(cx, |chat, cx| chat.add_attachment_path(&absolute, cx));
                            }),
                        ))
                    }),
            )
            .child(
                div()
                    .id(SharedString::from(format!("file-view-{}", file.relative)))
                    .flex_1()
                    .min_h_0()
                    .overflow_scroll()
                    .bg(theme::rail())
                    .py(px(6.))
                    .font_family(theme::MONO)
                    .text_size(px(12.))
                    .line_height(px(18.))
                    .children(file.error.clone().map(|e| {
                        div().px(px(10.)).text_color(theme::danger()).child(e)
                    }))
                    .children(file.lines.iter().enumerate().map(|(n, line)| {
                        div()
                            .flex()
                            .flex_shrink_0()
                            .whitespace_nowrap()
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .w(px(22. + digits as f32 * 8.))
                                    .pl(px(8.))
                                    .pr(px(12.))
                                    .flex()
                                    .justify_end()
                                    .text_color(theme::faint())
                                    .child((n + 1).to_string()),
                            )
                            .child(
                                div()
                                    .pr(px(12.))
                                    .text_color(theme::text())
                                    .child(highlight_line(line, lang)),
                            )
                    }))
                    .when(file.total > file.lines.len(), |d| {
                        d.child(
                            div()
                                .px(px(10.))
                                .pt(px(6.))
                                .text_color(theme::faint())
                                .child(format!(
                                    "[… se muestran {} de {} líneas …]",
                                    file.lines.len(),
                                    file.total
                                )),
                        )
                    }),
            )
    }

    // ------------------------------------------------------------- panel

    fn tab(
        &self,
        id: &'static str,
        tab: SideTab,
        label: String,
        count: Option<usize>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let active = self.side_tab == tab;
        div()
            .id(id)
            .flex()
            .flex_shrink_0()
            .items_center()
            .gap(px(5.))
            .h(px(24.))
            .px(px(8.))
            .rounded(px(theme::RADIUS))
            .cursor_pointer()
            .text_size(px(12.))
            .max_w(px(160.))
            .text_color(if active { theme::text() } else { theme::muted() })
            .when(active, |d| d.bg(theme::raised()))
            .hover(|s| s.bg(theme::surface()))
            .child(div().truncate().child(label))
            .children(count.filter(|c| *c > 0).map(|c| {
                div()
                    .px(px(5.))
                    .rounded_full()
                    .bg(theme::surface())
                    .text_size(px(10.))
                    .text_color(theme::muted())
                    .child(c.to_string())
            }))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.side_tab = tab;
                if tab == SideTab::Changes {
                    this.refresh_last_turn(false);
                    this.refresh_git(cx);
                }
                cx.notify();
            }))
    }

    fn render_side_panel(&self, width: f32, overlay: bool, cx: &mut Context<Self>) -> gpui::Div {
        let file_name = self.file.as_ref().map(|f| {
            f.relative
                .rsplit('/')
                .next()
                .unwrap_or(&f.relative)
                .to_string()
        });
        let changes = self.git.as_ref().map(|g| g.files.len());
        let running = self.commands.iter().filter(|r| r.running).count();
        div()
            .w(px(width))
            .h_full()
            .flex_shrink_0()
            .when(overlay, |d| {
                d.absolute().top_0().right_0().bottom_0().shadow_lg()
            })
            .flex()
            .flex_col()
            .bg(theme::panel())
            .border_l_1()
            .border_color(theme::border())
            .children(
                self.pending
                    .as_ref()
                    .map(|request| self.render_approval(request, cx)),
            )
            .when(self.side_open, |d| {
                d.child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .flex()
                        .flex_col()
                        .child(
                            panel_header()
                                .gap(px(2.))
                                .child(self.tab(
                                    "tab-terminal",
                                    SideTab::Terminal,
                                    if running > 0 {
                                        "Terminal ●".into()
                                    } else {
                                        "Terminal".into()
                                    },
                                    Some(self.commands.len()),
                                    cx,
                                ))
                                .child(self.tab(
                                    "tab-changes",
                                    SideTab::Changes,
                                    "Cambios".into(),
                                    changes,
                                    cx,
                                ))
                                .children(file_name.map(|name| {
                                    self.tab("tab-file", SideTab::File, name, None, cx)
                                }))
                                .child(div().flex_1())
                                .when(self.side_tab == SideTab::Terminal, |d| {
                                    d.child(
                                        icon_button(
                                            "allow-rules",
                                            icon::PERMISSION_ASK,
                                            cx.listener(|this, _, _, cx| {
                                                this.rules_open = !this.rules_open;
                                                cx.notify();
                                            }),
                                        )
                                        .tooltip(tooltip("Comandos permitidos siempre")),
                                    )
                                    .when(!self.commands.is_empty(), |d| {
                                        d.child(
                                            icon_button(
                                                "clear-commands",
                                                icon::TRASH,
                                                cx.listener(|this, _, _, cx| {
                                                    this.commands.retain(|r| r.running);
                                                    cx.notify();
                                                }),
                                            )
                                            .tooltip(tooltip("Limpiar")),
                                        )
                                    })
                                })
                                .when(self.side_tab == SideTab::File, |d| {
                                    d.child(
                                        icon_button(
                                            "close-file",
                                            icon::CLOSE,
                                            cx.listener(|this, _, _, cx| {
                                                this.file = None;
                                                this.side_tab = SideTab::Terminal;
                                                cx.notify();
                                            }),
                                        )
                                        .tooltip(tooltip("Cerrar archivo")),
                                    )
                                })
                                .child(
                                    icon_button(
                                        "close-side",
                                        icon::MINUS,
                                        cx.listener(|this, _, _, cx| {
                                            this.side_open = false;
                                            this.side_overlay = false;
                                            cx.notify();
                                        }),
                                    )
                                    .tooltip(tooltip("Ocultar panel")),
                                ),
                        )
                        .child(match self.side_tab {
                            SideTab::Terminal => self.render_terminal(cx),
                            SideTab::Changes => self.render_changes(cx),
                            SideTab::File => self.render_file(cx),
                        }),
                )
            })
    }

    /// Aviso flotante para deshacer el último turno.
    fn render_undo_bar(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.undo_dismissed || self.last_turn.is_empty() || self.running {
            return None;
        }
        let mut files: Vec<&str> = self.last_turn.iter().map(|c| c.relative.as_str()).collect();
        files.sort_unstable();
        files.dedup();
        let label = match files.len() {
            1 => format!("Cambió {}", files[0].rsplit('/').next().unwrap_or(files[0])),
            n => format!("{n} archivos cambiados"),
        };
        Some(
            div()
                .absolute()
                .top(px(8.))
                .left_0()
                .right_0()
                .flex()
                .justify_center()
                .child(enter(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(4.))
                        .h(px(30.))
                        .pl(px(10.))
                        .pr(px(4.))
                        .rounded(px(theme::RADIUS_LG))
                        .border_1()
                        .border_color(theme::border_strong())
                        .bg(theme::panel())
                        .shadow_md()
                        .text_size(px(12.))
                        .child(icon_glyph(icon::REFRESH, 12., theme::muted()))
                        .child(div().pl(px(4.)).text_color(theme::muted()).child(label))
                        .child(small_action(
                            "undo-view",
                            "Ver",
                            theme::muted(),
                            cx.listener(|this, _, _, cx| this.show_changes(cx)),
                        ))
                        .child(small_action(
                            "undo-turn",
                            "Deshacer",
                            theme::danger(),
                            cx.listener(|this, _, _, cx| this.undo_last_turn(cx)),
                        ))
                        .child(
                            icon_button(
                                "undo-dismiss",
                                icon::CLOSE,
                                cx.listener(|this, _, _, cx| {
                                    this.undo_dismissed = true;
                                    cx.notify();
                                }),
                            )
                            .tooltip(tooltip("Ocultar")),
                        ),
                    "undo-bar",
                    6.,
                ))
                .into_any_element(),
        )
    }
}

/// Divide el diff de `compute_diff` en sus bloques (separados por «⋯»).
fn split_hunks(diff: &[DiffLine]) -> Vec<Vec<DiffLine>> {
    let mut hunks = vec![Vec::new()];
    for line in diff {
        if line.is_separator() && line.text == "⋯" {
            hunks.push(Vec::new());
        } else {
            hunks.last_mut().unwrap().push(line.clone());
        }
    }
    hunks
}

// ------------------------------------------------------------------ resaltado

#[derive(Clone, Copy, PartialEq)]
enum Lang {
    /// Comentarios `//`, cadenas con `"`, y `'` sólo para caracteres en Rust.
    CLike { rust: bool },
    /// Comentarios `#`.
    Hash,
    /// Comentarios `--`.
    Dash,
    Plain,
}

impl Lang {
    fn from_path(path: &str) -> Self {
        let ext = path.rsplit('.').next().unwrap_or("").to_lowercase();
        match ext.as_str() {
            "rs" => Lang::CLike { rust: true },
            "ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs" | "go" | "c" | "h" | "cpp" | "hpp"
            | "cc" | "java" | "cs" | "kt" | "swift" | "dart" | "scala" | "php" | "css" | "scss"
            | "json" | "jsonc" | "zig" => Lang::CLike { rust: false },
            "py" | "sh" | "bash" | "zsh" | "toml" | "yaml" | "yml" | "ps1" | "rb" | "r"
            | "nix" | "ini" | "cfg" | "conf" | "dockerfile" | "mk" => Lang::Hash,
            "sql" | "lua" | "hs" => Lang::Dash,
            _ => Lang::Plain,
        }
    }
}

const KEYWORDS: &[&str] = &[
    "as", "async", "await", "break", "case", "catch", "class", "const", "continue", "crate",
    "def", "default", "defer", "del", "do", "elif", "else", "enum", "except", "export", "extends",
    "false", "finally", "fn", "for", "from", "func", "function", "go", "if", "impl", "import",
    "in", "interface", "is", "let", "loop", "match", "mod", "move", "mut", "new", "nil", "None",
    "not", "null", "or", "and", "package", "pass", "pub", "raise", "ref", "return", "Self",
    "self", "static", "struct", "super", "switch", "this", "throw", "trait", "True", "False",
    "true", "try", "type", "typeof", "undefined", "unsafe", "use", "var", "where", "while",
    "with", "yield", "lambda", "select", "where", "SELECT", "FROM", "WHERE", "local", "then",
    "end", "void", "public", "private", "protected", "readonly", "override", "dyn", "extern",
];

/// Línea con colores para palabras clave, cadenas, números y comentarios.
fn highlight_line(line: &str, lang: Lang) -> StyledText {
    let text = SharedString::from(line.to_string());
    if lang == Lang::Plain || line.is_empty() {
        return StyledText::new(text);
    }
    let style = |color: Rgba| HighlightStyle {
        color: Some(color.into()),
        ..Default::default()
    };
    let keyword = style(rgb(0xc49bff));
    let string = style(rgb(0x8fcf8a));
    let number = style(rgb(0xe3b05c));
    let comment = HighlightStyle {
        color: Some(theme::faint().into()),
        font_style: Some(gpui::FontStyle::Italic),
        ..Default::default()
    };
    let mut ranges: Vec<(Range<usize>, HighlightStyle)> = Vec::new();
    let bytes = line.as_bytes();
    let mut i = 0;
    let starts_comment = |at: usize| match lang {
        Lang::CLike { .. } => line[at..].starts_with("//") || line[at..].starts_with("/*"),
        Lang::Hash => bytes[at] == b'#',
        Lang::Dash => line[at..].starts_with("--"),
        Lang::Plain => false,
    };
    while i < bytes.len() {
        let c = bytes[i];
        if starts_comment(i) {
            ranges.push((i..bytes.len(), comment));
            break;
        }
        let quote = c == b'"'
            || c == b'`'
            || (c == b'\'' && !matches!(lang, Lang::CLike { rust: true }));
        if quote {
            let mut j = i + 1;
            while j < bytes.len() && bytes[j] != c {
                if bytes[j] == b'\\' {
                    j += 1;
                }
                j += 1;
            }
            let end = (j + 1).min(bytes.len());
            ranges.push((i..end, string));
            i = end;
            continue;
        }
        if c.is_ascii_digit() && (i == 0 || !is_word(bytes[i - 1])) {
            let mut j = i;
            while j < bytes.len() && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'.' || bytes[j] == b'_') {
                j += 1;
            }
            ranges.push((i..j, number));
            i = j;
            continue;
        }
        if is_word(c) && !c.is_ascii_digit() {
            let mut j = i;
            while j < bytes.len() && is_word(bytes[j]) {
                j += 1;
            }
            if KEYWORDS.contains(&&line[i..j]) {
                ranges.push((i..j, keyword));
            }
            i = j;
            continue;
        }
        // Avanza al siguiente carácter completo (UTF-8).
        i += line[i..].chars().next().map_or(1, char::len_utf8);
    }
    StyledText::new(text).with_highlights(ranges)
}

fn is_word(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// Etiqueta pequeña tintada.
fn badge(text: impl Into<SharedString>, color: Rgba) -> impl IntoElement {
    div()
        .flex_shrink_0()
        .flex()
        .items_center()
        .h(px(18.))
        .px(px(6.))
        .rounded(px(theme::RADIUS_SM))
        .bg(theme::tint(color, 0.14))
        .font_family(theme::MONO)
        .text_size(px(11.))
        .text_color(color)
        .child(text.into())
}

/// Botón de texto pequeño (acciones de los paneles).
fn small_action(
    id: &'static str,
    label: &'static str,
    color: Rgba,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .flex()
        .flex_shrink_0()
        .items_center()
        .h(px(22.))
        .px(px(8.))
        .rounded(px(theme::RADIUS))
        .cursor_pointer()
        .text_size(px(12.))
        .font_weight(gpui::FontWeight::MEDIUM)
        .text_color(color)
        .hover(|s| s.bg(theme::tint(color, 0.12)))
        .child(label)
        .on_click(on_click)
}

/// Botón con icono y texto: relleno si tiene color, con borde si no.
fn action_button(
    id: &'static str,
    glyph: &'static str,
    label: SharedString,
    fill: Option<Rgba>,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let foreground = if fill.is_some() {
        theme::on_accent()
    } else {
        theme::text()
    };
    div()
        .id(id)
        .flex()
        .items_center()
        .gap(px(6.))
        .h(px(28.))
        .px(px(12.))
        .rounded(px(theme::RADIUS))
        .cursor_pointer()
        .text_size(px(12.))
        .font_weight(gpui::FontWeight::MEDIUM)
        .text_color(foreground)
        .map(|d| match fill {
            Some(color) => d
                .bg(color)
                .hover(|s| s.opacity(0.88))
                .active(|s| s.opacity(0.75)),
            None => d
                .border_1()
                .border_color(theme::border_strong())
                .hover(|s| s.bg(theme::raised()))
                .active(|s| s.bg(theme::surface())),
        })
        .child(icon_glyph(glyph, 13., foreground))
        .child(label)
        .on_click(on_click)
}

/// Barra de ventana de terminal (tres puntos).
fn terminal_dots() -> impl IntoElement {
    div()
        .flex()
        .gap(px(5.))
        .px(px(10.))
        .py(px(6.))
        .border_b_1()
        .border_color(theme::border())
        .bg(theme::panel())
        .children(
            [theme::danger(), waiting_color(), theme::success()]
                .into_iter()
                .map(|c| div().size(px(8.)).rounded_full().bg(theme::tint(c, 0.7))),
        )
}

impl Render for CodeView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Una tarjeta del chat revirtió una edición: refresca lo que muestra archivos.
        if self.generation != checkpoints::generation() {
            self.after_revert(cx);
        }
        // Reparto del ancho: el árbol se estrecha y el panel sólo va al lado
        // si la conversación conserva al menos MIN_CHAT_WIDTH.
        let viewport = f32::from(window.viewport_size().width);
        let tree_width = if viewport < 1200. { 190. } else { 240. };
        let spare = viewport - RAIL_WIDTH - tree_width - LIST_WIDTH - MIN_CHAT_WIDTH;
        let side_width = spare.min(if self.side_tab == SideTab::File { 560. } else { 440. });
        let has_side = self.pending.is_some() || self.side_open;
        let inline = has_side && side_width >= 280.;
        let overlay = has_side && !inline && (self.pending.is_some() || self.side_overlay);
        let toggle = (self.guard.is_some() && !self.pending.is_some() && !(self.side_open && (inline || overlay)))
            .then(|| {
                let running = self.commands.iter().any(|r| r.running);
                div()
                    .id("open-terminal")
                    .absolute()
                    .top(px(8.))
                    .right(px(12.))
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .h(px(26.))
                    .px(px(10.))
                    .rounded(px(theme::RADIUS))
                    .border_1()
                    .border_color(theme::border_strong())
                    .bg(theme::panel())
                    .cursor_pointer()
                    .hover(|s| s.bg(theme::raised()))
                    .text_size(px(12.))
                    .text_color(theme::muted())
                    .child(icon_glyph(icon::TERMINAL, 13., if running { theme::accent() } else { theme::muted() }))
                    .child(if self.commands.is_empty() {
                        "Panel".to_string()
                    } else {
                        format!("Terminal · {}", self.commands.len())
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.side_open = true;
                        this.side_overlay = true;
                        cx.notify();
                    }))
            });
        let undo = self.render_undo_bar(cx);
        div()
            .size_full()
            .flex()
            .child(self.render_tree(cx).w(px(tree_width)))
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .child(self.chat.clone())
                    .children(undo)
                    .children(toggle)
                    .when(overlay, |d| {
                        d.child(self.render_side_panel(
                            (if self.side_tab == SideTab::File { 460_f32 } else { 340. })
                                .min(viewport * 0.6),
                            true,
                            cx,
                        ))
                    }),
            )
            .when(inline, |d| d.child(self.render_side_panel(side_width, false, cx)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hunks_split_at_separators() {
        let old: String = (1..=30).map(|i| format!("l{i}\n")).collect();
        let new = old.replace("l2\n", "X\n").replace("l25\n", "Y\n");
        let diff = code_harness::compute_diff(&old, &new);
        let hunks = split_hunks(&diff);
        assert_eq!(hunks.len(), hunk_count(&diff));
        assert_eq!(hunks.len(), 2);
    }

    #[test]
    fn highlighting_keeps_char_boundaries() {
        // No debe entrar en pánico con texto no ASCII ni comillas sin cerrar.
        for lang in [Lang::CLike { rust: true }, Lang::CLike { rust: false }, Lang::Hash, Lang::Dash] {
            let _ = highlight_line("let ñandú = \"canción // no comentario\"; // sí 42", lang);
            let _ = highlight_line("x = 'sin cerrar ¿", lang);
            let _ = highlight_line("é 3.14 # comentario ü", lang);
        }
    }
}
