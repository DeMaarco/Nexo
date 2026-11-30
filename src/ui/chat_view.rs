//! Modo Chat: hilo de mensajes con streaming (canal Tokio → GPUI), adjuntos y
//! tarjetas de artefactos (imágenes y gráficos nativos). El Modo Código reutiliza
//! este panel de conversación con sus propias herramientas.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    Animation, AnimationExt, AnyElement, App, ClipboardItem, Context, Entity, EventEmitter,
    ExternalPaths, Focusable,
    HighlightStyle, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, ObjectFit,
    PathPromptOptions, Rgba, ScrollHandle, SharedString, StyledText, Task, Transformation, Window,
    canvas, div, img, percentage, point, prelude::*, px, relative,
};

use crate::AppPaths;
use crate::db::Db;
use crate::db::rewind::Rewind;
use crate::db::search::{self, SearchHit};
use crate::db::models::{
    Artifact, ArtifactKind, Attachment, AttachmentKind, ChatWorkspace, Conversation,
    ConversationMode, ConversationSummary, Message, MessageBody, ProviderKind, Role, StepKind,
    StepStatus, WorkStep,
};
use crate::providers::context::{self, ContextUsage};
use crate::providers::{
    AgentConfig, AgentEvent, ApprovalKind, ApprovalRequest, Cancel, DiffLine, PermissionMode,
    PlanItem, PlanStatus, ToolExecutor, run_agent,
};
use crate::tools::chat_artifacts::{ChartSpec, ChatToolExecutor, export_chart};
use crate::ui::app_shell::{
    ModelCatalog, ModelSelection, ModelUse, Pasted, PermissionPicked, PermissionPicker, TextInput, TextSubmitted, icon,
    icon_button, icon_glyph, panel_header, popup_layer, theme, tooltip,
};
use crate::ui::chart_canvas::render_chart;
use crate::ui::code_widgets::{
    ToolCard, ToolStatus, classify_result, enter, render_tool_card, shimmer, spinner,
};
use crate::ui::markdown::render_markdown;
use crate::ui::selection::{TextSelection, new_group, selectable};
use crate::ui::usage::{AccountUsage, UsageButton, progress_ring};
use crate::workspace::attachments::{self, PreparedAttachment};

const DEFAULT_TITLE: &str = "Nueva conversación";
const GENERAL_WORKSPACE: &str = "General";
const SIDEBAR_MIN: f32 = 160.;
const SIDEBAR_MAX: f32 = 420.;
const PERMISSIONS_KEY: &str = "code.permissions";

/// Eventos que el panel reenvía a su contenedor (usados por el Modo Código).
pub enum ChatViewEvent {
    Approval(ApprovalRequest),
    CommandOutput { command: String, output: String },
    /// Comando del harness con salida en vivo (inicio, fragmentos y final).
    CommandStarted { id: String, command: String },
    CommandChunk { id: String, text: String },
    CommandFinished { id: String, output: String },
    /// El agente terminó el turno.
    Finished,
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
    running_model: Option<(ProviderKind, String)>,
    pending_text: String,
    /// Aviso de progreso del modelo mientras trabaja.
    pending_progress: Option<String>,
    error: Option<String>,
    notice: Option<String>,
    scroll: ScrollHandle,
    /// Modo Chat: espacios de trabajo y el activo (`None` = General).
    chat_workspaces: Vec<ChatWorkspace>,
    chat_workspace: Option<String>,
    workspace_menu_open: bool,
    creating_workspace: bool,
    /// Espacio que se está renombrando y espacio pendiente de borrar (con sus chats).
    renaming_workspace: Option<String>,
    confirm_delete_workspace: Option<(String, usize)>,
    workspace_input: Entity<TextInput>,
    /// Ancho del panel lateral y arrastre en curso (x inicial, ancho inicial).
    sidebar_width: f32,
    resize_drag: Option<(f32, f32)>,
    /// Conversación pendiente de confirmar su borrado.
    confirm_delete: Option<String>,
    /// Conversación con el menú «Mover a…» abierto (Modo Chat).
    move_menu: Option<String>,
    /// Modo de permisos (sólo Modo Código).
    permissions: Option<Entity<PermissionPicker>>,
    /// Uso de la cuenta de ChatGPT.
    usage: Entity<UsageButton>,
    /// Qué hace el agente ahora y desde cuándo trabaja.
    activity: Option<String>,
    run_started: Option<Instant>,
    _ticker: Option<Task<()>>,
    /// Lista de tareas del agente en la conversación abierta.
    plan: Vec<PlanItem>,
    plan_open: bool,
    /// Uso estimado de la ventana de contexto (sólo Modo Código).
    context_usage: Option<ContextUsage>,
    context_open: bool,
    context_closed_at: Option<Instant>,
    compacting: bool,
    /// Resumen de la conversación abierta, si está compactada.
    summary: Option<ConversationSummary>,
    summary_expanded: bool,
    /// Diffs de las ediciones propuestas, por id de llamada (sólo en memoria).
    edit_diffs: HashMap<String, Vec<DiffLine>>,
    /// Llamada que espera la aprobación del usuario.
    awaiting_call: Option<String>,
    /// Tarjetas de herramientas desplegadas.
    expanded_tools: HashSet<String>,
    /// Pasos del turno en curso (Codex) y el mensaje donde se guardan.
    pending_steps: Vec<WorkStep>,
    running_message: Option<String>,
    /// Listas de pasos desplegadas (por mensaje) y pasos con el detalle abierto.
    expanded_steps: HashSet<String>,
    open_step_details: HashSet<String>,
    /// Búsqueda en los chats: campo, consulta aplicada y resultados.
    search_input: Entity<TextInput>,
    search_query: String,
    search_hits: Vec<SearchHit>,
    search_pending: bool,
    _search_task: Option<Task<()>>,
    /// Mensaje al que desplazarse al abrir un resultado (y si ya se hizo).
    scroll_target: Option<(String, Rc<Cell<bool>>)>,
    /// Mensaje resaltado un momento tras abrir un resultado (con su número de vez).
    flash: Option<(String, usize)>,
    flash_seq: usize,
    _flash_task: Option<Task<()>>,
    /// Señal para detener el turno en curso.
    cancel: Option<Cancel>,
    /// Mensaje del usuario que se está editando y su campo.
    editing: Option<String>,
    edit_input: Entity<TextInput>,
    /// Botón de copiar recién pulsado (muestra «Copiado» un momento).
    copied: Option<String>,
    _copied_task: Option<Task<()>>,
    /// Conversaciones que aún esperan su título automático.
    untitled: HashSet<String>,
    /// Edición o regeneración que espera confirmación.
    confirm_rewind: Option<ConfirmRewind>,
    /// El turno en curso ha fallado.
    run_failed: bool,
    /// Se marcó sin título al editar el primer mensaje.
    rerun_added_untitled: bool,
    /// Con qué se genera el título del turno en curso (proveedor, clave, modelo).
    title_job: Option<(String, ProviderKind, String, String)>,
    _agent_task: Option<Task<()>>,
}

impl EventEmitter<ChatViewEvent> for ChatView {}

impl ChatView {
    pub fn new(_window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::with_mode(ConversationMode::Chat, cx)
    }

    pub fn with_mode(mode: ConversationMode, cx: &mut Context<Self>) -> Self {
        // Cada sección tiene su propio modelo y esfuerzo, filtrados para su uso.
        let selection = cx.new(|cx| match mode {
            ConversationMode::Chat => ModelSelection::new("chat", ModelUse::Chat, true, cx),
            ConversationMode::Code => ModelSelection::new("code", ModelUse::Code, true, cx),
        });
        cx.observe(&selection, |this: &mut Self, _, cx| {
            this.refresh_context(cx);
            cx.notify()
        })
        .detach();
        let input = cx.new(|cx| TextInput::new(cx, "Mensaje").chromeless().accept_files());
        cx.observe(&input, |_, _, cx| cx.notify()).detach();
        cx.subscribe(&input, |this, _, pasted: &Pasted, cx| this.paste(pasted, cx))
            .detach();
        let edit_input = cx.new(|cx| TextInput::new(cx, "Mensaje").chromeless());
        cx.subscribe(&edit_input, |this, _, _: &TextSubmitted, cx| this.submit_edit(cx))
            .detach();
        cx.observe(&TextSelection::global(cx), |_, _, cx| cx.notify())
            .detach();
        cx.subscribe(&input, |this, _, _: &TextSubmitted, cx| this.send(cx))
            .detach();
        let search_input = cx.new(|cx| TextInput::new(cx, "Buscar chats").chromeless());
        cx.observe(&search_input, |this: &mut Self, input, cx| {
            let text = input.read(cx).text();
            if text != this.search_query {
                this.search_query = text;
                this.schedule_search(true, cx);
            }
            cx.notify()
        })
        .detach();
        let workspace_input = cx.new(|cx| TextInput::new(cx, "Nombre del espacio"));
        cx.subscribe(&workspace_input, |this, _, _: &TextSubmitted, cx| {
            this.submit_workspace_name(cx)
        })
        .detach();
        let db = cx.global::<Db>().clone();
        let default_width = if mode == ConversationMode::Code {
            190.
        } else {
            220.
        };
        let sidebar_width = db
            .setting(&Self::width_key(mode))
            .and_then(|w| w.parse::<f32>().ok())
            .unwrap_or(default_width)
            .clamp(SIDEBAR_MIN, SIDEBAR_MAX);
        let (chat_workspaces, chat_workspace) = if mode == ConversationMode::Chat {
            let workspaces = db.chat_workspaces().unwrap_or_default();
            let active = db
                .setting("chat.workspace")
                .filter(|id| workspaces.iter().any(|w| &w.id == id));
            (workspaces, active)
        } else {
            (Vec::new(), None)
        };
        let permissions = (mode == ConversationMode::Code).then(|| {
            let saved = db
                .setting(PERMISSIONS_KEY)
                .map(|v| PermissionMode::parse(&v))
                .unwrap_or_default();
            let picker = cx.new(|_| PermissionPicker::new(saved));
            cx.subscribe(&picker, |_, _, event: &PermissionPicked, cx| {
                let _ = cx
                    .global::<Db>()
                    .set_setting(PERMISSIONS_KEY, event.0.as_str());
                cx.notify();
            })
            .detach();
            picker
        });
        let usage = cx.new(|cx| {
            UsageButton::new(
                if mode == ConversationMode::Code {
                    "usage-code"
                } else {
                    "usage-chat"
                },
                cx,
            )
        });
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
            running_model: None,
            pending_text: String::new(),
            pending_progress: None,
            error: None,
            notice: None,
            scroll: ScrollHandle::new(),
            chat_workspaces,
            chat_workspace,
            workspace_menu_open: false,
            creating_workspace: false,
            renaming_workspace: None,
            confirm_delete_workspace: None,
            workspace_input,
            sidebar_width,
            resize_drag: None,
            confirm_delete: None,
            move_menu: None,
            permissions,
            usage,
            activity: None,
            run_started: None,
            _ticker: None,
            plan: Vec::new(),
            plan_open: true,
            context_usage: None,
            context_open: false,
            context_closed_at: None,
            compacting: false,
            summary: None,
            summary_expanded: false,
            edit_diffs: HashMap::new(),
            awaiting_call: None,
            expanded_tools: HashSet::new(),
            pending_steps: Vec::new(),
            running_message: None,
            expanded_steps: HashSet::new(),
            open_step_details: HashSet::new(),
            search_input,
            search_query: String::new(),
            search_hits: Vec::new(),
            search_pending: false,
            _search_task: None,
            scroll_target: None,
            flash: None,
            flash_seq: 0,
            _flash_task: None,
            cancel: None,
            editing: None,
            edit_input,
            copied: None,
            _copied_task: None,
            untitled: HashSet::new(),
            confirm_rewind: None,
            run_failed: false,
            rerun_added_untitled: false,
            title_job: None,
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
        self.summary = None;
        self.pending_attachments.clear();
        self.error = None;
        self.reload_conversations(cx);
        self.refresh_context(cx);
        cx.notify();
    }

    fn workspace_key(&self) -> Option<String> {
        match self.mode {
            ConversationMode::Chat => self.chat_workspace.clone(),
            ConversationMode::Code => self
                .workspace
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned()),
        }
    }

    fn width_key(mode: ConversationMode) -> String {
        format!("sidebar_width.{}", mode.as_str())
    }

    // ------------------------------------------------------------- espacios (Modo Chat)

    fn workspace_name(&self) -> String {
        self.chat_workspace
            .as_ref()
            .and_then(|id| self.chat_workspaces.iter().find(|w| &w.id == id))
            .map(|w| w.name.clone())
            .unwrap_or_else(|| GENERAL_WORKSPACE.to_string())
    }

    /// Cierra la edición en curso del menú de espacios (crear, renombrar o borrar).
    fn reset_workspace_edit(&mut self) {
        self.creating_workspace = false;
        self.renaming_workspace = None;
        self.confirm_delete_workspace = None;
    }

    fn select_workspace(&mut self, id: Option<String>, cx: &mut Context<Self>) {
        self.workspace_menu_open = false;
        self.reset_workspace_edit();
        if id != self.chat_workspace {
            self.chat_workspace = id;
            let _ = cx.global::<Db>().set_setting(
                "chat.workspace",
                self.chat_workspace.as_deref().unwrap_or(""),
            );
            self.current = None;
            self.messages.clear();
            self.confirm_delete = None;
            self.move_menu = None;
            self.error = None;
            self.notice = None;
            self.reload_conversations(cx);
        }
        cx.notify();
    }

    fn start_creating_workspace(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.reset_workspace_edit();
        self.creating_workspace = true;
        self.workspace_input
            .update(cx, |input, cx| input.set_text("", cx));
        self.workspace_input.focus_handle(cx).focus(window);
        cx.notify();
    }

    fn start_renaming_workspace(
        &mut self,
        id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name = self
            .chat_workspaces
            .iter()
            .find(|w| w.id == id)
            .map(|w| w.name.clone())
            .unwrap_or_default();
        self.reset_workspace_edit();
        self.renaming_workspace = Some(id);
        self.workspace_input
            .update(cx, |input, cx| input.set_text(name, cx));
        self.workspace_input.focus_handle(cx).focus(window);
        cx.notify();
    }

    fn submit_workspace_name(&mut self, cx: &mut Context<Self>) {
        if self.renaming_workspace.is_some() {
            self.rename_workspace(cx);
        } else if self.creating_workspace {
            self.create_workspace(cx);
        }
    }

    fn rename_workspace(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.renaming_workspace.clone() else {
            return;
        };
        let name = self.workspace_input.read(cx).text().trim().to_string();
        if name.is_empty() {
            return;
        }
        match cx.global::<Db>().rename_chat_workspace(&id, &name) {
            Ok(()) => {
                if let Some(workspace) = self.chat_workspaces.iter_mut().find(|w| w.id == id) {
                    workspace.name = name;
                }
                self.renaming_workspace = None;
            }
            Err(e) => self.error = Some(e),
        }
        cx.notify();
    }

    fn ask_delete_workspace(&mut self, id: String, cx: &mut Context<Self>) {
        let chats = cx.global::<Db>().chat_workspace_size(&id);
        self.reset_workspace_edit();
        self.confirm_delete_workspace = Some((id, chats));
        cx.notify();
    }

    fn delete_workspace(&mut self, id: String, cx: &mut Context<Self>) {
        self.confirm_delete_workspace = None;
        if let Err(e) = cx.global::<Db>().delete_chat_workspace(&id) {
            self.error = Some(e);
            cx.notify();
            return;
        }
        self.chat_workspaces.retain(|w| w.id != id);
        if self.chat_workspace.as_deref() == Some(id.as_str()) {
            // Estaba abierto: vuelve a General, donde ahora están sus chats.
            self.select_workspace(None, cx);
            self.workspace_menu_open = true;
        } else {
            self.reload_conversations(cx);
        }
        cx.notify();
    }

    fn create_workspace(&mut self, cx: &mut Context<Self>) {
        let name = self.workspace_input.read(cx).text().trim().to_string();
        if name.is_empty() {
            return;
        }
        match cx.global::<Db>().create_chat_workspace(&name) {
            Ok(workspace) => {
                let id = workspace.id.clone();
                self.chat_workspaces.push(workspace);
                self.select_workspace(Some(id), cx);
            }
            Err(e) => self.error = Some(e),
        }
        cx.notify();
    }

    // ------------------------------------------------------------- mover chats

    /// Destinos posibles para un chat: General y cada espacio, salvo el actual.
    fn move_targets(&self) -> Vec<(Option<String>, String)> {
        let mut targets = Vec::new();
        if self.chat_workspace.is_some() {
            targets.push((None, GENERAL_WORKSPACE.to_string()));
        }
        for workspace in &self.chat_workspaces {
            if self.chat_workspace.as_deref() != Some(workspace.id.as_str()) {
                targets.push((Some(workspace.id.clone()), workspace.name.clone()));
            }
        }
        targets
    }

    fn move_conversation(&mut self, id: String, target: Option<String>, cx: &mut Context<Self>) {
        self.move_menu = None;
        if let Err(e) = cx.global::<Db>().move_conversation(&id, target.as_deref()) {
            self.error = Some(e);
            cx.notify();
            return;
        }
        if self.current.as_deref() == Some(id.as_str()) {
            // El chat abierto se va con su espacio: se sigue mostrando allí.
            self.chat_workspace = target;
            let _ = cx.global::<Db>().set_setting(
                "chat.workspace",
                self.chat_workspace.as_deref().unwrap_or(""),
            );
        }
        self.reload_conversations(cx);
        cx.notify();
    }

    // ------------------------------------------------------------- borrar chats

    fn delete_conversation(&mut self, id: String, cx: &mut Context<Self>) {
        self.confirm_delete = None;
        if self.running_conversation.as_deref() == Some(id.as_str()) {
            self.error = Some("Espera a que termine la respuesta para borrar este chat".into());
            cx.notify();
            return;
        }
        match cx.global::<Db>().delete_conversation(&id) {
            Ok(files) => {
                // Sólo borra las copias que Nexo guardó en su carpeta de adjuntos.
                let dir = cx.global::<AppPaths>().attachments.clone();
                for file in files {
                    let path = PathBuf::from(file);
                    if path.starts_with(&dir) {
                        let _ = std::fs::remove_file(path);
                    }
                }
                if self.current.as_deref() == Some(id.as_str()) {
                    self.current = None;
                    self.messages.clear();
                    self.pending_attachments.clear();
                }
                self.reload_conversations(cx);
            }
            Err(e) => self.error = Some(e),
        }
        cx.notify();
    }

    // ------------------------------------------------------------- ancho del panel

    fn start_resize(&mut self, event: &MouseDownEvent, cx: &mut Context<Self>) {
        self.resize_drag = Some((f32::from(event.position.x), self.sidebar_width));
        cx.stop_propagation();
        cx.notify();
    }

    fn drag_resize(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        let Some((start_x, start_width)) = self.resize_drag else {
            return;
        };
        if event.pressed_button != Some(MouseButton::Left) {
            self.end_resize(cx);
            return;
        }
        let width =
            (start_width + f32::from(event.position.x) - start_x).clamp(SIDEBAR_MIN, SIDEBAR_MAX);
        if (width - self.sidebar_width).abs() >= 0.5 {
            self.sidebar_width = width;
            cx.notify();
        }
    }

    fn end_resize(&mut self, cx: &mut Context<Self>) {
        if self.resize_drag.take().is_some() {
            let _ = cx.global::<Db>().set_setting(
                &Self::width_key(self.mode),
                &format!("{:.0}", self.sidebar_width),
            );
            cx.notify();
        }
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
        // Los resultados pueden haber cambiado (chat borrado, movido o nuevo).
        if self.searching() {
            self.schedule_search(false, cx);
        }
    }

    // ------------------------------------------------------------- búsqueda

    fn searching(&self) -> bool {
        !self.search_query.trim().is_empty()
    }

    /// Lanza la búsqueda en segundo plano (`debounce`: espera a que se deje de escribir).
    fn schedule_search(&mut self, debounce: bool, cx: &mut Context<Self>) {
        if !self.searching() {
            self.search_hits.clear();
            self.search_pending = false;
            self._search_task = None;
            cx.notify();
            return;
        }
        let workspace = match self.mode {
            ConversationMode::Chat => None,
            ConversationMode::Code => match self.workspace_key() {
                Some(path) => Some(path),
                None => {
                    self.search_hits.clear();
                    return;
                }
            },
        };
        let db = cx.global::<Db>().clone();
        let mode = self.mode;
        let query = self.search_query.clone();
        self.search_pending = true;
        self._search_task = Some(cx.spawn(async move |this, cx| {
            if debounce {
                cx.background_executor()
                    .timer(Duration::from_millis(120))
                    .await;
            }
            let hits = cx
                .background_executor()
                .spawn(async move {
                    db.search_conversations(mode, workspace.as_deref(), &query)
                        .unwrap_or_default()
                })
                .await;
            this.update(cx, |this, cx| {
                this.search_hits = hits;
                this.search_pending = false;
                cx.notify();
            })
            .ok();
        }));
    }

    fn clear_search(&mut self, cx: &mut Context<Self>) {
        self.search_input.update(cx, |input, cx| input.set_text("", cx));
    }

    /// Abre un resultado: cambia de espacio si hace falta, abre el chat y
    /// lleva la vista al mensaje que coincide.
    fn open_search_hit(&mut self, hit: SearchHit, cx: &mut Context<Self>) {
        self.confirm_delete = None;
        self.move_menu = None;
        if self.mode == ConversationMode::Chat
            && hit.conversation.workspace_path != self.chat_workspace
        {
            self.select_workspace(hit.conversation.workspace_path.clone(), cx);
        }
        self.open_conversation(hit.conversation.id.clone(), cx);
        let Some(message) = hit.message_id else {
            return;
        };
        self.scroll_target = Some((message.clone(), Rc::new(Cell::new(false))));
        self.flash_seq += 1;
        self.flash = Some((message, self.flash_seq));
        let seq = self.flash_seq;
        self._flash_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(2400))
                .await;
            this.update(cx, |this, cx| {
                if this.flash.as_ref().is_some_and(|(_, s)| *s == seq) {
                    this.flash = None;
                    cx.notify();
                }
            })
            .ok();
        }));
    }

    fn reload_messages(&mut self, cx: &mut Context<Self>) {
        self.attachments.clear();
        self.artifacts.clear();
        self.charts.clear();
        let Some(id) = self.current.clone() else {
            self.messages.clear();
            self.summary = None;
            self.plan.clear();
            self.refresh_context(cx);
            return;
        };
        let db = cx.global::<Db>().clone();
        self.messages = db.messages(&id).unwrap_or_default();
        self.summary = db.summary(&id);
        // La lista de tareas del harness se reconstruye desde su última llamada;
        // la de Codex sólo vive mientras dura la sesión.
        match plan_from_history(&self.messages) {
            Some(plan) => self.plan = plan,
            None if self.running_conversation.as_deref() != Some(id.as_str()) => {
                self.plan.clear()
            }
            None => {}
        }
        self.refresh_context(cx);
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
        self.editing = None;
        self.confirm_rewind = None;
        self.current = Some(id);
        self.error = None;
        self.notice = None;
        self.reload_messages(cx);
        self.reopen_failed_edit(cx);
        cx.notify();
    }

    fn new_conversation(&mut self, cx: &mut Context<Self>) {
        self.current = None;
        self.messages.clear();
        self.summary = None;
        self.refresh_context(cx);
        self.error = None;
        self.notice = None;
        cx.notify();
    }

    /// Revalida el modelo elegido (p. ej. tras cambiar Ajustes).
    pub fn refresh_selection(&mut self, cx: &mut Context<Self>) {
        self.selection
            .update(cx, |selection, cx| selection.refresh(cx));
    }

    fn is_running(&self) -> bool {
        self.running_conversation.is_some()
    }

    /// El usuario respondió a la solicitud de aprobación en curso.
    pub fn approval_resolved(&mut self, cx: &mut Context<Self>) {
        self.activity = Some("Continuando…".into());
        if self.awaiting_call.take().is_some() {
            cx.notify();
        }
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

    // ------------------------------------------------------------- contexto

    /// Ventana de contexto del modelo elegido (sólo Modo Código).
    fn context_window(&self, cx: &App) -> Option<usize> {
        if self.mode != ConversationMode::Code {
            return None;
        }
        let selection = self.selection.read(cx);
        let provider = selection.provider?;
        let catalog = ModelCatalog::global(cx).read(cx);
        let info = catalog.models(provider).iter().find(|m| m.id == selection.model);
        Some(context::context_window(provider, &selection.model, info))
    }

    /// Recalcula el uso de contexto del siguiente envío.
    fn refresh_context(&mut self, cx: &mut Context<Self>) {
        self.context_usage = None;
        let Some(window) = self.context_window(cx) else {
            return;
        };
        let Ok(executor) = self.make_executor(cx) else {
            return;
        };
        // Con una cuenta (ChatGPT, Google), su agente pone sus propias herramientas.
        let (system, tools) = if self
            .selection
            .read(cx)
            .provider
            .is_some_and(|p| p.uses_account())
        {
            (
                executor.codex_settings().instructions.unwrap_or_default(),
                Vec::new(),
            )
        } else {
            (executor.system_prompt(), executor.tools())
        };
        let db = cx.global::<Db>().clone();
        self.context_usage = Some(match &self.current {
            Some(id) => context::measure(&db, id, &system, &tools, window),
            None => ContextUsage {
                system: context::estimate_text(&system) + context::estimate_tools(&tools),
                window,
                ..Default::default()
            },
        });
    }

    fn toggle_context(&mut self, cx: &mut Context<Self>) {
        let just_closed = self
            .context_closed_at
            .is_some_and(|t| t.elapsed() < Duration::from_millis(300));
        if self.context_open {
            self.context_open = false;
        } else if !just_closed {
            self.refresh_context(cx);
            self.context_open = true;
        }
        cx.notify();
    }

    /// Compacta la conversación abierta sin esperar al 75 %.
    fn compact_now(&mut self, cx: &mut Context<Self>) {
        if self.compacting || self.is_running() {
            return;
        }
        let Some(id) = self.current.clone() else {
            return;
        };
        let Some(window) = self.context_window(cx) else {
            return;
        };
        let (provider, api_key, model) = match self.selection.read(cx).resolve(cx) {
            Ok(resolved) => resolved,
            Err(e) => {
                self.error = Some(e);
                cx.notify();
                return;
            }
        };
        let db = cx.global::<Db>().clone();
        self.compacting = true;
        self.context_open = false;
        let task = crate::tokio_handle(cx).spawn(async move {
            context::compact(&db, &id, provider, &api_key, &model, window, true).await
        });
        cx.spawn(async move |this, cx| {
            let result = task.await.map_err(|e| e.to_string()).and_then(|r| r);
            this.update(cx, |this, cx| {
                this.compacting = false;
                match result {
                    Ok(true) => {
                        this.notice =
                            Some("Contexto compactado: la parte antigua se ha resumido".into())
                    }
                    Ok(false) => this.notice = Some("Todavía no hay nada que compactar".into()),
                    Err(e) => this.error = Some(format!("No se pudo compactar: {e}")),
                }
                this.reload_messages(cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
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
                let permissions = self
                    .permissions
                    .as_ref()
                    .map(|p| p.read(cx).mode)
                    .unwrap_or_default();
                let allow_rules = crate::tools::code_harness::allow_rules(&db, &root);
                crate::tools::code_harness::CodeToolExecutor::new(
                    &root,
                    crate::tools::code_harness::CodeOptions {
                        permissions,
                        allow_rules,
                        access: self.model_access(cx),
                    },
                )
            }
        }
    }

    /// Modelo elegido en esta sección, para el subagente o respuestas sueltas.
    pub fn model_access(&self, cx: &App) -> Option<crate::tools::explore::ModelAccess> {
        let (provider, api_key, model) = self.selection.read(cx).resolve(cx).ok()?;
        Some(crate::tools::explore::ModelAccess {
            db: cx.global::<Db>().clone(),
            provider,
            api_key,
            model,
        })
    }

    /// Añade `@ruta` al mensaje que se está escribiendo.
    pub fn insert_mention(&mut self, relative: &str, cx: &mut Context<Self>) {
        let current = self.input.read(cx).text();
        let separator = if current.is_empty() || current.ends_with(' ') {
            ""
        } else {
            " "
        };
        let text = format!("{current}{separator}@{relative} ");
        self.input.update(cx, |input, cx| input.set_text(text, cx));
        cx.notify();
    }

    /// Cambia el modo de permisos del Modo Código (p. ej. al aprobar un plan).
    pub fn set_permission_mode(&mut self, mode: PermissionMode, cx: &mut Context<Self>) {
        if let Some(picker) = &self.permissions {
            picker.update(cx, |picker, cx| {
                picker.mode = mode;
                cx.notify();
            });
            let _ = cx.global::<Db>().set_setting(PERMISSIONS_KEY, mode.as_str());
            cx.notify();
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
        let Some(run) = self.prepare_run(cx) else {
            return;
        };
        let db = cx.global::<Db>().clone();
        // Una sustitución que no se pudo cerrar se deshace antes de escribir más:
        // si no, al recuperarla más tarde se llevaría también lo nuevo.
        if let Some(id) = self.current.clone() {
            match db.settle_rewind(&id, true) {
                Ok(Rewind::Restored) => {
                    self.reload_messages(cx);
                    self.notice = Some(
                        "Quedaba una respuesta sin cerrar: ha vuelto la conversación anterior. \
                         Revísala y envía de nuevo"
                            .into(),
                    );
                    self.reopen_failed_edit(cx);
                    cx.notify();
                    return;
                }
                Ok(_) => {}
                Err(e) => {
                    self.error = Some(e);
                    cx.notify();
                    return;
                }
            }
        }

        let title_source = if text.is_empty() {
            self.pending_attachments
                .first()
                .map(|a| a.file_name.clone())
                .unwrap_or_default()
        } else {
            text.clone()
        };
        let title: String = title_source.chars().take(48).collect();
        let first_message = self.current.is_none() || self.messages.is_empty();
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
        // El título provisional es el inicio del mensaje; al terminar la primera
        // respuesta, el modelo propone uno mejor.
        if first_message && !text.is_empty() {
            self.untitled.insert(conversation_id.clone());
        }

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
        self.start_run(conversation_id, run, cx);
    }

    /// Modelo, clave y herramientas para un turno; si falta algo, lo muestra.
    fn prepare_run(&mut self, cx: &mut Context<Self>) -> Option<PreparedRun> {
        let resolved = self.selection.read(cx).resolve(cx);
        let run = resolved.and_then(|(provider, api_key, model)| {
            let executor = self.make_executor(cx)?;
            Ok(PreparedRun {
                provider,
                api_key,
                model,
                executor,
            })
        });
        match run {
            Ok(run) => Some(run),
            Err(e) => {
                self.error = Some(e);
                cx.notify();
                None
            }
        }
    }

    /// Lanza el turno del agente sobre la conversación tal como está guardada.
    fn start_run(&mut self, conversation_id: String, run: PreparedRun, cx: &mut Context<Self>) {
        let PreparedRun {
            provider,
            api_key,
            model,
            executor,
        } = run;
        let db = cx.global::<Db>().clone();
        self.current = Some(conversation_id.clone());
        self.running_conversation = Some(conversation_id.clone());
        self.editing = None;
        self.confirm_rewind = None;
        self.run_failed = false;
        self.pending_text.clear();
        self.pending_progress = None;
        self.error = None;
        self.notice = None;
        self.reload_conversations(cx);
        self.reload_messages(cx);

        self.title_job = self
            .untitled
            .contains(&conversation_id)
            .then(|| (conversation_id.clone(), provider, api_key.clone(), model.clone()));
        let cancel = Cancel::default();
        self.cancel = Some(cancel.clone());
        let (tx, rx) = async_channel::unbounded();
        self.running_model = Some((provider, model.clone()));
        self.activity = Some("Pensando…".into());
        self.run_started = Some(Instant::now());
        self.start_ticker(cx);
        let config = AgentConfig {
            db,
            conversation_id,
            provider,
            api_key,
            model,
            effort: self.selection.read(cx).effort.clone(),
            mode: self.mode,
            context_window: self.context_window(cx),
            cancel,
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

    /// Detiene el turno en curso; lo recibido hasta ahora se guarda.
    fn stop(&mut self, cx: &mut Context<Self>) {
        if let Some(cancel) = &self.cancel {
            cancel.cancel();
            self.activity = Some("Deteniendo…".into());
            cx.notify();
        }
    }

    /// Vuelve a generar la respuesta a un mensaje del usuario, con el modelo
    /// elegido ahora; con `new_text`, reescribe antes ese mensaje. Lo posterior
    /// a él se sustituye: si incluye otros mensajes del usuario, antes se pide
    /// confirmación (`confirmed`).
    fn rerun_from(
        &mut self,
        message_id: String,
        new_text: Option<String>,
        confirmed: bool,
        cx: &mut Context<Self>,
    ) {
        if self.is_running() {
            return;
        }
        let Some(conversation_id) = self.current.clone() else {
            return;
        };
        let Some(pos) = self.messages.iter().position(|m| m.id == message_id) else {
            return;
        };
        let message = self.messages[pos].clone();
        let later = self.messages[pos + 1..]
            .iter()
            .filter(|m| m.role == Role::User)
            .count();
        if later > 0 && !confirmed {
            self.confirm_rewind = Some(ConfirmRewind {
                conversation_id,
                message_id,
                edit: new_text.is_some(),
                later,
            });
            cx.notify();
            return;
        }
        self.confirm_rewind = None;
        let Some(run) = self.prepare_run(cx) else {
            return;
        };
        let db = cx.global::<Db>().clone();
        // Si es el primer mensaje, el título se rehace con el nuevo texto.
        let first = self
            .messages
            .iter()
            .find(|m| m.role == Role::User)
            .is_some_and(|m| m.id == message.id);
        let body = new_text.map(|text| {
            let mut body = message.body.clone();
            body.text = text;
            body
        });
        let title: Option<String> = body
            .as_ref()
            .filter(|body| first && !body.text.is_empty())
            .map(|body| body.text.chars().take(48).collect());
        if let Err(e) = db.begin_rewind(
            &conversation_id,
            &message.id,
            body.as_ref(),
            title.as_deref(),
        ) {
            self.error = Some(e);
            cx.notify();
            return;
        }
        self.rerun_added_untitled =
            title.is_some() && self.untitled.insert(conversation_id.clone());
        self.start_run(conversation_id, run, cx);
    }

    /// Regenera el turno del agente que termina en `message_id`.
    fn regenerate(&mut self, message_id: &str, cx: &mut Context<Self>) {
        let Some(pos) = self.messages.iter().position(|m| m.id == message_id) else {
            return;
        };
        if let Some(user) = self.messages[..pos].iter().rev().find(|m| m.role == Role::User) {
            self.rerun_from(user.id.clone(), None, false, cx);
        }
    }

    fn start_edit(&mut self, message_id: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(text) = self
            .messages
            .iter()
            .find(|m| m.id == message_id)
            .map(|m| m.body.text.clone())
        else {
            return;
        };
        self.edit_input.update(cx, |input, cx| input.set_text(text, cx));
        window.focus(&self.edit_input.focus_handle(cx));
        self.editing = Some(message_id);
        self.confirm_rewind = None;
        cx.notify();
    }

    fn submit_edit(&mut self, cx: &mut Context<Self>) {
        self.send_edit(false, cx);
    }

    fn send_edit(&mut self, confirmed: bool, cx: &mut Context<Self>) {
        let Some(message_id) = self.editing.clone() else {
            return;
        };
        let text = self.edit_input.read(cx).text().trim().to_string();
        let has_attachments = self.attachments.get(&message_id).is_some_and(|a| !a.is_empty());
        if text.is_empty() && !has_attachments {
            return;
        }
        self.rerun_from(message_id, Some(text), confirmed, cx);
    }

    fn cancel_edit(&mut self, cx: &mut Context<Self>) {
        self.editing = None;
        self.confirm_rewind = None;
        cx.notify();
    }

    /// El texto de una edición que falló vuelve al editor en cuanto se ve su
    /// chat, aunque entonces se estuviera mirando otro o se cerrara la app.
    fn reopen_failed_edit(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.current.clone() else {
            return;
        };
        if self.running_conversation.as_ref() == Some(&id) {
            return;
        }
        let Ok(Some((message_id, text))) = cx.global::<Db>().take_rewind_draft(&id) else {
            return;
        };
        if !self.messages.iter().any(|m| m.id == message_id) {
            return;
        }
        self.edit_input
            .update(cx, |input, cx| input.set_text(text, cx));
        self.editing = Some(message_id);
        self.notice = Some(
            "Tu edición no obtuvo respuesta: la conversación está como antes y el texto sigue \
             en el editor"
                .into(),
        );
    }

    /// El usuario acepta sustituir los turnos posteriores.
    fn accept_rewind(&mut self, cx: &mut Context<Self>) {
        let Some(pending) = self.confirm_rewind.take() else {
            return;
        };
        if self.current.as_ref() != Some(&pending.conversation_id) {
            return;
        }
        if !pending.edit {
            self.rerun_from(pending.message_id, None, true, cx);
        } else if self.editing.as_ref() == Some(&pending.message_id) {
            // Se envía lo que haya ahora en el editor.
            self.send_edit(true, cx);
        }
        cx.notify();
    }

    fn render_rewind_confirm(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let pending = self
            .confirm_rewind
            .as_ref()
            .filter(|p| self.current.as_ref() == Some(&p.conversation_id) && !self.is_running())?;
        let lost = match pending.later {
            1 => "1 mensaje tuyo posterior y sus respuestas".to_string(),
            n => format!("{n} mensajes tuyos posteriores y sus respuestas"),
        };
        let button = |id: &'static str, label: &'static str| {
            div()
                .id(id)
                .flex_shrink_0()
                .px(px(10.))
                .h(px(26.))
                .flex()
                .items_center()
                .rounded(px(theme::RADIUS))
                .cursor_pointer()
                .text_size(px(12.5))
                .child(label)
        };
        Some(
            div()
                .flex_shrink_0()
                .flex()
                .justify_center()
                .px(px(20.))
                .pt(px(6.))
                .child(
                    div()
                        .w_full()
                        .max_w(px(740.))
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .px(px(10.))
                        .py(px(6.))
                        .rounded(px(theme::RADIUS))
                        .border_1()
                        .border_color(theme::tint(theme::danger(), 0.45))
                        .bg(theme::tint(theme::danger(), 0.07))
                        .text_size(px(13.))
                        .child(icon_glyph(icon::WARNING, 15., theme::danger()))
                        .child(div().flex_1().min_w_0().child(format!(
                            "Se borrarán {lost}. Sólo se recuperan si la respuesta nueva falla."
                        )))
                        .child(
                            button("rewind-cancel", "Cancelar")
                                .text_color(theme::muted())
                                .hover(|s| s.bg(theme::raised()))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.confirm_rewind = None;
                                    cx.notify();
                                })),
                        )
                        .child(
                            button("rewind-accept", "Continuar")
                                .bg(theme::danger())
                                .text_color(theme::on_accent())
                                .hover(|s| s.opacity(0.88))
                                .on_click(cx.listener(|this, _, _, cx| this.accept_rewind(cx))),
                        ),
                )
                .into_any_element(),
        )
    }

    /// Copia un texto y marca el botón como «Copiado» un momento.
    fn copy_text(&mut self, key: String, text: String, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.copied = Some(key.clone());
        self._copied_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(1500)).await;
            this.update(cx, |this, cx| {
                if this.copied.as_deref() == Some(key.as_str()) {
                    this.copied = None;
                    cx.notify();
                }
            })
            .ok();
        }));
        cx.notify();
    }

    // ------------------------------------------------------------- pegar y soltar

    fn paste(&mut self, pasted: &Pasted, cx: &mut Context<Self>) {
        match pasted {
            Pasted::Paths(paths) => {
                for path in paths {
                    self.add_attachment_path(path, cx);
                }
            }
            Pasted::Image(image) => {
                let extension = match image.format {
                    gpui::ImageFormat::Png => "png",
                    gpui::ImageFormat::Jpeg => "jpg",
                    gpui::ImageFormat::Gif => "gif",
                    gpui::ImageFormat::Webp => "webp",
                    gpui::ImageFormat::Bmp => "bmp",
                    _ => {
                        self.error = Some("Ese formato de imagen no se puede adjuntar".into());
                        cx.notify();
                        return;
                    }
                };
                match write_pasted_image(&image.bytes, extension) {
                    Ok(path) => {
                        self.add_attachment_path(&path, cx);
                        let _ = std::fs::remove_file(path);
                    }
                    Err(e) => {
                        self.error = Some(e);
                        cx.notify();
                    }
                }
            }
            // Capturas de pantalla en mapa de bits: GPUI no las lee, Windows sí.
            Pasted::Unknown => {
                let task = crate::tokio_handle(cx).spawn_blocking(clipboard_bitmap_to_png);
                cx.spawn(async move |this, cx| {
                    let Ok(Some(path)) = task.await else {
                        return;
                    };
                    this.update(cx, |this, cx| {
                        this.add_attachment_path(&path, cx);
                        let _ = std::fs::remove_file(path);
                    })
                    .ok();
                })
                .detach();
            }
        }
    }

    // ------------------------------------------------------------- títulos

    /// Pide al modelo un título corto a partir del primer intercambio.
    fn generate_title(
        &mut self,
        (conversation_id, provider, api_key, model): (String, ProviderKind, String, String),
        cx: &mut Context<Self>,
    ) {
        let db = cx.global::<Db>().clone();
        let messages = db.messages(&conversation_id).unwrap_or_default();
        let Some(question) = messages
            .iter()
            .find(|m| m.role == Role::User)
            .map(|m| m.body.text.clone())
            .filter(|t| !t.trim().is_empty())
        else {
            return;
        };
        let answer = messages
            .iter()
            .filter(|m| m.role == Role::Assistant)
            .map(|m| m.body.text.trim())
            .find(|t| !t.is_empty())
            .unwrap_or_default()
            .to_string();
        let task = crate::tokio_handle(cx).spawn(async move {
            context::suggest_title(provider, &api_key, &model, &question, &answer)
                .await
                .map(|result| (result, model))
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(((title, usage), model))) = task.await else {
                return;
            };
            let _ = db.record_usage(provider, &model, "title", Some(&conversation_id), &usage);
            if db.rename_conversation(&conversation_id, &title).is_ok() {
                this.update(cx, |this, cx| {
                    this.reload_conversations(cx);
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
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
            AgentEvent::SetText(text) => self.pending_text = text,
            AgentEvent::Progress(progress) => {
                self.pending_progress = progress;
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
            AgentEvent::Approval(request) => {
                self.activity = Some("Esperando tu aprobación".into());
                self.awaiting_call = request.kind.call_id().map(str::to_string);
                if let ApprovalKind::Edit {
                    diff,
                    call_id: Some(call_id),
                    ..
                } = &request.kind
                {
                    self.edit_diffs.insert(call_id.clone(), diff.clone());
                }
                cx.emit(ChatViewEvent::Approval(request))
            }
            AgentEvent::Activity(activity) => self.activity = activity,
            AgentEvent::Plan(items) => {
                if showing_run {
                    self.plan = items;
                    self.plan_open = true;
                }
            }
            AgentEvent::Steps { message_id, steps } => {
                let grew = steps.len() > self.pending_steps.len();
                self.running_message = Some(message_id);
                self.pending_steps = steps;
                if showing_run && grew {
                    self.scroll.scroll_to_bottom();
                }
            }
            AgentEvent::Compacted => {
                self.notice = Some("Contexto compactado: la parte antigua se ha resumido".into());
            }
            AgentEvent::CommandStarted { id, command } => {
                cx.emit(ChatViewEvent::CommandStarted { id, command })
            }
            AgentEvent::CommandChunk { id, text } => {
                cx.emit(ChatViewEvent::CommandChunk { id, text })
            }
            AgentEvent::CommandFinished { id, output } => {
                cx.emit(ChatViewEvent::CommandFinished { id, output })
            }
            AgentEvent::PermissionChanged(mode) => {
                self.set_permission_mode(mode, cx);
                self.notice = Some(format!("Plan aprobado: modo {}", mode.label()));
            }
            AgentEvent::EditApplied { call_id, diff } => {
                self.edit_diffs.insert(call_id, diff);
            }
            AgentEvent::CommandOutput { command, output } => {
                cx.emit(ChatViewEvent::CommandOutput { command, output })
            }
            AgentEvent::Error(error) => {
                self.run_failed = true;
                self.error = Some(error);
            }
            AgentEvent::Warning(warning) => self.error = Some(warning),
            AgentEvent::Finished => {
                let stopped = self.cancel.take().is_some_and(|c| c.is_cancelled());
                // Tras editar o regenerar: se queda la respuesta nueva o vuelve
                // lo anterior.
                let failed = std::mem::take(&mut self.run_failed);
                let added_untitled = std::mem::take(&mut self.rerun_added_untitled);
                let mut restored = false;
                if let Some(id) = self.running_conversation.clone() {
                    match cx.global::<Db>().settle_rewind(&id, failed) {
                        Ok(Rewind::Restored) => {
                            if added_untitled {
                                self.untitled.remove(&id);
                            }
                            restored = true;
                        }
                        Ok(_) => {}
                        Err(e) => {
                            self.error = Some(format!(
                                "No se pudo recuperar la conversación anterior: {e}"
                            ));
                        }
                    }
                }
                if let Some(job) = self.title_job.take()
                    && !stopped
                    && !restored
                    && self.error.is_none()
                {
                    self.untitled.remove(&job.0);
                    self.generate_title(job, cx);
                }
                self.running_conversation = None;
                self.activity = None;
                self.run_started = None;
                self._ticker = None;
                self.awaiting_call = None;
                self.pending_text.clear();
                self.pending_progress = None;
                self.pending_steps.clear();
                self.running_message = None;
                self.reload_conversations(cx);
                if showing_run {
                    self.reload_messages(cx);
                    if restored {
                        self.notice = Some(
                            "La respuesta nueva no llegó completa: la conversación vuelve a estar como antes"
                                .into(),
                        );
                        self.reopen_failed_edit(cx);
                    }
                }
                cx.emit(ChatViewEvent::Finished);
                // El turno pudo gastar cuota del plan de ChatGPT.
                if self.running_model.as_ref().map(|(p, _)| *p) == Some(ProviderKind::ChatGpt)
                    || self.selection.read(cx).provider == Some(ProviderKind::ChatGpt)
                {
                    AccountUsage::refresh_global(cx);
                }
            }
        }
        cx.notify();
    }

    // ------------------------------------------------------------- render

    /// Fila del menú de espacios de trabajo.
    fn workspace_row(
        &self,
        id: Option<String>,
        name: String,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let selected = id == self.chat_workspace;
        let key = id.clone().unwrap_or_else(|| "general".to_string());
        if id.is_some() && self.renaming_workspace == id {
            return self
                .workspace_input_row(&format!("rename-{key}"), "Guardar", cx)
                .into_any_element();
        }
        if let Some((pending, chats)) = &self.confirm_delete_workspace
            && id.as_deref() == Some(pending.as_str())
        {
            let delete_id = pending.clone();
            let detail = match chats {
                0 => "Está vacío".to_string(),
                1 => "Su chat pasará a General".to_string(),
                n => format!("Sus {n} chats pasarán a General"),
            };
            let small_button = |id: String, label: &'static str| {
                div()
                    .id(SharedString::from(id))
                    .flex_shrink_0()
                    .px(px(8.))
                    .h(px(22.))
                    .flex()
                    .items_center()
                    .rounded(px(theme::RADIUS_SM))
                    .cursor_pointer()
                    .text_size(px(12.))
                    .child(label)
            };
            return div()
                .flex_shrink_0()
                .flex()
                .flex_col()
                .gap(px(6.))
                .px(px(8.))
                .py(px(7.))
                .rounded(px(theme::RADIUS))
                .bg(theme::tint(theme::danger(), 0.10))
                .child(
                    div()
                        .text_size(px(13.))
                        .line_height(px(18.))
                        .text_color(theme::danger())
                        .child(format!("¿Borrar «{name}»?")),
                )
                .child(
                    div()
                        .text_size(px(11.5))
                        .line_height(px(16.))
                        .text_color(theme::muted())
                        .child(detail),
                )
                .child(
                    div()
                        .flex()
                        .justify_end()
                        .gap(px(4.))
                        .child(
                            small_button(format!("workspace-delete-no-{key}"), "Cancelar")
                                .text_color(theme::muted())
                                .hover(|s| s.bg(theme::raised()).text_color(theme::text()))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.confirm_delete_workspace = None;
                                    cx.notify();
                                })),
                        )
                        .child(
                            small_button(format!("workspace-delete-yes-{key}"), "Borrar")
                                .text_color(theme::on_accent())
                                .bg(theme::danger())
                                .hover(|s| s.opacity(0.88))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.delete_workspace(delete_id.clone(), cx)
                                })),
                        ),
                )
                .into_any_element();
        }

        let actions = id.clone().map(|workspace_id| {
            let rename_id = workspace_id.clone();
            div()
                .absolute()
                .right(px(4.))
                .top(px(3.))
                .flex()
                .gap(px(2.))
                .invisible()
                .group_hover("workspace-row", |s| s.visible())
                .child(
                    icon_button(
                        SharedString::from(format!("workspace-rename-{key}")),
                        icon::RENAME,
                        cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.start_renaming_workspace(rename_id.clone(), window, cx)
                        }),
                    )
                    .size(px(22.))
                    .tooltip(tooltip("Renombrar")),
                )
                .child(
                    icon_button(
                        SharedString::from(format!("workspace-delete-{key}")),
                        icon::TRASH,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.ask_delete_workspace(workspace_id.clone(), cx)
                        }),
                    )
                    .size(px(22.))
                    .hover(|s| s.bg(theme::tint(theme::danger(), 0.15)))
                    .tooltip(tooltip("Borrar espacio")),
                )
        });
        let has_actions = actions.is_some();
        div()
            .id(SharedString::from(format!("workspace-{key}")))
            .group("workspace-row")
            .relative()
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap(px(8.))
            .h(px(28.))
            .px(px(8.))
            .rounded(px(theme::RADIUS))
            .cursor_pointer()
            .text_size(px(13.))
            .text_color(if selected {
                theme::text()
            } else {
                theme::muted()
            })
            .hover(|s| s.bg(theme::surface()).text_color(theme::text()))
            .child(icon_glyph(
                if id.is_some() {
                    icon::FOLDER
                } else {
                    icon::CHAT
                },
                13.,
                theme::faint(),
            ))
            .child(div().flex_1().min_w_0().truncate().child(name))
            .when(selected, |d| {
                d.child(
                    div()
                        .when(has_actions, |d| {
                            d.group_hover("workspace-row", |s| s.invisible())
                        })
                        .child(icon_glyph(icon::CHECK, 12., theme::accent())),
                )
            })
            .children(actions)
            .on_click(cx.listener(move |this, _, _, cx| this.select_workspace(id.clone(), cx)))
            .into_any_element()
    }

    /// Campo para escribir el nombre de un espacio (al crearlo o renombrarlo).
    fn workspace_input_row(
        &self,
        key: &str,
        confirm: &'static str,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        div()
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap(px(4.))
            .py(px(1.))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .child(self.workspace_input.clone()),
            )
            .child(
                icon_button(
                    SharedString::from(format!("workspace-{key}-ok")),
                    icon::CHECK,
                    cx.listener(|this, _, _, cx| this.submit_workspace_name(cx)),
                )
                .tooltip(tooltip(confirm)),
            )
            .child(
                icon_button(
                    SharedString::from(format!("workspace-{key}-cancel")),
                    icon::CLOSE,
                    cx.listener(|this, _, _, cx| {
                        this.reset_workspace_edit();
                        cx.notify();
                    }),
                )
                .tooltip(tooltip("Cancelar")),
            )
    }

    /// Selector y menú de espacios de trabajo (sólo Modo Chat).
    fn render_workspaces(&self, cx: &mut Context<Self>) -> gpui::Div {
        let open = self.workspace_menu_open;
        let mut section = div().flex_shrink_0().flex().flex_col().child(
            div()
                .flex_shrink_0()
                .flex()
                .items_center()
                .gap(px(4.))
                .h(px(36.))
                .pl(px(4.))
                .pr(px(6.))
                .border_b_1()
                .border_color(theme::border())
                .child(
                    div()
                        .id("workspace-switcher")
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .h(px(28.))
                        .px(px(6.))
                        .rounded(px(theme::RADIUS))
                        .cursor_pointer()
                        .when(open, |d| d.bg(theme::raised()))
                        .hover(|s| s.bg(theme::raised()))
                        .child(icon_glyph(
                            if self.chat_workspace.is_some() {
                                icon::FOLDER
                            } else {
                                icon::CHAT
                            },
                            14.,
                            theme::muted(),
                        ))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(px(13.))
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .text_color(theme::text())
                                .child(self.workspace_name()),
                        )
                        .child(icon_glyph(icon::CHEVRON_DOWN, 11., theme::faint()))
                        .tooltip(tooltip("Espacios de trabajo"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.workspace_menu_open = !this.workspace_menu_open;
                            this.reset_workspace_edit();
                            cx.notify();
                        })),
                )
                .child(
                    icon_button(
                        "new-conversation",
                        icon::ADD,
                        cx.listener(|this, _, _, cx| this.new_conversation(cx)),
                    )
                    .tooltip(tooltip("Nueva conversación")),
                ),
        );
        if open {
            let mut menu = div()
                .flex_shrink_0()
                .flex()
                .flex_col()
                .p(px(4.))
                .gap(px(1.))
                .bg(theme::rail())
                .border_b_1()
                .border_color(theme::border())
                .child(self.workspace_row(None, GENERAL_WORKSPACE.to_string(), cx));
            for workspace in &self.chat_workspaces {
                menu = menu.child(self.workspace_row(
                    Some(workspace.id.clone()),
                    workspace.name.clone(),
                    cx,
                ));
            }
            menu = if self.creating_workspace {
                menu.child(self.workspace_input_row("create", "Crear", cx))
            } else {
                menu.child(
                    div()
                        .id("workspace-new")
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .h(px(28.))
                        .px(px(8.))
                        .rounded(px(theme::RADIUS))
                        .cursor_pointer()
                        .text_size(px(13.))
                        .text_color(theme::muted())
                        .hover(|s| s.bg(theme::surface()).text_color(theme::text()))
                        .child(icon_glyph(icon::ADD, 13., theme::faint()))
                        .child("Nuevo espacio")
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.start_creating_workspace(window, cx)
                        })),
                )
            };
            section = section.child(menu);
        }
        section
    }

    fn render_conversation_row(
        &self,
        conversation: &Conversation,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = conversation.id.clone();
        let selected = self.current.as_deref() == Some(id.as_str());
        let row = div()
            .id(SharedString::from(format!("conv-{id}")))
            .group("conversation-row")
            .relative()
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap_2()
            .h(px(28.))
            .px(px(8.))
            .rounded(px(theme::RADIUS))
            .text_size(px(13.));

        if self.confirm_delete.as_deref() == Some(id.as_str()) {
            let confirm_id = id.clone();
            return row
                .bg(theme::tint(theme::danger(), 0.10))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_color(theme::danger())
                        .child("¿Borrar este chat?"),
                )
                .child(
                    div()
                        .id(SharedString::from(format!("conv-delete-yes-{id}")))
                        .flex_shrink_0()
                        .px(px(6.))
                        .h(px(20.))
                        .flex()
                        .items_center()
                        .rounded(px(theme::RADIUS_SM))
                        .cursor_pointer()
                        .text_size(px(12.))
                        .text_color(theme::on_accent())
                        .bg(theme::danger())
                        .hover(|s| s.opacity(0.88))
                        .child("Borrar")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.delete_conversation(confirm_id.clone(), cx)
                        })),
                )
                .child(
                    icon_button(
                        SharedString::from(format!("conv-delete-no-{id}")),
                        icon::CLOSE,
                        cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.confirm_delete = None;
                            cx.notify();
                        }),
                    )
                    .size(px(20.))
                    .tooltip(tooltip("Cancelar")),
                )
                .into_any_element();
        }

        let targets = if self.mode == ConversationMode::Chat {
            self.move_targets()
        } else {
            Vec::new()
        };
        let menu_open = self.move_menu.as_deref() == Some(id.as_str());
        let delete_id = id.clone();
        let move_id = id.clone();
        let hover_action = |key: &str, glyph: &'static str, label: &'static str, danger: bool| {
            div()
                .id(SharedString::from(format!("conv-{key}-{id}")))
                .flex()
                .items_center()
                .justify_center()
                .size(px(22.))
                .rounded(px(theme::RADIUS))
                .cursor_pointer()
                .hover(move |s| {
                    s.bg(if danger {
                        theme::tint(theme::danger(), 0.15)
                    } else {
                        theme::raised()
                    })
                })
                .child(icon_glyph(glyph, 13., theme::muted()))
                .tooltip(tooltip(label))
        };
        let row = row
            .cursor_pointer()
            .text_color(if selected || menu_open {
                theme::text()
            } else {
                theme::muted()
            })
            .when(selected || menu_open, |d| d.bg(theme::raised()))
            .hover(|s| s.bg(theme::surface()).text_color(theme::text()))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(conversation.title.clone()),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .text_size(px(11.))
                    .text_color(theme::faint())
                    .group_hover("conversation-row", |s| s.invisible())
                    .child(short_date(&conversation.created_at)),
            )
            .child(
                // Acciones al pasar el ratón; el fondo tapa el final del título.
                div()
                    .absolute()
                    .right(px(3.))
                    .top(px(3.))
                    .flex()
                    .gap(px(2.))
                    .pl(px(4.))
                    .bg(theme::surface())
                    .invisible()
                    .group_hover("conversation-row", |s| s.visible())
                    .when(!targets.is_empty(), |d| {
                        d.child(hover_action("move", icon::MOVE, "Mover a…", false).on_click(
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.confirm_delete = None;
                                this.move_menu = if this.move_menu.as_deref()
                                    == Some(move_id.as_str())
                                {
                                    None
                                } else {
                                    Some(move_id.clone())
                                };
                                cx.notify();
                            }),
                        ))
                    })
                    .child(
                        hover_action("delete", icon::TRASH, "Borrar chat", true).on_click(
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.move_menu = None;
                                this.confirm_delete = Some(delete_id.clone());
                                cx.notify();
                            }),
                        ),
                    ),
            )
            .on_click({
                let id = id.clone();
                cx.listener(move |this, _, _, cx| {
                    this.confirm_delete = None;
                    this.move_menu = None;
                    this.open_conversation(id.clone(), cx)
                })
            });

        if !menu_open || targets.is_empty() {
            return row.into_any_element();
        }
        let items = targets.into_iter().enumerate().map(|(i, (target, name))| {
            let move_id = id.clone();
            div()
                .id(SharedString::from(format!("conv-move-{id}-{i}")))
                .flex()
                .items_center()
                .gap(px(8.))
                .h(px(26.))
                .px(px(6.))
                .rounded(px(theme::RADIUS_SM))
                .cursor_pointer()
                .text_size(px(13.))
                .text_color(theme::muted())
                .hover(|s| s.bg(theme::raised()).text_color(theme::text()))
                .child(icon_glyph(
                    if target.is_some() { icon::FOLDER } else { icon::CHAT },
                    13.,
                    theme::faint(),
                ))
                .child(div().flex_1().min_w_0().truncate().child(name))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.move_conversation(move_id.clone(), target.clone(), cx)
                }))
        });
        div()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .child(row)
            .child(
                div()
                    .mx(px(4.))
                    .mt(px(2.))
                    .mb(px(4.))
                    .p(px(4.))
                    .flex()
                    .flex_col()
                    .rounded(px(theme::RADIUS))
                    .border_1()
                    .border_color(theme::border())
                    .bg(theme::surface())
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .h(px(20.))
                            .px(px(6.))
                            .text_size(px(11.))
                            .text_color(theme::faint())
                            .child(div().flex_1().child("Mover a"))
                            .child(
                                icon_button(
                                    SharedString::from(format!("conv-move-close-{id}")),
                                    icon::CLOSE,
                                    cx.listener(|this, _, _, cx| {
                                        this.move_menu = None;
                                        cx.notify();
                                    }),
                                )
                                .size(px(18.)),
                            ),
                    )
                    .children(items),
            )
            .into_any_element()
    }

    fn render_search_bar(&self, window: &Window, cx: &mut Context<Self>) -> gpui::Div {
        let focused = self.search_input.focus_handle(cx).is_focused(window);
        let has_text = !self.search_query.is_empty();
        div().flex_shrink_0().flex().px(px(6.)).pt(px(6.)).pb(px(2.)).child(
            div()
                .id("chat-search")
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .gap(px(6.))
                .h(px(28.))
                .pl(px(8.))
                .pr(px(3.))
                .rounded(px(theme::RADIUS))
                .border_1()
                .border_color(if focused {
                    theme::accent()
                } else {
                    theme::border()
                })
                .bg(theme::rail())
                .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                    if event.keystroke.key == "escape" {
                        cx.stop_propagation();
                        this.clear_search(cx);
                    }
                }))
                .child(icon_glyph(
                    icon::SEARCH,
                    13.,
                    if focused || has_text {
                        theme::muted()
                    } else {
                        theme::faint()
                    },
                ))
                .child(
                    div()
                        .flex()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .text_size(px(13.))
                        .child(self.search_input.clone()),
                )
                .when(has_text, |d| {
                    d.child(
                        icon_button(
                            "chat-search-clear",
                            icon::CLOSE,
                            cx.listener(|this, _, _, cx| this.clear_search(cx)),
                        )
                        .size(px(20.))
                        .tooltip(tooltip("Borrar búsqueda (Esc)")),
                    )
                }),
        )
    }

    /// Texto de una línea con las palabras buscadas resaltadas.
    fn highlighted(text: &str, terms: &[String], strong: bool) -> StyledText {
        let style = HighlightStyle {
            color: Some(theme::text().into()),
            background_color: Some(theme::tint(theme::accent(), 0.28).into()),
            font_weight: strong.then_some(gpui::FontWeight::SEMIBOLD),
            ..Default::default()
        };
        let ranges = search::highlights(text, terms)
            .into_iter()
            .map(|r| (r, style))
            .collect::<Vec<_>>();
        StyledText::new(SharedString::from(text.to_string())).with_highlights(ranges)
    }

    fn render_search_hit(
        &self,
        index: usize,
        hit: &SearchHit,
        terms: &[String],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let conversation = &hit.conversation;
        let selected = self.current.as_deref() == Some(conversation.id.as_str());
        // En el Modo Chat, el espacio del resultado si no es el abierto.
        let place = (self.mode == ConversationMode::Chat
            && conversation.workspace_path != self.chat_workspace)
            .then(|| {
                conversation
                    .workspace_path
                    .as_ref()
                    .and_then(|id| self.chat_workspaces.iter().find(|w| &w.id == id))
                    .map(|w| w.name.clone())
                    .unwrap_or_else(|| GENERAL_WORKSPACE.to_string())
            });
        let open = hit.clone();
        div()
            .id(SharedString::from(format!("search-hit-{index}")))
            .flex_shrink_0()
            .flex()
            .flex_col()
            .gap(px(2.))
            .px(px(8.))
            .py(px(6.))
            .rounded(px(theme::RADIUS))
            .cursor_pointer()
            .when(selected, |d| d.bg(theme::raised()))
            .hover(|s| s.bg(theme::surface()))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(13.))
                            .text_color(if selected {
                                theme::text()
                            } else {
                                theme::muted()
                            })
                            .child(Self::highlighted(&conversation.title, terms, true)),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(11.))
                            .text_color(theme::faint())
                            .child(short_date(&conversation.created_at)),
                    ),
            )
            .when(!hit.snippet.is_empty(), |d| {
                d.child(
                    div()
                        .text_size(px(12.))
                        .line_height(px(16.))
                        .text_color(theme::faint())
                        .line_clamp(2)
                        .child(Self::highlighted(&hit.snippet, terms, false)),
                )
            })
            .children(place.map(|name| {
                div()
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .text_size(px(11.))
                    .text_color(theme::faint())
                    .child(icon_glyph(icon::FOLDER, 11., theme::faint()))
                    .child(div().min_w_0().truncate().child(name))
            }))
            .on_click(cx.listener(move |this, _, _, cx| this.open_search_hit(open.clone(), cx)))
            .into_any_element()
    }

    fn render_search_results(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let terms = search::terms(&self.search_query);
        if self.search_hits.is_empty() {
            let text = if self.search_pending {
                "Buscando…".to_string()
            } else {
                format!("Sin resultados para «{}»", self.search_query.trim())
            };
            return vec![
                div()
                    .px(px(8.))
                    .py(px(10.))
                    .text_size(px(12.))
                    .text_color(theme::faint())
                    .child(text)
                    .into_any_element(),
            ];
        }
        let count = self.search_hits.len();
        let mut rows = vec![
            div()
                .px(px(8.))
                .pt(px(4.))
                .pb(px(4.))
                .text_size(px(11.))
                .text_color(theme::faint())
                .child(match count {
                    1 => "1 chat".to_string(),
                    n if n >= search::MAX_RESULTS => format!("{n}+ chats"),
                    n => format!("{n} chats"),
                })
                .into_any_element(),
        ];
        rows.extend(
            self.search_hits
                .iter()
                .enumerate()
                .map(|(i, hit)| self.render_search_hit(i, hit, &terms, cx)),
        );
        rows
    }

    fn render_conversation_list(&self, window: &Window, cx: &mut Context<Self>) -> gpui::Div {
        let header = if self.mode == ConversationMode::Chat {
            self.render_workspaces(cx)
        } else {
            panel_header()
                .child(icon_glyph(icon::CHAT, 14., theme::faint()))
                .child(div().flex_1())
                .child(
                    icon_button(
                        "new-conversation",
                        icon::ADD,
                        cx.listener(|this, _, _, cx| this.new_conversation(cx)),
                    )
                    .tooltip(tooltip("Nueva conversación")),
                )
        };
        let searching = self.searching();
        let rows: Vec<AnyElement> = if searching {
            self.render_search_results(cx)
        } else {
            self.conversations
                .iter()
                .map(|c| self.render_conversation_row(c, cx))
                .collect()
        };
        let show_search = searching
            || !self.conversations.is_empty()
            || (self.mode == ConversationMode::Chat && !self.chat_workspaces.is_empty());
        let resizing = self.resize_drag.is_some();
        div()
            .relative()
            .w(px(self.sidebar_width))
            .h_full()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .bg(theme::panel())
            .border_r_1()
            .border_color(theme::border())
            .child(header)
            .when(show_search, |d| d.child(self.render_search_bar(window, cx)))
            .child(
                div()
                    .id("conversation-list")
                    .flex_1()
                    .overflow_y_scroll()
                    .p(px(4.))
                    .flex()
                    .flex_col()
                    .when(rows.is_empty(), |d| {
                        d.child(
                            div()
                                .px(px(8.))
                                .py(px(10.))
                                .text_size(px(12.))
                                .text_color(theme::faint())
                                .child("Sin conversaciones"),
                        )
                    })
                    .children(rows),
            )
            .child(
                div()
                    .id("sidebar-resize")
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .right(px(-1.))
                    .w(px(5.))
                    .cursor_col_resize()
                    .when(resizing, |d| d.bg(theme::tint(theme::accent(), 0.5)))
                    .hover(|s| s.bg(theme::tint(theme::accent(), 0.35)))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, event: &MouseDownEvent, _, cx| {
                            this.start_resize(event, cx)
                        }),
                    ),
            )
    }

    fn render_attachment(&self, attachment: &Attachment) -> AnyElement {
        let name = attachments::display_name(&attachment.file_path);
        match attachment.kind {
            AttachmentKind::Image => img(PathBuf::from(&attachment.file_path))
                .h(px(120.))
                .rounded(px(theme::RADIUS))
                .object_fit(ObjectFit::Contain)
                .into_any_element(),
            AttachmentKind::Document => div()
                .flex()
                .items_center()
                .gap(px(6.))
                .px(px(8.))
                .h(px(24.))
                .rounded(px(theme::RADIUS))
                .border_1()
                .border_color(theme::border())
                .bg(theme::panel())
                .text_size(px(12.))
                .text_color(theme::muted())
                .child(icon_glyph(icon::DOCUMENT, 13., theme::faint()))
                .child(name)
                .into_any_element(),
        }
    }

    fn render_artifact(&self, artifact: &Artifact, cx: &mut Context<Self>) -> AnyElement {
        let card = div()
            .rounded(px(theme::RADIUS_LG))
            .border_1()
            .border_color(theme::border())
            .bg(theme::panel())
            .flex()
            .flex_col();
        let footer = |content: gpui::Div| {
            content
                .flex()
                .items_center()
                .gap_2()
                .h(px(32.))
                .px(px(10.))
                .border_t_1()
                .border_color(theme::border())
                .text_size(px(12.))
                .text_color(theme::muted())
        };
        match artifact.kind {
            ArtifactKind::Image => {
                let path = artifact.file_path.clone().unwrap_or_default();
                card.child(
                    div().p(px(10.)).child(
                        img(PathBuf::from(&path))
                            .w(px(460.))
                            .rounded(px(theme::RADIUS))
                            .object_fit(ObjectFit::Contain),
                    ),
                )
                .child(
                    footer(div())
                        .child(icon_glyph(icon::IMAGE, 13., theme::faint()))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .child(artifact.title.clone()),
                        ),
                )
                .into_any_element()
            }
            ArtifactKind::Chart => {
                let Some(spec) = self.charts.get(&artifact.id) else {
                    return card
                        .p(px(10.))
                        .text_color(theme::danger())
                        .child("Gráfico ilegible")
                        .into_any_element();
                };
                let title = artifact.title.clone();
                let payload = artifact.payload_json.clone().unwrap_or_default();
                card.child(div().p(px(12.)).child(render_chart(spec)))
                    .child(
                        footer(div())
                            .child(icon_glyph(icon::CHART, 13., theme::faint()))
                            .child(div().flex_1())
                            .child(
                                icon_button(
                                    SharedString::from(format!("export-{}", artifact.id)),
                                    icon::EXPORT,
                                    cx.listener(move |this, _, _, cx| {
                                        let dir = cx.global::<AppPaths>().artifacts.clone();
                                        match export_chart(&dir, &title, &payload) {
                                            Ok(path) => {
                                                this.notice = Some(format!("Exportado en {path}"))
                                            }
                                            Err(e) => this.error = Some(e),
                                        }
                                        cx.notify();
                                    }),
                                )
                                .tooltip(tooltip("Exportar a artefactos")),
                            ),
                    )
                    .into_any_element()
            }
            ArtifactKind::File => card
                .p(px(10.))
                .gap_1()
                .child(div().child(artifact.title.clone()))
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(theme::faint())
                        .child(artifact.file_path.clone().unwrap_or_default()),
                )
                .into_any_element(),
        }
    }

    /// Respuesta del asistente: marca del proveedor, modelo y franja de color.
    fn assistant_frame(
        provider: Option<ProviderKind>,
        model: Option<String>,
        body: Vec<AnyElement>,
    ) -> AnyElement {
        let color = theme::provider_or_accent(provider);
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .text_size(px(11.))
                    .text_color(theme::faint())
                    .child(div().size(px(6.)).rounded(px(1.5)).bg(color))
                    .children(model),
            )
            .child(div().flex().flex_col().gap(px(14.)).children(body))
            .into_any_element()
    }

    /// Indicador de contexto del compositor (Modo Código): anillo con el
    /// porcentaje y, al pulsarlo, el reparto de la ventana.
    fn render_context_gauge(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let usage = self.context_usage?;
        let ratio = usage.ratio();
        let color = context_color(ratio);
        let percent = (ratio * 100.).round() as u32;
        let label = if self.compacting {
            "Compactando…".to_string()
        } else {
            format!("{percent}%")
        };
        let popup = self.context_open.then(|| self.render_context_popup(usage, cx));
        Some(
            div()
                .flex()
                .items_center()
                .gap(px(2.))
                .child(div().w(px(1.)).h(px(14.)).mx(px(2.)).bg(theme::border()))
                .child(
                    div()
                        .relative()
                        .flex_shrink_0()
                        .child(
                            div()
                                .id("context-gauge")
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .h(px(28.))
                                .px(px(8.))
                                .rounded(px(theme::RADIUS))
                                .cursor_pointer()
                                .text_size(px(12.))
                                .text_color(if ratio > 0.5 { color } else { theme::muted() })
                                .when(self.context_open, |d| d.bg(theme::raised()))
                                .hover(|s| s.bg(theme::raised()))
                                .tooltip(tooltip(format!(
                                    "Contexto: ≈ {} de {} tokens",
                                    fmt_tokens(usage.used()),
                                    fmt_tokens(usage.window)
                                )))
                                .child(progress_ring(ratio, color))
                                .child(label)
                                .on_click(cx.listener(|this, _, _, cx| this.toggle_context(cx))),
                        )
                        .children(popup.map(|popup| popup_layer(popup, true))),
                )
                .into_any_element(),
        )
    }

    fn render_context_popup(&self, usage: ContextUsage, cx: &mut Context<Self>) -> gpui::Div {
        let ratio = usage.ratio();
        let color = context_color(ratio);
        let window = usage.window.max(1) as f32;
        let free = usage.window.saturating_sub(usage.used());
        let summary_color = theme::provider(ProviderKind::Anthropic);
        let segment = |tokens: usize, color: Rgba| {
            div()
                .h_full()
                .w(relative((tokens as f32 / window).min(1.)))
                .bg(color)
        };
        let legend = |label: &str, tokens: usize, color: Rgba| {
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .text_size(px(12.))
                .child(div().size(px(7.)).rounded(px(2.)).bg(color))
                .child(
                    div()
                        .flex_1()
                        .text_color(theme::muted())
                        .child(label.to_string()),
                )
                .child(
                    div()
                        .font_family(theme::MONO)
                        .text_size(px(11.))
                        .text_color(theme::text())
                        .child(fmt_tokens(tokens)),
                )
        };
        let can_compact = self.current.is_some() && !self.is_running() && !self.compacting;
        div()
            .occlude()
            .w(px(270.))
            .p(px(12.))
            .flex()
            .flex_col()
            .gap(px(10.))
            .bg(theme::panel())
            .border_1()
            .border_color(theme::border_strong())
            .rounded(px(theme::RADIUS_LG))
            .shadow_md()
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                this.context_open = false;
                this.context_closed_at = Some(Instant::now());
                cx.notify();
            }))
            .child(
                div()
                    .flex()
                    .items_baseline()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex_1()
                            .text_size(px(13.))
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(theme::text())
                            .child("Contexto"),
                    )
                    .child(
                        div()
                            .text_size(px(13.))
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(color)
                            .child(format!("{}%", (ratio * 100.).round() as u32)),
                    ),
            )
            .child(
                div()
                    .text_size(px(11.))
                    .text_color(theme::faint())
                    .child(format!(
                        "≈ {} de {} tokens",
                        fmt_tokens(usage.used()),
                        fmt_tokens(usage.window)
                    )),
            )
            .child(
                // Barra apilada con una marca en el umbral de compactado.
                div()
                    .relative()
                    .h(px(6.))
                    .rounded(px(3.))
                    .bg(theme::raised())
                    .overflow_hidden()
                    .flex()
                    .child(segment(usage.system, theme::muted()))
                    .child(segment(usage.summary, summary_color))
                    .child(segment(usage.messages, color))
                    .child(
                        div()
                            .absolute()
                            .top_0()
                            .bottom_0()
                            .left(relative(context::COMPACT_AT))
                            .w(px(1.))
                            .bg(theme::text()),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(5.))
                    .child(legend("Instrucciones y herramientas", usage.system, theme::muted()))
                    .when(usage.summary > 0, |d| {
                        d.child(legend("Resumen", usage.summary, summary_color))
                    })
                    .child(legend("Mensajes", usage.messages, color))
                    .child(legend("Libre", free, theme::raised())),
            )
            .child(
                div()
                    .text_size(px(11.))
                    .line_height(px(15.))
                    .text_color(theme::faint())
                    .child(if usage.summarized > 0 {
                        format!(
                            "{} mensajes resumidos. Se compacta automáticamente al {} %.",
                            usage.summarized,
                            (context::COMPACT_AT * 100.) as u32
                        )
                    } else {
                        format!(
                            "Se compacta automáticamente al {} %.",
                            (context::COMPACT_AT * 100.) as u32
                        )
                    }),
            )
            .child(
                div()
                    .id("compact-now")
                    .flex()
                    .items_center()
                    .justify_center()
                    .h(px(26.))
                    .rounded(px(theme::RADIUS))
                    .border_1()
                    .border_color(theme::border_strong())
                    .text_size(px(12.))
                    .text_color(if can_compact {
                        theme::text()
                    } else {
                        theme::faint()
                    })
                    .when(can_compact, |d| {
                        d.cursor_pointer()
                            .hover(|s| s.bg(theme::raised()))
                            .on_click(cx.listener(|this, _, _, cx| this.compact_now(cx)))
                    })
                    .child("Compactar ahora"),
            )
    }

    /// Separador donde empieza la parte que se envía tal cual; despliega el resumen.
    fn render_summary_divider(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(summary) = &self.summary else {
            return div().into_any_element();
        };
        let expanded = self.summary_expanded;
        let line = || div().flex_1().h(px(1.)).bg(theme::border());
        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(
                div()
                    .id("summary-divider")
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .cursor_pointer()
                    .text_size(px(11.))
                    .text_color(theme::faint())
                    .hover(|s| s.text_color(theme::muted()))
                    .child(line())
                    .child(format!(
                        "Contexto compactado · {} mensajes resumidos",
                        summary.summarized
                    ))
                    .child(icon_glyph(icon::CHEVRON_DOWN, 9., theme::faint()))
                    .child(line())
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.summary_expanded = !this.summary_expanded;
                        cx.notify();
                    })),
            )
            .when(expanded, |d| {
                d.child(
                    div()
                        .p(px(12.))
                        .rounded(px(theme::RADIUS))
                        .border_1()
                        .border_color(theme::border())
                        .bg(theme::surface())
                        .text_size(px(13.))
                        .child(render_markdown(&summary.summary, "summary".to_string(), cx)),
                )
            })
            .into_any_element()
    }

    /// Re-dibuja cada segundo mientras el agente trabaja (tiempo transcurrido).
    fn start_ticker(&mut self, cx: &mut Context<Self>) {
        self._ticker = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let running = this
                    .update(cx, |this, cx| {
                        cx.notify();
                        this.run_started.is_some()
                    })
                    .unwrap_or(false);
                if !running {
                    break;
                }
            }
        }));
    }

    /// Qué está haciendo el agente: icono animado, acción y tiempo.
    fn render_activity(&self) -> AnyElement {
        let waiting = self
            .activity
            .as_deref()
            .is_some_and(|a| a.starts_with("Esperando"));
        let text = self.activity.clone().unwrap_or_else(|| "Trabajando…".into());
        let elapsed = self.run_started.map(|t| fmt_elapsed(t.elapsed().as_secs()));
        let steps = self.running_steps();
        let color = if waiting {
            theme::provider(ProviderKind::Anthropic)
        } else {
            theme::accent()
        };
        div()
            .flex()
            .items_center()
            .gap(px(8.))
            .text_size(px(13.))
            .line_height(px(20.))
            .child(spinner("activity-spin", 13., color))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_color(theme::muted())
                    .child(shimmer("activity-text", text)),
            )
            .children(elapsed.map(|elapsed| {
                let detail = if steps > 0 {
                    format!("{elapsed} · {steps} {}", if steps == 1 { "paso" } else { "pasos" })
                } else {
                    elapsed
                };
                div()
                    .flex_shrink_0()
                    .text_size(px(11.))
                    .font_family(theme::MONO)
                    .text_color(theme::faint())
                    .child(detail)
            }))
            .into_any_element()
    }

    /// Herramientas usadas en la respuesta en curso (desde el último mensaje del usuario).
    fn running_steps(&self) -> usize {
        self.messages
            .iter()
            .rev()
            .take_while(|m| m.role != Role::User)
            .map(|m| m.body.tool_calls.len())
            .sum()
    }

    /// Lista de tareas del agente, encima del compositor.
    fn render_plan(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.plan.is_empty() {
            return None;
        }
        let total = self.plan.len();
        let done = self
            .plan
            .iter()
            .filter(|i| i.status == PlanStatus::Completed)
            .count();
        let current = self
            .plan
            .iter()
            .find(|i| i.status == PlanStatus::InProgress)
            .map(|i| i.content.clone());
        let open = self.plan_open;
        let live = self.current.is_some() && self.current == self.running_conversation;
        let rows = self.plan.iter().enumerate().map(|(i, item)| {
            let marker = match item.status {
                PlanStatus::Completed => icon_glyph(icon::CHECK, 12., theme::success()).into_any_element(),
                PlanStatus::InProgress if live => {
                    spinner(SharedString::from(format!("plan-spin-{i}")), 12., theme::accent())
                        .into_any_element()
                }
                PlanStatus::InProgress => div()
                    .size(px(8.))
                    .rounded_full()
                    .bg(theme::accent())
                    .into_any_element(),
                PlanStatus::Pending => div()
                    .size(px(9.))
                    .rounded_full()
                    .border_1()
                    .border_color(theme::border_strong())
                    .into_any_element(),
            };
            div()
                .flex()
                .items_start()
                .gap(px(8.))
                .text_size(px(12.))
                .line_height(px(18.))
                .child(
                    div()
                        .flex_shrink_0()
                        .size(px(18.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(marker),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .map(|d| match item.status {
                            PlanStatus::Completed => d.text_color(theme::faint()).line_through(),
                            PlanStatus::InProgress => d
                                .text_color(theme::text())
                                .font_weight(gpui::FontWeight::MEDIUM),
                            PlanStatus::Pending => d.text_color(theme::muted()),
                        })
                        .child(item.content.clone()),
                )
        });
        let card = div()
            .w_full()
            .max_w(px(740.))
            .flex()
            .flex_col()
            .rounded(px(10.))
            .border_1()
            .border_color(theme::border())
            .bg(theme::panel())
            .overflow_hidden()
            .child(
                div()
                    .id("plan-header")
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .h(px(32.))
                    .px(px(12.))
                    .cursor_pointer()
                    .hover(|s| s.bg(theme::surface()))
                    .child(icon_glyph(icon::LIST, 13., theme::faint()))
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(12.))
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(theme::text())
                            .child("Tareas"),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .w(px(48.))
                            .h(px(4.))
                            .rounded(px(2.))
                            .bg(theme::raised())
                            .overflow_hidden()
                            .child(
                                div()
                                    .h_full()
                                    .w(relative(done as f32 / total as f32))
                                    .bg(theme::success()),
                            ),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .font_family(theme::MONO)
                            .text_size(px(11.))
                            .text_color(theme::faint())
                            .child(format!("{done}/{total}")),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(12.))
                            .text_color(theme::muted())
                            .when(!open, |d| d.children(current)),
                    )
                    .child(icon_glyph(icon::CHEVRON_DOWN, 9., theme::faint()))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.plan_open = !this.plan_open;
                        cx.notify();
                    })),
            )
            .when(open, |d| {
                d.child(
                    div()
                        .id("plan-list")
                        .max_h(px(168.))
                        .overflow_y_scroll()
                        .px(px(12.))
                        .pt(px(2.))
                        .pb(px(10.))
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .children(rows),
                )
            });
        Some(
            div()
                .flex_shrink_0()
                .flex()
                .justify_center()
                .px(px(20.))
                .pt(px(6.))
                .child(enter(card, "plan-card", 6.))
                .into_any_element(),
        )
    }

    /// Línea de estado mientras el modelo trabaja (preámbulos de Codex).
    fn render_progress(text: &str) -> AnyElement {
        let line = text.trim().lines().last().unwrap_or("").trim().to_string();
        div()
            .flex()
            .items_center()
            .gap(px(8.))
            .text_size(px(13.))
            .line_height(px(20.))
            .text_color(theme::faint())
            .child(icon_glyph(icon::SPARKLE, 13., theme::faint()))
            .child(div().flex_1().min_w_0().truncate().child(line))
            .into_any_element()
    }

    /// Registro de pasos del agente (Codex), en orden. En directo se muestra
    /// abierto; en un mensaje terminado, plegado tras una línea de resumen.
    fn render_steps(
        &self,
        key: &str,
        steps: &[WorkStep],
        elapsed_ms: Option<u64>,
        live: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let open = live || self.expanded_steps.contains(key);
        let count = steps.len();
        let failed = steps
            .iter()
            .filter(|s| s.status == StepStatus::Failed)
            .count();
        let mut summary = format!("{count} {}", if count == 1 { "paso" } else { "pasos" });
        match (elapsed_ms, live) {
            (_, true) => {}
            (Some(ms), false) => summary.push_str(&format!(" · {}", fmt_ms(ms))),
            (None, false) => summary.push_str(" · interrumpido"),
        }
        if failed > 0 && !live {
            summary.push_str(&format!(
                " · {failed} {}",
                if failed == 1 { "fallido" } else { "fallidos" }
            ));
        }
        let header_key = key.to_string();
        let header = div()
            .id(SharedString::from(format!("steps-head-{key}")))
            .flex()
            .items_center()
            .gap(px(6.))
            .h(px(22.))
            .text_size(px(12.))
            .text_color(theme::faint())
            .when(!live, |d| {
                d.cursor_pointer()
                    .hover(|s| s.text_color(theme::muted()))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if !this.expanded_steps.remove(&header_key) {
                            this.expanded_steps.insert(header_key.clone());
                        }
                        cx.notify();
                    }))
            })
            .child(icon_glyph(icon::LIST, 12., theme::faint()))
            .child(summary)
            .when(!live, |d| {
                d.child(
                    icon_glyph(icon::CHEVRON_DOWN, 9., theme::faint()).with_transformation(
                        Transformation::rotate(percentage(if open { 0. } else { 0.75 })),
                    ),
                )
            });
        if !open {
            return header.into_any_element();
        }
        let rows = steps.iter().enumerate().map(|(i, step)| {
            let detail_key = format!("{key}:{i}");
            let detail_open = self.open_step_details.contains(&detail_key);
            let running = step.status == StepStatus::Running;
            let marker = if running && live {
                spinner(
                    SharedString::from(format!("step-spin-{key}-{i}")),
                    12.,
                    theme::accent(),
                )
                .into_any_element()
            } else if step.status == StepStatus::Failed || running {
                icon_glyph(icon::WARNING, 12., theme::danger()).into_any_element()
            } else {
                icon_glyph(step_icon(step.kind), 12., theme::faint()).into_any_element()
            };
            let muted_kind = matches!(step.kind, StepKind::Think | StepKind::Note);
            let duration = match step.duration_ms {
                Some(ms) => Some(fmt_ms(ms)),
                None if running && !live => Some("sin terminar".to_string()),
                None => None,
            };
            let has_detail = step.detail.is_some();
            let toggle_key = detail_key.clone();
            let row = div()
                .id(SharedString::from(format!("step-{key}-{i}")))
                .flex()
                .items_center()
                .gap(px(8.))
                .min_h(px(24.))
                .px(px(6.))
                .rounded(px(theme::RADIUS))
                .text_size(px(12.5))
                .line_height(px(18.))
                .when(has_detail, |d| {
                    d.cursor_pointer()
                        .hover(|s| s.bg(theme::surface()))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if !this.open_step_details.remove(&toggle_key) {
                                this.open_step_details.insert(toggle_key.clone());
                            }
                            cx.notify();
                        }))
                })
                .child(
                    div()
                        .flex_shrink_0()
                        .w(px(18.))
                        .text_size(px(10.5))
                        .font_family(theme::MONO)
                        .text_color(theme::faint())
                        .child(format!("{}", i + 1)),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .size(px(14.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(marker),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_color(if muted_kind {
                            theme::faint()
                        } else if running && live {
                            theme::text()
                        } else {
                            theme::muted()
                        })
                        .when(step.kind == StepKind::Think, |d| d.italic())
                        .child(step.title.clone()),
                )
                .children(duration.map(|duration| {
                    div()
                        .flex_shrink_0()
                        .text_size(px(10.5))
                        .font_family(theme::MONO)
                        .text_color(theme::faint())
                        .child(duration)
                }))
                .when(has_detail, |d| {
                    d.child(
                        icon_glyph(icon::CHEVRON_DOWN, 8., theme::faint()).with_transformation(
                            // -0,25 vuelta = 0,75 (percentage exige 0..1 en debug).
                            Transformation::rotate(percentage(if detail_open {
                                0.
                            } else {
                                0.75
                            })),
                        ),
                    )
                });
            let detail = step.detail.clone().filter(|_| detail_open).map(|detail| {
                div()
                    .id(SharedString::from(format!("step-detail-{key}-{i}")))
                    .ml(px(46.))
                    .mr(px(6.))
                    .mb(px(4.))
                    .max_h(px(240.))
                    .overflow_y_scroll()
                    .px(px(10.))
                    .py(px(8.))
                    .rounded(px(theme::RADIUS))
                    .bg(theme::rail())
                    .border_1()
                    .border_color(theme::border())
                    .text_size(px(11.5))
                    .line_height(px(17.))
                    .when(!muted_kind, |d| d.font_family(theme::MONO))
                    .text_color(theme::muted())
                    .child(selectable(
                        SharedString::from(format!("step-text-{key}-{i}")),
                        &new_group(),
                        detail,
                        Vec::new(),
                        cx,
                        |text| text.into_any_element(),
                    ))
            });
            div().flex().flex_col().child(row).children(detail)
        });
        div()
            .flex()
            .flex_col()
            .gap(px(2.))
            .child(header)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .pl(px(2.))
                    .border_l_1()
                    .border_color(theme::border())
                    .children(rows),
            )
            .into_any_element()
    }

    /// Botón pequeño de la barra de acciones de un mensaje.
    fn action_button(
        &self,
        id: String,
        glyph: &'static str,
        tip: &'static str,
        on_click: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .id(SharedString::from(id))
            .flex()
            .items_center()
            .justify_center()
            .size(px(24.))
            .rounded(px(theme::RADIUS_SM))
            .cursor_pointer()
            .hover(|s| s.bg(theme::raised()))
            .child(icon_glyph(glyph, 13., theme::faint()))
            .tooltip(tooltip(tip))
            .on_click(cx.listener(move |this, _, window, cx| on_click(this, window, cx)))
            .into_any_element()
    }

    /// Botón de copiar que muestra un ✓ un momento tras pulsarlo.
    fn copy_button(&self, key: String, text: String, cx: &mut Context<Self>) -> AnyElement {
        let copied = self.copied.as_deref() == Some(key.as_str());
        let glyph = if copied { icon::CHECK } else { icon::RESTORE };
        let tip = if copied { "Copiado" } else { "Copiar" };
        let id = format!("btn-{key}");
        self.action_button(
            id,
            glyph,
            tip,
            move |this, _, cx| this.copy_text(key.clone(), text.clone(), cx),
            cx,
        )
    }

    /// Fila de acciones bajo un mensaje: siempre visible en el último turno y,
    /// en los demás, al pasar el ratón.
    fn action_row(group: &SharedString, always: bool, buttons: Vec<AnyElement>) -> gpui::Div {
        let group = group.clone();
        div()
            .flex()
            .items_center()
            .gap(px(2.))
            .h(px(24.))
            .when(!always, move |d| {
                d.opacity(0.).group_hover(group, |s| s.opacity(1.))
            })
            .children(buttons)
    }

    /// Editor en línea de un mensaje del usuario.
    fn render_edit_box(&self, cx: &mut Context<Self>) -> AnyElement {
        let ready = !self.edit_input.read(cx).text().trim().is_empty();
        let color = theme::provider_or_accent(self.selection.read(cx).provider);
        div()
            .w(relative(0.78))
            .flex()
            .flex_col()
            .gap(px(8.))
            .px(px(14.))
            .pt(px(10.))
            .pb(px(8.))
            .rounded(px(14.))
            .border_1()
            .border_color(theme::border_strong())
            .bg(theme::panel())
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" {
                    this.cancel_edit(cx);
                }
            }))
            .child(
                div()
                    .flex()
                    .text_size(px(15.))
                    .line_height(px(24.))
                    .child(self.edit_input.clone()),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(11.5))
                            .text_color(theme::faint())
                            .child("Lo que viene después se sustituye por una respuesta nueva"),
                    )
                    .child(
                        div()
                            .id("edit-cancel")
                            .px(px(10.))
                            .h(px(26.))
                            .flex()
                            .items_center()
                            .rounded(px(theme::RADIUS))
                            .text_size(px(12.5))
                            .text_color(theme::muted())
                            .cursor_pointer()
                            .hover(|s| s.bg(theme::raised()))
                            .child("Cancelar")
                            .on_click(cx.listener(|this, _, _, cx| this.cancel_edit(cx))),
                    )
                    .child(
                        div()
                            .id("edit-send")
                            .px(px(10.))
                            .h(px(26.))
                            .flex()
                            .items_center()
                            .rounded(px(theme::RADIUS))
                            .text_size(px(12.5))
                            .bg(if ready { color } else { theme::raised() })
                            .text_color(if ready { theme::on_accent() } else { theme::faint() })
                            .when(ready, |d| d.cursor_pointer().hover(|s| s.opacity(0.88)))
                            .child("Enviar")
                            .on_click(cx.listener(|this, _, _, cx| this.submit_edit(cx))),
                    ),
            )
            .into_any_element()
    }

    fn render_message(
        &self,
        message: &Message,
        tool_results: &HashMap<&str, &str>,
        turn_end: Option<&TurnEnd>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let provider = message.provider.as_deref().and_then(ProviderKind::parse);
        let group = SharedString::from(format!("msg-group-{}", message.id));
        // Editar y regenerar sólo en el Modo Chat: en Código no deshacen los
        // cambios ya hechos en los archivos.
        let can_rerun = self.mode == ConversationMode::Chat && !self.is_running();
        match message.role {
            Role::User if self.editing.as_deref() == Some(message.id.as_str()) => div()
                .w_full()
                .flex()
                .flex_col()
                .items_end()
                .child(self.render_edit_box(cx))
                .into_any_element(),
            Role::User => {
                let attachments = self
                    .attachments
                    .get(&message.id)
                    .cloned()
                    .unwrap_or_default();
                let mut buttons = Vec::new();
                if !message.body.text.is_empty() {
                    buttons.push(self.copy_button(
                        format!("user-{}", message.id),
                        message.body.text.clone(),
                        cx,
                    ));
                }
                if can_rerun {
                    let id = message.id.clone();
                    buttons.push(self.action_button(
                        format!("edit-{}", message.id),
                        icon::RENAME,
                        "Editar",
                        move |this, window, cx| this.start_edit(id.clone(), window, cx),
                        cx,
                    ));
                }
                div()
                    .group(group.clone())
                    .w_full()
                    .flex()
                    .flex_col()
                    .items_end()
                    .gap(px(6.))
                    .when(!message.body.text.is_empty(), |d| {
                        d.child(
                            div()
                                .max_w(relative(0.78))
                                .px(px(14.))
                                .py(px(9.))
                                .rounded(px(14.))
                                .bg(theme::raised())
                                .text_size(px(15.))
                                .line_height(px(24.))
                                .child(selectable(
                                    SharedString::from(format!("user-{}", message.id)),
                                    &new_group(),
                                    message.body.text.clone(),
                                    Vec::new(),
                                    cx,
                                    |text| text.into_any_element(),
                                )),
                        )
                    })
                    .when(!attachments.is_empty(), |d| {
                        d.child(
                            div()
                                .max_w(relative(0.78))
                                .flex()
                                .flex_wrap()
                                .justify_end()
                                .gap_2()
                                .children(attachments.iter().map(|a| self.render_attachment(a))),
                        )
                    })
                    .when(!buttons.is_empty(), |d| {
                        d.child(Self::action_row(&group, false, buttons).mb(px(-18.)))
                    })
                    .into_any_element()
            }
            Role::Assistant => {
                let artifacts = self.artifacts.get(&message.id).cloned().unwrap_or_default();
                let mut body: Vec<AnyElement> = Vec::new();
                if !message.body.steps.is_empty() {
                    body.push(self.render_steps(
                        &message.id,
                        &message.body.steps,
                        message.body.elapsed_ms,
                        false,
                        cx,
                    ));
                }
                if !message.body.text.is_empty() {
                    body.push(render_markdown(
                        &message.body.text,
                        format!("msg-{}", message.id),
                        cx,
                    ));
                }
                let live = self.current.is_some() && self.current == self.running_conversation;
                for call in &message.body.tool_calls {
                    let result = tool_results.get(call.id.as_str()).copied();
                    let status = match result {
                        Some(text) => classify_result(&call.name, text),
                        None if live && self.awaiting_call.as_deref() == Some(&call.id) => {
                            ToolStatus::Awaiting
                        }
                        None if live => ToolStatus::Running,
                        None => ToolStatus::Interrupted,
                    };
                    let call_id = call.id.clone();
                    body.push(render_tool_card(
                        ToolCard {
                            call,
                            status,
                            result,
                            diff: self.edit_diffs.get(&call.id).map(Vec::as_slice),
                            expanded: self.expanded_tools.contains(&call.id),
                        },
                        cx.listener(move |this, _, _, cx| {
                            if !this.expanded_tools.remove(&call_id) {
                                this.expanded_tools.insert(call_id.clone());
                            }
                            cx.notify();
                        }),
                    ));
                }
                for artifact in &artifacts {
                    body.push(self.render_artifact(artifact, cx));
                }
                if let Some(end) = turn_end {
                    let mut buttons = Vec::new();
                    if !end.text.is_empty() {
                        buttons.push(self.copy_button(
                            format!("reply-{}", message.id),
                            end.text.clone(),
                            cx,
                        ));
                    }
                    if can_rerun {
                        let id = message.id.clone();
                        buttons.push(self.action_button(
                            format!("regen-{}", message.id),
                            icon::REFRESH,
                            "Regenerar con el modelo elegido",
                            move |this, _, cx| this.regenerate(&id, cx),
                            cx,
                        ));
                    }
                    // Una respuesta a medias se señala siempre, no sólo al
                    // pasar por encima.
                    let mark = if end.stopped {
                        Some((icon::STOP, "Detenida".to_string()))
                    } else {
                        end.incomplete
                            .as_ref()
                            .map(|reason| (icon::WARNING, format!("Incompleta · {reason}")))
                    };
                    let mut row = Self::action_row(&group, end.last || mark.is_some(), buttons);
                    if let Some((glyph, label)) = mark {
                        row = row.child(
                            div()
                                .ml(px(4.))
                                .min_w_0()
                                .flex()
                                .items_center()
                                .gap(px(5.))
                                .text_size(px(11.5))
                                .text_color(theme::faint())
                                .child(icon_glyph(glyph, 11., theme::faint()))
                                .child(div().min_w_0().truncate().child(label)),
                        );
                    }
                    body.push(row.mt(px(-8.)).into_any_element());
                }
                div()
                    .group(group)
                    .child(Self::assistant_frame(provider, message.model.clone(), body))
                    .into_any_element()
            }
            Role::Tool => {
                let preview: String = message.body.text.chars().take(400).collect();
                let color = theme::provider_or_accent(provider);
                div()
                    .ml(px(3.))
                    .pl(px(13.))
                    .border_l_2()
                    .border_color(theme::tint(color, 0.25))
                    .text_size(px(12.))
                    .font_family(theme::MONO)
                    .text_color(theme::faint())
                    .line_clamp(2)
                    .child(format!(
                        "{}: {preview}",
                        message.body.tool_name.clone().unwrap_or_default()
                    ))
                    .into_any_element()
            }
            Role::System => div()
                .text_size(px(12.))
                .text_color(theme::muted())
                .child(message.body.text.clone())
                .into_any_element(),
        }
    }

    fn render_empty_state(&self) -> gpui::Div {
        let (glyph, hint) = match self.mode {
            ConversationMode::Chat => (icon::CHAT, "Escribe para empezar"),
            ConversationMode::Code if self.workspace.is_none() => {
                (icon::FOLDER, "Abre una carpeta para empezar")
            }
            ConversationMode::Code => (icon::CODE, "Pide un cambio en el proyecto"),
        };
        div()
            .w_full()
            .pt(px(180.))
            .flex()
            .flex_col()
            .items_center()
            .gap(px(10.))
            .child(icon_glyph(glyph, 28., theme::border_strong()))
            .child(
                div()
                    .text_size(px(13.))
                    .text_color(theme::faint())
                    .child(hint),
            )
    }

    fn render_composer(&self, cx: &mut Context<Self>) -> gpui::Div {
        let running = self.is_running();
        let color = theme::provider_or_accent(self.selection.read(cx).provider);
        let ready = !running && !self.input.read(cx).text().trim().is_empty();
        div()
            .flex_shrink_0()
            .flex()
            .justify_center()
            .px(px(20.))
            .pt(px(6.))
            .pb(px(16.))
            .child(
                div()
                    .w_full()
                    .max_w(px(740.))
                    .flex()
                    .flex_col()
                    .rounded(px(10.))
                    .border_1()
                    .border_color(theme::border())
                    .bg(theme::panel())
                    .shadow_md()
                    .when(!self.pending_attachments.is_empty(), |d| {
                        d.child(
                            div()
                                .flex()
                                .flex_wrap()
                                .gap(px(6.))
                                .px(px(10.))
                                .pt(px(8.))
                                .children(self.pending_attachments.iter().enumerate().map(
                                    |(i, attachment)| {
                                        let glyph = if attachment.kind == AttachmentKind::Image {
                                            icon::IMAGE
                                        } else {
                                            icon::DOCUMENT
                                        };
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(6.))
                                            .pl(px(8.))
                                            .pr(px(2.))
                                            .h(px(24.))
                                            .rounded(px(theme::RADIUS))
                                            .border_1()
                                            .border_color(theme::border())
                                            .bg(theme::surface())
                                            .text_size(px(12.))
                                            .child(icon_glyph(glyph, 13., theme::muted()))
                                            .child(attachment.file_name.clone())
                                            .child(
                                                div()
                                                    .id(SharedString::from(format!("pending-{i}")))
                                                    .flex()
                                                    .items_center()
                                                    .justify_center()
                                                    .size(px(18.))
                                                    .rounded(px(theme::RADIUS_SM))
                                                    .cursor_pointer()
                                                    .hover(|s| s.bg(theme::removed_bg()))
                                                    .child(icon_glyph(
                                                        icon::CLOSE,
                                                        11.,
                                                        theme::muted(),
                                                    ))
                                                    .on_click(cx.listener(
                                                        move |this, _, _, cx| {
                                                            if i < this.pending_attachments.len() {
                                                                this.pending_attachments.remove(i);
                                                            }
                                                            cx.notify();
                                                        },
                                                    )),
                                            )
                                    },
                                )),
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .px(px(14.))
                            .pt(px(12.))
                            .pb(px(6.))
                            .text_size(px(14.))
                            .child(self.input.clone()),
                    )
                    .child(
                        // Los controles pasan a otra línea si no caben; el botón de
                        // enviar queda siempre a la derecha.
                        div()
                            .flex()
                            .items_end()
                            .gap(px(6.))
                            .min_h(px(40.))
                            .pl(px(6.))
                            .pr(px(6.))
                            .pb(px(5.))
                            .child(
                            div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap(px(2.))
                            .child(
                                div()
                                    .id("attach")
                                    .flex()
                                    .flex_shrink_0()
                                    .items_center()
                                    .justify_center()
                                    .size(px(28.))
                                    .rounded(px(theme::RADIUS))
                                    .cursor_pointer()
                                    .hover(|s| s.bg(theme::raised()))
                                    .child(icon_glyph(icon::ATTACH, 15., theme::muted()))
                                    .tooltip(tooltip("Adjuntar"))
                                    .on_click(
                                        cx.listener(|this, _, _, cx| this.pick_attachments(cx)),
                                    ),
                            )
                            .child(self.selection.clone())
                            .children(self.permissions.clone().map(|picker| {
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(2.))
                                    .child(
                                        div().w(px(1.)).h(px(14.)).mx(px(2.)).bg(theme::border()),
                                    )
                                    .child(picker)
                            }))
                            .children(self.render_context_gauge(cx))
                            .child(self.usage.clone()),
                            )
                            .child(if running {
                                let stopping =
                                    self.cancel.as_ref().is_some_and(|c| c.is_cancelled());
                                div()
                                    .id("stop")
                                    .flex()
                                    .flex_shrink_0()
                                    .items_center()
                                    .justify_center()
                                    .size(px(30.))
                                    .rounded(px(8.))
                                    .border_1()
                                    .border_color(theme::border_strong())
                                    .bg(theme::surface())
                                    .when(!stopping, |d| {
                                        d.cursor_pointer()
                                            .hover(|s| s.bg(theme::raised()))
                                            .active(|s| s.opacity(0.75))
                                    })
                                    .child(icon_glyph(
                                        icon::SQUARE,
                                        12.,
                                        if stopping { theme::faint() } else { theme::text() },
                                    ))
                                    .tooltip(tooltip(if stopping {
                                        "Deteniendo…"
                                    } else {
                                        "Detener"
                                    }))
                                    .on_click(cx.listener(|this, _, _, cx| this.stop(cx)))
                            } else {
                                div()
                                    .id("send")
                                    .flex()
                                    .flex_shrink_0()
                                    .items_center()
                                    .justify_center()
                                    .size(px(30.))
                                    .rounded(px(8.))
                                    .bg(if ready { color } else { theme::raised() })
                                    .when(ready, |d| {
                                        d.cursor_pointer()
                                            .hover(|s| s.opacity(0.88))
                                            .active(|s| s.opacity(0.75))
                                    })
                                    .child(icon_glyph(
                                        icon::SEND,
                                        15.,
                                        if ready {
                                            theme::on_accent()
                                        } else {
                                            theme::faint()
                                        },
                                    ))
                                    .tooltip(tooltip("Enviar"))
                                    .on_click(cx.listener(|this, _, _, cx| this.send(cx)))
                            }),
                    ),
            )
    }
}

/// Fecha corta para la lista de conversaciones.
fn short_date(rfc3339: &str) -> String {
    chrono::DateTime::parse_from_rfc3339(rfc3339)
        .map(|d| d.format("%d/%m").to_string())
        .unwrap_or_default()
}

impl Render for ChatView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let showing_run = self.current.is_some() && self.current == self.running_conversation;
        let all_messages = self.messages.clone();
        // Resultados de herramientas emparejados con su llamada: se muestran
        // dentro de la tarjeta de la llamada en lugar de como mensaje aparte.
        let call_ids: HashSet<&str> = all_messages
            .iter()
            .flat_map(|m| m.body.tool_calls.iter().map(|c| c.id.as_str()))
            .collect();
        let tool_results: HashMap<&str, &str> = all_messages
            .iter()
            .filter(|m| m.role == Role::Tool)
            .filter_map(|m| {
                let id = m.body.tool_call_id.as_deref()?;
                call_ids.contains(id).then_some((id, m.body.text.as_str()))
            })
            .collect();
        let turn_ends = turn_ends(
            &all_messages,
            showing_run.then_some(self.running_message.as_deref()).flatten(),
        );
        // Posición del último mensaje resumido: el separador va justo después.
        let summary_end = self.summary.as_ref().and_then(|s| {
            all_messages
                .iter()
                .position(|m| m.id == s.last_message_id)
        });
        let mut messages: Vec<AnyElement> = Vec::new();
        let mut divider_done = summary_end.is_none();
        for (i, m) in all_messages.iter().enumerate() {
            // El mensaje que el agente está escribiendo se muestra en directo abajo.
            if showing_run && self.running_message.as_deref() == Some(m.id.as_str()) {
                continue;
            }
            if m.role == Role::Tool
                && m.body
                    .tool_call_id
                    .as_deref()
                    .is_some_and(|id| tool_results.contains_key(id))
            {
                continue;
            }
            if !divider_done && summary_end.is_some_and(|end| i > end) {
                divider_done = true;
                messages.push(self.render_summary_divider(cx));
            }
            let mut item = div().w_full().relative();
            // Resultado de búsqueda recién abierto: un fondo que se desvanece.
            if let Some((_, seq)) = self.flash.as_ref().filter(|(id, _)| id == &m.id) {
                item = item.child(
                    div()
                        .absolute()
                        .top(px(-8.))
                        .bottom(px(-8.))
                        .left(px(-12.))
                        .right(px(-12.))
                        .rounded(px(theme::RADIUS_LG))
                        .bg(theme::tint(theme::accent(), 0.16))
                        .with_animation(
                            SharedString::from(format!("search-flash-{seq}")),
                            Animation::new(Duration::from_millis(2200)),
                            |el, t| el.opacity(if t < 0.45 { 1. } else { (1. - t) / 0.55 }),
                        ),
                );
            }
            // Y la vista se desplaza hasta él en cuanto se conoce su posición.
            if let Some((_, done)) = self
                .scroll_target
                .as_ref()
                .filter(|(id, done)| id == &m.id && !done.get())
            {
                let handle = self.scroll.clone();
                let done = done.clone();
                item = item.child(
                    canvas(
                        move |bounds, window, _| {
                            if done.replace(true) {
                                return;
                            }
                            let viewport = handle.bounds();
                            let offset = handle.offset();
                            let delta = bounds.origin.y - viewport.origin.y - px(44.);
                            handle.set_offset(point(offset.x, offset.y - delta));
                            window.refresh();
                        },
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full(),
                );
            }
            messages.push(
                enter(
                    item.child(self.render_message(m, &tool_results, turn_ends.get(&m.id), cx)),
                    SharedString::from(format!("msg-in-{}", m.id)),
                    6.,
                )
                .into_any_element(),
            );
        }
        if !divider_done {
            messages.push(self.render_summary_divider(cx));
        }
        let active_provider = self.running_model.as_ref().map(|(p, _)| *p);
        let active_model = self.running_model.as_ref().map(|(_, m)| m.clone());

        let column = div()
            .w_full()
            .max_w(px(780.))
            .px(px(20.))
            .pt(px(24.))
            .pb(px(32.))
            .flex()
            .flex_col()
            .gap(px(28.))
            .when(self.messages.is_empty() && !showing_run, |d| {
                d.child(self.render_empty_state())
            })
            .children(messages)
            .when(showing_run, |d| {
                let mut body: Vec<AnyElement> = Vec::new();
                if !self.pending_steps.is_empty() {
                    body.push(self.render_steps("live", &self.pending_steps, None, true, cx));
                }
                if let Some(progress) = &self.pending_progress {
                    body.push(Self::render_progress(progress));
                }
                if !self.pending_text.is_empty() {
                    body.push(render_markdown(&self.pending_text, "pending", cx));
                }
                body.push(self.render_activity());
                d.child(Self::assistant_frame(
                    active_provider,
                    active_model.clone(),
                    body,
                ))
            })
            .children(self.error.clone().map(|e| {
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .px(px(10.))
                    .py(px(6.))
                    .rounded(px(theme::RADIUS))
                    .border_1()
                    .border_color(theme::tint(theme::danger(), 0.45))
                    .bg(theme::tint(theme::danger(), 0.07))
                    .text_size(px(13.))
                    .text_color(theme::danger())
                    .child(icon_glyph(icon::WARNING, 15., theme::danger()))
                    .child(div().flex_1().min_w_0().max_w(px(740.)).child(e))
            }))
            .children(self.notice.clone().map(|n| {
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .text_size(px(12.))
                    .text_color(theme::success())
                    .child(icon_glyph(icon::CHECK, 13., theme::success()))
                    .child(n)
            }));

        let thread = div()
            .id("message-thread")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .child(div().w_full().flex().justify_center().child(column));

        div()
            .size_full()
            .flex()
            .when(self.resize_drag.is_some(), |d| d.cursor_col_resize())
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                TextSelection::global(cx).update(cx, |selection, cx| selection.clear(cx));
            })
            .on_mouse_move(
                cx.listener(|this, event: &MouseMoveEvent, _, cx| this.drag_resize(event, cx)),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| this.end_resize(cx)),
            )
            .child(self.render_conversation_list(window, cx))
            .child(
                div()
                    .id("chat-drop")
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .flex_col()
                    // Archivos soltados desde el Explorador: se adjuntan.
                    .drag_over::<ExternalPaths>(|style, _, _, _| {
                        style.bg(theme::tint(theme::accent(), 0.06))
                    })
                    .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| {
                        for path in paths.paths() {
                            this.add_attachment_path(path, cx);
                        }
                    }))
                    .child(thread)
                    .children(self.render_plan(cx))
                    .children(self.render_rewind_confirm(cx))
                    .child(self.render_composer(cx)),
            )
    }
}

/// Último mensaje del agente en un turno: ahí va la barra de acciones.
struct TurnEnd {
    /// Texto de todo el turno (puede repartirse entre varios mensajes).
    text: String,
    /// Es el último turno de la conversación.
    last: bool,
    stopped: bool,
    /// Motivo por el que la respuesta quedó cortada.
    incomplete: Option<String>,
}

/// Fin de cada turno del agente, por id de su último mensaje. Un turno va de
/// un mensaje del usuario al siguiente; `running` (el que se escribe ahora) no
/// cuenta.
fn turn_ends(messages: &[Message], running: Option<&str>) -> HashMap<String, TurnEnd> {
    let mut ends = HashMap::new();
    let mut texts: Vec<&str> = Vec::new();
    let mut last_assistant: Option<&Message> = None;
    let mut close = |texts: &mut Vec<&str>, last: Option<&Message>, is_last: bool| {
        if let Some(message) = last.filter(|m| Some(m.id.as_str()) != running) {
            ends.insert(
                message.id.clone(),
                TurnEnd {
                    text: texts.join("\n\n"),
                    last: is_last,
                    stopped: message.body.stopped,
                    incomplete: message.body.incomplete.clone(),
                },
            );
        }
        texts.clear();
    };
    for message in messages {
        match message.role {
            Role::User => {
                close(&mut texts, last_assistant.take(), false);
            }
            Role::Assistant => {
                let text = message.body.text.trim();
                if !text.is_empty() {
                    texts.push(text);
                }
                last_assistant = Some(message);
            }
            _ => {}
        }
    }
    close(&mut texts, last_assistant, true);
    ends
}

/// Una edición o regeneración que borraría turnos posteriores.
struct ConfirmRewind {
    conversation_id: String,
    message_id: String,
    /// Viene del editor (si no, es «Regenerar»).
    edit: bool,
    /// Mensajes del usuario que hay después.
    later: usize,
}

/// Lo necesario para lanzar un turno.
struct PreparedRun {
    provider: ProviderKind,
    api_key: String,
    model: String,
    executor: Arc<dyn ToolExecutor>,
}

/// Carpeta temporal para lo pegado antes de copiarlo a los adjuntos.
fn paste_dir() -> Result<PathBuf, String> {
    let dir = std::env::temp_dir().join("nexo-pegado");
    std::fs::create_dir_all(&dir).map_err(|e| format!("No se pudo preparar la imagen: {e}"))?;
    Ok(dir)
}

fn paste_name(extension: &str) -> String {
    format!(
        "imagen-pegada-{}.{extension}",
        chrono::Local::now().format("%Y%m%d-%H%M%S")
    )
}

/// Guarda una imagen pegada en un archivo temporal para adjuntarla.
fn write_pasted_image(bytes: &[u8], extension: &str) -> Result<PathBuf, String> {
    let path = paste_dir()?.join(paste_name(extension));
    std::fs::write(&path, bytes).map_err(|e| format!("No se pudo guardar la imagen: {e}"))?;
    Ok(path)
}

/// Guarda como PNG la imagen del portapapeles de Windows (p. ej. una captura con
/// Impr Pant, que va como mapa de bits). `None` si no hay imagen.
fn clipboard_bitmap_to_png() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let path = paste_dir().ok()?.join(paste_name("png"));
        let script = format!(
            "Add-Type -AssemblyName System.Windows.Forms,System.Drawing; \
             $i = [System.Windows.Forms.Clipboard]::GetImage(); \
             if ($i) {{ $i.Save('{}', [System.Drawing.Imaging.ImageFormat]::Png) }}",
            path.to_string_lossy().replace('\'', "''")
        );
        let status = std::process::Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-STA", "-Command", &script])
            .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
            .status()
            .ok()?;
        (status.success() && path.is_file()).then_some(path)
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// Última lista de tareas del harness (llamada a `update_todos`) en el historial.
fn plan_from_history(messages: &[Message]) -> Option<Vec<PlanItem>> {
    // La más reciente: una llamada a `update_todos` o el plan guardado de Codex.
    for message in messages.iter().rev() {
        if !message.body.plan.is_empty() {
            return Some(message.body.plan.iter().map(PlanItem::from_saved).collect());
        }
        if let Some(call) = message
            .body
            .tool_calls
            .iter()
            .rev()
            .find(|call| call.name == "update_todos")
        {
            let plan = crate::tools::code_harness::parse_todos(&call.arguments);
            return (!plan.is_empty()).then_some(plan);
        }
    }
    None
}

/// Duración de un paso: 0,4 s, 12 s, 1 min 05 s.
fn fmt_ms(ms: u64) -> String {
    if ms < 1000 {
        format!("0,{} s", (ms / 100).max(1))
    } else if ms < 10_000 {
        format!("{},{} s", ms / 1000, (ms % 1000) / 100)
    } else {
        fmt_elapsed(ms / 1000)
    }
}

fn step_icon(kind: StepKind) -> &'static str {
    match kind {
        StepKind::Think => icon::EFFORT,
        StepKind::Note => icon::SPARKLE,
        StepKind::Read => icon::FILE,
        StepKind::Search | StepKind::Web => icon::SEARCH,
        StepKind::List => icon::FOLDER,
        StepKind::Command => icon::TERMINAL,
        StepKind::Edit => icon::RENAME,
        StepKind::Tool => icon::TOOL,
        StepKind::Image => icon::IMAGE,
    }
}

/// Tiempo transcurrido: 8 s, 1 min 05 s.
fn fmt_elapsed(secs: u64) -> String {
    if secs < 60 {
        format!("{secs} s")
    } else {
        format!("{} min {:02} s", secs / 60, secs % 60)
    }
}

/// Color del indicador de contexto: normal, aviso y cerca del compactado.
fn context_color(ratio: f32) -> Rgba {
    if ratio >= context::COMPACT_AT {
        theme::danger()
    } else if ratio >= 0.5 {
        theme::provider(ProviderKind::Anthropic)
    } else {
        theme::accent()
    }
}

/// Tokens en formato corto: 950, 12,4 k, 1 M, 1,05 M.
fn fmt_tokens(tokens: usize) -> String {
    let short = |value: f64, decimals: usize, unit: &str| {
        let number = format!("{value:.decimals$}");
        let number = if number.contains('.') {
            number.trim_end_matches('0').trim_end_matches('.')
        } else {
            &number
        };
        format!("{} {unit}", number.replace('.', ","))
    };
    if tokens < 1_000 {
        tokens.to_string()
    } else if tokens < 999_500 {
        short(tokens as f64 / 1_000., 1, "k")
    } else {
        short(tokens as f64 / 1_000_000., 2, "M")
    }
}

#[cfg(test)]
mod tests {
    use super::{fmt_tokens, turn_ends};
    use crate::db::models::{Message, MessageBody, Role};
    use crate::ui::app_shell::pasted_paths;

    fn message(id: &str, role: Role, text: &str) -> Message {
        Message {
            id: id.into(),
            conversation_id: "c".into(),
            role,
            body: MessageBody::text(text),
            provider: None,
            model: None,
            created_at: String::new(),
        }
    }

    #[test]
    fn turn_end_is_the_last_reply_before_the_next_question() {
        let mut stopped = message("a3", Role::Assistant, "Corta");
        stopped.body.stopped = true;
        let messages = vec![
            message("u1", Role::User, "Hola"),
            message("a1", Role::Assistant, "Voy a buscar"),
            message("t1", Role::Tool, "resultado"),
            message("a2", Role::Assistant, "Aquí está"),
            message("u2", Role::User, "Otra"),
            stopped,
        ];
        let ends = turn_ends(&messages, None);
        assert_eq!(ends.len(), 2);
        assert_eq!(ends["a2"].text, "Voy a buscar\n\nAquí está");
        assert!(!ends["a2"].last);
        assert!(ends["a3"].last && ends["a3"].stopped);
        // El mensaje que se está escribiendo no tiene barra todavía.
        assert!(!turn_ends(&messages, Some("a3")).contains_key("a3"));
    }

    #[test]
    fn stopped_replies_tell_the_model_they_were_cut() {
        let mut body = MessageBody::text("Empezaba a explicar");
        body.stopped = true;
        assert_eq!(
            body.context_text(),
            "Empezaba a explicar\n[El usuario detuvo esta respuesta antes de que terminara]"
        );
        let json = body.to_json();
        assert!(MessageBody::from_json(&json).stopped);
        assert!(!MessageBody::text("ok").to_json().contains("stopped"));
    }

    #[test]
    fn pasted_text_becomes_files_only_if_all_exist() {
        let dir = std::env::temp_dir().join("nexo-paste-test");
        std::fs::create_dir_all(&dir).unwrap();
        let a = dir.join("a.txt");
        let b = dir.join("b.png");
        std::fs::write(&a, "a").unwrap();
        std::fs::write(&b, "b").unwrap();
        let (a_str, b_str) = (a.to_string_lossy(), b.to_string_lossy());
        assert_eq!(pasted_paths(&format!("\"{a_str}\"")), vec![a.clone()]);
        assert_eq!(pasted_paths(&format!("{a_str}{b_str}")), vec![a.clone(), b.clone()]);
        assert_eq!(pasted_paths(&format!("{a_str}\r\n{b_str}")), vec![a.clone(), b]);
        assert!(pasted_paths("hola mundo").is_empty());
        assert!(pasted_paths(&format!("mira {a_str}")).is_empty());
        assert!(pasted_paths(&format!("{a_str}C:\\no-existe.txt")).is_empty());
    }

    #[test]
    fn token_counts_read_naturally() {
        assert_eq!(fmt_tokens(950), "950");
        assert_eq!(fmt_tokens(12_400), "12,4 k");
        assert_eq!(fmt_tokens(272_000), "272 k");
        assert_eq!(fmt_tokens(999_958), "1 M");
        assert_eq!(fmt_tokens(1_000_000), "1 M");
        assert_eq!(fmt_tokens(1_048_576), "1,05 M");
    }
}
