use std::{collections::HashMap, fmt, path::PathBuf, sync::Arc, time::Duration};

#[cfg(test)]
use ash_core::SessionError;
use ash_core::{
    AshError, CollaborationLifecycle, Conversation, Input, SessionEvent, SessionHistory, SessionId,
    SessionPhase, SessionSummary, SessionView, TurnId,
};
use crossterm::event::{
    Event as CrosstermEvent, EventStream, KeyCode, KeyEvent, KeyEventKind, KeyModifiers,
};
use futures::StreamExt;
use tokio::time::Instant;

use crate::{
    inline::{BlockStore, RenderPlan, StatusState, TerminalUi},
    input::InputState,
    menu::ComposerMenuState,
    picker::PickerState,
    slash_command::{self, ParsedInput, SlashCommand},
};

/// Pace complete assistant lines so streaming remains readable rather than
/// tracking every delta: newline deltas flush immediately and this periodic
/// status refresh redraws anything that did not complete a line yet.
const STATUS_INTERVAL: Duration = Duration::from_millis(350);
const TITLE_INTERVAL: Duration = Duration::from_millis(100);

#[derive(Default)]
struct RefreshSchedule {
    title: Option<Instant>,
    display: Option<Instant>,
}

impl RefreshSchedule {
    fn sync(&mut self, title_active: bool, display_active: bool, now: Instant) {
        self.title = title_active.then(|| self.title.unwrap_or(now + TITLE_INTERVAL));
        self.display = display_active.then(|| self.display.unwrap_or(now + STATUS_INTERVAL));
    }

    fn deadline(&self) -> Option<Instant> {
        self.title.into_iter().chain(self.display).min()
    }

    async fn wait(&self) {
        match self.deadline() {
            Some(deadline) => tokio::time::sleep_until(deadline).await,
            None => std::future::pending().await,
        }
    }

    fn reset_display(&mut self, now: Instant) {
        self.display = self.display.map(|_| now + STATUS_INTERVAL);
    }

    fn advance(&mut self, now: Instant) -> (bool, bool) {
        let title = self.title.is_some_and(|deadline| deadline <= now);
        let display = self.display.is_some_and(|deadline| deadline <= now);
        if title {
            self.title = Some(now + TITLE_INTERVAL);
        }
        if display {
            self.display = Some(now + STATUS_INTERVAL);
        }
        (title, display)
    }
}

#[derive(Debug)]
pub enum UiError {
    Agent(AshError),
    ControllerStopped,
    CommandQueueFull,
    InputDropped,
}

impl fmt::Display for UiError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Agent(error) => write!(formatter, "{error}"),
            Self::ControllerStopped => formatter.write_str("session controller has stopped"),
            Self::CommandQueueFull => formatter.write_str("session command queue is full"),
            Self::InputDropped => formatter.write_str("session controller dropped the input"),
        }
    }
}

impl std::error::Error for UiError {}

impl From<AshError> for UiError {
    fn from(error: AshError) -> Self {
        Self::Agent(error)
    }
}

#[derive(Debug)]
pub enum UiCommand {
    ListModels,
    SelectModel(String),
    Submit {
        input: String,
        reply: tokio::sync::oneshot::Sender<Result<TurnId, UiError>>,
    },
    Cancel,
    Undo,
    Compact,
    NewSession,
    ListSessions,
    ResumeSession(SessionId),
    ForkSession(TurnId),
    Exit,
}

#[derive(Debug, Clone)]
pub enum UiEvent {
    ModelsListed {
        models: Vec<crate::ModelOption>,
    },
    ModelChanged {
        model: String,
        provider: String,
        protocol: String,
    },
    Session {
        session_id: SessionId,
        event: SessionEvent,
    },
    SessionRecovered(SessionHistory),
    ConversationChanged {
        source: ViewSource,
        conversation: Conversation,
        input: Option<Input>,
    },
    CompactionCompleted {
        changed: bool,
        conversation: Conversation,
    },
    SessionsListed {
        sessions: Vec<SessionSummary>,
    },
    CommandFailed(String),
    Warning(String),
}

#[derive(Clone)]
pub struct ViewSource(Arc<dyn Fn() -> SessionView + Send + Sync>);

impl ViewSource {
    pub fn new(query: impl Fn() -> SessionView + Send + Sync + 'static) -> Self {
        Self(Arc::new(query))
    }

    fn read(&self) -> SessionView {
        (self.0)()
    }
}

impl fmt::Debug for ViewSource {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("ViewSource")
    }
}

#[derive(Default)]
pub(crate) struct TranscriptTurn {
    pub(crate) id: Option<TurnId>,
    pub(crate) committed_steps: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum BackgroundAction {
    ListModels,
    SelectModel,
    ListSessions,
    Resume,
    Fork,
    Compact,
    Undo,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SubmissionPolicy {
    Start,
    Queue,
}

pub(crate) struct AppState {
    terminal_focused: bool,
    source: Option<ViewSource>,
    pub(crate) view: Option<SessionView>,
    submission: Option<PendingSubmission>,
    suppressed_turn: Option<TurnId>,
    pub(crate) protocol: String,
    pub(crate) model: String,
    pub(crate) provider: String,
    pub(crate) working_dir: PathBuf,
    pub(crate) input: InputState,
    pending_action: Option<BackgroundAction>,
    pub(crate) menu: ComposerMenuState,
    pub(crate) conversation: Conversation,
    pub(crate) inputs: HashMap<TurnId, String>,
    pub(crate) blocks: BlockStore,
    pub(crate) tools_expanded: bool,
    pub(crate) scroll_top: Option<u16>,
    pub(crate) status: StatusState,
    pub(crate) turn: TranscriptTurn,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum LoopAction {
    Continue,
    ResetTimers,
    Exit,
}

struct PendingSubmission {
    input: String,
    policy: SubmissionPolicy,
    result: tokio::sync::oneshot::Receiver<Result<TurnId, UiError>>,
}

impl PendingSubmission {
    fn send(
        commands: &tokio::sync::mpsc::Sender<UiCommand>,
        input: String,
        policy: SubmissionPolicy,
    ) -> Result<Self, UiError> {
        let (reply, result) = tokio::sync::oneshot::channel();
        commands
            .try_send(UiCommand::Submit {
                input: input.clone(),
                reply,
            })
            .map_err(|error| match error {
                tokio::sync::mpsc::error::TrySendError::Full(_) => UiError::CommandQueueFull,
                tokio::sync::mpsc::error::TrySendError::Closed(_) => UiError::ControllerStopped,
            })?;
        Ok(Self {
            input,
            policy,
            result,
        })
    }

    async fn wait(&mut self) -> Result<TurnId, UiError> {
        (&mut self.result)
            .await
            .map_err(|_| UiError::InputDropped)?
    }
}

async fn submission_result(submission: &mut Option<PendingSubmission>) -> Result<TurnId, UiError> {
    match submission {
        Some(submission) => submission.wait().await,
        None => std::future::pending().await,
    }
}

#[derive(Clone, Copy)]
enum PickerAction<T> {
    KeepOpen,
    Close,
    Confirm(T),
}

impl AppState {
    fn owns_turn(&self, id: TurnId) -> bool {
        self.turn.id == Some(id) || (self.turn.id.is_none() && self.inputs.contains_key(&id))
    }

    fn accepts_live_event(&self, turn_id: TurnId) -> bool {
        // Execution snapshots can advance before the transcript consumes its events.
        self.displayed_turn_id() == Some(turn_id)
            && self.suppressed_turn != Some(turn_id)
            && !matches!(self.phase(), SessionPhase::Cancelling { turn_id: current, .. } if current == turn_id)
    }

    fn phase(&self) -> SessionPhase {
        self.view
            .as_ref()
            .map_or(SessionPhase::Idle, |view| view.session.phase)
    }

    pub(crate) fn activity_header(&self) -> Option<&'static str> {
        match self.phase() {
            SessionPhase::Compacting => Some("Compacting"),
            SessionPhase::Closing => Some("Closing"),
            _ if self.pending_action == Some(BackgroundAction::Compact) => Some("Compacting"),
            SessionPhase::Cancelling { .. } => Some("Interrupting"),
            _ if self.suppressed_turn.is_some() => Some("Interrupting"),
            SessionPhase::Running { .. } => Some("Working"),
            _ if self.turn.id.is_some() => Some("Working"),
            _ => None,
        }
    }

    fn submission_policy(&self) -> Option<SubmissionPolicy> {
        if self.pending_action.is_some() || self.suppressed_turn.is_some() {
            return None;
        }
        match self.phase() {
            SessionPhase::Idle
                if self.turn.id.is_none()
                    && self.inputs.is_empty()
                    && self
                        .view
                        .as_ref()
                        .is_none_or(|view| view.session.queued_turns == 0) =>
            {
                Some(SubmissionPolicy::Start)
            }
            SessionPhase::Idle | SessionPhase::Running { .. } => Some(SubmissionPolicy::Queue),
            _ => None,
        }
    }

    fn can_cancel(&self) -> bool {
        self.submission_policy() == Some(SubmissionPolicy::Queue)
            && (self.turn.id.is_some() || self.phase().current_turn().is_some())
    }

    fn begin_cancellation(&mut self) -> bool {
        if !self.can_cancel() {
            return false;
        }
        self.suppressed_turn = self
            .phase()
            .current_turn()
            .map(|(id, _)| id)
            .or(self.turn.id);
        self.suppressed_turn.is_some()
    }

    fn finish_background(&mut self, action: BackgroundAction) {
        if self.pending_action == Some(action) {
            self.pending_action = None;
        }
    }

    fn new(
        input_history: Vec<String>,
        protocol: String,
        model: String,
        working_dir: PathBuf,
    ) -> Self {
        Self {
            terminal_focused: true,
            source: None,
            view: None,
            submission: None,
            suppressed_turn: None,
            protocol,
            model,
            provider: String::new(),
            working_dir,
            input: InputState::with_history(input_history),
            pending_action: None,
            menu: ComposerMenuState::default(),
            conversation: Conversation::new(),
            inputs: HashMap::new(),
            blocks: BlockStore::default(),
            tools_expanded: false,
            scroll_top: None,
            status: StatusState::default(),
            turn: TranscriptTurn::default(),
        }
    }

    fn select_session(&mut self, source: ViewSource, conversation: Conversation) {
        self.source = Some(source);
        self.refresh_view();
        self.conversation = conversation;
        self.inputs.clear();
        self.turn = TranscriptTurn::default();
        self.suppressed_turn = None;
    }

    fn change_conversation(
        &mut self,
        source: ViewSource,
        conversation: Conversation,
    ) -> RenderPlan {
        let initial_empty = self.session_id().is_none()
            && conversation.turns().is_empty()
            && conversation.summary().is_none();
        self.select_session(source, conversation);
        if initial_empty {
            RenderPlan::Redraw
        } else {
            self.restore_session()
        }
    }

    fn refresh_view(&mut self) {
        if let Some(source) = &self.source {
            let mut view = source.read();
            if let Some(collaboration) = &mut view.collaboration {
                collaboration.agents.sort_by(|left, right| {
                    right
                        .session
                        .as_ref()
                        .is_some_and(|session| session.phase.is_active())
                        .cmp(
                            &left
                                .session
                                .as_ref()
                                .is_some_and(|session| session.phase.is_active()),
                        )
                        .then_with(|| left.info.name.cmp(&right.info.name))
                });
            }
            self.view = Some(view);
        }
    }

    pub(crate) fn session_title(&self) -> Option<&str> {
        self.view
            .as_ref()
            .and_then(|view| view.session.title.as_deref())
    }

    fn session_id(&self) -> Option<SessionId> {
        self.view.as_ref().map(|view| view.session.identity.id())
    }

    fn needs_refresh(&self) -> bool {
        self.activity_header().is_some()
            || self.view.as_ref().is_some_and(|view| {
                view.session.phase.is_active()
                    || view.session.queued_turns > 0
                    || view.collaboration.as_ref().is_some_and(|collaboration| {
                        collaboration.lifecycle == CollaborationLifecycle::Closing
                            || collaboration.agents.iter().any(|agent| {
                                agent.session.as_ref().is_some_and(|session| {
                                    session.phase.is_active()
                                        || session.queued_turns > 0
                                        || session.pending_results > 0
                                })
                            })
                    })
            })
    }

    fn recover_session(
        &mut self,
        conversation: Conversation,
        snapshot: &ash_core::SessionSnapshot,
    ) -> RenderPlan {
        let active = snapshot.phase.current_turn().map(|(id, _)| id);
        self.suppressed_turn = self.suppressed_turn.filter(|id| {
            active == Some(*id) || self.phase().current_turn().map(|(id, _)| id) == Some(*id)
        });
        if let Some(previous) = self.turn.id.filter(|id| Some(*id) != active) {
            let settled = conversation.turns().iter().any(|turn| turn.id == previous);
            if let Some(input) = self
                .inputs
                .remove(&previous)
                .filter(|_| !settled && self.turn.committed_steps == 0 && self.input.is_empty())
            {
                self.input.restore_submission(input);
            }
        }
        self.inputs
            .retain(|id, _| !conversation.turns().iter().any(|turn| turn.id == *id));
        self.conversation = conversation;
        self.turn = TranscriptTurn::default();
        let mut plan = self.restore_session();
        if let Some(turn_id) = active {
            if let Some(input) = self.input(turn_id).map(str::to_string).or_else(|| {
                snapshot
                    .current_input
                    .as_ref()
                    .filter(|input| input.id == turn_id)
                    .map(|input| input.input.text())
            }) {
                plan = plan.merge(self.commit_input(turn_id, &input));
            } else {
                self.track_turn(turn_id);
            }
            if matches!(snapshot.phase, ash_core::SessionPhase::Cancelling { .. }) {
                self.suppressed_turn = Some(turn_id);
            }
        }
        plan
    }

    fn queue_input(&mut self, turn_id: TurnId, input: String) {
        self.inputs.insert(turn_id, input);
    }

    fn input(&self, turn_id: TurnId) -> Option<&str> {
        self.inputs.get(&turn_id).map(String::as_str)
    }

    fn finish_turn(&mut self, turn_id: TurnId) -> Option<String> {
        if self.suppressed_turn == Some(turn_id) {
            self.suppressed_turn = None;
        }
        self.inputs.remove(&turn_id)
    }

    fn should_notify_completion(&self, event: &SessionEvent) -> bool {
        let SessionEvent::Finished { turn, .. } = event else {
            return false;
        };
        !self.terminal_focused
            && self.submission.is_none()
            && self.suppressed_turn != Some(turn.id)
            && matches!(
                turn.result,
                ash_core::TurnResult::Stopped(ash_core::StopReason::EndTurn)
            )
            && self.owns_turn(turn.id)
            && self.inputs.keys().all(|id| *id == turn.id)
    }

    fn finish_command_failure(&mut self) {
        self.pending_action = None;
        self.suppressed_turn = None;
        self.menu.close_picker();
    }

    fn paste(&mut self, text: &str) {
        if let Some(input) = self.menu.search_input_mut() {
            input.insert_str(&text.split_whitespace().collect::<Vec<_>>().join(" "));
            self.menu.filter();
        } else {
            self.input.insert_paste(text);
        }
    }

    fn sync_menu(&mut self) {
        self.menu
            .sync_commands(self.input.text(), self.input.cursor());
    }

    fn render(&mut self, terminal: &mut TerminalUi) -> std::io::Result<()> {
        self.apply(terminal, RenderPlan::Redraw)
    }

    fn apply(&mut self, terminal: &mut TerminalUi, plan: RenderPlan) -> std::io::Result<()> {
        self.sync_menu();
        self.status.set_active(self.activity_header().is_some());
        terminal.apply_plan(self, plan)
    }

    fn resize(
        &mut self,
        terminal: &mut TerminalUi,
        width: u16,
        height: u16,
    ) -> std::io::Result<()> {
        self.sync_menu();
        terminal.resize_view(self, width, height)
    }
}

pub struct App {
    protocol: String,
    model: String,
    provider: String,
    working_dir: PathBuf,
    input_history: Vec<String>,
}

impl App {
    #[must_use]
    pub const fn new(protocol: String, model: String, working_dir: PathBuf) -> Self {
        Self {
            protocol,
            model,
            provider: String::new(),
            working_dir,
            input_history: Vec::new(),
        }
    }

    #[must_use]
    pub fn with_provider(mut self, provider: String) -> Self {
        self.provider = provider;
        self
    }

    #[must_use]
    pub fn with_input_history(mut self, input_history: Vec<String>) -> Self {
        self.input_history = input_history;
        self
    }

    /// Run the TUI loop until the terminal closes or an unrecoverable I/O
    /// error occurs.
    ///
    /// # Errors
    ///
    /// Returns an error when terminal I/O (render, key input, or the
    /// alternate screen) fails and cannot be recovered.
    pub async fn run(
        mut self,
        mut events: impl futures::Stream<Item = UiEvent> + Unpin,
        commands: tokio::sync::mpsc::Sender<UiCommand>,
    ) -> anyhow::Result<()> {
        let mut terminal = TerminalUi::enter()?;
        let mut state = AppState::new(
            std::mem::take(&mut self.input_history),
            self.protocol,
            self.model,
            self.working_dir,
        );
        state.provider = self.provider;
        let mut keys = EventStream::new();
        let mut refresh = RefreshSchedule::default();
        let effect = state.welcome();
        state.apply(&mut terminal, effect)?;

        loop {
            refresh.sync(
                state.activity_header().is_some(),
                state.needs_refresh(),
                Instant::now(),
            );
            tokio::select! {
                biased;
                result = submission_result(&mut state.submission) => {
                    let (plan, action) = finish_submission(&mut state, result);
                    state.apply(&mut terminal, plan)?;
                    if action == LoopAction::ResetTimers {
                        refresh.reset_display(Instant::now());
                    }
                }
                key = keys.next() => {
                    let Some(key) = key else { break };
                    let event = key?;
                    match handle_terminal_event(&mut state, &mut terminal, &commands, event).await? {
                        LoopAction::Continue => {}
                        LoopAction::ResetTimers => refresh.reset_display(Instant::now()),
                        LoopAction::Exit => break,
                    }
                }
                () = refresh.wait() => {
                    let (title, display) = refresh.advance(Instant::now());
                    if display {
                        state.refresh_view();
                        state.apply(&mut terminal, RenderPlan::Redraw)?;
                    } else if title {
                        terminal.refresh_title(&state)?;
                    }
                }
                event = events.next() => {
                    let Some(event) = event else { break };
                    match handle_ui_event(&mut state, &mut terminal, event)? {
                        LoopAction::Continue => {}
                        LoopAction::ResetTimers => {
                            refresh.reset_display(Instant::now());
                        }
                        LoopAction::Exit => break,
                    }
                }
            }
        }

        terminal.leave(&mut state)?;
        Ok(())
    }
}

fn handle_ui_event(
    state: &mut AppState,
    terminal: &mut TerminalUi,
    event: UiEvent,
) -> anyhow::Result<LoopAction> {
    match event {
        UiEvent::ModelsListed { models } => {
            state.finish_background(BackgroundAction::ListModels);
            state.menu =
                crate::menu::ComposerMenuState::Models(crate::picker::SearchPicker::new(models));
            state.apply(terminal, RenderPlan::Redraw)?;
            Ok(LoopAction::Continue)
        }
        UiEvent::ModelChanged {
            model,
            provider,
            protocol,
        } => {
            state.finish_background(BackgroundAction::SelectModel);
            state.model = model;
            state.provider = provider;
            state.protocol = protocol;
            state.refresh_view();
            let effect = state.command_output(&format!("Model: {}", state.model));
            state.apply(terminal, effect)?;
            Ok(LoopAction::Continue)
        }
        UiEvent::Session { session_id, event } if state.session_id() == Some(session_id) => {
            if matches!(
                event,
                SessionEvent::Started { .. }
                    | SessionEvent::StepCommitted { .. }
                    | SessionEvent::ToolFinished { .. }
                    | SessionEvent::Finished { .. }
                    | SessionEvent::Discarded { .. }
            ) {
                state.refresh_view();
            }
            handle_session_event(state, terminal, event)
        }
        UiEvent::SessionRecovered(history)
            if state.session_id() == Some(history.snapshot.identity.id()) =>
        {
            state.refresh_view();
            let plan = state.recover_session(history.conversation, &history.snapshot);
            state.apply(terminal, plan)?;
            Ok(LoopAction::Continue)
        }
        UiEvent::Session { .. } | UiEvent::SessionRecovered(_) => Ok(LoopAction::Continue),
        UiEvent::CommandFailed(error) => {
            state.finish_command_failure();
            let plan = state.error(&error).merge(RenderPlan::Redraw);
            state.apply(terminal, plan)?;
            Ok(LoopAction::Continue)
        }
        UiEvent::Warning(message) => {
            let plan = state.error(&message).merge(RenderPlan::Redraw);
            state.apply(terminal, plan)?;
            Ok(LoopAction::Continue)
        }
        UiEvent::CompactionCompleted {
            changed,
            conversation,
        } => {
            state.refresh_view();
            state.conversation = conversation;
            state.pending_action = None;
            let effect = if changed {
                state.restore_session()
            } else {
                RenderPlan::None
            }
            .merge(state.finish_compaction(changed));
            state.apply(terminal, effect)?;
            Ok(LoopAction::Continue)
        }
        UiEvent::ConversationChanged {
            source,
            conversation,
            input,
        } => {
            let effect = state.change_conversation(source, conversation);
            state.menu.close_picker();
            state.pending_action = None;
            if let Some(input) = input {
                state.input.set_text(input.text());
            }
            state.apply(terminal, effect)?;
            Ok(LoopAction::Continue)
        }
        UiEvent::SessionsListed { sessions } => {
            state.finish_background(BackgroundAction::ListSessions);
            let effect = if sessions.is_empty() {
                state.command_output("No saved chats are available to resume.")
            } else {
                state.menu.open_sessions(sessions);
                RenderPlan::Redraw
            };
            state.apply(terminal, effect)?;
            Ok(LoopAction::Continue)
        }
    }
}

#[allow(clippy::too_many_lines)]
fn handle_session_event(
    state: &mut AppState,
    terminal: &mut TerminalUi,
    event: SessionEvent,
) -> anyhow::Result<LoopAction> {
    let notify = state.should_notify_completion(&event);
    let (plan, action) = update_session(state, event);
    state.apply(terminal, plan)?;
    if notify {
        crate::notification::completed(state.session_title());
    }
    Ok(action)
}

#[allow(clippy::too_many_lines)]
fn update_session(state: &mut AppState, event: SessionEvent) -> (RenderPlan, LoopAction) {
    match event {
        SessionEvent::Retrying { turn_id } if state.displayed_turn_id() == Some(turn_id) => {
            (state.reset_response(), LoopAction::Continue)
        }
        SessionEvent::Started { turn_id, input } => {
            if state
                .conversation
                .turns()
                .iter()
                .any(|turn| turn.id == turn_id)
            {
                return (RenderPlan::None, LoopAction::Continue);
            }
            if state
                .displayed_turn_id()
                .is_some_and(|current| current != turn_id)
            {
                return (RenderPlan::None, LoopAction::Continue);
            }
            let already_tracked = state.displayed_turn_id() == Some(turn_id);
            let input_effect = if !already_tracked {
                let text = state
                    .input(turn_id)
                    .map(str::to_string)
                    .unwrap_or_else(|| input.text());
                state.commit_input(turn_id, &text)
            } else {
                RenderPlan::None
            };
            state.track_turn(turn_id);
            state.turn.committed_steps = 0;
            let effect = RenderPlan::Redraw.merge(input_effect);
            let action = if already_tracked {
                LoopAction::Continue
            } else {
                LoopAction::ResetTimers
            };
            (effect, action)
        }
        SessionEvent::Text { turn_id, text } if state.accepts_live_event(turn_id) => {
            let effect = state.text(&text);
            (effect, LoopAction::Continue)
        }
        SessionEvent::Thought { turn_id, text } if state.accepts_live_event(turn_id) => {
            let effect = state.thinking(&text);
            (effect, LoopAction::Continue)
        }
        SessionEvent::ToolStarted {
            turn_id,
            id,
            name,
            arguments,
        } if state.accepts_live_event(turn_id) => {
            let effect = state.tool_started(id, name, arguments);
            (effect, LoopAction::Continue)
        }
        SessionEvent::ToolFinished {
            turn_id,
            id,
            result,
        } if state.accepts_live_event(turn_id) => {
            let (output, is_error) = match &result {
                Ok(output) => (output.as_str(), false),
                Err(error) => (error.as_str(), true),
            };
            let effect = state.tool_finished(&id, output, is_error);
            (effect, LoopAction::Continue)
        }
        SessionEvent::StepCommitted {
            turn_id,
            index,
            step,
        } if state.accepts_live_event(turn_id) && index == state.turn.committed_steps => {
            let effect = state.commit_step(&step);
            (effect, LoopAction::Continue)
        }
        SessionEvent::Finished { turn, summary } => {
            if !state.owns_turn(turn.id) {
                return (RenderPlan::None, LoopAction::Continue);
            }
            state.track_turn(turn.id);
            state.finish_turn(turn.id);
            let compacted = summary.is_some();
            state.conversation.push(Arc::clone(&turn), summary);
            let effect = if compacted {
                state.restore_session()
            } else {
                state.commit_turn(&turn)
            };
            (effect, LoopAction::Continue)
        }
        SessionEvent::Discarded { turn_id, error } if state.owns_turn(turn_id) => {
            let input = state.finish_turn(turn_id);
            let has_committed_steps = state.turn.committed_steps > 0;
            if !has_committed_steps {
                if let Some(input) = input {
                    state.input.restore_submission(input);
                }
            }
            let mut effect = state.discard_turn(turn_id);
            if let Some(error) = error {
                effect = effect.merge(state.error(&error));
            }
            (effect, LoopAction::Continue)
        }
        SessionEvent::Text { .. }
        | SessionEvent::Retrying { .. }
        | SessionEvent::Thought { .. }
        | SessionEvent::Activity { .. }
        | SessionEvent::Context { .. }
        | SessionEvent::ToolStarted { .. }
        | SessionEvent::ToolFinished { .. }
        | SessionEvent::StepCommitted { .. }
        | SessionEvent::Discarded { .. } => (RenderPlan::None, LoopAction::Continue),
    }
}

async fn handle_terminal_event(
    state: &mut AppState,
    terminal: &mut TerminalUi,
    commands: &tokio::sync::mpsc::Sender<UiCommand>,
    event: CrosstermEvent,
) -> anyhow::Result<LoopAction> {
    match event {
        CrosstermEvent::FocusGained => {
            state.terminal_focused = true;
            Ok(LoopAction::Continue)
        }
        CrosstermEvent::FocusLost => {
            state.terminal_focused = false;
            Ok(LoopAction::Continue)
        }
        CrosstermEvent::Resize(width, height) => {
            state.resize(terminal, width, height)?;
            Ok(LoopAction::Continue)
        }
        CrosstermEvent::Paste(text) => {
            state.paste(&text);
            state.render(terminal)?;
            Ok(LoopAction::Continue)
        }
        CrosstermEvent::Key(key)
            if matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) =>
        {
            handle_key(state, terminal, commands, key).await
        }
        _ => Ok(LoopAction::Continue),
    }
}

async fn handle_key(
    state: &mut AppState,
    terminal: &mut TerminalUi,
    commands: &tokio::sync::mpsc::Sender<UiCommand>,
    key: KeyEvent,
) -> anyhow::Result<LoopAction> {
    if state.menu.picker_is_visible() {
        return handle_picker_key(state, terminal, commands, key).await;
    }
    if is_cancel_key(state, &key) {
        return cancel_turn(state, terminal, commands).await;
    }
    if handle_completion_key(state, terminal, key)? {
        return Ok(LoopAction::Continue);
    }

    match key.code {
        _ if inserts_newline(&key) => state.input.insert('\n'),
        KeyCode::PageUp => {
            terminal.scroll_page_up(state)?;
            return Ok(LoopAction::Continue);
        }
        KeyCode::PageDown => {
            terminal.scroll_page_down(state)?;
            return Ok(LoopAction::Continue);
        }
        KeyCode::Home if key.modifiers.contains(KeyModifiers::CONTROL) => {
            let effect = state.scroll_to_top();
            state.apply(terminal, effect)?;
            return Ok(LoopAction::Continue);
        }
        KeyCode::End if key.modifiers.contains(KeyModifiers::CONTROL) => {
            let effect = state.scroll_to_bottom();
            state.apply(terminal, effect)?;
            return Ok(LoopAction::Continue);
        }
        KeyCode::Char('o') if key.modifiers.contains(KeyModifiers::CONTROL) => {
            let effect = state.toggle_tool_expanded();
            state.apply(terminal, effect)?;
            return Ok(LoopAction::Continue);
        }
        KeyCode::Enter => return submit_input(state, terminal, commands).await,
        KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
            match ctrl_c_action(state.input.is_empty(), state.can_cancel()) {
                CtrlCAction::ClearInput => state.input.clear(),
                CtrlCAction::CancelTurn => {
                    // A running turn treats Ctrl+C as a cancellation request
                    // (like Esc) instead of falling through to insert a literal
                    // 'c' into the composer.
                    return cancel_turn(state, terminal, commands).await;
                }
                CtrlCAction::Exit => {
                    let _ = commands.send(UiCommand::Exit).await;
                    return Ok(LoopAction::Exit);
                }
            }
        }
        KeyCode::Char('d')
            if key.modifiers.contains(KeyModifiers::CONTROL) && state.input.is_empty() =>
        {
            let _ = commands.send(UiCommand::Exit).await;
            return Ok(LoopAction::Exit);
        }
        KeyCode::Char(character) => state.input.insert(character),
        KeyCode::Backspace => state.input.backspace(),
        KeyCode::Delete => state.input.delete(),
        KeyCode::Left => state.input.move_left(),
        KeyCode::Right => state.input.move_right(),
        KeyCode::Home => state.input.move_home(),
        KeyCode::End => state.input.move_end(),
        KeyCode::Up => {
            if !state.input.move_up(TerminalUi::composer_text_width()?) {
                state.input.history_previous();
            }
        }
        KeyCode::Down => {
            if !state.input.move_down(TerminalUi::composer_text_width()?) {
                state.input.history_next();
            }
        }
        _ => return Ok(LoopAction::Continue),
    }
    state.render(terminal)?;
    Ok(LoopAction::Continue)
}

async fn handle_picker_key(
    state: &mut AppState,
    terminal: &mut TerminalUi,
    commands: &tokio::sync::mpsc::Sender<UiCommand>,
    key: KeyEvent,
) -> anyhow::Result<LoopAction> {
    if edit_picker_input(&mut state.menu, key) {
        state.render(terminal)?;
        return Ok(LoopAction::Continue);
    }
    let action =
        match &mut state.menu {
            ComposerMenuState::Models(models) => {
                picker_key_action(&mut models.picker, key).map(|action| {
                    action.map(|index| {
                        (
                            BackgroundAction::SelectModel,
                            UiCommand::SelectModel(models.picker.items()[index].id.clone()),
                        )
                    })
                })
            }
            ComposerMenuState::Sessions(sessions) => picker_key_action(&mut sessions.picker, key)
                .map(|action| {
                    action.map(|index| {
                        (
                            BackgroundAction::Resume,
                            UiCommand::ResumeSession(sessions.picker.items()[index].session_id),
                        )
                    })
                }),
            ComposerMenuState::ForkPoints(points) => picker_key_action(&mut points.picker, key)
                .map(|action| {
                    action.map(|index| {
                        (
                            BackgroundAction::Fork,
                            UiCommand::ForkSession(points.picker.items()[index].turn_id),
                        )
                    })
                }),
            ComposerMenuState::Commands(_) => None,
        };
    let Some(action) = action else {
        return Ok(LoopAction::Continue);
    };
    let command = match action {
        PickerAction::KeepOpen => None,
        PickerAction::Close => {
            state.menu.close_picker();
            None
        }
        PickerAction::Confirm((background, command)) => {
            state.menu.close_picker();
            state.pending_action = Some(background);
            Some(command)
        }
    };
    state.render(terminal)?;
    if let Some(command) = command {
        if commands.send(command).await.is_err() {
            return Ok(LoopAction::Exit);
        }
    }
    Ok(LoopAction::Continue)
}

fn edit_picker_input(menu: &mut crate::menu::ComposerMenuState, key: KeyEvent) -> bool {
    let Some(input) = menu.search_input_mut() else {
        return false;
    };
    if key
        .modifiers
        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
    {
        return false;
    }
    let changed = match key.code {
        KeyCode::Char(ch) if !ch.is_control() => {
            input.insert(ch);
            true
        }
        KeyCode::Backspace => {
            input.backspace();
            true
        }
        KeyCode::Delete => {
            input.delete();
            true
        }
        KeyCode::Left => {
            input.move_left();
            false
        }
        KeyCode::Right => {
            input.move_right();
            false
        }
        KeyCode::Home => {
            input.move_home();
            false
        }
        KeyCode::End => {
            input.move_end();
            false
        }
        _ => return false,
    };
    if changed {
        menu.filter();
    }
    true
}

fn picker_key_action<T>(picker: &mut PickerState<T>, key: KeyEvent) -> Option<PickerAction<usize>> {
    match key.code {
        KeyCode::Esc => Some(PickerAction::Close),
        KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
            Some(PickerAction::Close)
        }
        KeyCode::Up => {
            picker.move_up();
            Some(PickerAction::KeepOpen)
        }
        KeyCode::Down => {
            picker.move_down();
            Some(PickerAction::KeepOpen)
        }
        KeyCode::Char('p') if key.modifiers.contains(KeyModifiers::CONTROL) => {
            picker.move_up();
            Some(PickerAction::KeepOpen)
        }
        KeyCode::Char('n') if key.modifiers.contains(KeyModifiers::CONTROL) => {
            picker.move_down();
            Some(PickerAction::KeepOpen)
        }
        KeyCode::Enter => Some(if picker.is_visible() {
            PickerAction::Confirm(picker.selected_index())
        } else {
            PickerAction::KeepOpen
        }),
        _ => None,
    }
}

impl<T> PickerAction<T> {
    fn map<U>(self, map: impl FnOnce(T) -> U) -> PickerAction<U> {
        match self {
            Self::KeepOpen => PickerAction::KeepOpen,
            Self::Close => PickerAction::Close,
            Self::Confirm(value) => PickerAction::Confirm(map(value)),
        }
    }
}

fn handle_completion_key(
    state: &mut AppState,
    terminal: &mut TerminalUi,
    key: KeyEvent,
) -> anyhow::Result<bool> {
    let Some(completion) = state.menu.visible_completion_mut() else {
        return Ok(false);
    };
    match key.code {
        KeyCode::Esc => completion.dismiss(),
        KeyCode::Up => completion.move_up(),
        KeyCode::Down => completion.move_down(),
        KeyCode::Char('p') if key.modifiers.contains(KeyModifiers::CONTROL) => completion.move_up(),
        KeyCode::Char('n') if key.modifiers.contains(KeyModifiers::CONTROL) => {
            completion.move_down();
        }
        KeyCode::Tab => {
            if let Some(selected) = completion.selected() {
                state.input.set_text(format!("/{} ", selected.name));
            }
        }
        KeyCode::Enter if !inserts_newline(&key) => {
            if let Some(selected) = completion.selected() {
                state.input.set_text(format!("/{}", selected.name));
            }
            return Ok(false);
        }
        _ => return Ok(false),
    }
    state.render(terminal)?;
    Ok(true)
}

fn is_cancel_key(state: &AppState, key: &KeyEvent) -> bool {
    state.can_cancel()
        && key.code == KeyCode::Esc
        && key.kind == KeyEventKind::Press
        && key.modifiers.is_empty()
}

/// What Ctrl+C should do in the composer. With a draft it clears the input;
/// while a turn is running it cancels the turn (matching Esc); otherwise it
/// exits the application. Kept as a pure function so the key dispatch stays
/// testable.
#[derive(Debug, Eq, PartialEq)]
enum CtrlCAction {
    ClearInput,
    CancelTurn,
    Exit,
}

const fn ctrl_c_action(input_is_empty: bool, can_cancel: bool) -> CtrlCAction {
    if !input_is_empty {
        CtrlCAction::ClearInput
    } else if can_cancel {
        CtrlCAction::CancelTurn
    } else {
        CtrlCAction::Exit
    }
}

async fn cancel_turn(
    state: &mut AppState,
    terminal: &mut TerminalUi,
    commands: &tokio::sync::mpsc::Sender<UiCommand>,
) -> anyhow::Result<LoopAction> {
    state.refresh_view();
    state.prepare_cancellation();
    if !state.begin_cancellation() {
        return Ok(LoopAction::Continue);
    }
    state.render(terminal)?;
    Ok(if commands.send(UiCommand::Cancel).await.is_err() {
        LoopAction::Exit
    } else {
        LoopAction::Continue
    })
}

async fn submit_input(
    state: &mut AppState,
    terminal: &mut TerminalUi,
    commands: &tokio::sync::mpsc::Sender<UiCommand>,
) -> anyhow::Result<LoopAction> {
    if state.submission.is_some() {
        return Ok(LoopAction::Continue);
    }
    let Some(policy) = state.submission_policy() else {
        return Ok(LoopAction::Continue);
    };
    let parsed = slash_command::parse(state.input.text());
    if submission_is_blocked(policy, &parsed) {
        return Ok(LoopAction::Continue);
    }
    let input = state.input.submit();
    if input.trim().is_empty() {
        state.apply(terminal, RenderPlan::Redraw)?;
        return Ok(LoopAction::Continue);
    }
    if slash_command::is_bare_exit(&input) {
        state.commit_exit(&input);
        let _ = commands.send(UiCommand::Exit).await;
        return Ok(LoopAction::Exit);
    }

    match (policy, parsed) {
        (policy, ParsedInput::Message) => {
            match PendingSubmission::send(commands, input.clone(), policy) {
                Ok(submission) => {
                    state.submission = Some(submission);
                    state.apply(terminal, RenderPlan::Redraw)?;
                    Ok(LoopAction::Continue)
                }
                Err(error) => reject_input(state, terminal, input, "submit", &error),
            }
        }
        (_, ParsedInput::Invalid(error)) => {
            let effect = state.command_error(&error);
            state.apply(terminal, effect)?;
            Ok(LoopAction::Continue)
        }
        (_, ParsedInput::Command(command)) => {
            run_command(state, terminal, commands, command, &input).await
        }
    }
}

fn finish_submission(
    state: &mut AppState,
    result: Result<TurnId, UiError>,
) -> (RenderPlan, LoopAction) {
    let Some(PendingSubmission { input, policy, .. }) = state.submission.take() else {
        return (RenderPlan::None, LoopAction::Continue);
    };
    match result {
        Ok(turn_id) => {
            state.refresh_view();
            let settled = state
                .conversation
                .turns()
                .iter()
                .any(|turn| turn.id == turn_id);
            if !settled {
                state.queue_input(turn_id, input.clone());
            }
            let (effect, action) = match policy {
                SubmissionPolicy::Start if !settled && state.displayed_turn_id().is_none() => {
                    let effect = state.commit_input(turn_id, &input);
                    (effect, LoopAction::ResetTimers)
                }
                SubmissionPolicy::Start | SubmissionPolicy::Queue => {
                    (RenderPlan::Redraw, LoopAction::Continue)
                }
            };
            state.input.record_submission(&input);
            (effect, action)
        }
        Err(error) => {
            if state.input.is_empty() {
                state.input.set_text(input);
            } else {
                state.input.record_submission(&input);
            }
            let plan = state.error(&format!("Failed to submit input: {error}"));
            (plan, LoopAction::Continue)
        }
    }
}

fn reject_input(
    state: &mut AppState,
    terminal: &mut TerminalUi,
    input: String,
    action: &str,
    error: &UiError,
) -> anyhow::Result<LoopAction> {
    state.input.set_text(input);
    let effect = state.error(&format!("Failed to {action} input: {error}"));
    state.apply(terminal, effect)?;
    Ok(LoopAction::Continue)
}

async fn run_command(
    state: &mut AppState,
    terminal: &mut TerminalUi,
    commands: &tokio::sync::mpsc::Sender<UiCommand>,
    command: SlashCommand,
    input: &str,
) -> anyhow::Result<LoopAction> {
    let mut effect = RenderPlan::Redraw;
    let outgoing = match command {
        SlashCommand::Model => {
            state.pending_action = Some(BackgroundAction::ListModels);
            Some(UiCommand::ListModels)
        }
        SlashCommand::New | SlashCommand::Clear => {
            state.menu.close_picker();
            Some(UiCommand::NewSession)
        }
        SlashCommand::Resume => {
            state.pending_action = Some(BackgroundAction::ListSessions);
            Some(UiCommand::ListSessions)
        }
        SlashCommand::Undo => {
            state.pending_action = Some(BackgroundAction::Undo);
            Some(UiCommand::Undo)
        }
        SlashCommand::Fork => {
            let points = state
                .conversation
                .turns()
                .iter()
                .rev()
                .map(|turn| crate::fork_picker::ForkOption {
                    turn_id: turn.id,
                    prompt: turn.input.text(),
                })
                .collect::<Vec<_>>();
            if points.is_empty() {
                effect = effect.merge(
                    state.command_output("No submitted prompts are available to fork from."),
                );
            } else {
                state.menu.open_fork_points(points);
            }
            None
        }
        SlashCommand::Compact => {
            state.refresh_view();
            state.pending_action = Some(BackgroundAction::Compact);
            Some(UiCommand::Compact)
        }
        SlashCommand::Status => {
            effect = effect.merge(state.show_session_status());
            None
        }
        SlashCommand::Exit => {
            state.commit_exit(input);
            let _ = commands.send(UiCommand::Exit).await;
            return Ok(LoopAction::Exit);
        }
    };
    state.apply(terminal, effect)?;
    if let Some(command) = outgoing {
        if commands.send(command).await.is_err() {
            return Ok(LoopAction::Exit);
        }
    }
    Ok(LoopAction::Continue)
}

const fn submission_is_blocked(policy: SubmissionPolicy, input: &ParsedInput) -> bool {
    match (policy, input) {
        (SubmissionPolicy::Start, _) | (SubmissionPolicy::Queue, ParsedInput::Message) => false,
        (SubmissionPolicy::Queue, ParsedInput::Command(command)) => !command.can_run_while_busy(),
        (SubmissionPolicy::Queue, ParsedInput::Invalid(_)) => true,
    }
}

fn inserts_newline(key: &KeyEvent) -> bool {
    (key.code == KeyCode::Enter
        && key
            .modifiers
            .intersects(KeyModifiers::SHIFT | KeyModifiers::ALT))
        || (key.code == KeyCode::Char('j') && key.modifiers.contains(KeyModifiers::CONTROL))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(identity: ash_core::SessionIdentity) -> ash_core::SessionSnapshot {
        ash_core::SessionSnapshot {
            identity,
            title: None,
            stats: ash_core::SessionStats::ZERO,
            last_turn: None,
            queued_turns: 0,
            current_input: None,
            pending_results: 0,
            last_result: None,
            phase: ash_core::SessionPhase::Idle,
            context: None,
        }
    }

    fn source(session_id: SessionId, title: Option<String>) -> ViewSource {
        let mut snapshot = snapshot(ash_core::SessionIdentity::root(session_id));
        snapshot.title = title;
        let view = SessionView {
            session: Arc::new(snapshot),
            collaboration: None,
        };
        ViewSource::new(move || view.clone())
    }

    fn test_state() -> AppState {
        AppState::new(
            Vec::new(),
            "openai".to_string(),
            "mock".to_string(),
            PathBuf::from("/tmp/ash"),
        )
    }

    #[test]
    fn snapshot_phase_drives_controls_before_any_execution_event() {
        let identity = ash_core::SessionIdentity::root(SessionId::new());
        let mut state = test_state();
        let id = TurnId::new();
        for (phase, header, policy) in [
            (
                SessionPhase::Running {
                    turn_id: id,
                    activity: Default::default(),
                },
                Some("Working"),
                Some(SubmissionPolicy::Queue),
            ),
            (
                SessionPhase::Cancelling {
                    turn_id: id,
                    activity: Default::default(),
                },
                Some("Interrupting"),
                None,
            ),
            (SessionPhase::Compacting, Some("Compacting"), None),
            (SessionPhase::Closing, Some("Closing"), None),
            (SessionPhase::Closed, None, None),
            (SessionPhase::Idle, None, Some(SubmissionPolicy::Start)),
        ] {
            let mut session = snapshot(identity);
            session.phase = phase;
            state.view = Some(SessionView {
                session: Arc::new(session),
                collaboration: None,
            });
            assert_eq!(state.activity_header(), header);
            assert_eq!(state.submission_policy(), policy);
            assert_eq!(
                state.can_cancel(),
                matches!(phase, SessionPhase::Running { .. })
            );
            assert_eq!(state.displayed_turn_id(), None);
        }
    }

    #[test]
    fn cancellation_before_the_start_event_still_suppresses_late_preview() {
        let mut state = test_state();
        let id = TurnId::new();
        let mut session = snapshot(ash_core::SessionIdentity::root(SessionId::new()));
        session.phase = SessionPhase::Running {
            turn_id: id,
            activity: Default::default(),
        };
        state.view = Some(SessionView {
            session: Arc::new(session),
            collaboration: None,
        });
        state.queue_input(id, "task".into());
        assert!(state.begin_cancellation());
        Arc::make_mut(&mut state.view.as_mut().unwrap().session).phase = SessionPhase::Idle;
        update_session(
            &mut state,
            SessionEvent::Started {
                turn_id: id,
                input: Arc::new("question".into()),
            },
        );
        assert_eq!(state.suppressed_turn, Some(id));
        let blocks = state.blocks.pending().len();
        let (plan, _) = update_session(
            &mut state,
            SessionEvent::Text {
                turn_id: id,
                text: "late".into(),
            },
        );
        assert_eq!(plan, RenderPlan::None);
        assert_eq!(state.blocks.pending().len(), blocks);
        update_session(
            &mut state,
            SessionEvent::Finished {
                turn: settled_turn(id, "task"),
                summary: None,
            },
        );
        assert_eq!(state.suppressed_turn, None);
        assert_eq!(state.submission_policy(), Some(SubmissionPolicy::Start));
    }

    #[test]
    fn a_settled_snapshot_does_not_drop_the_remaining_streamed_body() {
        let mut state = test_state();
        let id = TurnId::new();
        state.view = Some(SessionView {
            session: Arc::new(snapshot(ash_core::SessionIdentity::root(SessionId::new()))),
            collaboration: None,
        });
        state.queue_input(id, "task".into());
        update_session(
            &mut state,
            SessionEvent::Started {
                turn_id: id,
                input: Arc::new("question".into()),
            },
        );
        update_session(
            &mut state,
            SessionEvent::Text {
                turn_id: id,
                text: "answer".into(),
            },
        );
        assert!(state
            .blocks
            .pending()
            .iter()
            .any(crate::live_block::LiveBlock::is_streaming_assistant));
        assert_eq!(state.submission_policy(), Some(SubmissionPolicy::Queue));
    }

    #[test]
    fn queued_work_does_not_start_a_second_rendered_turn() {
        let mut state = test_state();
        let mut session = snapshot(ash_core::SessionIdentity::root(SessionId::new()));
        session.queued_turns = 1;
        state.view = Some(SessionView {
            session: Arc::new(session),
            collaboration: None,
        });
        assert_eq!(state.submission_policy(), Some(SubmissionPolicy::Queue));
        let (commands, _receiver) = tokio::sync::mpsc::channel(1);
        state.submission = Some(
            PendingSubmission::send(&commands, "next".into(), SubmissionPolicy::Queue).unwrap(),
        );
        finish_submission(&mut state, Ok(TurnId::new()));
        assert_eq!(state.displayed_turn_id(), None);
        assert!(state.blocks.pending().is_empty());
    }

    #[test]
    fn completion_preserves_a_pending_command_until_its_reply() {
        let mut state = test_state();
        let id = TurnId::new();
        state.track_turn(id);
        state.pending_action = Some(BackgroundAction::ListSessions);
        update_session(
            &mut state,
            SessionEvent::Finished {
                turn: settled_turn(id, "task"),
                summary: None,
            },
        );
        assert_eq!(state.submission_policy(), None);
        state.finish_background(BackgroundAction::ListSessions);
        assert_eq!(state.submission_policy(), Some(SubmissionPolicy::Start));
    }

    #[test]
    fn refresh_deadlines_stop_when_idle_and_resume_from_the_current_time() {
        let now = Instant::now();
        let mut schedule = RefreshSchedule::default();
        schedule.sync(false, false, now);
        assert_eq!(schedule.deadline(), None);
        schedule.sync(true, true, now);
        assert_eq!(schedule.deadline(), Some(now + TITLE_INTERVAL));
        schedule.sync(false, true, now + TITLE_INTERVAL);
        assert_eq!(schedule.deadline(), Some(now + STATUS_INTERVAL));
        schedule.sync(false, false, now + STATUS_INTERVAL);
        assert_eq!(schedule.deadline(), None);

        let later = now + Duration::from_secs(20);
        schedule.sync(true, true, later);
        assert_eq!(schedule.advance(later), (false, false));
        assert_eq!(schedule.deadline(), Some(later + TITLE_INTERVAL));
    }

    #[test]
    fn one_refresh_wakeup_coalesces_title_and_display_without_catching_up() {
        let now = Instant::now();
        let mut schedule = RefreshSchedule::default();
        schedule.sync(true, true, now);
        assert_eq!(schedule.advance(now + TITLE_INTERVAL), (true, false));
        let overdue = now + Duration::from_secs(5);
        assert_eq!(schedule.advance(overdue), (true, true));
        assert_eq!(schedule.advance(overdue), (false, false));
        assert_eq!(schedule.deadline(), Some(overdue + TITLE_INTERVAL));
    }

    #[test]
    fn partial_text_is_received_before_its_display_deadline_and_newlines_redraw() {
        let mut state = test_state();
        let turn_id = TurnId::new();
        state.queue_input(turn_id, "question".into());
        update_session(
            &mut state,
            SessionEvent::Started {
                turn_id,
                input: Arc::new("question".into()),
            },
        );
        let now = Instant::now();
        let mut schedule = RefreshSchedule::default();
        schedule.sync(false, state.needs_refresh(), now);
        let (plan, _) = update_session(
            &mut state,
            SessionEvent::Text {
                turn_id,
                text: "partial".into(),
            },
        );
        assert_eq!(plan, RenderPlan::None);
        assert!(state
            .blocks
            .pending()
            .iter()
            .any(crate::live_block::LiveBlock::is_streaming_assistant));
        assert_eq!(
            schedule.advance(now + STATUS_INTERVAL - Duration::from_millis(1)),
            (false, false)
        );
        let (plan, _) = update_session(
            &mut state,
            SessionEvent::Text {
                turn_id,
                text: "\n".into(),
            },
        );
        assert_eq!(plan, RenderPlan::Redraw);
        assert_eq!(schedule.advance(now + STATUS_INTERVAL), (false, true));
    }

    #[test]
    fn initial_empty_conversation_keeps_existing_terminal_history() {
        let mut state = test_state();
        state.welcome();
        state.blocks.mark_all_committed();
        let first = SessionId::new();

        assert_eq!(
            state.change_conversation(source(first, None), Conversation::new()),
            RenderPlan::Redraw
        );
        assert_eq!(state.session_id(), Some(first));
        assert!(state.blocks.pending().is_empty());

        let second = SessionId::new();
        assert_eq!(
            state.change_conversation(source(second, None), Conversation::new()),
            RenderPlan::Rebuild
        );
        assert_eq!(state.session_id(), Some(second));
        assert!(state.blocks.pending().is_empty());
    }

    #[test]
    fn restored_title_uses_session_metadata_after_compaction() {
        let mut conversation = Conversation::new();
        conversation.push(settled_turn(TurnId::new(), "original title"), None);
        conversation.compact("summary".into());
        conversation.push(settled_turn(TurnId::new(), "later input"), None);

        let mut state = test_state();
        state.change_conversation(
            source(SessionId::new(), Some("original title".into())),
            conversation,
        );
        assert_eq!(state.session_title(), Some("original title"));

        state.change_conversation(source(SessionId::new(), None), Conversation::new());
        assert_eq!(state.session_title(), None);
    }

    #[test]
    fn welcome_shows_provider_while_footer_shows_model_and_directory() {
        let mut state = test_state();
        state.model = "Coding Display".into();
        state.provider = "gateway".into();
        state.welcome();
        let frame = crate::viewport::render(&state, 100, 20);
        let rows = (0..frame.buffer.area.height)
            .map(|y| {
                (0..frame.buffer.area.width)
                    .map(|x| frame.buffer[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>();
        assert!(rows
            .iter()
            .any(|row| row.contains("model:     Coding Display")));
        assert!(rows.iter().any(|row| row.contains("provider:  gateway")));
        assert!(rows
            .iter()
            .any(|row| row.contains("Coding Display · /tmp/ash")));
        assert!(!rows.iter().any(|row| row.contains("gateway · openai")));
    }

    fn searchable_menus() -> [crate::menu::ComposerMenuState; 3] {
        use crate::{menu::ComposerMenuState, picker::SearchPicker};
        [
            ComposerMenuState::Models(SearchPicker::new(vec![crate::ModelOption {
                id: "gateway/alpha".into(),
                name: "中文 Alpha".into(),
                current: true,
                recent: false,
            }])),
            ComposerMenuState::Sessions(SearchPicker::new(vec![ash_core::SessionSummary {
                session_id: SessionId::new(),
                title: "中文 Alpha".into(),
                created_at: "2026-09-22".into(),
            }])),
            ComposerMenuState::ForkPoints(SearchPicker::new(vec![
                crate::fork_picker::ForkOption {
                    turn_id: TurnId::new(),
                    prompt: "中文 Alpha".into(),
                },
            ])),
        ]
    }

    #[test]
    fn every_picker_shows_search_and_empty_results_without_changing_draft() {
        for menu in searchable_menus() {
            let mut state = test_state();
            state.input.set_text("preserved draft");
            state.menu = menu;
            for ch in "zz".chars() {
                assert!(edit_picker_input(
                    &mut state.menu,
                    KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE)
                ));
            }
            let frame = crate::viewport::render(&state, 80, 20);
            let row = |y| {
                (0..80)
                    .map(|x| frame.buffer[(x, y)].symbol())
                    .collect::<String>()
            };
            assert!(row(0).contains("zz"));
            assert!(row(1).contains("No matches"));
            assert!(!row(0).contains("preserved draft"));
            assert!(state.menu.picker_is_visible());
            for _ in 0..2 {
                edit_picker_input(
                    &mut state.menu,
                    KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE),
                );
            }
            state.paste("中文\nALPHA");
            let frame = crate::viewport::render(&state, 80, 20);
            let text = frame
                .buffer
                .content
                .iter()
                .map(|cell| cell.symbol())
                .collect::<String>();
            assert!(text.contains("Alpha"));
            assert!(!text.contains("No matches"));
            assert_eq!(state.menu.search_input().unwrap().text(), "中文 ALPHA");
            state.menu.close_picker();
            assert_eq!(state.input.text(), "preserved draft");
        }
    }

    #[test]
    fn picker_query_supports_cursor_editing_and_empty_enter_does_not_close() {
        for menu in searchable_menus() {
            let mut state = test_state();
            state.menu = menu;
            state.paste("中X文");
            for code in [KeyCode::Home, KeyCode::Right, KeyCode::Delete] {
                assert!(edit_picker_input(
                    &mut state.menu,
                    KeyEvent::new(code, KeyModifiers::NONE)
                ));
            }
            assert_eq!(state.menu.search_input().unwrap().text(), "中文");
        }
        let mut picker = PickerState::<String>::default();
        assert!(matches!(
            picker_key_action(
                &mut picker,
                KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)
            ),
            Some(PickerAction::KeepOpen)
        ));
        assert!(matches!(
            picker_key_action(
                &mut picker,
                KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL)
            ),
            Some(PickerAction::Close)
        ));
    }

    #[test]
    fn whitespace_between_reads_does_not_add_rows_or_break_grouping() {
        let mut state = test_state();
        let read = |path: &str| {
            ash_core::Item::ToolCall(ash_core::ToolCall {
                id: ash_core::ToolCallId::from_provider(path),
                name: "read".into(),
                arguments: serde_json::json!({"path": path}),
                result: Ok("contents".into()),
            })
        };
        state.commit_step(&ash_core::Step {
            items: vec![
                read("router.rs"),
                ash_core::Item::Text("\n\n".into()),
                read("api.rs"),
            ],
        });
        let groups = crate::viewport::grouped_transcript(state.blocks.pending(), 79, false, None);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].buffer.area.height, 1);
        assert_eq!(groups[0].source.len(), 2);
    }

    #[test]
    fn whitespace_preview_is_removed_when_tools_start() {
        let mut state = test_state();
        state.text("\n\n");
        state.tool_started(
            ash_core::ToolCallId::from_provider("read"),
            "read".into(),
            serde_json::json!({"path": "api.rs"}),
        );
        assert_eq!(state.blocks.pending().len(), 1);
    }

    #[test]
    fn streamed_indentation_survives_until_nonblank_text_arrives() {
        let mut state = test_state();
        state.text("    ");
        state.text("let value = 1;\n");
        state.tool_started(
            ash_core::ToolCallId::from_provider("read"),
            "read".into(),
            serde_json::json!({"path": "api.rs"}),
        );

        let blocks = state.blocks.pending();
        assert_eq!(blocks.len(), 2);
        assert_eq!(
            blocks[0].render(79, false),
            crate::live_block::LiveBlock::assistant("    let value = 1;\n".into())
                .render(79, false)
        );
    }

    #[test]
    fn retry_discards_only_the_uncommitted_response_preview() {
        let mut state = test_state();
        let turn_id = TurnId::new();
        state.commit_input(turn_id, "hello");
        state.thinking("old thought");
        state.text("old answer");
        assert_eq!(state.blocks.pending().len(), 3);
        update_session(&mut state, SessionEvent::Retrying { turn_id });
        assert_eq!(state.blocks.pending().len(), 1);
        assert!(!state
            .blocks
            .pending()
            .iter()
            .any(crate::live_block::LiveBlock::is_running_reasoning));
        assert!(!state
            .blocks
            .pending()
            .iter()
            .any(crate::live_block::LiveBlock::is_streaming_assistant));
        assert_eq!(state.displayed_turn_id(), Some(turn_id));
        state.text("new answer");
        assert_eq!(state.blocks.pending().len(), 2);
    }

    #[test]
    fn derives_terminal_view_from_one_app_state() {
        let mut state = test_state();
        state.input.set_text("/");
        state.track_turn(TurnId::new());

        state.sync_menu();
        assert!(state.activity_header().is_some());
        let crate::menu::MenuView::Commands { items, .. } = state.menu.view() else {
            panic!("expected command completions");
        };
        assert_eq!(items.len(), 9);
    }

    #[test]
    fn cancellation_finishes_when_the_turn_finishes() {
        let mut state = test_state();
        let id = TurnId::new();
        state.track_turn(id);
        assert!(state.begin_cancellation());

        update_session(
            &mut state,
            SessionEvent::Finished {
                turn: settled_turn(id, "task"),
                summary: None,
            },
        );
        assert_eq!(state.submission_policy(), Some(SubmissionPolicy::Start));
        assert!(state.input.is_empty());
    }

    #[test]
    fn failed_cancellation_releases_the_request_and_preserves_the_live_turn() {
        let mut state = test_state();
        state.track_turn(TurnId::new());
        assert!(state.begin_cancellation());

        state.finish_command_failure();

        assert_eq!(state.suppressed_turn, None);
        assert_eq!(state.submission_policy(), Some(SubmissionPolicy::Queue));
    }

    #[test]
    fn child_work_keeps_refreshing_after_the_root_finishes() {
        let root = ash_core::SessionIdentity::root(SessionId::new());
        let mut state = test_state();
        let mut child = snapshot(root.child());
        child.pending_results = 1;
        let mut view = SessionView {
            session: Arc::new(snapshot(root)),
            collaboration: Some(ash_core::CollaborationView {
                lifecycle: CollaborationLifecycle::Open,
                agents: vec![ash_core::ChildView {
                    info: Arc::new(ash_core::ChildInfo {
                        identity: child.identity,
                        name: "worker".into(),
                        profile: "default".into(),
                    }),
                    session: Some(Arc::new(child)),
                }],
            }),
        };
        state.view = Some(view.clone());
        assert_eq!(state.submission_policy(), Some(SubmissionPolicy::Start));
        assert!(state.needs_refresh());
        Arc::make_mut(
            view.collaboration.as_mut().unwrap().agents[0]
                .session
                .as_mut()
                .unwrap(),
        )
        .pending_results = 0;
        state.view = Some(view);
        assert!(!state.needs_refresh());
    }

    #[test]
    fn changing_sources_replaces_child_rows_and_title() {
        let first = ash_core::SessionIdentity::root(SessionId::new());
        let second = ash_core::SessionIdentity::root(SessionId::new());
        let source = |identity: ash_core::SessionIdentity, name: &str| {
            let mut session = snapshot(identity);
            session.title = Some(name.into());
            let view = SessionView {
                session: Arc::new(session),
                collaboration: Some(ash_core::CollaborationView {
                    lifecycle: CollaborationLifecycle::Open,
                    agents: vec![ash_core::ChildView {
                        info: Arc::new(ash_core::ChildInfo {
                            identity: identity.child(),
                            name: name.into(),
                            profile: "default".into(),
                        }),
                        session: None,
                    }],
                }),
            };
            ViewSource::new(move || view.clone())
        };
        let mut state = test_state();
        state.select_session(source(first, "first"), Conversation::new());
        state.select_session(source(second, "second"), Conversation::new());
        assert_eq!(state.session_id(), Some(second.id()));
        assert_eq!(state.session_title(), Some("second"));
        let agents = &state
            .view
            .as_ref()
            .unwrap()
            .collaboration
            .as_ref()
            .unwrap()
            .agents;
        assert_eq!(agents.len(), 1);
        assert_eq!(agents[0].info.identity.parent_id(), Some(second.id()));
        assert_eq!(agents[0].info.name, "second");
    }

    #[test]
    fn activity_events_wait_for_the_scheduled_snapshot_refresh() {
        let mut state = test_state();
        let id = TurnId::new();
        state.queue_input(id, "question".into());
        update_session(
            &mut state,
            SessionEvent::Started {
                turn_id: id,
                input: Arc::new("question".into()),
            },
        );
        for event in [
            SessionEvent::Activity {
                turn_id: id,
                activity: ash_core::TurnActivity::default(),
            },
            SessionEvent::Context {
                turn_id: id,
                tokens: 500,
                limit: 1_000,
            },
        ] {
            let (plan, _) = update_session(&mut state, event);
            assert_eq!(plan, RenderPlan::None);
        }
    }

    #[test]
    fn automatic_result_start_and_recovery_preserve_the_composer_draft() {
        let identity = ash_core::SessionIdentity::root(SessionId::new());
        let id = TurnId::new();
        let input = Arc::new(ash_core::SessionInput::ChildResult {
            agent: "worker".into(),
            result: ash_core::SessionOutput::from_result(
                ash_core::DeliveryId {
                    session: identity.child().id(),
                    sequence: 1,
                },
                TurnId::new(),
                &ash_core::TurnResult::Stopped(ash_core::StopReason::EndTurn),
                Some("completed task"),
            ),
        });
        let mut state = test_state();
        state.input.set_text("next draft");
        state.input.move_left();
        let cursor = state.input.cursor();
        update_session(
            &mut state,
            SessionEvent::Started {
                turn_id: id,
                input: input.clone(),
            },
        );
        assert_eq!(state.input.text(), "next draft");
        assert_eq!(state.input.cursor(), cursor);
        assert_eq!(state.displayed_turn_id(), Some(id));
        assert!(state.inputs.is_empty());

        let mut snapshot = snapshot(identity);
        snapshot.phase = SessionPhase::Running {
            turn_id: id,
            activity: Default::default(),
        };
        snapshot.current_input = Some(Arc::new(ash_core::AcceptedInput {
            id,
            input: (*input).clone(),
        }));
        let mut recovered = test_state();
        recovered.input.set_text("next draft");
        recovered.input.move_left();
        recovered.recover_session(Conversation::new(), &snapshot);
        assert_eq!(recovered.input.text(), "next draft");
        assert_eq!(recovered.input.cursor(), cursor);
        assert_eq!(recovered.displayed_turn_id(), Some(id));
        let blocks = recovered.blocks.pending().len();
        update_session(&mut recovered, SessionEvent::Started { turn_id: id, input });
        assert_eq!(recovered.blocks.pending().len(), blocks);
    }

    #[test]
    fn recovering_settled_history_ignores_delayed_turn_events() {
        let mut state = test_state();
        let turn = settled_turn(TurnId::new(), "question");
        state.queue_input(turn.id, "question".into());
        update_session(
            &mut state,
            SessionEvent::Started {
                turn_id: turn.id,
                input: Arc::new("question".into()),
            },
        );
        let mut conversation = Conversation::new();
        conversation.push(Arc::clone(&turn), None);
        state.recover_session(
            conversation,
            &snapshot(ash_core::SessionIdentity::root(SessionId::new())),
        );
        assert_eq!(state.submission_policy(), Some(SubmissionPolicy::Start));
        for event in [
            SessionEvent::Started {
                turn_id: turn.id,
                input: Arc::new("question".into()),
            },
            SessionEvent::Finished {
                turn: Arc::clone(&turn),
                summary: None,
            },
        ] {
            let (plan, _) = update_session(&mut state, event);
            assert_eq!(plan, RenderPlan::None);
        }
        assert_eq!(state.conversation.turns().len(), 1);
        assert_eq!(state.submission_policy(), Some(SubmissionPolicy::Start));
    }

    #[test]
    fn queued_inputs_are_displayed_by_their_turn_id() {
        let mut state = test_state();
        let first = TurnId::new();
        let second = TurnId::new();
        state.queue_input(first, "first".to_string());
        state.queue_input(second, "second".to_string());

        assert_eq!(state.input(first), Some("first"));
        assert_eq!(state.finish_turn(first).as_deref(), Some("first"));
        assert_eq!(state.finish_turn(second).as_deref(), Some("second"));
        assert!(state.inputs.is_empty());
    }

    #[test]
    fn recovery_uses_the_history_phase_when_the_live_snapshot_has_advanced() {
        let mut state = test_state();
        let identity = ash_core::SessionIdentity::root(SessionId::new());
        let turn = settled_turn(TurnId::new(), "question");
        state.queue_input(turn.id, "question".into());
        update_session(
            &mut state,
            SessionEvent::Started {
                turn_id: turn.id,
                input: Arc::new("question".into()),
            },
        );
        state.input.set_text("next draft");
        state.input.move_left();
        let cursor = state.input.cursor();
        let mut history_snapshot = snapshot(identity);
        history_snapshot.phase = ash_core::SessionPhase::Running {
            turn_id: turn.id,
            activity: ash_core::TurnActivity::default(),
        };
        let mut live = snapshot(identity);
        live.last_turn = Some(turn.id);
        state.view = Some(SessionView {
            session: Arc::new(live),
            collaboration: None,
        });
        state.recover_session(Conversation::new(), &history_snapshot);
        assert_eq!(state.input.text(), "next draft");
        assert_eq!(state.input.cursor(), cursor);
        assert_eq!(state.displayed_turn_id(), Some(turn.id));
        update_session(
            &mut state,
            SessionEvent::Finished {
                turn,
                summary: None,
            },
        );
        assert_eq!(state.conversation.turns().len(), 1);
        assert_eq!(state.submission_policy(), Some(SubmissionPolicy::Start));
    }

    fn settled_turn(id: TurnId, input: &str) -> Arc<ash_core::Turn> {
        Arc::new(ash_core::Turn {
            id,
            input: Input::user(input).into(),
            steps: Vec::new(),
            result: ash_core::TurnResult::Stopped(ash_core::StopReason::EndTurn),
            stats: ash_core::TurnStats::default(),
        })
    }

    #[test]
    fn completion_notification_requires_an_unfocused_idle_queue_and_live_success() {
        let mut state = test_state();
        let id = TurnId::new();
        let event = SessionEvent::Finished {
            turn: settled_turn(id, "task"),
            summary: None,
        };
        state.queue_input(id, "task".into());
        state.track_turn(id);
        assert!(!state.should_notify_completion(&event));
        state.terminal_focused = false;
        assert!(state.should_notify_completion(&event));

        let next = TurnId::new();
        state.queue_input(next, "follow up".into());
        assert!(!state.should_notify_completion(&event));
        state.finish_turn(next);

        let (commands, _receiver) = tokio::sync::mpsc::channel(1);
        state.submission = Some(
            PendingSubmission::send(&commands, "follow up".into(), SubmissionPolicy::Queue)
                .unwrap(),
        );
        assert!(!state.should_notify_completion(&event));
        state.submission = None;

        for result in [
            ash_core::TurnResult::Cancelled,
            ash_core::TurnResult::Failed("failed".into()),
            ash_core::TurnResult::Truncated,
            ash_core::TurnResult::Stopped(ash_core::StopReason::MaxTokens),
        ] {
            let mut turn = (*settled_turn(id, "task")).clone();
            turn.result = result;
            assert!(!state.should_notify_completion(&SessionEvent::Finished {
                turn: Arc::new(turn),
                summary: None,
            }));
        }
        state.begin_cancellation();
        assert!(!state.should_notify_completion(&event));
        state.suppressed_turn = None;
        assert!(!state.should_notify_completion(&SessionEvent::Finished {
            turn: settled_turn(next, "stale"),
            summary: None,
        }));

        assert!(state.should_notify_completion(&event));
        update_session(&mut state, event.clone());
        // Duplicate completion or restored history cannot notify again.
        assert!(!state.should_notify_completion(&event));
    }

    #[test]
    fn ignores_events_for_an_untracked_turn() {
        let mut state = test_state();
        let tracked = TurnId::new();
        let stale = TurnId::new();
        state.track_turn(tracked);
        let blocks = state.blocks.pending().len();

        let (plan, action) = update_session(
            &mut state,
            SessionEvent::Text {
                turn_id: stale,
                text: "stale".to_string(),
            },
        );

        assert_eq!(plan, RenderPlan::None);
        assert_eq!(action, LoopAction::Continue);
        assert_eq!(state.blocks.pending().len(), blocks);
        assert!(state.conversation.turns().is_empty());
    }

    #[test]
    fn accepts_a_finished_turn_when_started_was_missed() {
        let mut state = test_state();
        let id = TurnId::new();
        state.queue_input(id, "hello".to_string());

        let (_, action) = update_session(
            &mut state,
            SessionEvent::Finished {
                turn: settled_turn(id, "hello"),
                summary: None,
            },
        );

        assert_eq!(action, LoopAction::Continue);
        assert_eq!(state.conversation.turns().len(), 1);
        assert!(!state.inputs.contains_key(&id));
    }

    #[test]
    fn finished_turn_does_not_project_an_already_committed_step_twice() {
        let mut state = test_state();
        let id = TurnId::new();
        let step = Arc::new(ash_core::Step {
            items: vec![ash_core::Item::Text("answer".to_string())],
        });
        state.queue_input(id, "question".to_string());
        update_session(
            &mut state,
            SessionEvent::Started {
                turn_id: id,
                input: Arc::new("question".into()),
            },
        );

        let (plan, _) = update_session(
            &mut state,
            SessionEvent::StepCommitted {
                turn_id: id,
                index: 0,
                step: Arc::clone(&step),
            },
        );
        assert_eq!(plan, RenderPlan::Commit);
        assert_eq!(state.turn.committed_steps, 1);
        // Model the successful RenderPlan::Commit before receiving completion.
        state.blocks.mark_all_committed();
        let blocks = state.blocks.pending().len();

        let turn = Arc::new(ash_core::Turn {
            id,
            input: Input::user("question").into(),
            steps: vec![step],
            result: ash_core::TurnResult::Stopped(ash_core::StopReason::EndTurn),
            stats: ash_core::TurnStats::default(),
        });
        let (plan, _) = update_session(
            &mut state,
            SessionEvent::Finished {
                turn,
                summary: None,
            },
        );

        assert_eq!(plan, RenderPlan::Commit);
        assert_eq!(
            state.blocks.pending().len(),
            blocks + 1,
            "only the footer is new"
        );
        assert_eq!(state.turn.committed_steps, 0);
    }

    #[test]
    fn finished_turn_projects_a_missed_committed_step() {
        let mut state = test_state();
        let id = TurnId::new();
        state.queue_input(id, "question".to_string());
        update_session(
            &mut state,
            SessionEvent::Started {
                turn_id: id,
                input: Arc::new("question".into()),
            },
        );
        let blocks = state.blocks.pending().len();
        let turn = Arc::new(ash_core::Turn {
            id,
            input: Input::user("question").into(),
            steps: vec![Arc::new(ash_core::Step {
                items: vec![ash_core::Item::Text("answer".to_string())],
            })],
            result: ash_core::TurnResult::Stopped(ash_core::StopReason::EndTurn),
            stats: ash_core::TurnStats::default(),
        });

        let (plan, _) = update_session(
            &mut state,
            SessionEvent::Finished {
                turn,
                summary: None,
            },
        );

        assert_eq!(plan, RenderPlan::Commit);
        assert_eq!(state.blocks.pending().len(), blocks + 2);
    }

    #[test]
    fn automatic_compaction_rebuilds_from_the_reduced_conversation() {
        let mut state = test_state();
        let old = settled_turn(TurnId::new(), "old");
        state.conversation.push(Arc::clone(&old), None);
        let id = TurnId::new();
        state.queue_input(id, "new".to_string());
        update_session(
            &mut state,
            SessionEvent::Started {
                turn_id: id,
                input: Arc::new("question".into()),
            },
        );

        let (plan, _) = update_session(
            &mut state,
            SessionEvent::Finished {
                turn: settled_turn(id, "new"),
                summary: Some("old summary".to_string()),
            },
        );

        assert_eq!(plan, RenderPlan::Rebuild);
        assert_eq!(state.conversation.summary(), Some("old summary"));
        assert_eq!(state.conversation.turns().len(), 1);
        assert_eq!(state.conversation.turns()[0].id, id);
        assert_eq!(Arc::strong_count(&old), 1);
    }

    #[test]
    fn discarded_turn_does_not_restore_input_after_a_step_was_committed() {
        let mut state = test_state();
        let id = TurnId::new();
        state.queue_input(id, "do not retry".to_string());
        update_session(
            &mut state,
            SessionEvent::Started {
                turn_id: id,
                input: Arc::new("question".into()),
            },
        );
        update_session(
            &mut state,
            SessionEvent::StepCommitted {
                turn_id: id,
                index: 0,
                step: Arc::new(ash_core::Step {
                    items: vec![ash_core::Item::Text("durable".to_string())],
                }),
            },
        );

        let (plan, _) = update_session(
            &mut state,
            SessionEvent::Discarded {
                turn_id: id,
                error: None,
            },
        );

        assert_eq!(plan, RenderPlan::Redraw);
        assert!(state.input.text().is_empty());
        assert_eq!(state.turn.committed_steps, 0);
    }

    #[test]
    fn ignores_a_finished_turn_after_session_state_was_replaced() {
        let mut state = test_state();

        let (plan, action) = update_session(
            &mut state,
            SessionEvent::Finished {
                turn: settled_turn(TurnId::new(), "old"),
                summary: None,
            },
        );

        assert_eq!(plan, RenderPlan::None);
        assert_eq!(action, LoopAction::Continue);
        assert!(state.conversation.turns().is_empty());
    }

    #[test]
    fn discarded_storage_failure_restores_input_and_surfaces_the_error() {
        let mut state = test_state();
        let id = TurnId::new();
        state.queue_input(id, "retry this".to_string());
        state.track_turn(id);
        let (plan, action) = update_session(
            &mut state,
            SessionEvent::Discarded {
                turn_id: id,
                error: Some("disk full".to_string()),
            },
        );

        assert_eq!(action, LoopAction::Continue);
        assert_eq!(plan, RenderPlan::Rebuild.merge(RenderPlan::Commit));
        assert_eq!(state.input.text(), "retry this");
        assert_eq!(state.submission_policy(), Some(SubmissionPolicy::Start));
    }

    #[test]
    fn escape_cancels_a_running_turn_even_with_a_draft() {
        let mut state = test_state();
        state.track_turn(TurnId::new());
        state.input.set_text("keep this draft");
        let escape = KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);

        assert!(is_cancel_key(&state, &escape));
        assert_eq!(state.input.text(), "keep this draft");
    }

    #[test]
    fn ctrl_c_clears_cancels_or_exits_without_inserting_a_character() {
        // With a draft, Ctrl+C clears the input.
        assert_eq!(ctrl_c_action(false, false), CtrlCAction::ClearInput);
        assert_eq!(ctrl_c_action(false, true), CtrlCAction::ClearInput);
        // While a turn is running and the composer is empty, Ctrl+C cancels
        // the turn instead of inserting a literal 'c'.
        assert_eq!(ctrl_c_action(true, true), CtrlCAction::CancelTurn);
        // Compacting or cancelling is busy but not interruptible: empty Ctrl+C exits.
        assert_eq!(ctrl_c_action(true, false), CtrlCAction::Exit);
    }

    #[test]
    fn unavailable_input_is_blocked_without_changing_the_draft() {
        let mut state = test_state();
        state.track_turn(TurnId::new());
        state.input.set_text("/new");

        let policy = state.submission_policy().unwrap();
        let parsed = slash_command::parse(state.input.text());
        assert!(submission_is_blocked(policy, &parsed));
        assert_eq!(state.input.text(), "/new");

        let parsed = slash_command::parse("/status");
        assert!(submission_is_blocked(policy, &parsed));

        let parsed = slash_command::parse("/missing");
        assert!(submission_is_blocked(policy, &parsed));

        let parsed = slash_command::parse("queue another turn");
        assert!(!submission_is_blocked(policy, &parsed));

        let parsed = slash_command::parse("/exit");
        assert!(!submission_is_blocked(policy, &parsed));

        assert!(state.begin_cancellation());
        assert_eq!(state.submission_policy(), None);
        assert_eq!(state.input.text(), "/new");
    }

    #[tokio::test]
    async fn confirmed_input_returns_the_controller_rejection() {
        let (commands, mut incoming) = tokio::sync::mpsc::channel(1);
        let mut submission = PendingSubmission::send(
            &commands,
            "change direction".into(),
            SubmissionPolicy::Start,
        )
        .unwrap();

        let Some(UiCommand::Submit { input, reply }) = incoming.recv().await else {
            panic!("expected submit command");
        };
        assert_eq!(input, "change direction");
        reply
            .send(Err(UiError::Agent(AshError::Session(
                SessionError::InactiveTurn,
            ))))
            .unwrap();

        let error = submission.wait().await.unwrap_err();
        assert_eq!(error.to_string(), SessionError::InactiveTurn.to_string());
    }

    #[tokio::test]
    async fn pending_submission_keeps_event_backpressure_from_blocking_confirmation() {
        let (commands, mut incoming) = tokio::sync::mpsc::channel(1);
        let (outgoing, mut events) = tokio::sync::mpsc::channel(1);
        outgoing.send(()).await.unwrap();
        let turn_id = TurnId::new();
        let controller = tokio::spawn(async move {
            outgoing.send(()).await.unwrap();
            let Some(UiCommand::Submit { reply, .. }) = incoming.recv().await else {
                panic!("expected submission");
            };
            reply.send(Ok(turn_id)).unwrap();
        });
        let mut submission = Some(
            PendingSubmission::send(&commands, "hello".into(), SubmissionPolicy::Start).unwrap(),
        );
        let confirmed = tokio::time::timeout(Duration::from_secs(1), async {
            loop {
                tokio::select! {
                    biased;
                    result = submission_result(&mut submission) => break result.unwrap(),
                    Some(()) = events.recv() => {}
                }
            }
        })
        .await
        .unwrap();
        assert_eq!(confirmed, turn_id);
        controller.await.unwrap();
    }

    #[test]
    fn submission_confirmation_preserves_the_next_draft() {
        let (commands, _incoming) = tokio::sync::mpsc::channel(1);
        let mut state = test_state();
        state.submission = Some(
            PendingSubmission::send(&commands, "submitted".into(), SubmissionPolicy::Start)
                .unwrap(),
        );
        state.input.set_text("next draft");
        let turn_id = TurnId::new();
        let (_, action) = finish_submission(&mut state, Ok(turn_id));
        assert_eq!(action, LoopAction::ResetTimers);
        assert_eq!(state.input.text(), "next draft");
        assert_eq!(state.input(turn_id), Some("submitted"));
        assert!(state.submission.is_none());
    }

    #[test]
    fn late_submission_confirmation_does_not_repeat_started_or_finished_inputs() {
        for finished in [false, true] {
            let (commands, _incoming) = tokio::sync::mpsc::channel(1);
            let mut state = test_state();
            state.submission = Some(
                PendingSubmission::send(&commands, "submitted".into(), SubmissionPolicy::Start)
                    .unwrap(),
            );
            let id = TurnId::new();
            update_session(
                &mut state,
                SessionEvent::Started {
                    turn_id: id,
                    input: Arc::new("submitted".into()),
                },
            );
            if finished {
                update_session(
                    &mut state,
                    SessionEvent::Finished {
                        turn: settled_turn(id, "submitted"),
                        summary: None,
                    },
                );
            }
            state.input.set_text("next draft");
            let blocks = state.blocks.pending().len();
            let (_, action) = finish_submission(&mut state, Ok(id));
            assert_eq!(action, LoopAction::Continue);
            assert_eq!(state.blocks.pending().len(), blocks);
            assert_eq!(state.input.text(), "next draft");
            assert_eq!(state.displayed_turn_id(), (!finished).then_some(id));
            assert_eq!(state.input(id), (!finished).then_some("submitted"));
        }
    }

    #[test]
    fn submission_rejects_a_full_command_queue_without_waiting() {
        let (commands, _incoming) = tokio::sync::mpsc::channel(1);
        commands.try_send(UiCommand::Cancel).unwrap();
        assert!(matches!(
            PendingSubmission::send(&commands, "hello".into(), SubmissionPolicy::Start),
            Err(UiError::CommandQueueFull)
        ));
    }

    #[test]
    fn modified_enter_inserts_a_newline() {
        assert!(inserts_newline(&KeyEvent::new(
            KeyCode::Enter,
            KeyModifiers::SHIFT
        )));
        assert!(inserts_newline(&KeyEvent::new(
            KeyCode::Enter,
            KeyModifiers::ALT
        )));
        assert!(inserts_newline(&KeyEvent::new(
            KeyCode::Char('j'),
            KeyModifiers::CONTROL
        )));
        assert!(!inserts_newline(&KeyEvent::new(
            KeyCode::Enter,
            KeyModifiers::NONE
        )));
    }
}
