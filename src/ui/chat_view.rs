//! Modo Chat: hilo de mensajes con streaming (canal Tokio → GPUI), adjuntos y
//! tarjetas de artefactos (imágenes y gráficos nativos). El Modo Código reutiliza
//! este panel de conversación con sus propias herramientas.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use gpui::{
    AnyElement, Context, Entity, EventEmitter, ObjectFit, PathPromptOptions, ScrollHandle,
    SharedString, Task, Window, div, img, prelude::*, px, rgb,
};

use crate::AppPaths;
use crate::db::Db;
use crate::db::models::{
    Artifact, ArtifactKind, Attachment, AttachmentKind, Conversation, ConversationMode, Message,
    MessageBody, Role,
};
use crate::providers::{AgentConfig, AgentEvent, ApprovalRequest, ToolExecutor, run_agent};
use crate::tools::chat_artifacts::{ChartSpec, ChatToolExecutor, export_chart};
use crate::ui::app_shell::{
    ModelSelection, TextInput, TextSubmitted, button, section_title, styled_button, theme,
};
use crate::ui::chart_canvas::render_chart;
use crate::workspace::attachments::{self, PreparedAttachment};

const DEFAULT_TITLE: &str = "Nueva conversación";

/// Eventos que el panel reenvía a su contenedor (usados por el Modo Código).
pub enum ChatViewEvent {
    Approval(ApprovalRequest),
    CommandOutput { command: String, output: String },
}

pub struct ChatView {
    mode: ConversationMode,
    workspace: Option<PathBuf>,
    selection: Entity<ModelSelection>,
    conversations: Vec<Conversation>,
    current: Option<String>,
    messages: Vec<Message>,
    attachments: HashMap<String, Vec<Attachment>>,
    artifacts: HashMap<String, Vec<Artifact>>,
    charts: HashMap<String, ChartSpec>,
    input: Entity<TextInput>,
    pending_attachments: Vec<PreparedAttachment>,
    running_conversation: Option<String>,
    pending_text: String,
    error: Option<String>,
    notice: Option<String>,
    scroll: ScrollHandle,
    _agent_task: Option<Task<()>>,
}

impl EventEmitter<ChatViewEvent> for ChatView {}

impl ChatView {
    pub fn new(
        selection: Entity<ModelSelection>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::with_mode(ConversationMode::Chat, selection, cx)
    }

    pub fn with_mode(
        mode: ConversationMode,
        selection: Entity<ModelSelection>,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx.new(|cx| TextInput::new(cx, "Escribe un mensaje y pulsa Enter…"));
        cx.subscribe(&input, |this, _, _: &TextSubmitted, cx| this.send(cx))
            .detach();
        let mut view = Self {
            mode,
            workspace: None,
            selection,
            conversations: Vec::new(),
            current: None,
            messages: Vec::new(),
            attachments: HashMap::new(),
            artifacts: HashMap::new(),
            charts: HashMap::new(),
            input,
            pending_attachments: Vec::new(),
            running_conversation: None,
            pending_text: String::new(),
            error: None,
            notice: None,
            scroll: ScrollHandle::new(),
            _agent_task: None,
        };
        view.reload_conversations(cx);
        view
    }

    /// Cambia la carpeta de trabajo (Modo Código) y filtra sus conversaciones.
    pub fn set_workspace(&mut self, workspace: Option<PathBuf>, cx: &mut Context<Self>) {
        self.workspace = workspace;
        self.current = None;
        self.messages.clear();
        self.pending_attachments.clear();
        self.error = None;
        self.reload_conversations(cx);
        cx.notify();
    }

    fn workspace_key(&self) -> Option<String> {
        self.workspace
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned())
    }

    fn reload_conversations(&mut self, cx: &mut Context<Self>) {
        let workspace = self.workspace_key();
        if self.mode == ConversationMode::Code && workspace.is_none() {
            self.conversations.clear();
            return;
        }
        self.conversations = cx
            .global::<Db>()
            .conversations(self.mode, workspace.as_deref())
            .unwrap_or_default();
    }

    fn reload_messages(&mut self, cx: &mut Context<Self>) {
        self.attachments.clear();
        self.artifacts.clear();
        self.charts.clear();
        let Some(id) = self.current.clone() else {
            self.messages.clear();
            return;
        };
        let db = cx.global::<Db>().clone();
        self.messages = db.messages(&id).unwrap_or_default();
        for attachment in db.attachments_for_conversation(&id).unwrap_or_default() {
            self.attachments
                .entry(attachment.message_id.clone())
                .or_default()
                .push(attachment);
        }
        for artifact in db.artifacts_for_conversation(&id).unwrap_or_default() {
            if artifact.kind == ArtifactKind::Chart
                && let Some(spec) = artifact
                    .payload_json
                    .as_deref()
                    .and_then(|p| serde_json::from_str::<ChartSpec>(p).ok())
            {
                self.charts.insert(artifact.id.clone(), spec);
            }
            self.artifacts
                .entry(artifact.message_id.clone())
                .or_default()
                .push(artifact);
        }
        self.scroll.scroll_to_bottom();
    }

    fn open_conversation(&mut self, id: String, cx: &mut Context<Self>) {
        self.current = Some(id);
        self.error = None;
        self.notice = None;
        self.reload_messages(cx);
        cx.notify();
    }

    fn new_conversation(&mut self, cx: &mut Context<Self>) {
        self.current = None;
        self.messages.clear();
        self.error = None;
        self.notice = None;
        cx.notify();
    }

    fn is_running(&self) -> bool {
        self.running_conversation.is_some()
    }

    // ------------------------------------------------------------- adjuntos

    fn pick_attachments(&mut self, cx: &mut Context<Self>) {
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("Adjuntar".into()),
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
                    this.add_attachment_path(&path, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// Copia un archivo a `adjuntos/` y lo añade al próximo mensaje.
    pub fn add_attachment_path(&mut self, path: &std::path::Path, cx: &mut Context<Self>) {
        let dir = cx.global::<AppPaths>().attachments.clone();
        match attachments::import(path, &dir) {
            Ok(prepared) => {
                self.pending_attachments.push(prepared);
                self.error = None;
            }
            Err(e) => self.error = Some(e),
        }
        cx.notify();
    }

    // ------------------------------------------------------------- envío

    fn make_executor(&self, cx: &mut Context<Self>) -> Result<Arc<dyn ToolExecutor>, String> {
        let db = cx.global::<Db>().clone();
        let paths = cx.global::<AppPaths>().clone();
        let active_provider = self
            .selection
            .read(cx)
            .provider
            .ok_or("Sin proveedor activo")?;
        match self.mode {
            ConversationMode::Chat => Ok(Arc::new(ChatToolExecutor {
                db,
                paths,
                active_provider,
            })),
            ConversationMode::Code => {
                let root = self.workspace.clone().ok_or("Abre una carpeta primero")?;
                crate::tools::code_harness::CodeToolExecutor::new(&root)
            }
        }
    }

    fn send(&mut self, cx: &mut Context<Self>) {
        if self.is_running() {
            return;
        }
        let text = self.input.read(cx).text().trim().to_string();
        if text.is_empty() && self.pending_attachments.is_empty() {
            return;
        }
        if self.mode == ConversationMode::Code && self.workspace.is_none() {
            self.error = Some("Abre una carpeta antes de conversar en Modo Código".into());
            cx.notify();
            return;
        }
        let (provider, api_key, model) = match self.selection.read(cx).resolve(cx) {
            Ok(v) => v,
            Err(e) => {
                self.error = Some(e);
                cx.notify();
                return;
            }
        };
        let executor = match self.make_executor(cx) {
            Ok(e) => e,
            Err(e) => {
                self.error = Some(e);
                cx.notify();
                return;
            }
        };
        let db = cx.global::<Db>().clone();

        let title_source = if text.is_empty() {
            self.pending_attachments
                .first()
                .map(|a| a.file_name.clone())
                .unwrap_or_default()
        } else {
            text.clone()
        };
        let title: String = title_source.chars().take(48).collect();
        let conversation_id = match self.current.clone() {
            Some(id) => {
                if self.messages.is_empty() {
                    let _ = db.rename_conversation(&id, &title);
                }
                id
            }
            None => match db.create_conversation(
                self.mode,
                if title.is_empty() {
                    DEFAULT_TITLE
                } else {
                    &title
                },
                self.workspace_key().as_deref(),
            ) {
                Ok(conversation) => conversation.id,
                Err(e) => {
                    self.error = Some(e);
                    cx.notify();
                    return;
                }
            },
        };

        let message = match db.insert_message(
            &conversation_id,
            Role::User,
            &MessageBody::text(&text),
            None,
            None,
        ) {
            Ok(m) => m,
            Err(e) => {
                self.error = Some(e);
                cx.notify();
                return;
            }
        };
        for attachment in self.pending_attachments.drain(..) {
            let _ = db.insert_attachment(
                &message.id,
                attachment.kind,
                &attachment.file_path.to_string_lossy(),
                &attachment.mime_type,
            );
        }
        self.input.update(cx, |input, cx| input.set_text("", cx));
        self.current = Some(conversation_id.clone());
        self.running_conversation = Some(conversation_id.clone());
        self.pending_text.clear();
        self.error = None;
        self.notice = None;
        self.reload_conversations(cx);
        self.reload_messages(cx);

        let (tx, rx) = async_channel::unbounded();
        let config = AgentConfig {
            db,
            conversation_id,
            provider,
            api_key,
            model,
        };
        crate::tokio_handle(cx).spawn(run_agent(config, executor, tx));
        self._agent_task = Some(cx.spawn(async move |this, cx| {
            while let Ok(event) = rx.recv().await {
                if this
                    .update(cx, |this, cx| this.handle_event(event, cx))
                    .is_err()
                {
                    break;
                }
            }
        }));
        cx.notify();
    }

    fn handle_event(&mut self, event: AgentEvent, cx: &mut Context<Self>) {
        let showing_run = self.current.is_some() && self.current == self.running_conversation;
        match event {
            AgentEvent::Delta(delta) => {
                self.pending_text.push_str(&delta);
                if showing_run {
                    self.scroll.scroll_to_bottom();
                }
            }
            AgentEvent::Reload => {
                self.pending_text.clear();
                if showing_run {
                    self.reload_messages(cx);
                }
            }
            AgentEvent::Approval(request) => cx.emit(ChatViewEvent::Approval(request)),
            AgentEvent::CommandOutput { command, output } => {
                cx.emit(ChatViewEvent::CommandOutput { command, output })
            }
            AgentEvent::Error(error) => self.error = Some(error),
            AgentEvent::Finished => {
                self.running_conversation = None;
                self.pending_text.clear();
                self.reload_conversations(cx);
                if showing_run {
                    self.reload_messages(cx);
                }
            }
        }
        cx.notify();
    }

    // ------------------------------------------------------------- render

    fn render_conversation_list(&self, cx: &mut Context<Self>) -> gpui::Div {
        let width = if self.mode == ConversationMode::Code {
            180.
        } else {
            220.
        };
        div()
            .w(px(width))
            .h_full()
            .flex()
            .flex_col()
            .border_r_1()
            .border_color(theme::border())
            .bg(theme::panel())
            .child(div().p_2().child(button(
                "new-conversation",
                "+ Nueva conversación",
                cx.listener(|this, _, _, cx| this.new_conversation(cx)),
            )))
            .child(
                div()
                    .id("conversation-list")
                    .flex_1()
                    .overflow_y_scroll()
                    .px_2()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .children(self.conversations.iter().map(|conversation| {
                        let id = conversation.id.clone();
                        let selected = self.current.as_deref() == Some(id.as_str());
                        div()
                            .id(SharedString::from(format!("conv-{id}")))
                            .flex_shrink_0()
                            .px_2()
                            .py_1()
                            .rounded_md()
                            .text_sm()
                            .truncate()
                            .cursor_pointer()
                            .text_color(if selected {
                                theme::text()
                            } else {
                                theme::muted()
                            })
                            .when(selected, |d| d.bg(theme::surface()))
                            .hover(|s| s.bg(theme::surface()))
                            .child(conversation.title.clone())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.open_conversation(id.clone(), cx)
                            }))
                    })),
            )
    }

    fn render_attachment(&self, attachment: &Attachment) -> AnyElement {
        let name = attachments::display_name(&attachment.file_path);
        match attachment.kind {
            AttachmentKind::Image => div()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    img(PathBuf::from(&attachment.file_path))
                        .h(px(110.))
                        .rounded_md()
                        .object_fit(ObjectFit::Contain),
                )
                .child(div().text_xs().text_color(theme::muted()).child(name))
                .into_any_element(),
            AttachmentKind::Document => div()
                .px_2()
                .py_1()
                .rounded_md()
                .bg(theme::bg())
                .text_xs()
                .text_color(theme::muted())
                .child(format!("Documento: {name}"))
                .into_any_element(),
        }
    }

    fn render_artifact(&self, artifact: &Artifact, cx: &mut Context<Self>) -> AnyElement {
        let card = div()
            .p_3()
            .rounded_lg()
            .border_1()
            .border_color(theme::border())
            .bg(theme::bg())
            .flex()
            .flex_col()
            .gap_2();
        match artifact.kind {
            ArtifactKind::Image => {
                let path = artifact.file_path.clone().unwrap_or_default();
                card.child(
                    img(PathBuf::from(&path))
                        .w(px(420.))
                        .rounded_md()
                        .object_fit(ObjectFit::Contain),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(theme::muted())
                        .child(format!("{} — {}", artifact.title, path)),
                )
                .into_any_element()
            }
            ArtifactKind::Chart => {
                let Some(spec) = self.charts.get(&artifact.id) else {
                    return card.child("Gráfico inválido").into_any_element();
                };
                let title = artifact.title.clone();
                let payload = artifact.payload_json.clone().unwrap_or_default();
                card.child(render_chart(spec))
                    .child(div().flex().child(button(
                        SharedString::from(format!("export-{}", artifact.id)),
                        "Exportar a artefactos",
                        cx.listener(move |this, _, _, cx| {
                            let dir = cx.global::<AppPaths>().artifacts.clone();
                            match export_chart(&dir, &title, &payload) {
                                Ok(path) => this.notice = Some(format!("Exportado: {path}")),
                                Err(e) => this.error = Some(e),
                            }
                            cx.notify();
                        }),
                    )))
                    .into_any_element()
            }
            ArtifactKind::File => card
                .child(div().text_sm().child(format!(
                    "{} — {}",
                    artifact.title,
                    artifact.file_path.clone().unwrap_or_default()
                )))
                .into_any_element(),
        }
    }

    fn render_message(&self, message: &Message, cx: &mut Context<Self>) -> AnyElement {
        match message.role {
            Role::User => {
                let attachments = self
                    .attachments
                    .get(&message.id)
                    .cloned()
                    .unwrap_or_default();
                div()
                    .flex()
                    .justify_end()
                    .child(
                        div()
                            .max_w(px(640.))
                            .p_3()
                            .rounded_lg()
                            .bg(rgb(0x2b3a5c))
                            .flex()
                            .flex_col()
                            .gap_2()
                            .when(!message.body.text.is_empty(), |d| {
                                d.child(message.body.text.clone())
                            })
                            .when(!attachments.is_empty(), |d| {
                                d.child(div().flex().flex_wrap().gap_2().children(
                                    attachments.iter().map(|a| self.render_attachment(a)),
                                ))
                            }),
                    )
                    .into_any_element()
            }
            Role::Assistant => {
                let artifacts = self.artifacts.get(&message.id).cloned().unwrap_or_default();
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .max_w(px(760.))
                    .when(!message.body.text.is_empty(), |d| {
                        d.child(
                            div()
                                .p_3()
                                .rounded_lg()
                                .bg(theme::panel())
                                .child(message.body.text.clone()),
                        )
                    })
                    .children(message.body.tool_calls.iter().map(|call| {
                        let args: String = call.arguments.to_string().chars().take(160).collect();
                        div()
                            .text_xs()
                            .font_family(theme::MONO)
                            .text_color(theme::muted())
                            .child(format!("› {}({args})", call.name))
                    }))
                    .children(artifacts.iter().map(|a| self.render_artifact(a, cx)))
                    .child(div().text_xs().text_color(theme::muted()).child(format!(
                        "{} · {}",
                        message.provider.clone().unwrap_or_default(),
                        message.model.clone().unwrap_or_default()
                    )))
                    .into_any_element()
            }
            Role::Tool => {
                let preview: String = message.body.text.chars().take(300).collect();
                div()
                    .text_xs()
                    .font_family(theme::MONO)
                    .text_color(theme::muted())
                    .pl_3()
                    .border_l_2()
                    .border_color(theme::border())
                    .child(format!(
                        "{} → {preview}",
                        message.body.tool_name.clone().unwrap_or_default()
                    ))
                    .into_any_element()
            }
            Role::System => div()
                .text_xs()
                .text_color(theme::muted())
                .child(message.body.text.clone())
                .into_any_element(),
        }
    }

    fn render_composer(&self, cx: &mut Context<Self>) -> gpui::Div {
        let running = self.is_running();
        div()
            .p_3()
            .border_t_1()
            .border_color(theme::border())
            .bg(theme::panel())
            .flex()
            .flex_col()
            .gap_2()
            .when(!self.pending_attachments.is_empty(), |d| {
                d.child(
                    div().flex().flex_wrap().gap_2().children(
                        self.pending_attachments
                            .iter()
                            .enumerate()
                            .map(|(i, attachment)| {
                                div()
                                    .id(SharedString::from(format!("pending-{i}")))
                                    .px_2()
                                    .py_1()
                                    .rounded_md()
                                    .bg(theme::surface())
                                    .text_xs()
                                    .cursor_pointer()
                                    .hover(|s| s.bg(theme::removed_bg()))
                                    .child(format!(
                                        "{} {}  ✕",
                                        if attachment.kind == AttachmentKind::Image {
                                            "Imagen:"
                                        } else {
                                            "Documento:"
                                        },
                                        attachment.file_name
                                    ))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if i < this.pending_attachments.len() {
                                            this.pending_attachments.remove(i);
                                        }
                                        cx.notify();
                                    }))
                            }),
                    ),
                )
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(button(
                        "attach",
                        "Adjuntar",
                        cx.listener(|this, _, _, cx| this.pick_attachments(cx)),
                    ))
                    .child(div().flex().flex_1().min_w_0().child(self.input.clone()))
                    .child(styled_button(
                        "send",
                        if running { "Generando…" } else { "Enviar" },
                        if running {
                            theme::surface()
                        } else {
                            theme::accent()
                        },
                        cx.listener(|this, _, _, cx| this.send(cx)),
                    )),
            )
    }
}

impl Render for ChatView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let showing_run = self.current.is_some() && self.current == self.running_conversation;
        let messages: Vec<AnyElement> = self
            .messages
            .clone()
            .iter()
            .map(|m| self.render_message(m, cx))
            .collect();

        let thread = div()
            .id("message-thread")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .p_4()
            .flex()
            .flex_col()
            .gap_3()
            .when(self.messages.is_empty() && !showing_run, |d| {
                d.child(
                    div()
                        .text_sm()
                        .text_color(theme::muted())
                        .child(match self.mode {
                            ConversationMode::Chat => "Empieza una conversación. Puedes adjuntar imágenes y documentos, pedir imágenes o gráficos.",
                            ConversationMode::Code => "Pide al modelo que explore, lea o modifique archivos de la carpeta abierta.",
                        }),
                )
            })
            .children(messages)
            .when(showing_run, |d| {
                d.child(
                    div()
                        .max_w(px(760.))
                        .p_3()
                        .rounded_lg()
                        .bg(theme::panel())
                        .child(if self.pending_text.is_empty() {
                            "…".to_string()
                        } else {
                            self.pending_text.clone()
                        }),
                )
            })
            .children(self.error.clone().map(|e| {
                div()
                    .p_2()
                    .rounded_md()
                    .bg(theme::removed_bg())
                    .text_sm()
                    .text_color(theme::danger())
                    .child(e)
            }))
            .children(self.notice.clone().map(|n| {
                div().text_xs().text_color(theme::success()).child(n)
            }));

        let title = self
            .current
            .as_ref()
            .and_then(|id| self.conversations.iter().find(|c| &c.id == id))
            .map(|c| c.title.clone())
            .unwrap_or_else(|| DEFAULT_TITLE.to_string());

        div()
            .size_full()
            .flex()
            .child(self.render_conversation_list(cx))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .px_4()
                            .py_2()
                            .border_b_1()
                            .border_color(theme::border())
                            .child(section_title(title)),
                    )
                    .child(thread)
                    .child(self.render_composer(cx)),
            )
    }
}
