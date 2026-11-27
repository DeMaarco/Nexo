//! Modo Código: árbol de archivos, conversación con el mini harness, visor de
//! diffs con aprobar/rechazar y panel de aprobación de comandos.

use gpui::{Context, Entity, PathPromptOptions, SharedString, Window, div, prelude::*, px};
use similar::ChangeTag;

use crate::db::models::ConversationMode;
use crate::providers::{ApprovalKind, ApprovalRequest};
use crate::ui::app_shell::{ModelSelection, button, section_title, styled_button, theme};
use crate::ui::chat_view::{ChatView, ChatViewEvent};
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
    commands: Vec<CommandRecord>,
    status: Option<String>,
}

impl CodeView {
    pub fn new(
        selection: Entity<ModelSelection>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let chat = cx.new(|cx| ChatView::with_mode(ConversationMode::Code, selection, cx));
        cx.subscribe(&chat, |this, _, event: &ChatViewEvent, cx| {
            match event {
                ChatViewEvent::Approval(request) => {
                    // Si quedaba una solicitud anterior sin responder, se rechaza.
                    if let Some(previous) = this.pending.replace(request.clone()) {
                        previous.respond(false);
                    }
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
            commands: Vec::new(),
            status: None,
        }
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
        }
        cx.notify();
    }

    fn render_tree(&self, cx: &mut Context<Self>) -> gpui::Div {
        div()
            .w(px(240.))
            .h_full()
            .flex()
            .flex_col()
            .border_r_1()
            .border_color(theme::border())
            .bg(theme::panel())
            .child(
                div()
                    .p_2()
                    .flex()
                    .gap_2()
                    .child(button(
                        "open-folder",
                        "Abrir carpeta",
                        cx.listener(|this, _, _, cx| this.open_folder(cx)),
                    ))
                    .when(self.guard.is_some(), |d| {
                        d.child(button(
                            "refresh-tree",
                            "Refrescar",
                            cx.listener(|this, _, _, cx| {
                                this.refresh_tree();
                                cx.notify();
                            }),
                        ))
                    }),
            )
            .children(self.guard.as_ref().map(|guard| {
                div()
                    .px_2()
                    .pb_2()
                    .text_xs()
                    .text_color(theme::muted())
                    .truncate()
                    .child(
                        guard
                            .root()
                            .to_string_lossy()
                            .trim_start_matches(r"\\?\")
                            .to_string(),
                    )
            }))
            .children(
                self.status
                    .clone()
                    .map(|s| div().px_2().text_xs().text_color(theme::danger()).child(s)),
            )
            .child(
                div()
                    .id("file-tree")
                    .flex_1()
                    .overflow_y_scroll()
                    .px_1()
                    .pb_2()
                    .font_family(theme::MONO)
                    .text_xs()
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
                            .pl(px(6. + entry.depth as f32 * 12.))
                            .py(px(1.))
                            .rounded_sm()
                            .truncate()
                            .text_color(if entry.is_dir {
                                theme::muted()
                            } else {
                                theme::text()
                            })
                            .child(if entry.is_dir {
                                format!("▸ {name}/")
                            } else {
                                name
                            })
                            .when(attachable, |d| {
                                d.cursor_pointer()
                                    .hover(|s| s.bg(theme::surface()))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.chat.update(cx, |chat, cx| {
                                            chat.add_attachment_path(&path, cx)
                                        });
                                    }))
                            })
                    })),
            )
    }

    fn render_side_panel(&self, cx: &mut Context<Self>) -> gpui::Div {
        let mut panel = div()
            .w(px(400.))
            .h_full()
            .flex()
            .flex_col()
            .border_l_1()
            .border_color(theme::border())
            .bg(theme::panel());

        if let Some(request) = &self.pending {
            let (title, body) = match &request.kind {
                ApprovalKind::Edit { path, reason, diff } => (
                    format!("Edición propuesta: {path}"),
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .when(!reason.is_empty(), |d| {
                            d.child(
                                div()
                                    .text_xs()
                                    .text_color(theme::muted())
                                    .child(reason.clone()),
                            )
                        })
                        .child(
                            div()
                                .id("diff-view")
                                .max_h(px(460.))
                                .overflow_y_scroll()
                                .rounded_md()
                                .border_1()
                                .border_color(theme::border())
                                .bg(theme::bg())
                                .font_family(theme::MONO)
                                .text_xs()
                                .children(diff.iter().map(|line| {
                                    let (prefix, background) = match line.tag {
                                        ChangeTag::Insert => ("+ ", Some(theme::added_bg())),
                                        ChangeTag::Delete => ("- ", Some(theme::removed_bg())),
                                        ChangeTag::Equal => ("  ", None),
                                    };
                                    div()
                                        .px_2()
                                        .whitespace_nowrap()
                                        .when_some(background, |d, bg| d.bg(bg))
                                        .child(format!("{prefix}{}", line.text))
                                })),
                        ),
                ),
                ApprovalKind::Command { command } => (
                    "Comando pendiente de aprobación".to_string(),
                    div()
                        .p_2()
                        .rounded_md()
                        .bg(theme::bg())
                        .font_family(theme::MONO)
                        .text_sm()
                        .child(command.clone()),
                ),
            };
            panel = panel.child(
                div()
                    .p_3()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .border_b_1()
                    .border_color(theme::border())
                    .child(section_title(title))
                    .child(body)
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(styled_button(
                                "approve",
                                "Aprobar",
                                theme::success(),
                                cx.listener(|this, _, _, cx| this.respond(true, cx)),
                            ))
                            .child(styled_button(
                                "reject",
                                "Rechazar",
                                theme::danger(),
                                cx.listener(|this, _, _, cx| this.respond(false, cx)),
                            )),
                    ),
            );
        }

        panel.child(
            div()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .child(
                    div()
                        .px_3()
                        .pt_3()
                        .pb_1()
                        .flex()
                        .items_center()
                        .child(section_title("Comandos"))
                        .child(div().flex_1())
                        .when(!self.commands.is_empty(), |d| {
                            d.child(button(
                                "clear-commands",
                                "Limpiar",
                                cx.listener(|this, _, _, cx| {
                                    this.commands.clear();
                                    cx.notify();
                                }),
                            ))
                        }),
                )
                .child(
                    div()
                        .id("command-log")
                        .flex_1()
                        .overflow_y_scroll()
                        .px_3()
                        .pb_3()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .when(self.commands.is_empty(), |d| {
                            d.child(
                                div()
                                    .text_xs()
                                    .text_color(theme::muted())
                                    .child("Los comandos aprobados y su salida aparecerán aquí."),
                            )
                        })
                        .children(self.commands.iter().enumerate().map(|(i, record)| {
                            div()
                                .id(SharedString::from(format!("cmd-{i}")))
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(
                                    div()
                                        .font_family(theme::MONO)
                                        .text_xs()
                                        .text_color(theme::accent())
                                        .child(format!("> {}", record.command)),
                                )
                                .child(
                                    div()
                                        .p_2()
                                        .rounded_md()
                                        .bg(theme::bg())
                                        .font_family(theme::MONO)
                                        .text_xs()
                                        .child(record.output.clone()),
                                )
                        })),
                ),
        )
    }
}

impl Render for CodeView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .child(self.render_tree(cx))
            .child(div().flex_1().min_w_0().h_full().child(self.chat.clone()))
            .child(self.render_side_panel(cx))
    }
}
