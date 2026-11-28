//! Modo Código: árbol de archivos, conversación con el mini harness, visor de
//! diffs con aprobar/rechazar y panel de aprobación de comandos.

use gpui::{
    AnyElement, App, ClickEvent, Context, Entity, PathPromptOptions, Rgba, SharedString, Window,
    div, prelude::*, px, relative,
};
use similar::ChangeTag;

use crate::db::models::{ConversationMode, ProviderKind};
use crate::providers::{ApprovalKind, ApprovalRequest};
use crate::ui::app_shell::{icon, icon_button, icon_glyph, panel_header, theme, tooltip};
use crate::ui::chat_view::{ChatView, ChatViewEvent};
use crate::ui::code_widgets::{
    diff_stats, enter, exit_code, pulse_dot, render_diff, stat_blocks, stat_counts,
};
use crate::workspace::attachments;
use crate::workspace::fs_guard::{FsGuard, WalkEntry};

const MAX_TREE_ENTRIES: usize = 3000;

struct CommandRecord {
    command: String,
    output: String,
}

pub struct CodeView {
    chat: Entity<ChatView>,
    guard: Option<FsGuard>,
    tree: Vec<WalkEntry>,
    pending: Option<ApprovalRequest>,
    /// Contador de solicitudes: da a cada una su propia animación de entrada.
    approval_seq: u64,
    commands: Vec<CommandRecord>,
    status: Option<String>,
    /// Ventana estrecha: la terminal se abre como panel flotante.
    terminal_overlay: bool,
}

/// Ancho mínimo que se reserva a la conversación antes de mostrar la terminal al lado.
const MIN_CHAT_WIDTH: f32 = 420.;
/// Ancho del riel de modos y de la lista de conversaciones (por defecto).
const RAIL_WIDTH: f32 = 48.;
const LIST_WIDTH: f32 = 190.;

/// Color de «esperando al usuario».
fn waiting_color() -> Rgba {
    theme::provider(ProviderKind::Anthropic)
}

impl CodeView {
    pub fn new(_window: &mut Window, cx: &mut Context<Self>) -> Self {
        let chat = cx.new(|cx| ChatView::with_mode(ConversationMode::Code, cx));
        cx.subscribe(&chat, |this, _, event: &ChatViewEvent, cx| {
            match event {
                ChatViewEvent::Approval(request) => {
                    // Si quedaba una solicitud anterior sin responder, se rechaza.
                    if let Some(previous) = this.pending.replace(request.clone()) {
                        previous.respond(false);
                    }
                    this.approval_seq += 1;
                }
                // El turno terminó (o falló): una solicitud que siga abierta ya no
                // tiene a nadie esperando, así que se retira.
                ChatViewEvent::Finished => {
                    if let Some(stale) = this.pending.take() {
                        stale.respond(false);
                    }
                    // En Auto y Libre los cambios se aplican sin aprobación: refresca el árbol.
                    this.refresh_tree();
                }
                ChatViewEvent::CommandOutput { command, output } => {
                    this.commands.push(CommandRecord {
                        command: command.clone(),
                        output: output.clone(),
                    });
                }
            }
            cx.notify();
        })
        .detach();
        Self {
            chat,
            guard: None,
            tree: Vec::new(),
            pending: None,
            approval_seq: 0,
            commands: Vec::new(),
            status: None,
            terminal_overlay: false,
        }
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
                    this.guard = Some(guard);
                    this.commands.clear();
                    this.status = None;
                    if let Some(pending) = this.pending.take() {
                        pending.respond(false);
                    }
                    this.refresh_tree();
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

    fn respond(&mut self, approved: bool, cx: &mut Context<Self>) {
        if let Some(request) = self.pending.take() {
            let was_edit = matches!(request.kind, ApprovalKind::Edit { .. });
            request.respond(approved);
            if approved && was_edit {
                self.refresh_tree();
            }
            self.chat.update(cx, |chat, cx| chat.approval_resolved(cx));
        }
        cx.notify();
    }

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
                                "refresh-tree",
                                icon::REFRESH,
                                cx.listener(|this, _, _, cx| {
                                    this.refresh_tree();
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
                        let attachable =
                            !entry.is_dir && attachments::classify(&entry.absolute).is_some();
                        let path = entry.absolute.clone();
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
                            .text_color(if entry.is_dir {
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
                            .when(attachable, |d| {
                                d.cursor_pointer()
                                    .hover(|s| s.bg(theme::surface()).text_color(theme::text()))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.chat.update(cx, |chat, cx| {
                                            chat.add_attachment_path(&path, cx)
                                        });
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

    /// Tarjeta de aprobación: cabecera que late, detalle de la edición o del
    /// comando y botones Rechazar / Aprobar.
    fn render_approval(&self, request: &ApprovalRequest, cx: &mut Context<Self>) -> AnyElement {
        let waiting = waiting_color();
        let (kind_label, approve_label, body) = match &request.kind {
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
                                    .child(format!("{} líneas cambiadas", added + removed)),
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
                    .child(
                        div()
                            .id("diff-view")
                            .overflow_x_scroll()
                            .rounded(px(theme::RADIUS))
                            .border_1()
                            .border_color(theme::border())
                            .bg(theme::rail())
                            .child(render_diff(diff, None)),
                    );
                ("Edición de archivo", "Aplicar cambios", body)
            }
            ApprovalKind::Command { command, .. } => {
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
                            .child("Raíz del proyecto · límite de 30 s"),
                    );
                ("Comando de terminal", "Ejecutar", body)
            }
        };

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
                        .justify_end()
                        .gap(px(8.))
                        .px(px(12.))
                        .py(px(10.))
                        .border_t_1()
                        .border_color(theme::tint(waiting, 0.15))
                        .child(action_button(
                            "reject",
                            icon::CLOSE,
                            "Rechazar",
                            None,
                            cx.listener(|this, _, _, cx| this.respond(false, cx)),
                        ))
                        .child(action_button(
                            "approve",
                            icon::CHECK,
                            approve_label,
                            Some(theme::success()),
                            cx.listener(|this, _, _, cx| this.respond(true, cx)),
                        )),
                ),
            SharedString::from(format!("approval-{}", self.approval_seq)),
            10.,
        )
        .into_any_element()
    }

    /// Entrada del registro de terminal: comando, código de salida y salida.
    fn render_command(i: usize, record: &CommandRecord) -> AnyElement {
        let code = exit_code(&record.output);
        let output = match code {
            Some(_) => record
                .output
                .split_once('\n')
                .map_or("", |(_, rest)| rest)
                .trim_end()
                .to_string(),
            None => record.output.trim_end().to_string(),
        };
        let color = match code {
            Some(0) => theme::success(),
            Some(_) => theme::danger(),
            None => theme::faint(),
        };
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
                        .children(code.map(|c| badge(format!("exit {c}"), color))),
                )
                .child(
                    div()
                        .id(SharedString::from(format!("cmd-out-{i}")))
                        .max_h(px(260.))
                        .overflow_y_scroll()
                        .px(px(10.))
                        .py(px(8.))
                        .text_color(theme::muted())
                        .child(if output.trim().is_empty() {
                            "(sin salida)".to_string()
                        } else {
                            output
                        }),
                ),
            SharedString::from(format!("cmd-{i}")),
            8.,
        )
        .into_any_element()
    }

    fn render_side_panel(&self, width: f32, overlay: bool, cx: &mut Context<Self>) -> gpui::Div {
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
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .child(
                        panel_header()
                            .child(icon_glyph(icon::TERMINAL, 14., theme::faint()))
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .font_weight(gpui::FontWeight::MEDIUM)
                                    .text_color(theme::muted())
                                    .child("Terminal"),
                            )
                            .when(!self.commands.is_empty(), |d| {
                                d.child(
                                    div()
                                        .px(px(6.))
                                        .rounded_full()
                                        .bg(theme::raised())
                                        .text_size(px(10.))
                                        .text_color(theme::muted())
                                        .child(self.commands.len().to_string()),
                                )
                            })
                            .child(div().flex_1())
                            .when(overlay, |d| {
                                d.child(
                                    icon_button(
                                        "close-terminal",
                                        icon::CLOSE,
                                        cx.listener(|this, _, _, cx| {
                                            this.terminal_overlay = false;
                                            cx.notify();
                                        }),
                                    )
                                    .tooltip(tooltip("Cerrar")),
                                )
                            })
                            .when(!self.commands.is_empty(), |d| {
                                d.child(
                                    icon_button(
                                        "clear-commands",
                                        icon::TRASH,
                                        cx.listener(|this, _, _, cx| {
                                            this.commands.clear();
                                            cx.notify();
                                        }),
                                    )
                                    .tooltip(tooltip("Limpiar")),
                                )
                            }),
                    )
                    .child(
                        div()
                            .id("command-log")
                            .flex_1()
                            .overflow_y_scroll()
                            .p(px(8.))
                            .flex()
                            .flex_col()
                            .gap(px(8.))
                            .when(self.commands.is_empty(), |d| {
                                d.child(
                                    div()
                                        .pt(px(24.))
                                        .flex()
                                        .justify_center()
                                        .text_size(px(12.))
                                        .text_color(theme::faint())
                                        .child("Los comandos ejecutados aparecerán aquí"),
                                )
                            })
                            .children(
                                self.commands
                                    .iter()
                                    .enumerate()
                                    .map(|(i, record)| Self::render_command(i, record)),
                            ),
                    ),
            )
    }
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

/// Botón con icono y texto: relleno si tiene color, con borde si no.
fn action_button(
    id: &'static str,
    glyph: &'static str,
    label: &'static str,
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
        // Reparto del ancho: el árbol se estrecha y la terminal sólo va al lado
        // si la conversación conserva al menos MIN_CHAT_WIDTH.
        let viewport = f32::from(window.viewport_size().width);
        let tree_width = if viewport < 1200. { 190. } else { 240. };
        let spare = viewport - RAIL_WIDTH - tree_width - LIST_WIDTH - MIN_CHAT_WIDTH;
        let side_width = spare.min(440.);
        let has_side = self.pending.is_some() || !self.commands.is_empty();
        let inline = has_side && side_width >= 280.;
        let overlay = has_side && !inline && (self.pending.is_some() || self.terminal_overlay);
        let toggle = (has_side && !inline && !overlay).then(|| {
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
                .child(icon_glyph(icon::TERMINAL, 13., theme::muted()))
                .child(format!("Terminal · {}", self.commands.len()))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.terminal_overlay = true;
                    cx.notify();
                }))
        });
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
                    .children(toggle)
                    .when(overlay, |d| {
                        d.child(self.render_side_panel(340_f32.min(viewport * 0.6), true, cx))
                    }),
            )
            .when(inline, |d| d.child(self.render_side_panel(side_width, false, cx)))
    }
}
