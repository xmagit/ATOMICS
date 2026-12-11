//! Simple mode (`[ui] mode = "simple"`): a chat-first window for people new to ATOMICS. The chief's conversation
//! is the centre; the plans are a list on the left, like conversations, each with its state; the right shows the
//! selected plan's work: what needs the user, as actions, and the [`flow`](crate::flow) of its tasks with what
//! passes between them ([`traffic`](crate::traffic)), or, switched beside it, the board's History as a run log
//! ([`run_log`](crate::run_log)). Every full feature stays one click away: a task's diff in
//! the existing diff view, its agent's terminal, the full board, and the full window itself.
//!
//! The host's `[ui] mode` says what its windows open in; each client may switch for itself ([`Client::mode`]),
//! which the platform keeps on its own side and never writes to the host's config. Nothing here decides a
//! permission or an approval on its own: the cards draw the same banner and send the same commands as the full
//! window ([`approvals::banner`], [`Command::ApproveAndStartPlan`], the notebook relay's decisions).
//!
//! [`approvals::banner`]: crate::approvals::banner

use std::sync::Arc;

use atomics_core::approvals::{FolderAccess, FolderTrustDecision};
use atomics_core::config::UiMode;
use atomics_core::plan::{PlanStatus, TaskStatus};
use atomics_core::session::AgentStatus;
use atomics_core::trace::{TraceOp, TurnRole};
use egui::emath::GuiRounding;
use egui::{Align2, Color32, Rect, RichText, Sense, Stroke, StrokeKind, pos2, vec2};

use crate::flow::{self, Flow, FlowState, Live, font};
use crate::terminal::Metrics;
use crate::terminal_surface::TerminalSurface;
use crate::theme::{Palette, lerp};
use crate::traffic::{Observed, Traffic};
use crate::working;
use crate::{Backend, Client, Command, FolderTrustRow, PlanState, PreviewStatus, SessionRow, approvals, icons, touch};
use look::Weight;

/// The plans rail's width, the top bar's height, and below which widths the window drops the rail and then shows
/// one of the chief and the work at a time.
pub const RAIL: f32 = 248.0;
pub const TOP: f32 = 44.0;
pub const RAIL_MIN: f32 = 1000.0;
pub const SPLIT_MIN: f32 = 700.0;

/// What the work panel shows: the flow, or one click away from it a task's diff, an agent's terminal or the full
/// board.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Work {
    #[default]
    Flow,
    /// The diff the window's diff target names: the task's whose diff was opened.
    Diff,
    /// An agent's terminal, by session id.
    Terminal(String),
    /// The plan's tasks as calm cards by status, with the board's own actions.
    Board,
    /// The ticket system: signing in, finding and reading tickets, and planning from them, as the Tickets panel does.
    Tickets,
}

impl Work {
    /// One of the work's tabs, rather than something opened from one.
    pub fn tab(&self) -> bool {
        matches!(self, Work::Flow | Work::Board | Work::Tickets)
    }
}

impl State {
    /// Shows `work`, which a view that is no tab is left for again ([`State::leave`]).
    pub fn show(&mut self, work: Work) {
        if !work.tab() && self.work.tab() {
            self.back = self.work.clone();
        }
        self.work = work;
        self.pane = Pane::Work;
        self.chat_focus = false;
    }

    /// Back from a diff or a terminal to the tab it was opened from.
    pub fn leave(&mut self) {
        if !self.work.tab() {
            self.work = std::mem::take(&mut self.back);
        }
    }
}

/// One pane at a time: on a phone, and in a window too narrow for both.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Pane {
    #[default]
    Chief,
    Work,
    Plans,
}

/// What one client holds of the simple view.
#[derive(Debug, Clone, Default)]
pub struct State {
    pub flow: FlowState,
    pub traffic: Traffic,
    pub work: Work,
    /// What the Work tab shows of the board: its live flow, its notebook or its history.
    pub face: board_history::Face,
    /// What the History holds open and the pair it lists.
    pub run: board_history::View,
    /// The chief's terminal shows in place of its conversation.
    pub chief_terminal: bool,
    pub chat_focus: bool,
    /// The chief's share of the space beside Work in this window.
    chat_fraction: Option<f32>,
    switch_chief: Option<(String, atomics_core::projection::ChiefSelection)>,
    pub linear_team: String,
    /// What is typed to the chief.
    pub composer: String,
    /// The box to write to the chief takes the keyboard when it is next drawn.
    pub focus_composer: bool,
    /// The pane on screen where only one fits.
    pub pane: Pane,
    /// The rows last drawn, by task id with their status: what the user saw.
    pub shown: Vec<(String, TaskStatus)>,
    /// Answers being typed to agents' questions, by session id.
    pub answers: std::collections::HashMap<String, String>,
    /// The task whose diff the work shows, by id.
    pub diff_task: Option<String>,
    /// The tab a diff or a terminal was opened from, which its "‹" goes back to.
    pub back: Work,
    /// What the user sent the chief that its conversation does not show yet, oldest first.
    pub outbox: Vec<Outgoing>,
    /// When this client first saw the chief starting, by its clock.
    pub chief_starting: Option<f64>,
    /// The plan whose Needs you inbox is expanded.
    pub inbox: Option<String>,
    pub plan_query: String,
    /// A ticket action may be acknowledged before its board is published.
    pub(crate) ticket_plan: Option<String>,
    /// The last board viewed, so its final frame stays on screen when it closes.
    last_plan: Option<(String, PlanStatus)>,
    /// A board explicitly selected from the plan browser.
    chat_plan: Option<String>,
    past_chat: Option<history::Chat>,
    chat_id: Option<String>,
    /// The chief's thread that what shows belongs to.
    provider_chat: String,
    /// Chats not sent yet, and the thread each joins where it does not start one of its own.
    joins: std::collections::HashMap<String, String>,
    /// Chats not sent yet, and the chief each was given to start with where it starts a thread of its own.
    chat_chiefs: std::collections::HashMap<String, atomics_core::projection::ChiefSelection>,
    /// The thread that showed before the chat that shows now.
    before_chat: String,
    /// The thread whose chief was asked to start for what waits.
    started: Option<String>,
    sessions: Vec<String>,
    /// Chats closed in this window: they leave the rail and stay in the history.
    dismissed: std::collections::HashSet<String>,
    /// Since when the chief's terminal has seemed to ask something, by this client's clock.
    asking_since: Option<f64>,
    /// A status change can outrun the first message in the transcript.
    welcome_after: Option<(String, f64)>,
    /// What the chief's column showed last, and since when: a change is logged, to find what flashes.
    column: Option<(Column, f64)>,
    restored_session: bool,
    session_titles: std::collections::HashMap<String, String>,
    conversation: Option<Conversation>,
    transcript: TranscriptRows,
    plan_dialog: Option<new_plan::Dialog>,
    approving: Option<(String, f64)>,
    drafts: std::collections::HashMap<String, String>,
    /// Reveal the inbox after a click on the top bar, even if the flow has scrolled.
    pub reveal_inbox: bool,
    /// The tabs head the work, where the top bar does not have them (a narrow window, a phone).
    pub tabs_in_header: bool,
    /// The task read in full, by id, over whatever shows.
    pub task_open: Option<String>,
    /// The task whose long brief shows whole, by id.
    pub brief_open: Option<String>,
    /// The project explicitly picked for messages in this window.
    pub project: Option<std::path::PathBuf>,
    /// Each working agent's status line, as this client counts on from its last reading.
    pub working: crate::working::Working,
    /// The setup page is open.
    pub setup_open: bool,
    pub systems_open: bool,
}

/// What a working session's line shows now, counted on from its last reading; `None` unless it works.
fn working_now(session: &SessionRow, backend: &dyn Backend, client: &mut Client, now: f64) -> Option<working::Shown> {
    if session.status != AgentStatus::Working {
        return None;
    }
    let reduce = reduce_motion(backend, client);
    let activity = session.activity.as_ref();
    let live = activity.and_then(|a| a.live.as_ref());
    let since = activity.and_then(|a| a.since);
    let host_now = backend.trace_now_ms() / 1000;
    client.simple.working.shown(&session.id, live, since, host_now, now, reduce)
}

/// Redraws on the working line's beat while something works: the spinner's step and the timer; under reduced motion
/// once a second, for the timer alone; while a count climbs or a verb fades, every frame.
fn working_beat(ui: &egui::Ui, client: &Client, reduce: bool, now: f64) {
    if !reduce && client.simple.working.climbing(now) {
        ui.ctx().request_repaint_after(crate::status::MOTION_STEP);
    } else if reduce {
        ui.ctx().request_repaint_after(std::time::Duration::from_secs(1));
    } else {
        ui.ctx().request_repaint_after(working::TICK);
    }
}

/// The project the user picked for messages in the composer's menu, while it is open; none by default.
fn picked_project(repos: &[std::path::PathBuf], state: &State) -> Option<std::path::PathBuf> {
    state.project.clone().filter(|project| repos.contains(project))
}

/// A message as the chief gets it: with the project it is about first, where several are open.
pub fn about_project(text: &str, project: Option<&std::path::Path>, open: usize) -> String {
    match project.and_then(|p| p.file_name()) {
        Some(name) if open > 1 => format!("In {}: {text}", name.to_string_lossy()),
        _ => text.to_string(),
    }
}

/// The repository the next message is about, inside the workspace menu.
fn message_projects(ui: &mut egui::Ui, backend: &dyn Backend, client: &mut Client) {
    let projects = backend.repos();
    if projects.len() < 2 {
        return;
    }
    let current = picked_project(&projects, &client.simple);
    ui.label(
        RichText::new("Send messages to").font(font(12.0)).color(client.palette.simple_text(client.palette.muted, 7.2)),
    );
    for project in projects {
        let name =
            project.file_name().map_or_else(|| backend.display(&project), |name| name.to_string_lossy().into_owned());
        if ui
            .selectable_label(Some(&project) == current.as_ref(), name)
            .on_hover_text(backend.display(&project))
            .clicked()
        {
            client.simple.project = Some(project);
            ui.close();
        }
    }
    ui.separator();
}

/// What this client shows: its own choice, else what the host's windows open in.
pub fn mode(backend: &dyn Backend, client: &Client) -> UiMode {
    client.mode.unwrap_or(backend.ui_config().mode)
}

/// Whether this client draws the simple view.
pub fn on(backend: &dyn Backend, client: &Client) -> bool {
    mode(backend, client) == UiMode::Simple
}

/// Switches this client alone: its choice is the host's own mode again when it matches, so a later change of
/// the host's `[ui] mode` reaches it. It keeps the place: the full window opens on the plan's board with the task
/// open, or on its diff or terminal; simple mode comes back to that plan, task and diff.
pub fn switch(backend: &dyn Backend, client: &mut Client, mode: UiMode) {
    if mode == self::mode(backend, client) {
        return;
    }
    match mode {
        UiMode::Full => to_full(backend, client),
        UiMode::Simple => to_simple(backend, client),
    }
    client.mode = (mode != backend.ui_config().mode).then_some(mode);
}

/// The other mode, for the shortcut ([`chord`]).
pub fn toggle(backend: &dyn Backend, client: &mut Client) {
    let other = if on(backend, client) { UiMode::Full } else { UiMode::Simple };
    switch(backend, client, other);
}

/// The shortcut that switches modes, on every client: Command+Shift+L on a Mac; Ctrl+Alt+Shift+L elsewhere, where
/// Ctrl+Shift+L is the steer bar's.
pub fn chord(os: egui::os::OperatingSystem) -> egui::KeyboardShortcut {
    let text = if crate::window_keys::command_chords(os) { "cmd+shift+l" } else { "cmd+alt+l" };
    crate::keys::shortcut_for_os(text, os).expect("a valid chord")
}

/// Takes the mode's chord from this frame's input: exactly its modifiers, before a `[keys]` binding that egui would
/// match whatever else is held. Ctrl+Shift+L still switches where nothing else takes it.
pub fn take_chord(ctx: &egui::Context) -> bool {
    let chord = chord(ctx.os());
    ctx.input_mut(|input| crate::keys::consume_chord(input, &chord))
}

/// What [`take_chord`] leaves to a `[keys]` binding of the same chord, once those had their turn.
pub fn take_plain_chord(ctx: &egui::Context) -> bool {
    let modifiers = egui::Modifiers::COMMAND | egui::Modifiers::SHIFT;
    ctx.input_mut(|input| input.consume_shortcut(&egui::KeyboardShortcut::new(modifiers, egui::Key::L)))
}

fn to_full(backend: &dyn Backend, client: &mut Client) {
    // A standalone conversation has no board. Opening the fallback plan here would also
    // switch the active chief and send the next message to a different conversation.
    if client.simple.chat_id.is_some() {
        crate::home::new_work(backend, client);
        return;
    }
    let Some(index) = displayed_plan(backend, client) else { return };
    let Some(row) = backend.plan_row(index) else { return };
    client.send(if row.status == PlanStatus::Open {
        Command::ShowPlan(index)
    } else {
        Command::ViewPlanHistory(index)
    });
    for task in client.simple.flow.selected.clone() {
        client.expanded_tasks.insert((row.id.clone(), task));
    }
    match client.simple.work.clone() {
        Work::Diff => {
            client.send(Command::SetPanel(crate::PanelMode::Diff));
            client.send(Command::OpenDiff);
        }
        Work::Terminal(session) if !session.is_empty() => {
            client.send(Command::Activate { session, open_diff: false });
        }
        _ => {
            client.send(Command::SetPanel(crate::PanelMode::Plan));
            client.send(Command::OpenDiff);
        }
    }
}

fn to_simple(backend: &dyn Backend, client: &mut Client) {
    let hints = backend.view_hints();
    let sessions = backend.sessions();
    let selected = hints.plan_view.then(|| backend.plan_row(hints.selected_plan)).flatten().filter(shown);
    // Pro may have changed boards while Simple was hidden, even on the same chief thread.
    if let Some(row) = &selected
        && draft_scope(client).as_ref() != Some(&row.id)
    {
        open_plan(backend, client, hints.selected_plan);
    }
    let task = hints
        .active
        .as_ref()
        .and_then(|id| sessions.iter().find(|s| &s.id == id))
        .and_then(|s| s.task.clone())
        .filter(|link| selected.as_ref().is_none_or(|row| row.id == link.plan));
    client.simple.diff_task = None;
    client.simple.work = Work::Flow;
    if let Some(link) = &task {
        client.simple.flow.selected = std::iter::once(link.task.clone()).collect();
    }
    if hints.diff_open && hints.panel == crate::PanelMode::Diff && hints.diff_target.is_some() {
        client.simple.work = Work::Diff;
        client.simple.back = Work::Flow;
        client.simple.diff_task = task.map(|link| link.task);
    }
    client.simple.pane = Pane::Work;
}

/// How a client keeps its own choice: `simple`, `full`, or empty for the host's.
pub fn mode_name(mode: Option<UiMode>) -> &'static str {
    match mode {
        Some(UiMode::Simple) => "simple",
        Some(UiMode::Full) => "full",
        None => "",
    }
}

/// A choice a client kept ([`mode_name`]); anything else is the host's.
pub fn named_mode(name: &str) -> Option<UiMode> {
    match name.trim() {
        "simple" => Some(UiMode::Simple),
        "full" => Some(UiMode::Full),
        _ => None,
    }
}

/// Whether what would move stays still: the host's `[ui] reduce_motion`, or the platform's (a browser's own).
pub fn reduce_motion(backend: &dyn Backend, client: &Client) -> bool {
    client.reduce_motion || backend.ui_config().reduce_motion
}

/// Whether a plan is worth showing: one with a goal or a task. A host keeps an empty plan for the chief to fill,
/// which is nothing yet.
pub fn shown(plan: &crate::PlanRow) -> bool {
    !plan.goal.trim().is_empty() || plan.total > 0
}

/// The plan the view shows: the one the window has selected, else the first open one, else the newest; never an
/// empty one.
pub fn selected_plan(backend: &dyn Backend) -> Option<usize> {
    let plans = backend.plans();
    let hints = backend.view_hints();
    if hints.plan_view && plans.get(hints.selected_plan).is_some_and(shown) {
        return Some(hints.selected_plan);
    }
    let open = plans.iter().position(|plan| plan.status == PlanStatus::Open && shown(plan));
    open.or_else(|| plans.iter().rposition(shown))
}

fn displayed_plan(backend: &dyn Backend, client: &Client) -> Option<usize> {
    client
        .simple
        .chat_plan
        .as_ref()
        .and_then(|id| backend.plans().iter().position(|row| &row.id == id))
        .or_else(|| selected_plan(backend))
}

/// The full window shows: it may bring another session in front, which simple mode then follows as it comes back.
pub(crate) fn left(client: &mut Client) {
    client.simple.restored_session = false;
}

/// Shows what the session in front is for: its selected board, newest open board, or chat.
fn follow_front(backend: &dyn Backend, client: &mut Client, thread: &str) {
    match thread_board(&backend.plans(), &backend.view_hints(), thread) {
        Some(index) => {
            open_plan(backend, client, index);
            client.simple.pane = Pane::Chief;
        }
        None => open_chat(backend, client, Some(thread.to_owned()).filter(|id| !id.is_empty())),
    }
}

fn thread_board(plans: &[crate::PlanRow], hints: &crate::ViewHints, thread: &str) -> Option<usize> {
    let open = |row: &crate::PlanRow| row.thread == thread && row.status == PlanStatus::Open && shown(row);
    if hints.plan_view && plans.get(hints.selected_plan).is_some_and(open) {
        return Some(hints.selected_plan);
    }
    plans
        .iter()
        .enumerate()
        .filter(|(_, row)| open(row))
        .max_by_key(|(_, row)| (row.created_at, row.id.as_str()))
        .map(|(index, _)| index)
}

fn sync_board(backend: &dyn Backend, client: &mut Client) {
    if !client.simple.restored_session
        && let Some(active) = backend.active_chief_chat()
    {
        client.simple.restored_session = true;
        if active != client.simple.provider_chat {
            follow_front(backend, client, &active);
        }
    }
    let plans = backend.plans();
    if let Some(dialog) = &client.simple.plan_dialog {
        if dialog.submitted
            && let Some(i) = plans.iter().position(|p| p.id == format!("plan-{}", dialog.request))
        {
            client.simple.plan_dialog = None;
            open_plan(backend, client, i);
            client.simple.pane = Pane::Chief;
        }
        return;
    }
    if client.simple.past_chat.is_some() {
        return;
    }
    if let Some(chat) = &client.simple.chat_id {
        let trace = backend.shared_trace();
        let promoted =
            backend.chief_history().iter().find(|s| &s.conversation == chat).and_then(|s| s.plan.as_deref()).or_else(
                || {
                    trace
                        .entries
                        .iter()
                        .rev()
                        .filter(|e| e.chat_id.as_ref() == Some(chat) && e.tool == "atomics_plan_set")
                        .find_map(|e| e.plan.as_ref()?.id.as_deref())
                },
            );
        // A chat shows as the board it planned while that board is open. Once it is over the chat is a chat again:
        // going to the finished board, and back to the chat its chief stands for, flashed the column without end.
        if let Some(i) = promoted.and_then(|id| plans.iter().position(|p| p.id == id && p.status == PlanStatus::Open)) {
            client.simple.sessions.retain(|saved| saved != chat);
            open_plan(backend, client, i);
            client.simple.pane = Pane::Chief;
        }
        return;
    }
    if let Some(id) = &client.simple.ticket_plan {
        if let Some(i) = plans.iter().position(|plan| &plan.id == id) {
            open_plan(backend, client, i);
            client.simple.pane = Pane::Chief;
            client.simple.ticket_plan = None;
        }
        return;
    }
    let hints = backend.view_hints();
    // The column owns its selection. The host's board index can change while another board is being edited.
    if let Some((index, row)) =
        client.simple.chat_plan.as_ref().and_then(|id| plans.iter().enumerate().find(|(_, row)| &row.id == id))
    {
        if row.status != PlanStatus::Open
            && client.simple.last_plan.as_ref().is_some_and(|(_, status)| *status == PlanStatus::Open)
        {
            client.send(Command::ViewPlanHistory(index));
        }
        client.simple.last_plan = Some((row.id.clone(), row.status));
        return;
    }
    client.simple.chat_plan = None;
    let selected = selected_plan(backend).and_then(|index| plans.get(index).map(|row| (index, row)));
    // With only one board, the workspace conversation can still show unscoped turns and drafts.
    let open = |row: &crate::PlanRow| row.status == PlanStatus::Open && shown(row);
    if plans.iter().filter(|row| open(row)).take(2).count() == 2
        && let Some(index) = thread_board(&plans, &hints, &client.simple.provider_chat)
            .or_else(|| selected.filter(|(_, row)| open(row)).map(|(index, _)| index))
    {
        let pane = client.simple.pane;
        open_plan(backend, client, index);
        client.simple.pane = pane;
        return;
    }
    let closed = match &client.simple.last_plan {
        Some((id, PlanStatus::Open)) => {
            plans.iter().enumerate().find(|(_, row)| &row.id == id && row.status != PlanStatus::Open)
        }
        None if hints.plan_view || chief_session(backend).is_none() => {
            selected.filter(|(_, row)| row.status != PlanStatus::Open && row.thread == client.simple.provider_chat)
        }
        _ => None,
    };
    if let Some((index, _)) = closed {
        let pane = client.simple.pane;
        open_plan(backend, client, index);
        client.simple.pane = pane;
        return;
    }
    client.simple.last_plan = selected.map(|(_, row)| (row.id.clone(), row.status));
}

pub(crate) fn chief_session(backend: &dyn Backend) -> Option<(usize, SessionRow)> {
    let index = backend.chief().session?;
    Some((index, backend.session_row(index)?))
}

fn chief_on_board(session: &SessionRow, board: Option<&str>) -> bool {
    board
        .zip(session.activity.as_ref().and_then(|activity| activity.plan.as_deref()))
        .is_none_or(|(shown, active)| shown == active)
}

/// A pill-shaped button the simple view draws its actions with: filled for the main one.
fn pill(ui: &mut egui::Ui, text: &str, primary: bool, client: &Client) -> egui::Response {
    let p = &client.palette;
    let color = if primary { p.on_accent } else { p.foreground };
    let weight = if primary { Weight::Medium } else { Weight::Regular };
    let button = egui::Button::new(look::text(text, look::LABEL, weight, color)).min_size(vec2(0.0, 32.0));
    let response = ui
        .scope(|ui| {
            ui.spacing_mut().button_padding.x = if primary { 14.0 } else { 12.0 };
            if primary {
                crate::controls::primary_style(ui, p);
            }
            ui.add(touch::sized(button, client.touch))
        })
        .inner;
    flow::record(ui, &format!("button:{text}"), response.rect);
    response
}

/// The top bar: the name, the plan on screen, what needs the user, the switch to the full window and settings.
/// Narrow, it also picks the plan and the pane.
/// A small chevron, drawn: down for a menu or something open, right for something to open. The faces the simple view
/// has everywhere it runs have no ▾ or ▸ of their own.
fn chevron(color: Color32, down: bool) -> egui::Atom<'static> {
    egui::Atom::paint(vec2(10.0, 10.0), move |ui: &egui::Ui, args: egui::AtomPaintArgs| {
        let c = args.rect.center();
        let points = if down {
            vec![c + vec2(-3.5, -1.5), c + vec2(0.0, 2.0), c + vec2(3.5, -1.5)]
        } else {
            vec![c + vec2(-1.5, -3.5), c + vec2(2.0, 0.0), c + vec2(-1.5, 3.5)]
        };
        ui.painter().add(egui::Shape::line(points, Stroke::new(1.3, color)));
    })
}

/// Text and a chevron after it, for a button.
fn with_chevron(text: RichText, color: Color32, down: bool) -> egui::Atoms<'static> {
    let mut atoms = egui::Atoms::default();
    atoms.push_right(text);
    atoms.push_right(chevron(color, down));
    atoms
}

/// Settings, behind the full window's gear; drawn where this frame has no icons.
fn settings_gear(ui: &mut egui::Ui, rect: Rect, backend: &dyn Backend, client: &mut Client) {
    if backend.management().is_none() {
        return;
    }
    let p = client.palette.clone();
    let size = client.touch.map_or(28.0, |touch| touch.target.max(28.0));
    let hit = Rect::from_center_size(rect.center(), vec2(size, size).min(rect.size().max(vec2(24.0, 24.0))));
    let response = ui.interact(hit, ui.scope_id().with("simple-settings-gear"), Sense::click());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, "Settings"));
    crate::topbar::record_item(ui, "Settings", &response);
    crate::controls::feedback(ui, hit, &response, 8.0, &p);
    let painter = ui.painter();
    let hover = crate::controls::hover_amount(ui, response.id, response.hovered());
    let color = if client.management.settings { p.foreground } else { lerp(p.muted, p.foreground, hover) };
    let c = hit.center();
    if !crate::icons::paint(painter, c, crate::icons::SETTINGS, 18.0, color) {
        for k in 0..8 {
            let angle = k as f32 / 8.0 * std::f32::consts::TAU;
            let dir = vec2(angle.cos(), angle.sin());
            painter.line_segment([c + dir * 5.0, c + dir * 7.5], Stroke::new(2.2, color));
        }
        painter.circle_stroke(c, 5.0, Stroke::new(1.6, color));
        painter.circle_stroke(c, 1.8, Stroke::new(1.3, color));
    }
    if response.on_hover_text("Settings").clicked() {
        client.management.settings = !client.management.settings;
    }
}

fn top_bar(ui: &mut egui::Ui, rect: Rect, backend: &dyn Backend, client: &mut Client, narrow: bool, panes: bool) {
    let p = client.palette.clone();
    let painter = ui.painter().clone();
    painter.rect_filled(rect, 0.0, p.topbar);
    painter.hline(rect.x_range(), rect.bottom() - 0.5, Stroke::new(1.0, p.separator));
    let y = rect.center().y;
    let mut x = rect.left() + 16.0;
    let mark = Rect::from_center_size(pos2(x + 9.0, y), vec2(18.0, 18.0));
    crate::chief::orbit_icon(&painter, mark, p.accent, p.foreground);
    x += 26.0;
    // The workspace and its projects: a small menu, as the Project menu has them.
    let place = Rect::from_min_max(pos2(x, rect.top() + 6.0), pos2(x + 220.0, rect.bottom() - 6.0));
    let mut child = ui.new_child(
        egui::UiBuilder::new()
            .id_salt("simple-workspace")
            .max_rect(place)
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    x += workspace_switcher(&mut child, backend, client) + 10.0;
    let right = rect.right() - 12.0;
    let settings = backend.management().is_some();
    // The switch to the full window is a setting, under the cogwheel, and a shortcut.
    let switch = Rect::from_min_size(pos2(right - if settings { 40.0 } else { 0.0 }, y - 13.0), vec2(0.0, 26.0));
    if settings {
        let gear = Rect::from_min_max(pos2(switch.right() + 6.0, rect.top() + 6.0), pos2(right, rect.bottom() - 6.0));
        settings_gear(ui, gear, backend, client);
    }
    let mut end = switch.left() - 12.0;
    // Usage, the machine and where the agents run, right of the tabs, where the window has room for them.
    if !narrow {
        let strip = Rect::from_min_max(
            pos2(rect.center().x + tabs_width(shown_tabs(backend, client).len()) / 2.0 + 16.0, rect.top() + 6.0),
            pos2(end, rect.bottom() - 6.0),
        );
        let mut child = ui.new_child(
            egui::UiBuilder::new()
                .id_salt("simple-status")
                .max_rect(strip)
                .layout(egui::Layout::right_to_left(egui::Align::Center)),
        );
        child.set_clip_rect(strip);
        status_strip(&mut child, backend, client);
    }
    if !panes {
        let tabs_rect =
            Rect::from_center_size(rect.center(), vec2(tabs_width(shown_tabs(backend, client).len()), 32.0));
        tabs(ui, tabs_rect, backend, client);
        end = end.min(tabs_rect.left() - 12.0);
    }
    let middle = Rect::from_min_max(pos2(x, rect.top() + 4.0), pos2(end, rect.bottom() - 4.0));
    let mut child = ui.new_child(
        egui::UiBuilder::new()
            .id_salt("simple-top-middle")
            .max_rect(middle)
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    child.set_clip_rect(middle);
    if panes {
        for (pane, label) in [(Pane::Chief, "Chief"), (Pane::Work, "Work")] {
            let on = client.simple.pane == pane;
            let text = RichText::new(label).font(font(13.0)).color(if on { p.accent } else { p.muted });
            let response = child.add(egui::Button::new(text).frame_when_inactive(false));
            flow::record(&child, &format!("pane:{label}"), response.rect);
            if response.clicked() {
                client.simple.pane = pane;
            }
        }
    }
    if narrow {
        plan_picker(&mut child, backend, client);
    } else if client.simple.chat_id.is_some() {
        child.label(look::text("Chat", look::LABEL, Weight::Medium, p.foreground));
    } else if let Some(index) = displayed_plan(backend, client)
        && let Some(plan) = backend.plan_row(index)
    {
        let reserve = if wanted(index, backend).is_empty() { 0.0 } else { 124.0 };
        let room = child.available_width() - reserve;
        if room > 48.0 {
            let text = look::text(
                format!("/  {}", goal(&plan.goal)),
                look::LABEL,
                Weight::Regular,
                look::Ink::of(&p).secondary,
            );
            child
                .add_sized(vec2(room, child.available_height()), egui::Label::new(text).truncate())
                .on_hover_text(&plan.goal);
        }
    }
    // What needs the user: the same count as the Needs you list and the phone's badge.
    let waiting = displayed_plan(backend, client).map_or(0, |index| wanted(index, backend).len());
    if waiting > 0 && client.simple.chat_id.is_none() {
        let text = RichText::new(format!("●  {waiting} need{} you", if waiting == 1 { "s" } else { "" }))
            .font(font(13.0))
            .color(p.warning);
        let response = child.add(egui::Button::new(text).frame_when_inactive(false));
        flow::record(&child, "need-you", response.rect);
        if response.clicked() {
            client.simple.inbox = displayed_plan(backend, client).and_then(|i| backend.plan_row(i)).map(|plan| plan.id);
            client.simple.reveal_inbox = true;
            client.simple.work = Work::Flow;
            client.simple.pane = Pane::Work;
        }
    }
}

/// The workspace's mark (its initial) and name, which open its projects, "Open a project…" and the other
/// workspaces: the Project menu's own items. Returns the width it took.
pub fn workspace_switcher(ui: &mut egui::Ui, backend: &dyn Backend, client: &mut Client) -> f32 {
    let p = client.palette.clone();
    let menu = backend.project_menu();
    let repos = backend.repos();
    let workspace = menu.current.clone().unwrap_or_else(|| {
        (repos.len() == 1)
            .then(|| &repos[0])
            .and_then(|r| r.file_name())
            .map_or("Workspace".into(), |n| n.to_string_lossy().into_owned())
    });
    let project = picked_project(&repos, &client.simple);
    let name =
        project.as_deref().and_then(|p| p.file_name()).map_or(workspace.clone(), |n| n.to_string_lossy().into_owned());
    let initial: String = workspace.chars().next().map(|c| c.to_uppercase().collect()).unwrap_or_default();
    let label = with_chevron(look::text(&name, look::LABEL + 0.5, Weight::Medium, p.foreground), p.muted, true);
    let start = ui.cursor().min.x;
    let (badge, _) = ui.allocate_exact_size(vec2(22.0, 22.0), Sense::hover());
    ui.painter().rect_filled(badge, 6.0, lerp(p.raised, p.accent, 0.35));
    ui.painter().text(badge.center(), Align2::CENTER_CENTER, initial, font(12.5), p.foreground);
    let can = repos.len() > 1 || backend.management().is_some() || backend.available(&Command::PickProject);
    let button = egui::Button::new(label).frame_when_inactive(false);
    if can {
        let response = egui::containers::menu::MenuButton::from_button(button)
            .ui(ui, |ui| {
                ui.set_min_width(240.0);
                message_projects(ui, backend, client);
                ui.label(RichText::new("Projects").font(font(11.0)).color(p.simple_text(p.quiet, 4.6)));
                crate::topbar::project_menu(ui, backend, client);
                ui.separator();
                if ui.button(RichText::new("Connected systems…").font(font(13.0))).clicked() {
                    setup::open_systems(backend, client);
                    ui.close();
                }
                if ui.button(RichText::new("Setup…").font(font(13.0))).clicked() {
                    setup::open(client);
                    ui.close();
                }
            })
            .0;
        flow::record(ui, "workspace", response.rect);
    } else {
        ui.add(egui::Label::new(label_text(&name, &p)));
    }
    ui.cursor().min.x - start
}

fn label_text(name: &str, p: &Palette) -> RichText {
    RichText::new(name).font(font(13.5)).color(p.foreground)
}

/// How a provider's quota stands: the least left of its session and week, unknown, or stale.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Quota {
    /// No reading yet, or none for either window.
    Unknown,
    /// The last reading is old, or its windows have reset since: what it said, and that it may be out of date.
    Stale {
        left: f64,
        observed_at: i64,
        expired: bool,
    },
    Left(f64),
}

/// How long a usage reading stays current, in seconds.
pub const USAGE_FRESH: i64 = 60 * 60;

/// How a provider's quota stands at `now` (seconds).
pub fn quota(usage: &atomics_core::usage::Usage, now: i64) -> Quota {
    if usage.observed_at <= 0 {
        return Quota::Unknown;
    }
    let readings = [&usage.session, &usage.weekly]
        .into_iter()
        .flatten()
        .map(|window| (window.left_percent, window.resets_at > now))
        .chain(usage.budget.iter().map(|budget| (budget.left_percent, budget.is_current(now))));
    let current = readings.clone().filter_map(|(left, current)| current.then_some(left)).reduce(f64::min);
    if now.saturating_sub(usage.observed_at) <= USAGE_FRESH
        && let Some(left) = current
    {
        return Quota::Left(left);
    }
    current.or_else(|| readings.map(|(left, _)| left).reduce(f64::min)).map_or(Quota::Unknown, |left| Quota::Stale {
        left,
        observed_at: usage.observed_at,
        expired: current.is_none(),
    })
}

/// A provider runs low: less than a fifth of a window left.
pub fn low(quota: Quota) -> bool {
    matches!(quota, Quota::Left(left) | Quota::Stale { left, expired: false, .. } if left < 20.0)
}

/// Where the agents run, in a few words for the status strip and a sentence for its hover: the machine, the VM's
/// hardening, how agents are isolated, and this client's link to the host (`None` in a window on the host).
/// `fallback` is what a client says without the host's word (an older host).
pub fn place_words(
    agents: Option<&atomics_core::projection::AgentsInfo>,
    link: Option<bool>,
    fallback: Option<&str>,
) -> (String, String) {
    use atomics_core::projection::AgentMachine;
    let on_host = link.is_none();
    let (mut short, mut long) = match agents {
        Some(agents) => {
            let isolated = match agents.isolation.as_str() {
                "sandbox" => "each in a sandbox of its own unless its task says otherwise",
                "bare" if agents.machine == AgentMachine::Vm => "the agents share the guest as their sandbox boundary",
                "bare" => "bare, with your account's access, unless its task says otherwise",
                _ => "as the settings say",
            };
            match agents.machine {
                AgentMachine::Mac => (
                    if on_host { "This Mac" } else { "On the Mac" }.to_string(),
                    format!("The agents run on the Mac, {isolated}."),
                ),
                AgentMachine::Vm => {
                    let name = agents.name.as_deref().map(|n| format!(" ({n})")).unwrap_or_default();
                    let (word, why) = match agents.hardened {
                        Some(true) => (" · hardened", ": hardened, so its user cannot become root"),
                        Some(false) => ("", ": not hardened, so its user may become root"),
                        None => ("", ""),
                    };
                    (format!("In the VM{word}"), format!("The agents run in ATOMICS's VM{name}{why}; {isolated}."))
                }
                AgentMachine::Other => (
                    agents.name.as_deref().map_or("On the host".into(), |name| format!("On {name}")),
                    format!("The agents run on {}, {isolated}.", agents.name.as_deref().unwrap_or("the host")),
                ),
            }
        }
        None => (
            fallback.map_or_else(|| if on_host { "This Mac" } else { "On the host" }.to_string(), str::to_string),
            "Where the agents run.".to_string(),
        ),
    };
    match link {
        Some(false) => {
            short.push_str(" · reconnecting");
            long.push_str(" This window has lost the host and is reconnecting.");
        }
        Some(true) => long.push_str(" This window is connected to it."),
        None => {}
    }
    long.push_str(" Machine has the details.");
    (short, long)
}

/// The host and its current load, each opening Machine.
fn status_strip(ui: &mut egui::Ui, backend: &dyn Backend, client: &mut Client) {
    let p = client.palette.clone();
    let agents = backend.agents();
    let (place, hover) = place_words(agents.as_ref(), client.link, client.machine_place.as_deref());
    let color = if client.link == Some(false) { p.warning } else { look::Ink::of(&p).secondary };
    let response =
        ui.add(egui::Button::new(RichText::new(place).font(font(look::SMALL)).color(color)).frame_when_inactive(false));
    flow::record(ui, "where", response.rect);
    if response.on_hover_text(hover).clicked() {
        client.machine_open = !client.machine_open;
    }
}

fn usage_footer(ui: &mut egui::Ui, backend: &dyn Backend, client: &Client) {
    usage_meters(ui, backend, client, false);
}

/// The providers USAGE shows, as [`usage_meters`] would draw them: how many rows, with or without those that have
/// no reading yet.
pub(crate) fn usage_rows(backend: &dyn Backend, unknown: bool) -> usize {
    let Some(resources) = backend.resources() else { return 0 };
    let empty = atomics_core::usage::Usage::default();
    resources
        .visible_provider_ids()
        .into_iter()
        .filter(|id| {
            unknown || quota(resources.provider_usage(id).unwrap_or(&empty), resources.sampled_at) != Quota::Unknown
        })
        .count()
}

/// The height [`usage_meters`] takes for `rows` providers: its rule, its word and a meter each.
pub(crate) fn usage_height(rows: usize) -> f32 {
    if rows == 0 { 0.0 } else { 30.0 + rows as f32 * 40.0 }
}

/// The windows a provider's meter names, shortest first: the five-hour session and the week, each with what is
/// left. Only windows that have not reset since the reading count; a provider with a current budget shows that
/// instead, so it gets none.
pub fn meter_windows(usage: &atomics_core::usage::Usage, now: i64) -> Vec<(&'static str, f64)> {
    if usage.budget.as_ref().is_some_and(|budget| budget.is_current(now)) {
        return Vec::new();
    }
    [("5h", &usage.session), ("week", &usage.weekly)]
        .into_iter()
        .filter_map(|(label, window)| {
            window.as_ref().filter(|window| window.resets_at > now).map(|window| (label, window.left_percent))
        })
        .collect()
}

/// Each provider running now as a compact meter: its name, what is left of its five-hour and weekly windows, and a
/// bar for each; a click shows its details. With `unknown`, a provider without a reading yet has its row too, quiet
/// and with an empty bar, as the full window's sidebar shows what runs.
pub(crate) fn usage_meters(ui: &mut egui::Ui, backend: &dyn Backend, client: &Client, unknown: bool) {
    let p = client.palette.clone();
    let Some(resources) = backend.resources() else { return };
    let now = resources.sampled_at;
    // A provider with no reading says nothing worth a row: an empty bar would only look broken.
    let empty = atomics_core::usage::Usage::default();
    let known: Vec<_> = resources
        .visible_provider_ids()
        .into_iter()
        .map(|id| {
            let name = atomics_core::usage::provider_display_name(id);
            let usage = resources.provider_usage(id).unwrap_or(&empty);
            let quota = quota(usage, now);
            let windows = if matches!(quota, Quota::Left(_)) { meter_windows(usage, now) } else { Vec::new() };
            (name, quota, windows)
        })
        .filter(|(_, quota, _)| unknown || *quota != Quota::Unknown)
        .collect();
    if known.is_empty() {
        return;
    }
    let ink = look::Ink::of(&p);
    let level = |left: f64, normal| {
        if left < 10.0 {
            p.error
        } else if left < 20.0 {
            p.warning
        } else {
            normal
        }
    };
    look::section(ui, &p, "Usage");
    ui.separator();
    for (name, quota, windows) in known {
        let (value, color) = match quota {
            Quota::Unknown if unknown => ("no reading yet".to_owned(), ink.tertiary),
            Quota::Unknown => ("Unknown".to_owned(), ink.tertiary),
            Quota::Stale { left, observed_at, .. } => {
                (crate::resources::last_reading(left, observed_at, now), ink.tertiary)
            }
            Quota::Left(left) if windows.is_empty() => (format!("{left:.0}%"), level(left, ink.secondary)),
            Quota::Left(left) => (
                windows.iter().map(|(label, left)| format!("{label} {left:.0}%")).collect::<Vec<_>>().join(" · "),
                level(left, ink.secondary),
            ),
        };
        let (row, response) = ui.allocate_exact_size(vec2(ui.available_width(), 36.0), Sense::click());
        response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, format!("{name} {value}")));
        crate::controls::feedback(ui, row.expand2(vec2(6.0, 2.0)), &response, 6.0, &p);
        let painter = ui.painter();
        painter.text(row.left_top(), Align2::LEFT_TOP, name, font(look::META), ink.primary);
        painter.text(row.right_top(), Align2::RIGHT_TOP, value, font(look::META), color);
        let full = lerp(p.success, p.muted, 0.35);
        let track = |top: f32, bottom: f32| {
            Rect::from_min_max(pos2(row.left(), row.bottom() - top), pos2(row.right(), row.bottom() - bottom))
        };
        let bar = |track: Rect, left: f64, color| {
            painter.rect_filled(track, 2.0, p.border);
            let fill = track.with_max_x(track.left() + track.width() * (left as f32 / 100.0).clamp(0.0, 1.0));
            painter.rect_filled(fill, 2.0, color);
        };
        match (quota, windows.as_slice()) {
            // Both windows: the five-hour bar above the week's, in the order the text names them.
            (Quota::Left(_), [(_, session), (_, week)]) => {
                bar(track(14.0, 11.0), *session, level(*session, full));
                bar(track(8.0, 5.0), *week, level(*week, full));
            }
            (Quota::Left(left), _) => bar(track(9.0, 5.0), left, level(left, full)),
            (Quota::Stale { left, .. }, _) => bar(track(9.0, 5.0), left, color),
            (Quota::Unknown, _) => {
                painter.rect_filled(track(9.0, 5.0), 2.0, p.border);
            }
        }
        egui::Popup::menu(&response).show(|ui| {
            ui.set_min_width(260.0);
            crate::resources::usage(ui, &resources, &p);
        });
        flow::record(ui, &format!("usage:{name}"), response.rect);
    }
}

/// The plans in a menu, where the window has no room for their rail.
fn plan_picker(ui: &mut egui::Ui, backend: &dyn Backend, client: &mut Client) {
    let plans = backend.plans();
    let selected = displayed_plan(backend, client);
    let title = selected.and_then(|i| plans.get(i)).map_or("Plans".to_string(), |plan| goal(&plan.goal).to_string());
    let title = if let Some(chat) = &client.simple.past_chat {
        &chat.title
    } else if client.simple.chat_id.is_some() {
        "Chats"
    } else {
        &title
    };
    let title: String = title.chars().take(36).collect();
    let p = client.palette.clone();
    let button = egui::Button::new(with_chevron(RichText::new(title).font(font(13.0)), p.muted, true));
    let config =
        egui::containers::menu::MenuConfig::new().close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside);
    egui::containers::menu::MenuButton::from_button(button).config(config).ui(ui, |ui| {
        ui.set_min_width(240.0);
        ui.set_max_height((ui.ctx().content_rect().height() - 100.0).clamp(150.0, 540.0));
        plan_list(ui, backend, client, 0.0);
    });
}

/// The chief's thread a chat or a board belongs to: a chat's own, or the one it joined.
fn session_scope(backend: &dyn Backend, client: &Client, scope: Option<&str>) -> String {
    match scope {
        Some(id) if atomics_core::trace::valid_chat_id(id) => {
            let known = backend.chief_history().iter().find(|chat| chat.conversation == id);
            match known {
                Some(chat) => chat.thread.clone().unwrap_or_else(|| id.to_owned()),
                None => client.simple.joins.get(id).cloned().unwrap_or_else(|| id.to_owned()),
            }
        }
        Some(plan) => {
            backend.plans().iter().find(|row| row.id == plan).map(|row| row.thread.clone()).unwrap_or_default()
        }
        None => String::new(),
    }
}

/// The chief session of `thread`, if it runs.
pub(crate) fn thread_session(backend: &dyn Backend, thread: &str) -> Option<SessionRow> {
    backend.sessions().iter().find(|s| s.chief && s.thread.as_deref().unwrap_or_default() == thread).cloned()
}

/// Whether nothing was said yet in the chat that shows: it may still start fresh, or not.
fn unsent(backend: &dyn Backend, client: &Client) -> bool {
    if !backend.chief_threads() {
        return false;
    }
    client.simple.chat_id.as_ref().is_some_and(|id| {
        !backend.chief_history().iter().any(|chat| &chat.conversation == id)
            && !client.simple.outbox.iter().any(|out| out.plan.as_ref() == Some(id))
    })
}

/// The chief a chat not sent yet starts with: the one picked for it, else the one the host would start.
pub(crate) fn chat_chief(
    client: &Client,
    chat: &str,
    options: &atomics_core::projection::AvailableChiefs,
) -> atomics_core::projection::ChiefSelection {
    client.simple.chat_chiefs.get(chat).cloned().unwrap_or_else(|| options.selected.clone())
}

/// Over how many tokens a session is better left for a fresh one.
const LARGE_CONTEXT: u64 = 200_000;

/// "Start with fresh context", with what the session that would go on holds. Whether it changed.
/// `under` draws on a line under it, lined up with its words, with whether the box is ticked.
pub(crate) fn fresh_context(
    ui: &mut egui::Ui,
    fresh: &mut bool,
    going_on: Option<&SessionRow>,
    p: &Palette,
    under: Option<impl FnOnce(&mut egui::Ui, bool)>,
) -> egui::Response {
    let ink = look::Ink::of(p);
    let response = ui
        .scope(|ui| {
            // An empty box must read as one on any surface.
            ui.visuals_mut().widgets.inactive.bg_stroke = Stroke::new(1.0, ink.tertiary);
            ui.checkbox(fresh, look::text("Start with fresh context", look::LABEL, Weight::Regular, ink.primary))
        })
        .inner
        .on_hover_text(
            "Start a separate conversation without the current chat history. Leave unchecked to continue this session.",
        );
    flow::record(ui, "fresh-context", response.rect);
    let size = going_on.and_then(|session| session.context).map(|tokens| match tokens {
        LARGE_CONTEXT.. => {
            (format!("This session holds {} tokens; a fresh one is quicker and cheaper.", thousands(tokens)), p.warning)
        }
        _ => (format!("This session holds {} tokens.", thousands(tokens)), ink.tertiary),
    });
    if let Some((words, color)) = size {
        ui.add(egui::Label::new(look::text(words, look::SMALL, Weight::Regular, color)).wrap());
    }
    if let Some(under) = under {
        let fresh = *fresh;
        ui.horizontal(|ui| {
            ui.add_space(ui.spacing().icon_width + ui.spacing().icon_spacing);
            under(ui, fresh);
        });
    }
    response
}

pub(crate) fn thousands(tokens: u64) -> String {
    match tokens {
        0..1_000 => tokens.to_string(),
        1_000..1_000_000 => format!("{}k", tokens / 1_000),
        _ => format!("{:.1}M", tokens as f64 / 1_000_000.0),
    }
}

pub(crate) fn select_provider_session(backend: &dyn Backend, client: &mut Client, target: &str) {
    if backend
        .active_chief_chat()
        .is_some_and(|active| active != target || backend.available_chiefs().is_some_and(|o| o.switching))
    {
        let expected_session = chief_session(backend).map(|(_, s)| s.id);
        client.send(Command::Manage(atomics_core::ops::HostAction::OpenChiefChat {
            chat: target.into(),
            expected_session,
            chief: None,
        }));
    }
}

fn draft_scope(client: &Client) -> Option<String> {
    client
        .simple
        .chat_id
        .clone()
        .or_else(|| client.simple.chat_plan.clone())
        .or_else(|| client.simple.last_plan.as_ref().map(|(id, _)| id.clone()))
}

fn open_chat(backend: &dyn Backend, client: &mut Client, id: Option<String>) {
    let target = session_scope(backend, client, id.as_deref());
    if client.simple.provider_chat != target {
        client.simple.before_chat = std::mem::take(&mut client.simple.provider_chat);
    }
    select_provider_session(backend, client, &target);
    client.simple.provider_chat = target;
    let previous = draft_scope(client);
    client.simple.drafts.insert(previous.unwrap_or_default(), std::mem::take(&mut client.simple.composer));
    client.simple.composer = client.simple.drafts.remove(id.as_deref().unwrap_or("")).unwrap_or_default();
    if let Some(id) = &id {
        client.simple.dismissed.remove(id);
        client.simple.sessions.retain(|saved| saved != id);
        client.simple.sessions.push(id.clone());
    }
    client.simple.chat_id = id;
    client.simple.chat_plan = None;
    client.simple.past_chat = None;
    client.simple.ticket_plan = None;
    client.simple.chief_terminal = false;
    client.simple.focus_composer = true;
    client.simple.pane = Pane::Chief;
    client.simple.work = Work::Flow;
}

pub(crate) fn open_plan(backend: &dyn Backend, client: &mut Client, index: usize) {
    let Some(plan) = backend.plan_row(index) else { return };
    client.simple.past_chat = None;
    let open = plan.status == PlanStatus::Open;
    let target = session_scope(backend, client, Some(&plan.id));
    select_provider_session(backend, client, &target);
    client.simple.provider_chat = target;
    let previous = draft_scope(client);
    if previous.as_ref() != Some(&plan.id) {
        client.simple.drafts.insert(previous.unwrap_or_default(), std::mem::take(&mut client.simple.composer));
        client.simple.composer = client.simple.drafts.remove(&plan.id).unwrap_or_default();
    }
    client.simple.chat_id = None;
    client.simple.last_plan = Some((plan.id.clone(), plan.status));
    client.simple.chat_plan = Some(plan.id);
    client.send(if open { Command::ShowPlan(index) } else { Command::ViewPlanHistory(index) });
    client.simple.work = Work::Flow;
    client.simple.flow.selected.clear();
    client.simple.pane = Pane::Work;
}

/// The desktop session rail and the dedicated plan browser on phones.
pub fn plans(ui: &mut egui::Ui, rect: Rect, backend: &dyn Backend, client: &mut Client) {
    let p = client.palette.clone();
    ui.painter().rect_filled(rect, 0.0, p.sidebar);
    let inner = rect.shrink2(vec2(12.0, 14.0));
    let mut child = ui.new_child(egui::UiBuilder::new().id_salt("simple-plans").max_rect(inner));
    child.set_clip_rect(rect);
    // On phones the full account panel sits below this rail.
    let footer = rect.width() <= RAIL && backend.resources().is_some();
    // Room for the meters the footer draws, and never less than the rail always kept for them.
    let reserve = if footer { usage_height(usage_rows(backend, false)).max(104.0) } else { 0.0 };
    if touch::stacks(client.touch) {
        plan_list(&mut child, backend, client, reserve);
    } else {
        plan_actions(&mut child, backend, client);
        child.add_space(18.0);
        look::section(&mut child, &p, "Active sessions");
        child.add_space(3.0);
        egui::ScrollArea::vertical()
            .id_salt("active-sessions")
            .max_height((child.available_height() - reserve - 64.0).max(PLAN_ROW))
            .auto_shrink([false, true])
            .show(&mut child, |ui| active_sessions(ui, backend, client));
        child.add_space(8.0);
        child.separator();
        child.add_space(4.0);
        let history_label = look::text("Browse history", look::LABEL, Weight::Medium, look::Ink::of(&p).secondary);
        let history = egui::Button::new((icons::with(icons::ARCHIVE, history_label), egui::Atom::grow()))
            .min_size(vec2(child.available_width(), 34.0))
            .frame_when_inactive(false);
        let config = egui::containers::menu::MenuConfig::new()
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .style(|style: &mut egui::Style| {
                egui::containers::menu::menu_style(style);
                style.spacing.menu_margin = egui::Margin::same(12);
                style.visuals.menu_corner_radius = 9.into();
            });
        egui::containers::menu::MenuButton::from_button(history).config(config).ui(&mut child, |ui| {
            // A popup can be wider than the rail, within the actual window.
            let width = (ui.ctx().content_rect().width() - 32.0).clamp(200.0, 392.0);
            ui.set_width(width);
            ui.set_max_height((rect.height() - 90.0).clamp(140.0, 540.0));
            ui.label(look::text("History", look::TITLE, Weight::Semibold, look::Ink::of(&p).primary));
            plan_browser(ui, backend, client, 0.0, false);
        });
    }
    if footer {
        let bottom = inner.with_min_y(inner.bottom() - reserve);
        let mut footer = ui.new_child(egui::UiBuilder::new().id_salt("simple-rail-usage").max_rect(bottom));
        footer.set_clip_rect(bottom);
        usage_footer(&mut footer, backend, client);
    }
}

/// Open boards and resumable workspace chats share the same one-click navigation.
fn active_sessions(ui: &mut egui::Ui, backend: &dyn Backend, client: &mut Client) {
    let p = client.palette.clone();
    let plans = backend.plans();
    let selected = client
        .simple
        .chat_plan
        .as_ref()
        .and_then(|id| plans.iter().position(|row| &row.id == id))
        .or_else(|| selected_plan(backend));
    let mut boards: Vec<_> =
        plans.iter().enumerate().filter(|(_, row)| shown(row) && row.status == PlanStatus::Open).collect();
    boards.sort_by_key(|(_, row)| std::cmp::Reverse(row.created_at));
    let open: Vec<(&str, &str)> = boards.iter().map(|(_, row)| (row.id.as_str(), row.thread.as_str())).collect();
    let chats =
        chat_rows(backend.chief_history(), &client.simple.sessions, &open, &client.simple.dismissed, |thread| {
            thread_session(backend, thread).is_some()
        });
    // The workspace's own chief has a row while every board has a thread of its own. It is selected while nothing
    // else is; a board lights up only when it is chosen, not because the window shows it.
    let workspace = boards.iter().all(|(_, row)| !row.thread.is_empty()).then(|| thread_session(backend, "")).flatten();
    let workspace_selected = workspace.is_some()
        && client.simple.chat_id.is_none()
        && client.simple.chat_plan.is_none()
        && client.simple.past_chat.is_none();
    let can_close = backend.available(&Command::CloseSession(String::new()));
    let reduced = reduce_motion(backend, client);
    for (index, row) in &boards {
        if !rail_row_visible(ui, PLAN_ROW) {
            continue;
        }
        let selected = !workspace_selected
            && selected == Some(*index)
            && client.simple.chat_id.is_none()
            && client.simple.past_chat.is_none();
        let own = thread_session(backend, &row.thread);
        // Where a session of its own has this board alone, all it does is for it.
        let alone =
            !row.thread.is_empty() && boards.iter().filter(|(_, other)| other.thread == row.thread).count() == 1;
        let working = own.as_ref().is_some_and(|s| {
            let plan = s.activity.as_ref().and_then(|a| a.plan.as_deref());
            s.status == AgentStatus::Working && plan.map_or(alone, |plan| plan == row.id)
        });
        let provider = crate::chief::provider(backend, own.as_ref());
        let (detail, color) = if row.awaits_approval() {
            ("Needs your approval".into(), p.warning)
        } else if row.attention > 0 {
            let needs = if row.attention == 1 {
                "1 task needs you".into()
            } else {
                format!("{} tasks need you", row.attention)
            };
            let detail = if let PlanState::Running(n) = row.state { format!("{needs} · {n} running") } else { needs };
            (detail, p.warning)
        } else {
            plan_detail(backend, *index, row, false, &p)
        };
        let (detail, mark) = if working {
            (format!("Chief working · {detail}"), history::Mark::Chief(provider, p.accent, !reduced))
        } else {
            (detail, history::Mark::Board(color))
        };
        let response = ui
            .push_id(("open-board", &row.id), |ui| {
                history::session_row(ui, &p, &goal(&row.goal), &detail, mark, selected)
            })
            .inner;
        let response = with_made(response, &goal(&row.goal), backend, *index, &p);
        flow::record(ui, &format!("plan:{index}"), response.rect);
        if response.clicked() {
            open_plan(backend, client, *index);
        }
    }
    for id in chats.iter().rev() {
        if !rail_row_visible(ui, PLAN_ROW) {
            continue;
        }
        let selected = client.simple.chat_id.as_ref() == Some(id) && client.simple.past_chat.is_none();
        let draft = client.simple.drafts.get(id).filter(|text| !text.trim().is_empty());
        // A chief that ran boards, all over now, is named for the last one: it is the chief, not the board.
        let ran =
            backend.chief_history().iter().find(|chat| &chat.conversation == id).and_then(|chat| chat.plan.clone());
        let ran = ran.and_then(|plan| plans.iter().find(|row| row.id == plan).map(|row| goal(&row.goal)));
        let mut title = match ran {
            Some(board) => format!("Chief · {board}"),
            None => history::session_title(backend, client, id),
        };
        if title == "Untitled chat"
            && let Some(text) = draft
        {
            title = goal(text);
        }
        let scope = session_scope(backend, client, Some(id));
        let current = thread_session(backend, &scope);
        let provider = crate::chief::provider(backend, current.as_ref());
        let detail = if draft.is_some() { "Draft" } else { current.as_ref().map_or("Chat", |s| s.status_label()) };
        let mark = current.as_ref().map_or(history::Mark::Chat, |s| {
            history::Mark::Chief(
                provider,
                crate::status::status_color(s.status, &p),
                s.status == AgentStatus::Working && !reduced,
            )
        });
        let response = ui
            .push_id(("open-chat", id), |ui| history::session_row(ui, &p, &title, detail, mark, selected))
            .inner
            .on_hover_text(&title);
        // Only a chat's own chief closes with it: one it joined goes on for the others.
        let own = current.as_ref().filter(|_| &scope == id);
        let hover = "Close this chat. Its chief stops; the chat stays in the history.";
        if at_rest(own) && (own.is_none() || can_close) && row_close(ui, &response, selected, &p, hover) {
            if let Some(chief) = own {
                client.send(Command::CloseSession(chief.id.clone()));
            }
            client.simple.sessions.retain(|saved| saved != id);
            client.simple.dismissed.insert(id.clone());
        } else if response.clicked() {
            open_chat(backend, client, Some(id.clone()));
        }
    }
    if let Some(chief) = workspace {
        let provider = crate::chief::provider(backend, Some(&chief));
        let name = format!("{} chief", provider.map(model::provider).unwrap_or("Workspace"));
        let mark = history::Mark::Chief(
            provider,
            crate::status::status_color(chief.status, &p),
            chief.status == AgentStatus::Working && !reduced,
        );
        let response =
            history::session_row(ui, &p, &name, chief.status_label(), mark, workspace_selected).on_hover_text(&name);
        let hover = "Close this chief. Its conversation stays in the history; New chat starts a fresh one.";
        if can_close && at_rest(Some(&chief)) && row_close(ui, &response, workspace_selected, &p, hover) {
            client.send(Command::CloseSession(chief.id.clone()));
        } else if response.clicked() {
            open_chat(backend, client, None);
        }
    }
    // A quick run can finish while the user is reading another board. Keep a short route back to its report.
    let now = backend.trace_now_ms() / 1000;
    let mut recent: Vec<_> = plans
        .iter()
        .enumerate()
        .filter(|(_, row)| {
            shown(row)
                && row.status != PlanStatus::Open
                && row.last_active > 0
                && now.saturating_sub(row.last_active) < 24 * 60 * 60
        })
        .collect();
    recent.sort_by_key(|(_, row)| std::cmp::Reverse((row.last_active, row.created_at)));
    if !recent.is_empty() {
        ui.add_space(9.0);
        look::section(ui, &p, "Recently finished");
        ui.add_space(3.0);
        for (index, row) in recent.into_iter().take(2) {
            if !rail_row_visible(ui, PLAN_ROW) {
                continue;
            }
            let selected = client.simple.chat_plan.as_ref() == Some(&row.id) && client.simple.past_chat.is_none();
            let detail = if row.status == PlanStatus::Archived {
                "stopped".into()
            } else {
                plan_detail(backend, index, row, false, &p).0
            };
            let response = ui
                .push_id(("finished-board", &row.id), |ui| {
                    history::session_row(ui, &p, &goal(&row.goal), &detail, history::Mark::Finished, selected)
                })
                .inner;
            let response = with_made(response, &goal(&row.goal), backend, index, &p);
            if response.clicked() {
                open_plan(backend, client, index);
            }
        }
    }
}

/// The chats the rail lists, each once: those the host knows, then those opened here. A chat an open board stands for,
/// one that acquired it or the thread it was planned in, shows as that board. One whose boards are over shows again
/// while its chief still runs (`live`, by thread), and is history otherwise. One closed here shows not at all.
fn chat_rows<'a>(
    history: &'a [atomics_core::projection::ChiefConversation],
    opened: &'a [String],
    boards: &[(&'a str, &'a str)],
    dismissed: &std::collections::HashSet<String>,
    live: impl Fn(&str) -> bool,
) -> Vec<String> {
    let mut seen: std::collections::HashSet<&str> = boards.iter().map(|(_, thread)| *thread).collect();
    for chat in history.iter().filter(|chat| chat.plan.is_some()) {
        let open = boards.iter().any(|(id, _)| chat.plan.as_deref() == Some(*id));
        if open || !live(chat.thread.as_deref().unwrap_or(&chat.conversation)) {
            seen.insert(chat.conversation.as_str());
        }
    }
    history
        .iter()
        .map(|c| &c.conversation)
        .chain(opened)
        .filter(|id| atomics_core::trace::valid_chat_id(id) && !dismissed.contains(*id) && seen.insert(id.as_str()))
        .cloned()
        .collect()
}

/// A board's row with its tooltip: its name, and what it made (its pull requests and links) as links the pointer can
/// move onto and click. The board is read only while the tooltip shows.
fn with_made(row: egui::Response, title: &str, backend: &dyn Backend, index: usize, p: &Palette) -> egui::Response {
    row.on_hover_ui(|ui| {
        ui.label(title);
        let outputs = backend.shared_board(index).map(|board| board.plan.outputs()).unwrap_or_default();
        if !outputs.is_empty() {
            ui.add_space(6.0);
            crate::output::links(ui, &outputs, p);
        }
    })
}

/// Whether a chief can be closed from the rail: none runs, or it waits for nothing and nobody waits for it.
fn at_rest(chief: Option<&SessionRow>) -> bool {
    chief.is_none_or(|chief| {
        matches!(chief.status, AgentStatus::Idle | AgentStatus::Done | AgentStatus::Exited)
            && chief.pending_approvals == 0
    })
}

/// A close button on a rail row, beside its status, while the pointer is on the row or the row is selected.
fn row_close(ui: &mut egui::Ui, row: &egui::Response, selected: bool, p: &Palette, hover: &str) -> bool {
    if !selected && !ui.rect_contains_pointer(row.rect) {
        return false;
    }
    let rect = Rect::from_center_size(pos2(row.rect.right() - 16.0, row.rect.top() + 33.0), vec2(22.0, 22.0));
    let ink = look::Ink::of(p);
    let glyph = icons::text(icons::CLOSE, 12.0).unwrap_or_else(|| RichText::new("×").size(15.0)).color(ink.secondary);
    let button = egui::Button::new(glyph).frame_when_inactive(false).corner_radius(6);
    let response = ui.put(rect, button).on_hover_text(hover);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, "Close"));
    response.clicked()
}

fn plan_list(ui: &mut egui::Ui, backend: &dyn Backend, client: &mut Client, reserved: f32) {
    plan_actions(ui, backend, client);
    plan_browser(ui, backend, client, reserved, true);
}

fn plan_actions(ui: &mut egui::Ui, backend: &dyn Backend, client: &mut Client) {
    let p = client.palette.clone();
    let ink = look::Ink::of(&p);
    let primary = egui::Button::new((
        icons::with(icons::NEW, look::text("New chat", look::BODY, Weight::Semibold, ink.primary)),
        egui::Atom::grow(),
    ))
    .corner_radius(10)
    .fill(lerp(p.raised, p.accent, 0.09))
    .stroke(Stroke::new(1.0, lerp(p.border, p.accent, 0.48)))
    .min_size(vec2(ui.available_width(), 40.0));
    let response = ui.add(primary);
    look::surface_edges(ui.painter(), response.rect, &p);
    if response.clicked()
        && let Ok(token) = atomics_core::ticket_ui::request_id()
    {
        open_chat(backend, client, Some(format!("chat-{token}")));
        if egui::containers::menu::is_in_menu(ui) {
            egui::Popup::close_all(ui.ctx());
            ui.close();
        }
    }
    ui.add_space(4.0);
    let plan = egui::Button::new((
        icons::with(icons::BOARD, look::text("New plan", look::LABEL, Weight::Medium, ink.secondary)),
        egui::Atom::grow(),
    ))
    .frame_when_inactive(false)
    .min_size(vec2(ui.available_width(), 34.0));
    let response = ui.add(plan);
    flow::record(ui, "new-plan", response.rect);
    if response.clicked() {
        new_plan::open(backend, client);
        if egui::containers::menu::is_in_menu(ui) {
            egui::Popup::close_all(ui.ctx());
            ui.close();
        }
    }
}

fn plan_browser(ui: &mut egui::Ui, backend: &dyn Backend, client: &mut Client, reserved: f32, include_open: bool) {
    let p = client.palette.clone();
    ui.add_space(8.0);
    let response = ui.add(
        egui::TextEdit::singleline(&mut client.simple.plan_query)
            .hint_text(look::text("Find a chat or plan…", look::LABEL, Weight::Regular, look::Ink::of(&p).tertiary))
            .font(font(look::LABEL))
            .desired_width(f32::INFINITY)
            .margin(egui::Margin::symmetric(10, 6)),
    );
    let response = response.accessible_name("Find a chat or plan");
    touch::opens_keyboard(ui, &response);
    let query = client.simple.plan_query.trim().to_lowercase();
    ui.add_space(12.0);
    let plans = backend.plans();
    let selected = displayed_plan(backend, client);
    let bottom = reserved + 8.0;
    egui::ScrollArea::vertical()
        .id_salt("simple-plan-list")
        .max_height((ui.available_height() - bottom).max(60.0))
        .show(ui, |ui| {
            let mut matches = history::list(ui, backend, client, &query, include_open);
            if matches > 0 {
                ui.add_space(10.0);
            }
            if plans.iter().any(|plan| shown(plan) && (include_open || plan.status != PlanStatus::Open)) {
                ui.label(look::text("Plans", look::LABEL, Weight::Semibold, look::Ink::of(&p).secondary));
                ui.add_space(4.0);
            }
            for (label, status) in
                [("Plans", PlanStatus::Open), ("Completed", PlanStatus::Completed), ("Archived", PlanStatus::Archived)]
            {
                if status == PlanStatus::Open && !include_open {
                    continue;
                }
                let mut indices: Vec<_> = plans
                    .iter()
                    .enumerate()
                    .rev()
                    .filter(|(_, plan)| {
                        plan.status == status
                            && shown(plan)
                            && (query.is_empty()
                                || [
                                    plan.goal.as_str(),
                                    &plan.id,
                                    &plan.tab_name,
                                    plan.first_message.as_deref().unwrap_or(""),
                                ]
                                .iter()
                                .any(|text| text.to_lowercase().contains(&query)))
                    })
                    .map(|(i, _)| i)
                    .collect();
                indices.sort_by_key(|&i| std::cmp::Reverse(plans[i].created_at));
                if indices.is_empty() {
                    continue;
                }
                matches += indices.len();
                let mut rows = |ui: &mut egui::Ui| {
                    for &i in &indices {
                        if rail_row_visible(ui, PLAN_ROW) {
                            ui.push_id(i, |ui| {
                                plan_item(
                                    ui,
                                    backend,
                                    client,
                                    i,
                                    client.simple.chat_id.is_none()
                                        && client.simple.past_chat.is_none()
                                        && selected == Some(i),
                                );
                            });
                        }
                    }
                };
                if status == PlanStatus::Open {
                    rows(ui);
                } else {
                    egui::CollapsingHeader::new(look::text(
                        format!("{label} ({})", indices.len()),
                        look::SMALL,
                        Weight::Medium,
                        look::Ink::of(&p).secondary,
                    ))
                    .id_salt(("simple-plan-folder", label))
                    .open((!query.is_empty()).then_some(true))
                    .show_unindented(ui, rows);
                }
                ui.add_space(8.0);
            }
            if matches == 0 && !query.is_empty() {
                ui.label(look::text(
                    "No matching chats or plans",
                    look::LABEL,
                    Weight::Regular,
                    look::Ink::of(&p).secondary,
                ));
            }
            if matches == 0 && query.is_empty() {
                ui.label(look::text(
                    if include_open { "No plans yet" } else { "No past sessions" },
                    look::LABEL,
                    Weight::Regular,
                    look::Ink::of(&p).tertiary,
                ));
            }
        });
}

/// A plan's goal on one line, or a word for a plan without one yet.
pub(crate) fn goal(text: &str) -> String {
    let title = crate::markdown::plain_title(text);
    if title.is_empty() { "Untitled plan".into() } else { title }
}

pub(crate) const PLAN_ROW: f32 = 50.0;

/// Preserve the scroll extent without constructing widgets for fixed-height rows outside the rail.
pub(crate) fn rail_row_visible(ui: &mut egui::Ui, height: f32) -> bool {
    let top = ui.next_widget_position().y;
    let visible = ui.clip_rect();
    if top + height >= visible.top() && top <= visible.bottom() {
        true
    } else {
        ui.add_space(height + ui.spacing().item_spacing.y);
        false
    }
}

/// A plan's state as a mark centred on `dot`: a haloed dot while it runs, a diamond while it needs the user, a tick
/// once it is finished, else a quiet ring. The rail, the full window's BOARDS and the start screen's cards share it.
pub(crate) fn plan_mark(painter: &egui::Painter, dot: egui::Pos2, plan: &crate::PlanRow, p: &Palette) {
    match plan.state {
        _ if plan.awaits_approval() => {
            let d = |x: f32, y: f32| dot + vec2(x, y);
            let diamond = vec![d(0.0, -5.0), d(5.0, 0.0), d(0.0, 5.0), d(-5.0, 0.0)];
            painter.add(egui::Shape::convex_polygon(diamond, p.warning, Stroke::NONE));
        }
        PlanState::Running(_) => {
            painter.circle_filled(dot, 7.0, p.accent.gamma_multiply(0.18));
            painter.circle_filled(dot, 3.5, p.accent);
        }
        PlanState::NeedsYou => {
            let d = |x: f32, y: f32| dot + vec2(x, y);
            let diamond = vec![d(0.0, -5.0), d(5.0, 0.0), d(0.0, 5.0), d(-5.0, 0.0)];
            painter.add(egui::Shape::convex_polygon(diamond, p.warning, Stroke::NONE));
        }
        PlanState::Completed | PlanState::Archived => {
            flow::tick(painter, dot, 9.0, Stroke::new(1.6, p.success.gamma_multiply(0.8)))
        }
        PlanState::Idle => {
            painter.circle_stroke(dot, 3.5, Stroke::new(1.2, p.quiet));
        }
    }
}

/// How a plan stands, in a few words and their colour: waits for approval, needs you, how many run and how much is
/// done, or how it ended. A finished plan says when with `dated`, which reads the host's files.
pub(crate) fn plan_detail(
    backend: &dyn Backend,
    index: usize,
    plan: &crate::PlanRow,
    dated: bool,
    p: &Palette,
) -> (String, Color32) {
    let ink = look::Ink::of(p);
    if plan.awaits_approval() {
        ("waits for your approval".to_string(), p.warning)
    } else if plan.status == PlanStatus::Open && plan.total == 0 {
        ("Planning".into(), ink.secondary)
    } else if plan.state == PlanState::NeedsYou {
        ("needs you".to_string(), p.warning)
    } else if plan.status != PlanStatus::Open {
        let word = if plan.status == PlanStatus::Completed { "done" } else { "archived" };
        let word = if plan.total > 0 { format!("{word} · {} of {}", plan.done, plan.total) } else { word.to_string() };
        let date = if dated { backend.plan_date(index) } else { String::new() };
        (if date.is_empty() { word } else { format!("{word} · {date}") }, ink.tertiary)
    } else {
        let running = match plan.state {
            PlanState::Running(n) => format!("{n} running · "),
            _ => String::new(),
        };
        (format!("{running}{} of {} done", plan.done, plan.total), ink.secondary)
    }
}

/// One plan's row, `PLAN_ROW` high: its state's mark, its goal, and `detail` in `color` under it. Returns the
/// row's response; selected, it is filled and marked with the accent.
pub(crate) fn plan_row(
    ui: &mut egui::Ui,
    plan: &crate::PlanRow,
    (detail, color): (&str, Color32),
    selected: bool,
    p: &Palette,
) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), PLAN_ROW), Sense::click());
    let painter = ui.painter();
    if selected {
        painter.rect_filled(rect, 10.0, lerp(p.sidebar, p.foreground, 0.07));
        painter.rect_filled(Rect::from_min_size(pos2(rect.left(), rect.top() + 13.0), vec2(3.0, 24.0)), 1.5, p.accent);
    }
    crate::controls::feedback_where(ui, rect, &response, ui.rect_contains_pointer(rect), 10.0, p);
    plan_mark(painter, pos2(rect.left() + 16.0, rect.top() + 17.0), plan, p);
    let closed = plan.status != PlanStatus::Open;
    let goal = goal(plan.first_message.as_deref().unwrap_or(&plan.goal));
    let width = rect.width() - 40.0;
    let ink = look::Ink::of(p);
    let goal =
        flow::truncated(painter, &goal, font(look::LABEL), if closed { ink.secondary } else { ink.primary }, width);
    painter.galley(pos2(rect.left() + 32.0, rect.top() + 17.0 - goal.size().y / 2.0), goal, p.foreground);
    let detail =
        flow::truncated(painter, detail, font(look::SMALL), p.simple_text(color, look::TERTIARY_CONTRAST), width);
    painter.galley(pos2(rect.left() + 32.0, rect.top() + 35.0 - detail.size().y / 2.0), detail, color);
    let name = goal_text(plan);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, name.clone()));
    response
}

pub(crate) fn goal_text(plan: &crate::PlanRow) -> String {
    goal(plan.first_message.as_deref().unwrap_or(&plan.goal))
}

/// One plan in the rail: its state's mark, its goal and how it stands.
fn plan_item(ui: &mut egui::Ui, backend: &dyn Backend, client: &mut Client, index: usize, selected: bool) {
    let Some(plan) = backend.plan_row(index) else { return };
    let p = client.palette.clone();
    let (detail, color) = plan_detail(backend, index, &plan, true, &p);
    let response = plan_row(ui, &plan, (&detail, color), selected, &p);
    flow::record(ui, &format!("plan:{index}"), response.rect);
    if response.clicked() {
        open_plan(backend, client, index);
        if egui::containers::menu::is_in_menu(ui) {
            egui::Popup::close_all(ui.ctx());
            ui.close();
        }
    }
}

/// One part of the chief's conversation, as the transcript draws it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Said {
    /// What the user (or a steering human) asked.
    User(String),
    /// A note ATOMICS itself gave the chief, such as a wake.
    Atomics(String),
    /// The chief's answer.
    Chief(String),
    /// The chief planned tasks: the plan, by id, and how many.
    Planned(Option<String>, usize),
    Action {
        title: &'static str,
        request: String,
        error: Option<String>,
        failed: bool,
        /// The board the action was on, where the trace or the request names it.
        plan: Option<String>,
    },
    /// A page the chief pointed the user at with atomics_report_preview: its port, and the path and label it gave.
    Preview { port: u16, path: String, label: String },
}

/// The chief's actions that can send an approved board back for approval: a task added or edited.
const PLAN_EDITS: [&str; 3] = ["Add a task", "Edit a task", "Update a task"];

/// Where a board's decision belongs in the conversation: under the latest change the chief made to it, the plan it
/// set or a task it added or edited since. A change that waits for approval is asked for where it was made, not at
/// the board's first card.
fn latest_changes(said: &[(u64, Said)]) -> std::collections::HashMap<&str, usize> {
    let mut changes = std::collections::HashMap::new();
    for (index, (_, item)) in said.iter().enumerate() {
        match item {
            Said::Planned(Some(id), _) => {
                changes.insert(id.as_str(), index);
            }
            Said::Action { title, failed: false, plan: Some(id), .. } if PLAN_EDITS.contains(title) => {
                changes.insert(id.as_str(), index);
            }
            _ => {}
        }
    }
    changes
}

/// The chief's conversation from its trace: its prompts and answers, and the plans it made, oldest first.
pub fn conversation(trace: &atomics_core::trace_feed::TraceData) -> Vec<Said> {
    timed(trace).into_iter().map(|(_, said)| said).collect()
}

/// [`conversation`], each with when it happened (milliseconds since the epoch, by the host's clock).
pub fn timed(trace: &atomics_core::trace_feed::TraceData) -> Vec<(u64, Said)> {
    timed_for(trace, None)
}

fn timed_for(trace: &atomics_core::trace_feed::TraceData, plan: Option<&str>) -> Vec<(u64, Said)> {
    let conversation = trace.entries.last().map(|entry| entry.session_id.clone());
    let original_chat = plan.and_then(|id| {
        trace.entries.iter().find_map(|e| {
            (e.tool == "atomics_plan_set"
                && (e.plan.as_ref().and_then(|p| p.id.as_deref()) == Some(id) || e.plan_id.as_deref() == Some(id)))
            .then_some((e.chat_id.as_deref(), (e.at, e.seq)))
        })
    });
    trace
        .entries
        .iter()
        .filter(|entry| match plan {
            Some(id) => {
                entry.plan_id.as_deref() == Some(id)
                    || entry.plan.as_ref().and_then(|p| p.id.as_deref()) == Some(id)
                    || (entry.plan_id.is_none()
                        && original_chat.is_some_and(|(chat, first_set)| {
                            chat.is_some() && chat == entry.chat_id.as_deref() && (entry.at, entry.seq) < first_set
                        }))
                    // A board the chief planned while talking in this one: its card shows here, to approve where it
                    // was proposed, not only in the list of boards.
                    || (entry.op == TraceOp::Plan
                        && entry.tool == "atomics_plan_set"
                        && original_chat.is_some_and(|(chat, first_set)| {
                            chat.is_some() && chat == entry.chat_id.as_deref() && (entry.at, entry.seq) > first_set
                        }))
                    // What the chief says in a turn no board started (a wake, a restart) is about the boards of its
                    // chat: it shows on each of them, where the person is looking, not only in the chief's own chat.
                    || (entry.plan_id.is_none()
                        && entry.turn.as_ref().is_some_and(|turn| turn.role == TurnRole::Chief)
                        && original_chat.is_some_and(|(chat, first_set)| {
                            chat.is_some() && chat == entry.chat_id.as_deref() && (entry.at, entry.seq) > first_set
                        }))
            }
            None => Some(&entry.session_id) == conversation.as_ref(),
        })
        .filter_map(|entry| match &entry.turn {
            Some(turn) => Some(match turn.role {
                TurnRole::User if atomics_core::trace::is_note(&turn.text) => Said::Atomics(turn.text.clone()),
                TurnRole::User => Said::User(turn.text.clone()),
                TurnRole::Chief => Said::Chief(turn.text.clone()),
            })
            .map(|said| (entry.at, said)),
            None if entry.op == TraceOp::Plan
                && entry.tool == "atomics_plan_set"
                && entry.state == atomics_core::trace::TraceState::Ok =>
            {
                let plan = entry.plan.as_ref();
                Some((
                    entry.at,
                    Said::Planned(
                        plan.and_then(|p| p.id.clone()).or(entry.plan_id.clone()),
                        plan.map_or(0, |p| p.tasks.len() + entry.omitted),
                    ),
                ))
            }
            None if entry.phase == atomics_core::trace::TracePhase::Post
                && entry.server == "atomics"
                && entry.tool == "atomics_report_preview" =>
            {
                if entry.state != atomics_core::trace::TraceState::Ok {
                    return None;
                }
                let args = serde_json::from_str::<serde_json::Value>(&entry.summary).ok()?;
                let port = u16::try_from(args.get("port")?.as_u64()?).ok().filter(|port| *port > 0)?;
                let text = |key: &str| args.get(key).and_then(|v| v.as_str()).unwrap_or_default().to_owned();
                Some((entry.at, Said::Preview { port, path: text("path"), label: text("label") }))
            }
            None if entry.phase == atomics_core::trace::TracePhase::Post && entry.server == "atomics" => {
                let title = match entry.tool.as_str() {
                    "atomics_start" => "Start an agent",
                    "atomics_send" => "Send a message",
                    "atomics_plan_broadcast" => "Message the board",
                    "atomics_plan_dispatch" => "Dispatch tasks",
                    "atomics_plan_update" => "Update a task",
                    "atomics_plan_integrate" => "Integrate a task",
                    "atomics_plan_add" => "Add a task",
                    "atomics_plan_patch" => "Edit a task",
                    "atomics_plan_close" => "Close the board",
                    _ => return None,
                };
                let failed = entry.state == atomics_core::trace::TraceState::Error;
                let plan = entry.plan_id.clone().or_else(|| {
                    let args = serde_json::from_str::<serde_json::Value>(&entry.summary).ok()?;
                    args.get("plan")?.as_str().filter(|id| !id.is_empty()).map(str::to_owned)
                });
                Some((
                    entry.at,
                    Said::Action { title, request: entry.summary.clone(), error: entry.error.clone(), failed, plan },
                ))
            }
            None => None,
        })
        .collect()
}

/// A task's state in a word, for the conversation's list of what the chief started.
fn state_word(status: TaskStatus, live: Live, p: &Palette) -> (&'static str, Color32) {
    match (status, live) {
        (_, Live::Waiting) => ("Needs you", p.warning),
        (TaskStatus::Running, Live::Working) => ("Working…", p.accent),
        (TaskStatus::Running, _) => ("Waiting", p.muted),
        (TaskStatus::Planned, _) => ("Planned", p.quiet),
        (TaskStatus::Review, _) => ("Ready for review", p.info),
        (TaskStatus::Blocked, _) => ("Blocked", p.error),
        (TaskStatus::Done, _) => ("Done", p.success),
    }
}

/// A message the user sent the chief, until the chief's conversation shows it.
#[derive(Debug, Clone, PartialEq)]
pub struct Outgoing {
    provider_chat: String,
    pub text: String,
    plan: Option<String>,
    /// Submitted to the host. Only a trace turn confirms delivery to the chief.
    pub sent: bool,
    now: bool,
    chief: Option<String>,
    after: u64,
}

/// The same text can be sent twice. Claim only a user turn after submission and only once.
fn delivered(out: &Outgoing, entry: &atomics_core::trace::TraceEntry) -> bool {
    let body = atomics_core::trace::chat_body(&out.text).trim();
    let thread = Some(out.provider_chat.as_str()).filter(|thread| !thread.is_empty());
    let plan = out.text.lines().next().and_then(|line| line.strip_prefix("[Plan ")?.strip_suffix(']'));
    entry.seq > out.after
        && plan.is_none_or(|plan| entry.plan_id.as_deref() == Some(plan))
        && [atomics_core::trace::chat_scope(&out.text), thread].contains(&entry.chat_id.as_deref())
        && entry.turn.as_ref().is_some_and(|turn| {
            turn.role == TurnRole::User
                && (turn.text.trim() == body
                    || entry.truncated && turn.text.strip_suffix('…').is_some_and(|prefix| body.starts_with(prefix)))
        })
}

fn reconcile_outbox(state: &mut State, trace: &atomics_core::trace_feed::TraceData) {
    if state.outbox.is_empty() {
        return;
    }
    let mut claimed = std::collections::HashSet::new();
    state.outbox.retain_mut(|out| {
        if !out.sent
            || out.provider_chat != state.provider_chat
            || out.chief.as_ref().is_some_and(|id| trace.session.as_ref().is_some_and(|session| session != id))
        {
            return true;
        }
        for entry in &trace.entries {
            if delivered(out, entry) {
                if claimed.insert(entry.seq) {
                    return false;
                }
                out.after = entry.seq;
            }
        }
        true
    });
}

const SEND_NOW_HELP: &str = "Send now interrupts the chief’s current step.";
const WAITING_FOR_STEP: &str = "Waiting for the chief to finish its step";

/// What the chief's column shows as a whole.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Column {
    Conversation,
    /// The conversation, with the chief's terminal under it for a question of its own.
    Asking,
    /// The chief's terminal instead of the conversation.
    Terminal,
    Welcome,
}

/// Notes what the chief's column shows. A change is logged with how long the last view lasted, so that a view that
/// comes and goes at once (a flash) can be found in the log afterwards.
fn column_shows(client: &mut Client, column: Column, now: f64) {
    match client.simple.column {
        Some((shown, _)) if shown == column => {}
        previous => {
            if let Some((shown, since)) = previous {
                watch("column", &format!("shows {column:?} after {shown:?} for {:.0} ms", (now - since) * 1000.0));
            }
            client.simple.column = Some((column, now));
        }
    }
}

/// How long the chief's terminal must seem to ask before the view shows it: longer than a message's delivery takes.
const ASK_SETTLES: f64 = 1.0;

/// How long a starting chief may go without its hooks before the view shows its terminal: it sits at a question.
pub const QUICK_ANSWER_AFTER: f64 = 6.0;

/// Example first messages, for an empty conversation.
/// Each with the few words its chip shows and the whole first message a click fills in.
const EXAMPLES: [(&str, &str); 3] = [
    ("Explain this project", "Look around this project and tell me what it does"),
    ("Fix the failing tests", "Fix the failing tests and explain what was wrong"),
    ("Plan from my tickets", "Plan this week's work from my tickets"),
];
/// The third example where no ticket system is connected.
const WITHOUT_TICKETS: (&str, &str) =
    ("Suggest improvements", "Suggest three small improvements to this project, without changing anything yet");

/// How long ago, in a few words.
/// How long ago, in a few words; nothing for a time that cannot be right (before 2020, ahead of now, or more than a
/// year back), rather than a wrong one.
pub fn ago(then_ms: u64, now_ms: u64) -> Option<String> {
    const YEAR_MS: u64 = 366 * 24 * 3600 * 1000;
    const SINCE_MS: u64 = 1_577_836_800_000; // 2020-01-01
    if then_ms < SINCE_MS || now_ms < SINCE_MS || then_ms > now_ms + 60_000 || now_ms - then_ms.min(now_ms) > YEAR_MS {
        return None;
    }
    let secs = now_ms.saturating_sub(then_ms) / 1000;
    Some(match secs {
        0..45 => "just now".into(),
        45..3600 => format!("{} min", secs.div_ceil(60)),
        3600..86400 => format!("{} h", secs / 3600),
        _ => format!("{} d", secs / 86400),
    })
}

/// The same reading width for a live conversation and its saved transcript.
fn conversation_column(rect: Rect) -> Rect {
    Rect::from_center_size(rect.center(), vec2(rect.width().min(808.0), rect.height()))
}

/// The chief's conversation as a chat: what the user sent at once, with where it stands; the chief's answers; the
/// plans it made, as cards; while it works, what it is doing; while it starts, how long, and when it sits at a
/// question of its own (a sign-in, a trust or theme prompt), its terminal right in the chat. One click shows its
/// whole terminal in place, and "← Chat" comes back. The box to write to it is there before the chief runs: the
/// first message starts it.
pub fn chat(
    ui: &mut egui::Ui,
    rect: Rect,
    backend: &dyn Backend,
    client: &mut Client,
    terminals: &mut dyn TerminalSurface,
) {
    if let Some(saved) = client.simple.past_chat.clone() {
        history::read(ui, rect, backend, client, &saved);
        return;
    }
    let p = client.palette.clone();
    ui.painter().rect_filled(rect, 0.0, p.background);
    let gutter = if touch::stacks(client.touch) { 16.0 } else { 24.0 };
    let inner = rect.shrink2(vec2(gutter, 0.0));
    let now = ui.input(|i| i.time);
    let chosen = client.simple.chat_plan.as_ref().and_then(|id| backend.plans().iter().find(|p| &p.id == id).cloned());
    let history = chosen.as_ref().is_some_and(|p| p.status != PlanStatus::Open);
    let chief = chief_session(backend);
    let active_chat = backend.active_chief_chat();
    let thread = chosen.as_ref().map_or(client.simple.provider_chat.as_str(), |plan| plan.thread.as_str());
    let active_thread = active_chat.as_deref().is_none_or(|active| active == thread);
    let thread_chief = backend.thread_chief(thread);
    let mut options = backend.available_chiefs();
    if let (Some(options), Some(choice)) = (&mut options, &thread_chief) {
        options.selected = choice.clone();
    }
    let matches_session = active_chat.as_ref().is_none_or(|id| id == &client.simple.provider_chat)
        && chief.as_ref().is_none_or(|(_, s)| chief_on_board(s, client.simple.chat_plan.as_deref()));
    let starting = matches_session && chief.as_ref().is_some_and(|(_, s)| s.status == AgentStatus::Starting);
    client.simple.chief_starting = match (starting, client.simple.chief_starting) {
        (true, None) => Some(now),
        (true, since) => since,
        (false, _) => None,
    };
    // Its terminal shows what it asks where nothing here can answer it: a menu named so, and any other question that
    // comes with no request to decide.
    let asking = matches_session
        && chief.as_ref().is_some_and(|(index, s)| match s.status_hint.as_deref() {
            Some(hint) => atomics_core::approvals::answered_in_terminal(hint),
            None => s.status == AgentStatus::NeedsInput && backend.session_approval(*index).is_none(),
        });
    // Its terminal comes up once the question stays. Delivering a message or a wake can look like one for a moment,
    // and a terminal flashing up and away is all that would show of that.
    client.simple.asking_since = asking.then(|| client.simple.asking_since.unwrap_or(now));
    let asks = client.simple.asking_since.is_some_and(|since| now - since >= ASK_SETTLES);
    if asking && !asks {
        ui.ctx().request_repaint_after(std::time::Duration::from_secs_f64(ASK_SETTLES));
    }
    let stuck = asks || client.simple.chief_starting.is_some_and(|since| now - since >= QUICK_ANSWER_AFTER);
    // The header: who the chief is and how it stands, and its terminal one click away.
    let header = Rect::from_min_size(pos2(inner.left(), rect.top() + 12.0), vec2(inner.width(), 34.0));
    let painter = ui.painter().clone();
    let c = pos2(header.left() + 14.0, header.center().y);
    let animate = matches_session
        && !reduce_motion(backend, client)
        && chief.as_ref().is_some_and(|(_, s)| s.status == AgentStatus::Working);
    crate::chief::provider_icon(
        &crate::status::chief_icon_painter(ui, &painter, animate),
        Rect::from_center_size(c, vec2(23.0, 23.0)),
        thread_chief
            .as_ref()
            .map(|choice| choice.agent)
            .or_else(|| crate::chief::provider(backend, chief.as_ref().filter(|_| active_thread).map(|(_, row)| row))),
        p.accent,
        p.foreground,
    );
    let ink = look::Ink::of(&p);
    // A word under the name only for what the thread does not show: its own activity is there, animated.
    let size = chief.as_ref().filter(|_| matches_session).and_then(|(_, session)| session.context).map(|tokens| {
        (format!("{} tokens", thousands(tokens)), if tokens >= LARGE_CONTEXT { p.warning } else { ink.tertiary })
    });
    let status = match &chief {
        _ if options.as_ref().is_some_and(|o| o.switching) => Some(("Switching chief…", ink.tertiary)),
        Some(_) if stuck => Some(("Needs a quick answer", p.warning)),
        Some((_, session)) if matches_session && session.needs_user() => Some((session.status_label(), p.warning)),
        _ if history => Some(("Plan history", ink.secondary)),
        // How much it holds says when to start another with a fresh context.
        _ => size.as_ref().map(|(words, color)| (words.as_str(), *color)),
    };
    let name_y = if status.is_some() { c.y - 7.0 } else { c.y };
    look::paint(
        &painter,
        pos2(c.x + 24.0, name_y),
        Align2::LEFT_CENTER,
        "Chief",
        look::TITLE,
        Weight::Semibold,
        ink.primary,
    );
    if let Some((status, color)) = status {
        // Its size is no state, and has no mark.
        let sized = size.as_ref().is_some_and(|(words, _)| words == status);
        if !sized {
            painter.circle_filled(pos2(c.x + 27.5, c.y + 9.0), 3.0, color);
        }
        let x = if sized { c.x + 24.0 } else { c.x + 35.0 };
        painter.text(pos2(x, c.y + 9.0), Align2::LEFT_CENTER, status, font(look::SMALL), color);
    }
    let has_chat = backend.chat();
    let expand = Rect::from_min_size(pos2(header.right() - 34.0, header.top()), vec2(34.0, 34.0));
    let response = ui.interact(expand, ui.scope_id().with("chief-expand"), Sense::click());
    let name = if client.simple.chat_focus { "Restore layout" } else { "Expand chat" };
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, name));
    flow::record(ui, "expand-chat", expand);
    crate::controls::feedback(ui, expand, &response, 8.0, &p);
    for x in [-1.0, 1.0] {
        for y in [-1.0, 1.0] {
            let (distance, leg) = if client.simple.chat_focus { (3.0, 4.0) } else { (7.0, -4.0) };
            let corner = expand.center() + vec2(x * distance, y * distance);
            painter.line_segment([corner + vec2(leg * x, 0.0), corner], Stroke::new(1.5, p.muted));
            painter.line_segment([corner, corner + vec2(0.0, leg * y)], Stroke::new(1.5, p.muted));
        }
    }
    if response.on_hover_text(name).clicked() {
        client.simple.chat_focus = !client.simple.chat_focus;
    }
    // The chief's terminal: back from it with a pill, to it from a menu, where a newcomer need not see it.
    if chief.is_some() && has_chat {
        if client.simple.chief_terminal {
            let toggle = Rect::from_min_size(pos2(expand.left() - 122.0, header.top() + 4.0), vec2(118.0, 26.0));
            let mut child = ui.new_child(
                egui::UiBuilder::new()
                    .id_salt("simple-chief-toggle")
                    .max_rect(toggle)
                    .layout(egui::Layout::right_to_left(egui::Align::Center)),
            );
            if pill(&mut child, "←  Chat", false, client).clicked() {
                client.simple.chief_terminal = false;
            }
        } else {
            let more = Rect::from_min_size(pos2(expand.left() - 36.0, header.top()), vec2(34.0, 34.0));
            chief_menu(ui, more, client);
        }
    }
    let line = header.bottom() + 10.0;
    if let Some(options) = options {
        let controls =
            if chief.is_some() && has_chat { if client.simple.chief_terminal { 126.0 } else { 40.0 } } else { 4.0 };
        let (top, bottom) =
            if status.is_some() { (header.top() - 1.0, header.center().y + 7.0) } else { (c.y - 13.0, c.y + 13.0) };
        let slot = Rect::from_min_max(pos2(header.left() + 92.0, top), pos2(expand.left() - controls, bottom));
        model::picker(ui, slot, &options, chief.as_ref().map(|(_, s)| s.id.as_str()), active_thread, backend, client);
    }
    painter.hline(inner.x_range(), line, Stroke::new(1.0, p.separator));
    let mut body = Rect::from_min_max(pos2(rect.left(), line + 1.0), rect.max);
    if client.simple.chat_id.is_some() {
        let plan = selected_plan(backend);
        let nav = body.shrink2(vec2(gutter, 0.0)).with_max_y(body.top() + 40.0);
        let mut row = ui.new_child(
            egui::UiBuilder::new()
                .id_salt("session-back")
                .max_rect(nav)
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
        );
        let label = if plan.is_some() { "Back to board" } else { "Back to chief" };
        if row
            .add(
                egui::Button::new(look::text(label, look::LABEL, Weight::Medium, ink.secondary))
                    .frame_when_inactive(false),
            )
            .clicked()
        {
            client.simple.chat_focus = false;
            if let Some(i) = plan {
                open_plan(backend, client, i);
            } else {
                open_chat(backend, client, None);
            }
            ui.ctx().request_repaint();
            return;
        }
        body.min.y = nav.bottom();
        // What the chat made, where it has no board to show it.
        let made = client.simple.chat_id.as_ref().and_then(|id| {
            let history = backend.chief_history();
            history.iter().find(|chat| &chat.conversation == id).map(|chat| chat.output.clone())
        });
        if let Some(made) = made.filter(|made| !made.is_empty()) {
            let area = body.shrink2(vec2(gutter, 0.0));
            let mut row = ui.new_child(egui::UiBuilder::new().id_salt("chat-output").max_rect(area));
            crate::output::strip(&mut row, &made, &p);
            body.min.y = row.min_rect().bottom() + 6.0;
        }
    }
    if !history
        && let Some((_, session)) = &chief
        && !backend.previews(Some(&session.id)).is_empty()
    {
        let area = body.shrink2(vec2(gutter, 0.0));
        let mut child = ui.new_child(egui::UiBuilder::new().id_salt("chief-previews").max_rect(area));
        child.shrink_clip_rect(area);
        egui::ScrollArea::vertical().max_height((area.height() * 0.25).min(124.0)).show(&mut child, |ui| {
            preview_pills(ui, &session.id, backend, client);
        });
        body.min.y = child.min_rect().bottom() + 4.0;
    }
    if !history
        && backend.active_chief_chat().is_none_or(|id| id == client.simple.provider_chat)
        && let Some((index, session)) = &chief
        && (client.simple.chief_terminal || !has_chat || session.outside)
    {
        column_shows(client, Column::Terminal, now);
        chief_terminal(ui, body.shrink2(vec2(6.0, 4.0)), *index, session, backend, client, terminals);
        return;
    }
    let permission = chief
        .as_ref()
        .filter(|_| matches_session)
        .and_then(|(index, _)| backend.session_approval(*index).map(|pending| (*index, pending)));
    let composer_h = composer_height(ui, inner.width(), body.height(), &client.simple.composer);
    let composer = Rect::from_min_max(
        pos2(inner.left(), body.bottom() - composer_h - 14.0),
        pos2(inner.right(), body.bottom() - 14.0),
    );
    let archived = chosen.as_ref().is_some_and(|plan| plan.status == PlanStatus::Archived);
    let transcript_bottom = if archived { body.bottom() } else { composer.top() - 8.0 };
    let transcript = Rect::from_min_max(pos2(inner.left(), body.top()), pos2(inner.right(), transcript_bottom));
    flush(backend, client);
    let Conversation { trace: live, merged: trace, said, .. } = shown_conversation(chosen.as_ref(), backend, client);
    reconcile_outbox(&mut client.simple, &live);
    let outbox: Vec<_> = client
        .simple
        .outbox
        .iter()
        .enumerate()
        .filter(|(_, out)| {
            out.provider_chat == client.simple.provider_chat
                && out.plan.as_ref() == client.simple.chat_id.as_ref().or(client.simple.chat_plan.as_ref())
        })
        .map(|(index, _)| index)
        .collect();
    // The chief of a chat that joined a session may work for another of its chats or boards: until this chat waits for
    // an answer, its work is not shown as this one's.
    let asked = !outbox.is_empty() || said.last().is_some_and(|(_, said)| matches!(said, Said::User(_)));
    let working_here = matches_session
        && (client.simple.chat_id.is_none() || active_chat.as_ref() == client.simple.chat_id.as_ref() || asked)
        && chief.as_ref().is_some_and(|(_, session)| session.status == AgentStatus::Working);
    // Keep an empty conversation anchored while the first turn arrives. Never hold a
    // different conversation or defer a permission request, a terminal question or a message.
    let blank = chosen.is_none() && said.is_empty() && outbox.is_empty() && permission.is_none();
    if blank && (working_here || stuck) {
        client.simple.welcome_after = Some((client.simple.provider_chat.clone(), now + 0.8));
    }
    let settling = blank
        && !working_here
        && !stuck
        && client
            .simple
            .welcome_after
            .as_ref()
            .is_some_and(|(thread, until)| thread == &client.simple.provider_chat && now < *until);
    if settling {
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
    } else if !blank || (!working_here && !stuck) {
        client.simple.welcome_after = None;
    }
    let empty = blank && !stuck && !working_here && !settling;
    if empty && body.height() > 290.0 {
        // On the optical centre, a little above the middle, as a page's title would be.
        let middle = body.top() + body.height() * 0.42;
        let composer = Rect::from_center_size(pos2(inner.center().x, middle), vec2(inner.width(), composer_h));
        let heading = if client.simple.chat_id.is_some() { "How can I help?" } else { "What would you like to do?" };
        let roomy = composer.top() - body.top() >= 160.0 && composer.width() >= 420.0;
        let title_y = composer.top() - if roomy { 50.0 } else { 20.0 };
        if roomy {
            look::welcome_mark(ui, body, pos2(composer.center().x, title_y - 65.0), &p);
            look::paint(
                ui.painter(),
                pos2(composer.center().x, composer.top() - 19.0),
                Align2::CENTER_BOTTOM,
                "The chief is your AI assistant. Start with a question or a task.",
                look::LABEL,
                Weight::Regular,
                look::Ink::of(&p).secondary,
            );
        }
        look::paint(
            ui.painter(),
            pos2(composer.center().x, title_y),
            Align2::CENTER_BOTTOM,
            heading,
            if roomy { 29.0 } else { look::DISPLAY },
            Weight::Semibold,
            p.foreground,
        );
        composer_box(ui, composer, chief.as_ref().map(|(_, s)| s), backend, client);
        let mut suggestions = Rect::from_min_max(pos2(inner.left(), composer.bottom() + 14.0), inner.max);
        if unsent(backend, client)
            && let Some(id) = client.simple.chat_id.clone()
        {
            let area = suggestions.with_max_y(suggestions.top() + 84.0);
            let mut row = ui.new_child(egui::UiBuilder::new().id_salt("new-chat-context").max_rect(area));
            let mut fresh = !client.simple.joins.contains_key(&id);
            let before = client.simple.before_chat.clone();
            let going_on = thread_session(backend, &before);
            let options = backend.available_chiefs().filter(|_| backend.chief_choice());
            let mut choice = options.as_ref().map(|options| chat_chief(client, &id, options));
            let mut picked = false;
            let picker = options.as_ref().zip(choice.as_mut()).map(|(options, choice)| {
                |ui: &mut egui::Ui, fresh| {
                    picked = model::new_thread_chief(ui, "new-chat-chief", options, choice, fresh, &p)
                }
            });
            let context = fresh_context(&mut row, &mut fresh, going_on.as_ref(), &p, picker);
            if let Some(choice) = choice.filter(|_| picked) {
                client.simple.chat_chiefs.insert(id.clone(), choice.clone());
                let expected_session = chief_session(backend).map(|(_, s)| s.id);
                client.send(Command::Manage(atomics_core::ops::HostAction::OpenChiefChat {
                    chat: id.clone(),
                    expected_session,
                    chief: Some(choice),
                }));
            }
            if context.changed() {
                if fresh {
                    client.simple.joins.remove(&id);
                } else {
                    client.simple.joins.insert(id.clone(), before);
                }
                let target = session_scope(backend, client, Some(&id));
                select_provider_session(backend, client, &target);
                client.simple.provider_chat = target;
            }
            suggestions.min.y = row.min_rect().bottom() + 10.0;
        }
        let mut chips = ui.new_child(
            egui::UiBuilder::new()
                .id_salt("welcome-suggestions")
                .max_rect(suggestions)
                .layout(egui::Layout::top_down(egui::Align::Center)),
        );
        examples(&mut chips, backend, client, true);
        column_shows(client, Column::Welcome, now);
        return;
    }
    column_shows(client, if stuck { Column::Asking } else { Column::Conversation }, now);
    let now_ms = backend.trace_now_ms().max(said.last().map_or(0, |(at, _)| *at));
    // The scroll bar runs in the gutter beside the column, clear of the bubbles' and cards' edges.
    let scrolled = transcript.with_max_x(transcript.right() + (gutter - 6.0).clamp(0.0, 14.0));
    let mut child = ui.new_child(
        egui::UiBuilder::new()
            .id_salt("simple-transcript")
            .max_rect(scrolled)
            .layout(egui::Layout::top_down(egui::Align::Min)),
    );
    child.set_clip_rect(scrolled);
    // Keep the bar over the gutter with no layout reservation, including under a different scroll style.
    let scroll = &mut child.spacing_mut().scroll;
    scroll.floating = true;
    scroll.floating_allocated_width = 0.0;
    scroll.bar_width = scroll.bar_width.min((scrolled.right() - transcript.right() - scroll.bar_outer_margin).max(1.0));
    let width = transcript.width().max(0.0).round_to_pixels(ui.pixels_per_point());
    let scrolled = egui::ScrollArea::vertical()
        .id_salt(("simple-transcript-scroll", client.simple.chat_id.as_ref(), chosen.as_ref().map(|p| &p.id)))
        .stick_to_bottom(true)
        .auto_shrink([false, false])
        .show(&mut child, |ui| {
            ui.set_width(width);
            if let Some(plan) = chosen.as_ref().filter(|_| history) {
                let ink = look::Ink::of(&p);
                ui.label(look::text(goal(&plan.goal), look::TITLE, Weight::Semibold, ink.primary));
                let state = if plan.status == PlanStatus::Completed { "Completed" } else { "Archived" };
                let summary = format!("{state} · {} of {} tasks accepted", plan.done, plan.total);
                ui.label(look::text(summary, look::LABEL, Weight::Regular, ink.secondary));
                if pill(ui, "View final board", false, client).clicked() {
                    client.simple.chat_focus = false;
                    client.simple.pane = Pane::Work;
                    client.simple.work = Work::Flow;
                }
                ui.add_space(16.0);
            }
            ui.add_space(14.0);
            if !history && said.is_empty() && outbox.is_empty() && !working_here && !stuck && !settling {
                if let Some(plan) = chosen.as_ref() {
                    ui.label(look::text(goal(&plan.goal), look::TITLE, Weight::Semibold, p.foreground));
                    ui.label(look::text(
                        "Message the chief to start this board’s conversation.",
                        look::LABEL,
                        Weight::Regular,
                        ink.secondary,
                    ));
                } else {
                    if client.simple.chat_id.is_some() {
                        ui.label(look::text("How can I help?", look::TITLE, Weight::Semibold, p.foreground));
                    } else {
                        first_use(ui, backend, client);
                    }
                }
            }
            with_transcript_width(ui, width, |ui| transcript_messages(ui, width, &said, now_ms, backend, client));
            // Restored and ctl-created proposals can arrive before their trace card.
            if client.simple.chat_id.is_none()
                && let Some(index) = displayed_plan(backend, client)
                && let Some(row) = backend.plan_row(index)
                && row.status == PlanStatus::Open
                && !latest_changes(&said).contains_key(row.id.as_str())
            {
                if row.awaits_approval() {
                    transcript_item(ui, &Said::Planned(Some(row.id), row.total), true, backend, client);
                } else {
                    approval_controls(ui, index, backend, client);
                }
            }
            for &index in &outbox {
                outgoing_bubble(ui, index, chief.as_ref().map(|(_, chief)| chief), backend, client);
                ui.add_space(ACTIONS);
            }
            if matches_session
                && (working_here || client.simple.chat_id.is_none() || !said.is_empty() || !outbox.is_empty())
                && (!history
                    || !outbox.is_empty()
                    || chief.as_ref().is_some_and(|(_, s)| s.needs_user())
                    || trace
                        .entries
                        .iter()
                        .rev()
                        .find(|e| e.turn.is_some())
                        .is_some_and(|e| e.plan_id.as_deref() == chosen.as_ref().map(|p| p.id.as_str())))
                && let Some((index, session)) = &chief
            {
                chief_now(ui, *index, session, stuck, now, backend, client, terminals);
            }
            if let Some((index, pending)) = &permission {
                ui.add_space(8.0);
                // The chief is named Chief everywhere, whichever provider runs it.
                approvals::card(ui, *index, pending, "Chief", backend, client);
            }
            ui.add_space(8.0);
        });
    settle_at_bottom(ui, &scrolled);
    if !archived {
        composer_box(ui, composer, chief.as_ref().map(|(_, s)| s), backend, client);
    }
}

/// What an empty conversation offers: what to do, and examples to start from; and what setup still misses.
/// Variable-height bubbles are measured once at the pane's current width. A scroll keeps their
/// real heights and draws only rows near the viewport, including their links and hover actions.
#[derive(Debug, Clone, Default)]
struct TranscriptRows {
    layout: Option<(egui::Id, u32, u32)>,
    rows: Vec<((u64, Said), Option<f32>)>,
}

impl TranscriptRows {
    fn sync(&mut self, layout: (egui::Id, u32, u32), said: &[(u64, Said)]) {
        if self.layout != Some(layout) {
            if let Some(was) = self.layout.filter(|_| !self.rows.is_empty()) {
                let why = if was.0 != layout.0 {
                    "it moved in the window".to_string()
                } else if was.1 != layout.1 {
                    format!("its width went from {:.0} to {:.0}", f32::from_bits(was.1), f32::from_bits(layout.1))
                } else {
                    "the scale changed".to_string()
                };
                watch("laid-out-again", &format!("all {} messages are laid out again: {why}", self.rows.len()));
            }
            self.rows.clear();
            self.layout = Some(layout);
        }
        if self.rows.len() == said.len() && self.rows.iter().zip(said).all(|((row, _), item)| row == item) {
            return;
        }
        let before = self.rows.len();
        let mut heights: std::collections::HashMap<_, _> = std::mem::take(&mut self.rows).into_iter().collect();
        self.rows = said.iter().map(|item| (item.clone(), heights.remove(item).flatten())).collect();
        let new = self.rows.iter().filter(|(_, height)| height.is_none()).count();
        if before > 0 && new > 2 {
            watch("rows-changed", &format!("{new} of {} messages are new or changed (it had {before})", said.len()));
        }
    }
}

/// A line in the log about what made the chief's column change, at most one a second of each kind, with how many
/// more there were. The log is the desktop's; a browser has none.
/// A scroll held at its bottom follows its content only after painting it: egui moves the offset once the frame has
/// drawn the content at the last frame's. Where the conversation grew or shrank while held there (the chief's text
/// coming in, its working lines coming and going, the composer taking room), egui lays the frame out again at the new
/// offset before it is shown, so the column never jumps by that much for a frame.
pub(crate) fn settle_at_bottom<R>(ui: &egui::Ui, scrolled: &egui::scroll_area::ScrollAreaOutput<R>) {
    let key = scrolled.id.with("painted-offset");
    let offset = scrolled.state.clamped_offset().y;
    let painted = ui.data(|data| data.get_temp::<f32>(key));
    ui.data_mut(|data| data.insert_temp(key, offset));
    let bottom = (scrolled.content_size.y - scrolled.inner_rect.height()).max(0.0);
    if (offset - bottom).abs() < 0.5 && painted.is_some_and(|painted| (painted - offset).abs() >= 0.5) {
        ui.ctx().request_discard("the conversation held at its bottom changed height");
    }
}

fn watch(kind: &'static str, what: &str) {
    #[cfg(not(target_arch = "wasm32"))]
    {
        use std::sync::Mutex;
        static LAST: Mutex<Vec<(&'static str, std::time::Instant, u32)>> = Mutex::new(Vec::new());
        let Ok(mut last) = LAST.lock() else { return };
        let now = std::time::Instant::now();
        match last.iter_mut().find(|(k, _, _)| *k == kind) {
            Some((_, at, skipped)) if now.duration_since(*at) < std::time::Duration::from_secs(1) => *skipped += 1,
            Some((_, at, skipped)) => {
                let more = std::mem::take(skipped);
                *at = now;
                let more = if more > 0 { format!(" ({more} more in the last second)") } else { String::new() };
                eprintln!("ATOMICS: the chief's column: {what}{more}");
            }
            None => {
                last.push((kind, now, 0));
                eprintln!("ATOMICS: the chief's column: {what}");
            }
        }
    }
    #[cfg(target_arch = "wasm32")]
    let _ = (kind, what);
}

fn with_transcript_width<R>(ui: &mut egui::Ui, width: f32, draw: impl FnOnce(&mut egui::Ui) -> R) -> R {
    let bounds = ui.available_rect_before_wrap();
    let rect = bounds.with_max_x(bounds.left() + width);
    ui.scope_builder(egui::UiBuilder::new().id_salt("fixed-transcript-width").max_rect(rect), |ui| {
        ui.set_width(width);
        draw(ui)
    })
    .inner
}

fn transcript_messages(
    ui: &mut egui::Ui,
    width: f32,
    said: &[(u64, Said)],
    now: u64,
    backend: &dyn Backend,
    client: &mut Client,
) {
    let mut transcript = std::mem::take(&mut client.simple.transcript);
    transcript.sync((ui.scope_id(), width.to_bits(), ui.ctx().pixels_per_point().to_bits()), said);
    let visible = ui.clip_rect().expand(80.0);
    let latest = said.iter().rposition(|(_, item)| matches!(item, Said::User(_)));
    let changes = latest_changes(said);
    for (index, ((at, item), height)) in transcript.rows.iter_mut().enumerate() {
        let top = ui.next_widget_position().y;
        if let Some(height) = *height
            && (top + height < visible.top() || top > visible.bottom())
        {
            ui.add_space(height);
            continue;
        }
        ui.push_id(index, |ui| {
            let message = ui
                .scope(|ui| {
                    if let Said::User(text) = item {
                        let state = if *at == 0 {
                            None
                        } else {
                            Some(ago(*at, now).map_or_else(|| "Delivered".into(), |when| format!("Delivered · {when}")))
                        };
                        bubble(ui, text, state.as_deref(), client);
                    } else {
                        let decides = |id: &str| changes.get(id) == Some(&index);
                        let decide = match item {
                            Said::Planned(Some(id), _) => decides(id),
                            _ => true,
                        };
                        transcript_item(ui, item, decide, backend, client);
                        // A change to a board that is not this action's own card: its decision comes under it.
                        if let Said::Action { plan: Some(id), .. } = item
                            && decides(id)
                            && let Some(plan) = backend.plans().iter().position(|row| &row.id == id)
                            && backend.plan_row(plan).is_some_and(|row| row.awaits_approval())
                        {
                            plan_card(ui, plan, true, backend, client);
                            ui.add_space(22.0);
                        }
                    }
                })
                .response;
            if matches!(item, Said::User(_) | Said::Chief(_)) {
                message_actions(ui, message.rect, item, ago(*at, now), latest == Some(index), backend, client);
            }
        });
        *height = Some(ui.next_widget_position().y - top);
    }
    client.simple.transcript = transcript;
}

fn first_use(ui: &mut egui::Ui, backend: &dyn Backend, client: &mut Client) {
    let p = client.palette.clone();
    ui.add_space(24.0);
    let ink = look::Ink::of(&p);
    ui.label(look::text("What would you like to do?", look::TITLE, Weight::Semibold, ink.primary));
    ui.add_space(4.0);
    let line = "The chief is your AI assistant. Ask a question or describe a task. You can review the plan and follow progress here.";
    ui.add(egui::Label::new(look::text(line, look::BODY, Weight::Regular, ink.secondary)).wrap());
    ui.add_space(14.0);
    examples(ui, backend, client, false);
}

/// The example first messages as chips in a row, centred under the welcome's composer or from the left in the
/// conversation; a click puts the whole message in the composer.
fn examples(ui: &mut egui::Ui, backend: &dyn Backend, client: &mut Client, centred: bool) {
    let p = client.palette.clone();
    let ink = look::Ink::of(&p);
    let (gap, pad) = (8.0, 12.0);
    let mut examples = EXAMPLES;
    if backend.tickets().is_none() {
        examples[2] = WITHOUT_TICKETS;
    }
    let widths: Vec<f32> = examples
        .iter()
        .map(|(label, _)| ui.painter().layout_no_wrap(label.to_string(), font(look::LABEL), ink.secondary).size().x)
        .map(|text| text + 2.0 * pad + if crate::icons::ready() { crate::icons::SIZE + gap } else { 0.0 })
        .collect();
    let row = widths.iter().sum::<f32>() + gap * (widths.len() - 1) as f32;
    if client.simple.composer.trim().is_empty() {
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(gap, gap);
            ui.spacing_mut().button_padding = vec2(pad, 6.0);
            if centred && row < ui.available_width() {
                ui.add_space((ui.available_width() - row) / 2.0);
            }
            let resting = &mut ui.visuals_mut().widgets.inactive;
            resting.weak_bg_fill = lerp(p.background, p.raised, 0.6);
            resting.bg_stroke = Stroke::new(1.0, p.border);
            let third = if backend.tickets().is_some() { crate::icons::TICKETS } else { crate::icons::PLANNED };
            for ((label, prompt), icon) in examples.into_iter().zip([crate::icons::CHAT, crate::icons::REVIEW, third]) {
                let button = egui::Button::new(crate::icons::with(
                    icon,
                    look::text(label, look::LABEL, Weight::Medium, ink.primary),
                ))
                .corner_radius(16)
                .min_size(vec2(0.0, 32.0));
                let response = ui.add(touch::sized(button, client.touch)).on_hover_text(prompt);
                flow::record(ui, &format!("example:{label}"), response.rect);
                if response.clicked() {
                    client.simple.composer = prompt.to_string();
                    client.simple.focus_composer = true;
                }
            }
        });
    }
    if let Some(missing) = setup_missing(backend) {
        ui.add_space(12.0);
        ui.horizontal_wrapped(|ui| {
            ui.label(look::text(missing, look::LABEL, Weight::Regular, p.warning));
            if pill(ui, "Open setup", false, client).clicked() {
                setup::open(client);
            }
        });
    }
}

/// What setup still misses, in a line, from the host's own setup steps; `None` when nothing does or it does not say.
fn setup_missing(backend: &dyn Backend) -> Option<String> {
    let info = backend.management()?;
    let missing: Vec<String> = info
        .setup
        .programs
        .iter()
        .filter(|program| program.agent.is_some() && program.found.is_none())
        .map(|program| program.name.clone())
        .take(3)
        .collect();
    (!missing.is_empty()).then(|| format!("Not found on the host yet: {}.", missing.join(", ")))
}

/// What the chief and the user said in the chat or the board that shows, oldest first, from the live trace and the
/// board's saved turns. Put together again only once one of them changed: it is drawn many times over.
fn shown_conversation(board: Option<&crate::PlanRow>, backend: &dyn Backend, client: &mut Client) -> Conversation {
    let plan = board.map(|board| board.id.as_str());
    let plans = backend.plans();
    let opening_board = board.or_else(|| {
        if client.simple.chat_id.is_some() {
            return None;
        }
        let mut open = plans
            .iter()
            .filter(|row| row.status == PlanStatus::Open && row.thread == client.simple.provider_chat && shown(row));
        open.next().filter(|_| open.next().is_none())
    });
    let first_line = opening_board.and_then(|board| board.first_message.as_deref()).or_else(|| {
        client.simple.chat_id.as_ref().and_then(|id| client.simple.session_titles.get(id)).map(String::as_str)
    });
    let trace = backend.shared_trace();
    let past = plan.and_then(|plan| backend.past_turns(plan)).filter(|past| !past.is_empty());
    let of = (client.simple.chat_id.clone(), plan.map(str::to_owned));
    if let Some(kept) = client.simple.conversation.as_ref().filter(|kept| kept.of != of) {
        watch("conversation", &format!("shows another conversation: {:?} after {:?}", of, kept.of));
    }
    if let Some(kept) = &client.simple.conversation
        && kept.of == of
        && kept.first_line.as_deref() == first_line
        && Arc::ptr_eq(&kept.trace, &trace)
        && kept.past.as_ref().map(Arc::as_ptr) == past.as_ref().map(Arc::as_ptr)
    {
        return kept.clone();
    }
    let mut merged = trace.clone();
    if let Some(past) = &past {
        let known: std::collections::HashSet<_> =
            trace.entries.iter().map(|e| (e.at, e.seq, e.session_id.as_str())).collect();
        let mut missing: Vec<_> =
            past.iter().filter(|e| !known.contains(&(e.at, e.seq, e.session_id.as_str()))).cloned().collect();
        if !missing.is_empty() {
            let merged = Arc::make_mut(&mut merged);
            merged.entries.append(&mut missing);
            merged.entries.sort_by_key(|e| (e.at, e.seq));
        }
    }
    let mut kept = true;
    let mut said = if let Some(chat) = &of.0 {
        let mut scoped = (*merged).clone();
        scoped.entries.retain(|e| e.chat_id.as_ref() == Some(chat));
        let mut said = timed(&scoped);
        if said.is_empty()
            && let Some(saved) = backend.chief_history().iter().find(|c| &c.conversation == chat)
        {
            // Its saved turns may grow without the trace.
            kept = false;
            said.extend(saved.turns.iter().map(|t| {
                (0, if t.speaker == "user" { Said::User(t.text.clone()) } else { Said::Chief(t.text.clone()) })
            }));
        }
        said
    } else if plan.is_none() && client.simple.provider_chat != backend.active_chief_chat().unwrap_or_default() {
        // Another session is in front, whose words are not of this one.
        let mut own = (*merged).clone();
        own.entries.retain(|e| {
            let of = e.chat_id.as_deref().map(|chat| session_scope(backend, client, Some(chat)));
            of.is_none_or(|of| of == client.simple.provider_chat)
        });
        kept = false;
        timed_for(&own, plan)
    } else {
        timed_for(&merged, plan)
    };
    for (_, item) in &mut said {
        if let Said::User(text) = item {
            let display = history::opening_text(text, first_line);
            if display != text {
                *text = display.to_owned();
            }
        }
    }
    let said = Arc::new(spoken(said));
    let conversation = Conversation { of, first_line: first_line.map(str::to_owned), trace, past, merged, said };
    client.simple.conversation = kept.then(|| conversation.clone());
    conversation
}

/// What is the user's and the chief's of a conversation, without the notes nobody typed. What the chief answers those
/// with, time after time the same, is said once, the last time.
fn spoken(mut said: Vec<(u64, Said)>) -> Vec<(u64, Said)> {
    said.retain(|(_, said)| !matches!(said, Said::Atomics(_)));
    said.dedup_by(|(at, next), (shown_at, shown)| {
        let again = matches!(shown, Said::Chief(_)) && next == shown;
        if again {
            *shown_at = *at;
        }
        again
    });
    said
}

/// A [`shown_conversation`], and what it was put together from.
#[derive(Debug, Clone)]
struct Conversation {
    of: (Option<String>, Option<String>),
    first_line: Option<String>,
    trace: Arc<atomics_core::trace_feed::TraceData>,
    past: Option<Arc<Vec<atomics_core::trace::TraceEntry>>>,
    merged: Arc<atomics_core::trace_feed::TraceData>,
    said: Arc<Vec<(u64, Said)>>,
}

/// What the chief does now, under its conversation: starting and for how long; at a question of its own, with its
/// terminal right here; or thinking, with what it is doing.
#[allow(clippy::too_many_arguments)]
fn chief_now(
    ui: &mut egui::Ui,
    index: usize,
    session: &SessionRow,
    stuck: bool,
    now: f64,
    backend: &dyn Backend,
    client: &mut Client,
    terminals: &mut dyn TerminalSurface,
) {
    let p = client.palette.clone();
    let since = client.simple.chief_starting;
    if stuck {
        ui.add_space(6.0);
        ui.label(look::text("The chief needs a quick answer", look::BODY, Weight::Medium, p.warning));
        let note = if since.is_some() {
            "Check the prompt below. You may need to sign in or confirm this folder before the chat can start."
        } else {
            "Use the arrow keys to choose an answer and press Enter to confirm. Press Escape to cancel."
        };
        ui.add(egui::Label::new(look::text(note, look::LABEL, Weight::Regular, look::Ink::of(&p).secondary)).wrap());
        ui.add_space(6.0);
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 300.0), Sense::hover());
        terminal(ui, rect, index, session, backend, client, terminals, "simple-chief-inline");
        flow::record(ui, "quick-answer", rect);
        return;
    }
    if let Some(since) = since {
        let text = format!("Starting the chief… {} s", (now - since).max(0.0) as u64);
        ui.label(look::text(text, look::LABEL, Weight::Regular, look::Ink::of(&p).secondary));
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(500));
        return;
    }
    if let Some(hint) = &session.status_hint {
        ui.add(egui::Label::new(look::text(hint, look::LABEL, Weight::Regular, p.warning)).wrap());
    }
    if waits_for_heartbeat(session, &backend.plans()) {
        let reduce = reduce_motion(backend, client);
        heartbeat_line(ui, now, reduce, &p, session.status == AgentStatus::Working);
        return;
    }
    let Some(shown) = working_now(session, backend, client, now) else { return };
    let reduce = reduce_motion(backend, client);
    working_beat(ui, client, reduce, now);
    working::line(ui, &shown, font(look::LABEL + 1.0), p.accent, look::Ink::of(&p).secondary, now, reduce);
    let ink = look::Ink::of(&p);
    let Some(activity) = session.activity.as_ref() else { return };
    let agents = activity.threads.iter().filter(|thread| thread.running);
    let count = agents.clone().count();
    if let Some(line) = current_step(activity) {
        ui.horizontal(|ui| {
            ui.add_space(22.0);
            ui.add(egui::Label::new(look::text(line, look::META, Weight::Regular, ink.secondary)).truncate());
        });
    }
    if count > 0 {
        let label = if count == 1 { "1 agent working".into() } else { format!("{count} agents working") };
        egui::CollapsingHeader::new(look::text(label, look::META, Weight::Medium, ink.secondary))
            .id_salt(("activity", &session.id))
            .show(ui, |ui| {
                for line in agents.map(agent_progress) {
                    ui.add(egui::Label::new(look::text(line, look::META, Weight::Regular, ink.secondary)).truncate());
                }
            });
    }
}

/// Whether the chief only waits: between turns while a board of its thread is open, the next heartbeat wakes it; in
/// `atomics_wait` it does nothing but wait for its agents' news or that heartbeat. A spinner is for work.
fn waits_for_heartbeat(session: &SessionRow, plans: &[crate::PlanRow]) -> bool {
    use atomics_core::projection::ActivityKind;
    match session.status {
        AgentStatus::Working => session
            .activity
            .as_ref()
            .and_then(|activity| activity.recent_tools.first())
            .is_some_and(|step| step.kind == ActivityKind::Wait),
        AgentStatus::Idle | AgentStatus::Done => {
            let thread = session.thread.as_deref().unwrap_or_default();
            plans.iter().any(|row| row.status == PlanStatus::Open && row.approved && shown(row) && row.thread == thread)
        }
        _ => false,
    }
}

/// How often the heartbeat's pulse is drawn: smooth enough to breathe, light enough for a window at rest.
const PULSE_FRAME: std::time::Duration = std::time::Duration::from_millis(50);
/// One beat of the pulse, in seconds.
const PULSE_PERIOD: f64 = 2.4;

/// Explain what will resume the work without exposing the heartbeat mechanism.
fn heartbeat_line(ui: &mut egui::Ui, now: f64, reduce: bool, p: &Palette, waiting: bool) {
    let ink = look::Ink::of(p);
    ui.horizontal(|ui| {
        let (rect, _) = ui.allocate_exact_size(vec2(18.0, 18.0), Sense::hover());
        let c = rect.center();
        let painter = ui.painter();
        if reduce || !waiting {
            painter.circle_filled(c, 3.5, p.accent);
        } else {
            let phase = (now / PULSE_PERIOD).fract() as f32;
            // Ease out: the ring leaves fast and settles as it fades.
            let out = 1.0 - (1.0 - phase).powi(3);
            painter.circle_stroke(c, 3.5 + 5.5 * out, Stroke::new(1.2, p.accent.gamma_multiply(0.5 * (1.0 - phase))));
            let breath = 0.5 - 0.5 * (phase * std::f32::consts::TAU).cos();
            painter.circle_filled(c, 3.0 + 0.8 * breath, p.accent.gamma_multiply(0.65 + 0.35 * breath));
            ui.ctx().request_repaint_after(PULSE_FRAME);
        }
        ui.add_space(4.0);
        ui.label(look::text(
            if waiting { "Waiting for updates from agents" } else { "The chief will check in automatically" },
            look::LABEL + 1.0,
            Weight::Regular,
            ink.secondary,
        ));
    });
}

/// Keep the latest action visible and format per-agent details only when expanded.
fn current_step(activity: &atomics_core::projection::ActivityInfo) -> Option<String> {
    use atomics_core::projection::ActivityKind;
    activity.recent_tools.first().map(|step| match step.kind {
        ActivityKind::Read => "Reading".to_string(),
        ActivityKind::Edit => "Editing".into(),
        ActivityKind::Run => "Running a command".into(),
        ActivityKind::Search => "Searching".into(),
        ActivityKind::Delegate => "Working with an agent".into(),
        ActivityKind::Plan => "Updating the plan".into(),
        ActivityKind::Communicate => "Sending an update".into(),
        ActivityKind::Wait => "Waiting for agents".into(),
        ActivityKind::Other => format!("Using {}", tool_name(&step.tool).replace('_', " ")),
    })
}

fn agent_progress(thread: &atomics_core::projection::ThreadInfo) -> String {
    let who = if thread.kind.is_empty() { "A subagent".to_string() } else { format!("{} agent", thread.kind) };
    let steps = if thread.steps == 1 { "1 step".to_string() } else { format!("{} steps", thread.steps) };
    match thread.tool.as_deref() {
        Some(tool) => format!("{who} · {steps} · {}…", tool_name(tool)),
        None => format!("{who} · {steps}"),
    }
}

/// A tool's own name, without the MCP server it came from: `mcp__relay__get_ticket` is `get_ticket`.
fn tool_name(tool: &str) -> &str {
    tool.strip_prefix("mcp__").and_then(|rest| rest.split_once("__")).map_or(tool, |(_, name)| name)
}

/// Sends what waits in the outbox once the chief can take it: started and ready.
pub(crate) fn flush(backend: &dyn Backend, client: &mut Client) {
    if client.simple.outbox.iter().all(|out| out.sent) {
        return;
    }
    let chief = chief_session(backend).map(|(_, chief)| chief);
    if chief.as_ref().is_some_and(|chief| chief.status == AgentStatus::Starting || !chief.can_receive) {
        return;
    }
    // A thread that rests is started by what waits for it, one message at a time.
    let starts = chief.is_none() && backend.available(&Command::VoiceToChief(String::new()));
    if chief.is_none() && !starts {
        // Where it cannot be started with the message, it is started once and the message follows.
        let front = backend.active_chief_chat();
        let waits = client.simple.outbox.iter().any(|out| !out.sent && front.as_ref() == Some(&out.provider_chat));
        if waits && client.simple.started != front && backend.available(&Command::ToggleChief) {
            client.simple.started = front;
            client.send(Command::ToggleChief);
        }
        return;
    }
    client.simple.started = None;
    let front = backend.active_chief_chat();
    let trace = backend.shared_trace();
    let waiting: Vec<_> = client
        .simple
        .outbox
        .iter_mut()
        .filter(|out| !out.sent && front.as_ref().is_none_or(|id| id == &out.provider_chat))
        .take(if starts { 1 } else { usize::MAX })
        .map(|out| out.submit(chief.as_ref(), &trace))
        .collect();
    for command in waiting {
        client.send(command);
    }
}

impl Outgoing {
    fn new(provider_chat: String, text: String, plan: Option<String>, now: bool) -> Self {
        Self { provider_chat, text, plan, now, sent: false, chief: None, after: 0 }
    }

    fn submit(&mut self, chief: Option<&SessionRow>, trace: &atomics_core::trace_feed::TraceData) -> Command {
        self.sent = true;
        self.after = trace.entries.iter().map(|entry| entry.seq).max().unwrap_or(0);
        if let Some(chief) = chief {
            self.chief = Some(chief.id.clone());
            Command::Steer { sessions: vec![chief.id.clone()], text: self.text.clone(), now: self.now }
        } else {
            Command::VoiceToChief(self.text.clone())
        }
    }
}

fn outgoing_bubble(
    ui: &mut egui::Ui,
    index: usize,
    chief: Option<&SessionRow>,
    backend: &dyn Backend,
    client: &mut Client,
) {
    let out = &client.simple.outbox[index];
    let state = if out.sent && chief.is_some_and(|chief| chief.status == AgentStatus::Working || chief.outside) {
        WAITING_FOR_STEP
    } else if out.sent && chief.is_some() {
        "Waiting for delivery…"
    } else if chief.is_none() {
        "starting the chief…"
    } else {
        "waiting for the chief to be ready…"
    };
    bubble(ui, &out.text, Some(state), client);
    let Some(chief) = chief.filter(|chief| {
        chief.status == AgentStatus::Working
            && chief.pending_approvals == 0
            && !chief.outside
            && out.chief.as_ref() == Some(&chief.id)
            && backend.active_chief_chat().is_none_or(|active| active == out.provider_chat)
    }) else {
        return;
    };
    let command = Command::SendChiefNow { session: chief.id.clone(), text: out.text.clone() };
    if backend.available(&command) {
        let clicked = ui
            .with_layout(egui::Layout::top_down(egui::Align::Max), |ui| {
                ui.push_id(index, |ui| pill(ui, "Send now", false, client).on_hover_text(SEND_NOW_HELP).clicked()).inner
            })
            .inner;
        if clicked {
            client.send(command);
        }
    }
}

/// A message of the user's: on the right, its text left-aligned within, and where it stands while it is on its way.
fn bubble(ui: &mut egui::Ui, text: &str, state: Option<&str>, client: &Client) {
    let p = &client.palette;
    let width = ui.available_width();
    let max = (width * 0.8).min(560.0);
    let text = said_by_you(text, client);
    let mut job = egui::text::LayoutJob::simple(text.into(), font(look::BODY), p.foreground, max - 32.0);
    job.sections[0].format.line_height = Some(look::leading(look::BODY));
    let galley = ui.painter().layout_job(job);
    let size = galley.size() + vec2(32.0, 20.0);
    let (rect, _) = ui.allocate_exact_size(vec2(width, size.y), Sense::hover());
    let bubble = Rect::from_min_size(pos2(rect.right() - size.x, rect.top()), size);
    let fill = lerp(p.raised, p.accent, 0.09);
    let frame = look::chat_surface(p).fill(fill);
    ui.painter().add(frame.paint(bubble.shrink(frame.stroke.width)));
    ui.painter().galley(bubble.min + vec2(16.0, 10.0), galley, p.foreground);
    if let Some(state) = state {
        ui.with_layout(egui::Layout::top_down(egui::Align::Max), |ui| {
            ui.label(look::text(state, look::META, Weight::Regular, look::Ink::of(p).tertiary));
        });
    }
}

/// A message of the user's as they wrote it, without the line that scopes it to a chat or a plan.
fn said_by_you<'a>(text: &'a str, client: &Client) -> &'a str {
    let text =
        atomics_core::trace::chat_scope(text).and_then(|_| text.split_once('\n').map(|(_, body)| body)).unwrap_or(text);
    // The first board can still be in the workspace conversation before chat_plan is set.
    let Some((line, body)) = text.split_once('\n') else { return text };
    let Some(id) = line.strip_prefix("[Plan ").and_then(|line| line.strip_suffix(']')) else { return text };
    let generated = id
        .strip_prefix("plan-")
        .is_some_and(|suffix| suffix.len() == 32 && suffix.bytes().all(|b| b.is_ascii_hexdigit()));
    if generated || client.simple.chat_plan.as_deref() == Some(id) { body } else { text }
}

/// The height of the row under a message where its time and actions show on hover.
const ACTIONS: f32 = 26.0;

/// The row under a message of the user's or the chief's: empty until the pointer is on the message, then when it was
/// said, Copy, and on the user's latest message Retry, which sends it to the chief again. Its words go right under
/// the user's bubble and left under the chief's reply, where each message is.
#[allow(clippy::too_many_arguments)]
fn message_actions(
    ui: &mut egui::Ui,
    message: Rect,
    item: &Said,
    when: Option<String>,
    latest: bool,
    backend: &dyn Backend,
    client: &mut Client,
) {
    let (text, mine) = match item {
        Said::User(text) => (said_by_you(text, client).to_owned(), true),
        Said::Chief(text) => (text.clone(), false),
        _ => return,
    };
    let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), ACTIONS), Sense::hover());
    if !ui.rect_contains_pointer(message.union(row)) {
        return;
    }
    let p = client.palette.clone();
    let ink = look::Ink::of(&p);
    let id = ui.scope_id().with(("message-copied", &text));
    let now = ui.input(|i| i.time);
    let copied = ui.data(|d| d.get_temp::<f64>(id)).is_some_and(|at| now - at < 1.6);
    let steer = Command::Steer { sessions: Vec::new(), text: String::new(), now: false };
    let retry = mine && latest && chief_session(backend).is_some() && backend.available(&steer);
    let layout = if mine {
        egui::Layout::right_to_left(egui::Align::Center)
    } else {
        egui::Layout::left_to_right(egui::Align::Center)
    };
    let mut child =
        ui.new_child(egui::UiBuilder::new().id_salt(id).max_rect(row.expand2(vec2(7.0, -2.0))).layout(layout));
    child.spacing_mut().item_spacing.x = 2.0;
    child.spacing_mut().button_padding = vec2(7.0, 2.0);
    let action = |ui: &mut egui::Ui, label: &str| {
        let words = look::text(label, look::SMALL, Weight::Medium, ink.secondary);
        ui.add(egui::Button::new(words).frame_when_inactive(false).corner_radius(6).min_size(vec2(0.0, 22.0)))
    };
    // The row reaches out by the buttons' padding, so their words line up with the message's edge. Right to left
    // for the user's: what reads last is added first.
    let mut parts: Vec<&str> = Vec::new();
    if let Some(when) = &when {
        parts.push(when);
    }
    parts.push(if copied { "Copied" } else { "Copy" });
    if retry {
        parts.push("Retry");
    }
    if mine {
        parts.reverse();
    }
    for part in parts {
        match part {
            "Copy" | "Copied" => {
                if action(&mut child, part).clicked() {
                    child.ctx().copy_text(text.clone());
                    child.data_mut(|d| d.insert_temp(id, now));
                }
            }
            "Retry" => {
                if action(&mut child, part).on_hover_text("Send this to the chief again").clicked() {
                    let raw = match item {
                        Said::User(raw) => raw.clone(),
                        _ => continue,
                    };
                    resend(raw, backend, client);
                }
            }
            when => {
                child.add_space(7.0);
                child.label(look::text(when, look::SMALL, Weight::Regular, ink.tertiary));
                child.add_space(5.0);
            }
        }
    }
    if copied {
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(300));
    }
}

/// A message the user sent before, to the chief again as it was: at once where the chief is ready, else once it is.
fn resend(text: String, backend: &dyn Backend, client: &mut Client) {
    // A chat's messages are kept without the line that says which it is.
    let text = match &client.simple.chat_id {
        Some(chat) if atomics_core::trace::chat_scope(&text).is_none() => format!("[Chat {chat}]\n{text}"),
        _ => text,
    };
    let target = client.simple.provider_chat.clone();
    select_provider_session(backend, client, &target);
    let chief = chief_session(backend).map(|(_, chief)| chief).filter(|chief| {
        chief.status != AgentStatus::Starting
            && chief.can_receive
            && backend.active_chief_chat().is_none_or(|id| id == target)
    });
    let plan = client.simple.chat_id.clone().or_else(|| client.simple.chat_plan.clone());
    let mut out = Outgoing::new(target, text, plan, false);
    if chief.is_some() {
        client.send(out.submit(chief.as_ref(), &backend.shared_trace()));
    }
    client.simple.outbox.push(out);
}

/// One part of the conversation. `decide` puts a waiting board's decision on its card: only the card of its latest
/// change asks for it ([`latest_changes`]).
fn transcript_item(ui: &mut egui::Ui, item: &Said, decide: bool, backend: &dyn Backend, client: &mut Client) {
    let p = client.palette.clone();
    match item {
        Said::User(text) => bubble(ui, text, None, client),
        Said::Atomics(text) => {
            let line = text.lines().next().unwrap_or_default();
            ui.add(
                egui::Label::new(look::text(line, look::SMALL, Weight::Regular, look::Ink::of(&p).tertiary)).truncate(),
            );
            ui.add_space(10.0);
        }
        Said::Chief(text) => prose::reply(ui, text, &p),
        Said::Preview { port, path, label } => preview_card(ui, *port, path, label, backend, client),
        Said::Action { title, request, error, failed, .. } => {
            let ink = look::Ink::of(&p);
            let args = serde_json::from_str::<serde_json::Value>(request).ok();
            let field = |key: &str| {
                args.as_ref()?.get(key)?.as_str().filter(|s| !s.is_empty() && *s != "[redacted]" && *s != "***")
            };
            let subject = ["id", "title", "agent", "session", "plan"].into_iter().find_map(field);
            let status = field("status");
            look::card(&p).inner_margin(egui::Margin::symmetric(12, 8)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal_wrapped(|ui| {
                    let (mark, color) = if *failed { (icons::FAILED, p.error) } else { (icons::DONE, p.success) };
                    if let Some(icon) = icons::text(mark, 16.0) {
                        ui.label(icon.color(color));
                    }
                    ui.label(look::text(*title, look::LABEL, Weight::Semibold, ink.primary));
                    if let Some(subject) = subject {
                        let caption = status.map_or_else(|| subject.to_string(), |s| format!("{subject} → {s}"));
                        ui.add(
                            egui::Label::new(look::text(caption, look::LABEL, Weight::Regular, ink.secondary))
                                .truncate(),
                        );
                    }
                    if *failed {
                        ui.label(look::text("Failed", look::SMALL, Weight::Medium, p.error));
                    }
                });
                if let Some(error) = error {
                    ui.add(egui::Label::new(look::text(error, look::LABEL, Weight::Regular, ink.primary)).wrap());
                }
                if !request.is_empty() && request != "null" && request != "{}" {
                    egui::CollapsingHeader::new(look::text(
                        "Action details",
                        look::SMALL,
                        Weight::Medium,
                        ink.secondary,
                    ))
                    .show(ui, |ui| {
                        if let Some(args) = &args {
                            crate::approvals::request_fields(ui, args, &p);
                        } else {
                            ui.add(
                                egui::Label::new(look::text(request, look::LABEL, Weight::Regular, ink.primary)).wrap(),
                            );
                        }
                    });
                }
            });
            ui.add_space(8.0);
        }
        Said::Planned(plan, count) => {
            let index = plan.as_ref().and_then(|id| backend.plans().iter().position(|row| &row.id == id));
            match index {
                Some(index) => plan_card(ui, index, decide, backend, client),
                // A plan this window no longer has: only the line that it was made.
                None => {
                    ui.horizontal(|ui| {
                        let (rect, _) = ui.allocate_exact_size(vec2(14.0, 14.0), Sense::hover());
                        ui.painter().circle_stroke(rect.center(), 5.5, Stroke::new(1.2, p.success));
                        flow::tick(ui.painter(), rect.center(), 5.0, Stroke::new(1.3, p.success));
                        let words = format!("Planned {count} task{}", if *count == 1 { "" } else { "s" });
                        ui.label(look::text(words, look::LABEL, Weight::Medium, look::Ink::of(&p).secondary));
                    });
                }
            }
            ui.add_space(22.0);
        }
    }
}

/// A plan the chief made, as one card in the chat: its title and where it stands, its tasks with who would run them
/// or how they stand, the final review as a quiet line under them, and, while the plan waits and `decide` says this
/// card asks, the decision itself. The chat asks under the board's latest change; an earlier card of the same
/// board shows where it stands.
fn plan_card(ui: &mut egui::Ui, index: usize, decide: bool, backend: &dyn Backend, client: &mut Client) {
    let Some(board) = backend.shared_board(index) else { return };
    let Some(row) = backend.plan_row(index) else { return };
    let p = client.palette.clone();
    let ink = look::Ink::of(&p);
    let proposal = row.awaits_approval() && decide;
    // A board that already ran asks for its changes.
    let changed = board.plan.tasks.iter().any(|task| task.status != TaskStatus::Planned);
    let is_review = |task: &&atomics_core::plan::Task| task.id == atomics_core::plan::REVIEW_TASK;
    let work: Vec<_> = board.plan.tasks.iter().filter(|task| !is_review(task)).collect();
    let review = board.plan.tasks.iter().find(is_review);
    let mut frame = look::card(&p);
    if proposal {
        frame.stroke.color = lerp(frame.stroke.color, p.warning, 0.24);
    }
    frame.inner_margin(egui::Margin { left: 16, right: 16, top: 14, bottom: 14 }).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.spacing_mut().item_spacing.y = 0.0;
        ui.add(
            egui::Label::new(look::text(goal(&board.plan.goal), look::BODY, Weight::Semibold, ink.primary)).truncate(),
        );
        ui.add_space(4.0);
        let count = format!("{} task{}  ·  ", work.len(), if work.len() == 1 { "" } else { "s" });
        let done = work.iter().filter(|task| task.status == TaskStatus::Done).count();
        let (state, color) = match () {
            _ if proposal && changed => ("Changes proposed".to_string(), p.warning),
            _ if proposal => ("Proposed".to_string(), p.warning),
            _ if !board.plan.is_open() => ("Finished".to_string(), ink.secondary),
            _ => (format!("{done} of {} done", work.len()), ink.secondary),
        };
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            ui.label(look::text(count, look::SMALL, Weight::Regular, ink.secondary));
            ui.label(look::text(state, look::SMALL, Weight::Medium, color));
        });
        ui.add_space(10.0);
        task_rows(ui, index, &board, &work, backend, client, proposal);
        if let Some(review) = review {
            let words = match review.status {
                TaskStatus::Planned => "+ An automatic review when they're done",
                TaskStatus::Running | TaskStatus::Review => "Final review in progress",
                TaskStatus::Done => "Final review passed",
                TaskStatus::Blocked => "Final review is blocked",
            };
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                ui.label(look::text(words, look::SMALL, Weight::Regular, ink.tertiary));
                if proposal {
                    let model = board.models.get(&review.id).cloned().unwrap_or_else(|| review.agent.clone());
                    ui.label(look::text(format!("  ·  {model}"), look::SMALL, Weight::Regular, ink.tertiary));
                }
            });
        }
        // Where it stands once approved (agents starting, a task that could not start) shows on every card.
        if decide || !row.awaits_approval() {
            approval_controls(ui, index, backend, client);
        }
    });
}

/// What a plan's approval asks or where it stands: while it waits, Approve and start, Change and what approving
/// means; once approved, the agents starting and any task that could not start, with a retry.
fn approval_controls(ui: &mut egui::Ui, index: usize, backend: &dyn Backend, client: &mut Client) {
    let Some(board) = backend.shared_board(index) else { return };
    if !board.plan.is_open() {
        return;
    }
    let p = client.palette.clone();
    let now = ui.input(|i| i.time);
    let pending = client.simple.approving.as_ref().is_some_and(|(id, at)| id == &board.plan.id && now - at < 5.0);
    let sessions = backend.sessions();
    let starting = board
        .plan
        .tasks
        .iter()
        .filter(|task| {
            task.status == TaskStatus::Running
                && task
                    .session
                    .as_ref()
                    .is_none_or(|id| sessions.iter().any(|s| &s.id == id && s.status == AgentStatus::Starting))
        })
        .count();
    let status = |ui: &mut egui::Ui, words: &str| {
        ui.add_space(12.0);
        ui.label(look::text(words, look::LABEL, Weight::Medium, p.accent));
    };
    if starting > 0 {
        status(ui, &format!("Starting {starting} agent{}…", if starting == 1 { "" } else { "s" }));
    } else if !board.plan.approved && !board.plan.tasks.is_empty() {
        if pending {
            status(ui, "Starting…");
            ui.ctx().request_repaint_after(std::time::Duration::from_secs(1));
            return;
        }
        ui.add_space(14.0);
        let (line, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
        ui.painter().hline(line.x_range(), line.center().y, Stroke::new(1.0, lerp(p.border, p.background, 0.3)));
        ui.add_space(14.0);
        decision(ui, index, &board.plan.id, backend, client);
    }
    if board.plan.approved {
        for task in board.plan.tasks.iter().filter(|t| t.status == TaskStatus::Planned) {
            if let Some(reason) = task.notes.last().filter(|s| s.starts_with("Could not start:")) {
                ui.add_space(10.0);
                let words = format!("{} · {reason}", task.title);
                ui.add(egui::Label::new(look::text(words, look::LABEL, Weight::Regular, p.warning)).wrap());
                let retry = Command::StartTask { plan: index, task: task.id.clone() };
                if backend.available(&retry) && pill(ui, &format!("Retry {}", task.title), false, client).clicked() {
                    client.send(retry);
                }
            }
        }
    }
}

/// A waiting board's decision: Approve and start, Change (a message to the chief about it) and what approving means.
/// The chat's card and the Needs you card both ask with it.
fn decision(ui: &mut egui::Ui, index: usize, plan: &str, backend: &dyn Backend, client: &mut Client) {
    let ink = look::Ink::of(&client.palette);
    let now = ui.input(|i| i.time);
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
        if backend.available(&Command::ApproveAndStartPlan(index))
            && pill(ui, "Approve and start", true, client).clicked()
        {
            client.simple.approving = Some((plan.to_string(), now));
            client.send(Command::ApproveAndStartPlan(index));
        }
        if pill(ui, "Change", false, client).on_hover_text("Tell the chief what to change").clicked() {
            client.simple.composer = "About the plan: ".into();
            client.simple.focus_composer = true;
            client.simple.chief_terminal = false;
            client.simple.pane = Pane::Chief;
        }
        ui.add_space(6.0);
        ui.label(look::text("Nothing runs until you approve", look::SMALL, Weight::Regular, ink.tertiary));
    });
}

/// A plan's tasks in its card, each with its live state, or while proposed who would run it; a click opens it.
#[allow(clippy::too_many_arguments)]
fn task_rows(
    ui: &mut egui::Ui,
    index: usize,
    board: &crate::BoardView,
    tasks: &[&atomics_core::plan::Task],
    backend: &dyn Backend,
    client: &mut Client,
    proposal: bool,
) {
    let p = client.palette.clone();
    let ink = look::Ink::of(&p);
    let sessions = backend.sessions();
    let large = tasks.len() > 12;
    let busy = |t: &&&atomics_core::plan::Task| {
        matches!(t.status, TaskStatus::Running | TaskStatus::Review | TaskStatus::Blocked)
    };
    let ongoing = tasks.iter().any(|t| busy(&t));
    let shown: Vec<_> =
        tasks.iter().filter(|t| !large || !ongoing || busy(t)).take(if large { 3 } else { 12 }).collect();
    for (k, task) in shown.into_iter().enumerate() {
        let session = task
            .session
            .as_deref()
            .filter(|_| board.plan.is_open())
            .and_then(|id| sessions.iter().find(|s| s.id == id));
        let (word, color) = state_word(task.status, flow::live(task.status, session), &p);
        // Proposed, a task says who would run it: its agent and model.
        let model = board.models.get(&task.id).cloned().unwrap_or_else(|| task.agent.clone());
        // In a change to a board that runs, the tasks already under way keep their state.
        let (word, color, dot) = if proposal && task.status == TaskStatus::Planned {
            (model.as_str(), ink.tertiary, ink.tertiary)
        } else {
            (word, lerp(ink.secondary, color, 0.7), color)
        };
        let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 36.0), Sense::click());
        let painter = ui.painter();
        if k > 0 {
            painter.hline(rect.x_range(), rect.top(), Stroke::new(1.0, lerp(p.background, p.border, 0.7)));
        }
        crate::controls::feedback(ui, rect.expand2(vec2(8.0, -2.0)), &response, 6.0, &p);
        painter.circle_filled(pos2(rect.left() + 3.0, rect.center().y), 3.0, dot);
        let words = painter.layout_no_wrap(word.to_string(), font(look::SMALL), color);
        let room = rect.width() - words.size().x - 36.0;
        let title = flow::truncated(painter, &task.title, font(look::LABEL + 1.0), ink.primary, room);
        painter.galley(pos2(rect.left() + 16.0, rect.center().y - title.size().y / 2.0), title, ink.primary);
        painter.galley(pos2(rect.right() - words.size().x, rect.center().y - words.size().y / 2.0), words, color);
        if response.clicked() {
            if Some(index) != displayed_plan(backend, client) {
                open_plan(backend, client, index);
            }
            open_task(client, &task.id);
        }
    }
    if large {
        ui.add_space(6.0);
        if pill(ui, &format!("View all {} tasks", tasks.len()), false, client).clicked() {
            open_plan(backend, client, index);
            client.simple.chat_focus = false;
        }
    }
}

const COMPOSER_MIN_HEIGHT: f32 = 100.0;
const COMPOSER_INSET: f32 = 14.0;
const COMPOSER_TOOLS_HEIGHT: f32 = 48.0;

/// How tall the composer is for `text`, in a column `width` wide of a body `body_height` tall. The frame's composer
/// keeps these, so that a key that changes its height can have the frame laid out again ([`relayout_composer`]).
pub(crate) fn composer_height(ui: &egui::Ui, width: f32, body_height: f32, text: &str) -> f32 {
    ui.data_mut(|data| data.insert_temp(composer_layout_id(), (width, body_height)));
    if text.is_empty() {
        return COMPOSER_MIN_HEIGHT;
    }
    let (height, row) = composer_text(ui, width, text);
    let max_height = (body_height * 0.35).clamp(COMPOSER_MIN_HEIGHT, 220.0);
    (COMPOSER_MIN_HEIGHT + (height - row).max(0.0)).min(max_height)
}

fn composer_layout_id() -> egui::Id {
    egui::Id::NULL.with("simple-composer-layout")
}

/// The composer and what is around it were laid out for its text before this frame's keys. Where its text now needs
/// another height (a new line, a wrap, a paste, a sent message), egui lays the frame out again before it is shown, so
/// no frame shows the text scrolled in a box of the old height.
fn relayout_composer(ui: &egui::Ui, rect: Rect, text: &str) {
    let (width, body_height) =
        ui.data(|data| data.get_temp::<(f32, f32)>(composer_layout_id())).unwrap_or((rect.width(), f32::INFINITY));
    if (composer_height(ui, width, body_height, text) - rect.height()).abs() >= 0.5 {
        ui.ctx().request_discard("the composer's text changed its height");
    } else {
        ui.ctx().request_repaint();
    }
}

/// How tall the composer's `text` is in a box `width` wide, and how tall one line of it is.
fn composer_text(ui: &egui::Ui, width: f32, text: &str) -> (f32, f32) {
    let font = font(look::BODY);
    let color = ui.visuals().text_color();
    ui.fonts_mut(|fonts| {
        let row = fonts.row_height(&font);
        let width = (width - 2.0 * COMPOSER_INSET).max(1.0);
        let height = if text.is_empty() { row } else { fonts.layout(text.to_owned(), font, color, width).size().y };
        (height, row)
    })
}

/// The box to write to the chief: Enter sends, Shift+Enter starts a new line. Before the chief runs, the first
/// message starts it (with that message, where the platform can, else it follows once the chief is ready). A file
/// dragged over the window and a file chosen here go through the same review dialog.
fn composer_box(ui: &mut egui::Ui, rect: Rect, chief: Option<&SessionRow>, backend: &dyn Backend, client: &mut Client) {
    if let Some((plain, now)) = composer_input(ui, rect, chief, None, backend, client) {
        send_composed(&plain, chief, true, now, backend, client);
    }
}

fn stop_chief(chief: &SessionRow, active: Option<&str>, state: &State) -> Option<Command> {
    (chief.status == AgentStatus::Working
        && chief.pending_approvals == 0
        && !chief.outside
        && active.is_none_or(|id| id == state.provider_chat)
        && chief_on_board(chief, state.chat_plan.as_deref()))
    .then(|| Command::StopChief(chief.id.clone()))
}

/// The chief's composer, as [`composer_box`] draws it, with `hint` in place of its own: returns what the user sent,
/// trimmed, and empties the box. The caller decides where it goes ([`send_composed`]).
pub(crate) fn composer_input(
    ui: &mut egui::Ui,
    rect: Rect,
    chief: Option<&SessionRow>,
    hint: Option<&str>,
    backend: &dyn Backend,
    client: &mut Client,
) -> Option<(String, bool)> {
    let p = client.palette.clone();
    let steer = Command::Steer { sessions: Vec::new(), text: String::new(), now: false };
    let can_send = match chief {
        Some(_) => backend.available(&steer),
        None => backend.available(&Command::VoiceToChief(String::new())) || backend.available(&Command::ToggleChief),
    };
    let dragging = ui.input(|i| !i.raw.hovered_files.is_empty());
    let id = ui.scope_id().with("simple-composer");
    let mut frame = look::card(&p).corner_radius(16);
    let over = ui.rect_contains_pointer(rect);
    let hover = crate::controls::hover_amount(ui, id, over);
    let focused = ui.memory(|m| m.has_focus(id));
    let emphasis = if focused { 0.65 } else { 0.40 * hover };
    frame.stroke.color = lerp(frame.stroke.color, p.accent, emphasis);
    frame.shadow.blur = 22;
    frame.shadow.offset = [0, 7];
    if emphasis > 0.0 {
        ui.painter().rect_stroke(
            rect.expand(1.0),
            17,
            Stroke::new(3.0, p.accent.gamma_multiply(0.16 * emphasis)),
            StrokeKind::Outside,
        );
    }
    if dragging {
        frame.stroke = Stroke::new(2.0, p.accent);
    }
    ui.painter().add(frame.paint(rect.shrink(frame.stroke.width)));
    look::surface_edges(ui.painter(), rect.shrink(2.0), &p);
    let tools = rect.with_min_y(rect.bottom() - COMPOSER_TOOLS_HEIGHT).shrink2(vec2(8.0, 2.0));
    let side = if client.touch.is_some() { 44.0 } else { 36.0 };
    let send = Rect::from_center_size(pos2(tools.right() - side / 2.0, tools.center().y), vec2(side, side));
    let conversation = hint.is_none();
    let stop = chief
        .filter(|_| conversation)
        .and_then(|chief| stop_chief(chief, backend.active_chief_chat().as_deref(), &client.simple))
        .filter(|command| backend.available(command));
    let stop_width = 52.0;
    let stop_spacing = if stop.is_some() { stop_width + 5.0 } else { 0.0 };
    let attach = send.translate(vec2(-side - 5.0 - stop_spacing, 0.0));
    let field = Rect::from_min_max(
        pos2(rect.left() + COMPOSER_INSET, rect.top() + 8.0),
        pos2(rect.right() - COMPOSER_INSET, rect.bottom() - COMPOSER_TOOLS_HEIGHT - 2.0),
    );
    // The empty area beside the toolbar belongs to the editor too. Keep the buttons' own targets.
    let padding = ui.interact(rect.with_max_x(attach.left() - 3.0), id.with("padding"), Sense::CLICK);
    if can_send {
        padding.clone().on_hover_cursor(egui::CursorIcon::Text);
        touch::opens_keyboard(ui, &padding);
    }
    let key = can_send.then(|| crate::chief::message_send_key(ui, id, conversation)).flatten();
    let mut sent = key.is_some();
    let send_now = key.unwrap_or(false);
    let mut child = ui.new_child(egui::UiBuilder::new().id_salt("simple-composer-field").max_rect(field));
    child.set_clip_rect(ui.clip_rect().intersect(field));
    child.visuals_mut().weak_text_color = Some(if dragging { p.accent } else { look::Ink::of(&p).secondary });
    let hint = if dragging {
        "Drop to review before sending"
    } else if !can_send {
        "This window can only watch"
    } else if let Some(hint) = hint {
        hint
    } else if chief.is_none() {
        "Ask a question or describe what you want to change…"
    } else {
        "Message the chief…"
    };
    let edit = egui::TextEdit::multiline(&mut client.simple.composer)
        .id(id)
        .return_key(crate::chief::MESSAGE_NEWLINE)
        .frame(egui::Frame::NONE)
        .margin(egui::Margin::ZERO)
        .desired_rows(1)
        .desired_width(field.width())
        .min_size(field.size())
        .font(font(look::BODY))
        .hint_text(look::text(
            hint,
            look::BODY,
            Weight::Regular,
            if dragging { p.accent } else { look::Ink::of(&p).tertiary },
        ));
    let mut key_filter = edit.get_event_filter();
    let response = egui::ScrollArea::vertical()
        .auto_shrink([false, true])
        .min_scrolled_height(0.0)
        .max_height(field.height())
        .show(&mut child, |ui| ui.add_enabled(can_send, edit))
        .inner
        .accessible_name("Message the chief");
    let now_key = if ui.ctx().os() == egui::os::OperatingSystem::Mac { "⌘Enter" } else { "Ctrl+Enter" };
    let help = if conversation {
        format!("Enter to send · {now_key} to send now · Shift+Enter for a new line")
    } else {
        "Enter to send · Shift+Enter for a new line".into()
    };
    ui.ctx().accesskit_node_builder(response.id, |node| {
        node.set_description(if can_send { &help } else { "This window can only watch" })
    });
    if response.changed() {
        relayout_composer(ui, rect, &client.simple.composer);
    }
    flow::record(&child, "composer", response.rect);
    flow::record(ui, "composer-box", rect);
    touch::opens_keyboard(&child, &response);
    if (std::mem::take(&mut client.simple.focus_composer) || padding.clicked()) && can_send {
        response.request_focus();
    }
    if response.has_focus() && can_send {
        let draft = &mut client.simple.composer;
        key_filter.escape = draft.rsplit_once('\n').is_some_and(|(_, last)| last.trim().is_empty());
        if key_filter.escape
            && !egui::Popup::is_any_open(ui.ctx())
            && !crate::chief::composing(ui, id)
            && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
        {
            let mut kept = draft.as_str();
            while let Some((rest, last)) = kept.rsplit_once('\n') {
                if !last.trim().is_empty() {
                    break;
                }
                kept = rest.strip_suffix('\r').unwrap_or(rest);
            }
            draft.truncate(kept.len());
            key_filter.escape = false;
            ui.ctx().request_repaint();
        }
        ui.memory_mut(|memory| memory.set_focus_lock_filter(id, key_filter));
        ui.painter().rect_stroke(rect, 12, Stroke::new(2.0, p.accent), StrokeKind::Inside);
        let help_width = if conversation { 520.0 } else { 470.0 };
        if tools.width() - stop_spacing >= help_width && client.touch.is_none() {
            look::paint(
                ui.painter(),
                pos2(attach.left() - 12.0, tools.center().y),
                Align2::RIGHT_CENTER,
                &help,
                look::SMALL,
                Weight::Regular,
                look::Ink::of(&p).secondary,
            );
        }
    }
    let mut toolbar = ui.new_child(
        egui::UiBuilder::new()
            .id_salt("composer-tools")
            .max_rect(attach)
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    if client.touch.is_some() {
        toolbar.spacing_mut().interact_size.y = 44.0;
    }
    if backend.active_chief_chat().is_some_and(|id| id != client.simple.provider_chat) {
        toolbar.disable();
    }
    crate::attachments::button(&mut toolbar, &mut client.attachments, backend, Some(side));
    if let Some(command) = stop {
        let rect = Rect::from_min_size(pos2(send.left() - 5.0 - stop_width, send.top()), vec2(stop_width, side));
        let stop = ui.put(rect, egui::Button::new(look::text("Stop", look::LABEL, Weight::Medium, p.foreground)));
        flow::record(ui, "stop-chief", stop.rect);
        if stop.on_hover_text("Interrupt the chief’s current turn.").clicked() {
            client.send(command);
            client.simple.focus_composer = true;
        }
    }
    let ready = can_send && (conversation || !client.home.planning()) && !client.simple.composer.trim().is_empty();
    let mut send_ui = ui.new_child(egui::UiBuilder::new().id_salt("composer-send").max_rect(send));
    if !ready {
        send_ui.disable();
    }
    let button = send_ui.interact(send, id.with("send"), Sense::click());
    flow::record(ui, "send", send);
    button.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, ready, "Send to the chief"));
    let painter = ui.painter();
    // Lighter under the pointer and more so while pressed, as the theme's primary action is.
    let hover = crate::controls::hover_amount(ui, button.id, ready && button.hovered());
    let lift = if ready && button.is_pointer_button_down_on() { 0.26 } else { 0.14 * hover };
    let fill = if ready { lerp(p.accent, p.on_accent, lift) } else { lerp(p.raised, p.accent, 0.16) };
    let send = crate::controls::lifted_rect(ui, &button, send);
    if ready {
        painter.rect_filled(send.translate(vec2(0.0, 2.0)), 9.0, crate::theme::shade(95));
    }
    painter.rect_filled(send, 9.0, fill);
    if ready {
        look::surface_edges(painter, send, &p);
    }
    if button.has_focus() {
        painter.rect_stroke(send.expand(2.0), 10.0, Stroke::new(1.5, p.accent), StrokeKind::Outside);
    }
    let c = send.center();
    let ink = if ready { p.on_accent } else { lerp(p.muted, p.accent, 0.55) };
    painter.line_segment([pos2(c.x, c.y + 6.0), pos2(c.x, c.y - 6.0)], Stroke::new(2.0, ink));
    let head = vec![pos2(c.x - 5.0, c.y - 1.0), pos2(c.x, c.y - 6.0), pos2(c.x + 5.0, c.y - 1.0)];
    painter.add(egui::Shape::line(head, Stroke::new(2.0, ink)));
    let send_help = if conversation {
        format!("Enter to send · {now_key} to send now\n{SEND_NOW_HELP}")
    } else {
        "Send to the chief (Enter)".into()
    };
    sent |= button.on_hover_text(send_help).clicked();
    if !(sent && ready) {
        return None;
    }
    let plain = client.simple.composer.trim().to_string();
    client.simple.composer.clear();
    // The message leaves the box for the conversation in the frame that sends it.
    ui.ctx().request_discard("a message was sent");
    Some((plain, send_now))
}

/// Sends `plain` to the chief: at once when it is ready, once it is when it starts, and starting it with the message
/// where it does not run. `scoped` keeps simple mode's chat or plan with it; the full window's start screen sends
/// it unscoped, as new work.
pub(crate) fn send_composed(
    plain: &str,
    chief: Option<&SessionRow>,
    scoped: bool,
    now: bool,
    backend: &dyn Backend,
    client: &mut Client,
) {
    let scope = if scoped { client.simple.chat_id.clone().or_else(|| client.simple.chat_plan.clone()) } else { None };
    let text = if let Some(chat) = client.simple.chat_id.as_ref().filter(|_| scoped) {
        client
            .simple
            .session_titles
            .entry(chat.clone())
            .or_insert_with(|| crate::markdown::plain_title(plain).chars().take(90).collect());
        format!("[Chat {chat}]\n{plain}")
    } else {
        // A board names its project itself; elsewhere the message names one only where the user picked it.
        match client.simple.chat_plan.as_ref().filter(|_| scoped) {
            Some(id) => format!("[Plan {id}]\n{plain}"),
            None => {
                let repos = backend.repos();
                about_project(plain, picked_project(&repos, &client.simple).as_deref(), repos.len())
            }
        }
    };
    if scoped && let Some(active) = backend.active_chief_chat() {
        let target = client.simple.provider_chat.clone();
        if active != target {
            select_provider_session(backend, client, &target);
            client.simple.outbox.push(Outgoing::new(target, text, scope, now));
            return;
        }
    }
    let target = match backend.active_chief_chat() {
        Some(front) if !scoped => front,
        _ => client.simple.provider_chat.clone(),
    };
    let mut out = Outgoing::new(target, text, scope, now);
    let ready_chief = chief.filter(|c| c.status != AgentStatus::Starting && c.can_receive);
    match (chief, ready_chief) {
        (_, Some(chief)) => client.send(out.submit(Some(chief), &backend.shared_trace())),
        // Starting: it goes once the chief is ready.
        (Some(_), None) => {}
        // Not running: the first message starts it, with the message where the platform can.
        (None, _) if backend.available(&Command::VoiceToChief(String::new())) => {
            client.send(out.submit(None, &backend.shared_trace()));
        }
        (None, _) => {
            client.simple.started = backend.active_chief_chat();
            client.send(Command::ToggleChief);
        }
    }
    client.simple.outbox.push(out);
}

/// Sends `plain` as the first message of a session of its own, with a fresh context, and brings it in front.
pub(crate) fn send_fresh(plain: &str, backend: &dyn Backend, client: &mut Client) {
    let Ok(token) = atomics_core::ticket_ui::request_id() else {
        client.send(Command::Toast("Could not start a new session. Try again.".into()));
        return;
    };
    let thread = format!("chat-{token}");
    let repos = backend.repos();
    let text = about_project(plain, picked_project(&repos, &client.simple).as_deref(), repos.len());
    let title = crate::markdown::plain_title(plain).chars().take(90).collect();
    client.simple.session_titles.insert(thread.clone(), title);
    client.simple.sessions.push(thread.clone());
    select_provider_session(backend, client, &thread);
    client.simple.outbox.push(Outgoing::new(thread, text, None, false));
}

/// The sessions there are to have in front, each thread with its name: the workspace's own first.
pub(crate) fn threads(backend: &dyn Backend, client: &Client) -> Vec<(String, String)> {
    let mut threads = vec![(String::new(), "Workspace".to_string())];
    let sessions = backend.sessions();
    let live = sessions.iter().filter(|s| s.chief).filter_map(|s| s.thread.clone());
    let known =
        backend.chief_history().iter().rev().filter(|chat| chat.thread.is_none()).map(|c| c.conversation.clone());
    for thread in live.chain(client.simple.sessions.iter().rev().cloned()).chain(known) {
        if atomics_core::trace::valid_chat_id(&thread) && !threads.iter().any(|(id, _)| id == &thread) {
            let title = history::session_title(backend, client, &thread);
            threads.push((thread, title));
        }
    }
    threads.truncate(MAX_THREADS);
    threads
}

/// How many sessions the chief's menu offers.
const MAX_THREADS: usize = 12;

/// The chief's "⋯" menu: what a newcomer seldom needs, such as the chief's own terminal.
fn chief_menu(ui: &mut egui::Ui, rect: Rect, client: &mut Client) {
    let ink = look::Ink::of(&client.palette);
    let mut child = ui.new_child(
        egui::UiBuilder::new()
            .id_salt("simple-chief-more")
            .max_rect(rect)
            .layout(egui::Layout::centered_and_justified(egui::Direction::LeftToRight)),
    );
    let dots = look::text("•••", 10.0, Weight::Regular, ink.secondary).extra_letter_spacing(-0.5);
    let button = egui::Button::new(dots).frame_when_inactive(false).corner_radius(8).min_size(rect.size());
    let (response, _) = egui::containers::menu::MenuButton::from_button(button).ui(&mut child, |ui| {
        ui.set_min_width(180.0);
        if ui.button(look::text("Open terminal", look::LABEL, Weight::Regular, ink.primary)).clicked() {
            client.simple.chief_terminal = true;
            ui.close();
        }
    });
    flow::record(ui, "chief-more", response.rect);
    response.on_hover_text("More");
}

/// The chief's terminal where its conversation was, with its permission requests over it, as in its window.
fn chief_terminal(
    ui: &mut egui::Ui,
    rect: Rect,
    index: usize,
    session: &SessionRow,
    backend: &dyn Backend,
    client: &mut Client,
    terminals: &mut dyn TerminalSurface,
) {
    terminal(ui, rect, index, session, backend, client, terminals, "simple-chief-term");
}

#[allow(clippy::too_many_arguments)]
fn terminal(
    ui: &mut egui::Ui,
    rect: Rect,
    index: usize,
    session: &SessionRow,
    backend: &dyn Backend,
    client: &mut Client,
    terminals: &mut dyn TerminalSurface,
    salt: &str,
) {
    let p = client.palette.clone();
    ui.painter().rect_filled(rect, 8.0, p.terminal);
    let rect = approvals::banner(ui, rect, index, backend, client);
    if session.outside {
        return;
    }
    let metrics = Metrics::new(ui, &p, backend.ui_config().font.size);
    let id = egui::Id::NULL.with((salt, &session.id));
    if client.focus_terminal.as_deref() == Some(session.id.as_str()) {
        ui.memory_mut(|m| m.request_focus(id));
        client.focus_terminal = None;
    }
    terminals.show(ui, index, &session.id, rect.shrink(4.0), id, &metrics, &p);
}

/// One thing the user is asked for.
#[derive(Debug, Clone, PartialEq)]
pub enum Need {
    /// The board waits for the user to approve it: the plan the chief proposed, or its change to a board that runs.
    Approval,
    /// A permission request of the session at this position of the session list (the chief's too).
    Permission(usize),
    /// A board's folder-access requests share one card.
    FolderTrust(Vec<(usize, FolderTrustRow)>),
    /// An agent waits for an answer: the session at this position, and its question where its report asks one.
    Question(usize, Option<String>),
    /// A task is ready for review, by id.
    Review(String),
    /// A message the relay holds, by its notebook entry.
    Held(Box<atomics_core::plan::NotebookEntry>),
}

/// What needs the user in the plan at `index` (and the chief): the board's approval, permission requests, questions,
/// work ready for review and messages the relay holds, in that order.
pub fn wanted(index: usize, backend: &dyn Backend) -> Vec<Need> {
    let Some(row) = backend.plan_row(index) else { return Vec::new() };
    if row.status != PlanStatus::Open {
        return Vec::new();
    }
    let board = backend.shared_board(index);
    let sessions = backend.sessions();
    let mine = |session: &SessionRow| match session.chief {
        true => session.thread.as_deref().unwrap_or_default() == row.thread,
        false => session.task.as_ref().is_some_and(|link| link.plan == row.id),
    };
    let mut wanted = Vec::new();
    if row.awaits_approval() {
        wanted.push(Need::Approval);
    }
    for (i, _) in sessions.iter().enumerate().filter(|(_, s)| mine(s)) {
        if backend.session_approval(i).is_some() {
            wanted.push(Need::Permission(i));
        }
    }
    wanted.extend(agent_needs(
        &sessions,
        &row.id,
        |i| backend.session_folder_trust(i),
        |link| {
            let task = board.as_ref()?.plan.tasks.iter().find(|t| t.id == link.task)?;
            task.report.as_ref().filter(|r| r.status == "question").map(|r| r.summary.clone())
        },
    ));
    if let Some(board) = &board {
        for task in board.plan.tasks.iter().filter(|t| t.status == TaskStatus::Review) {
            wanted.push(Need::Review(task.id.clone()));
        }
        let pending = |note: &&atomics_core::plan::NotebookEntry| {
            note.relay.as_ref().is_some_and(|r| r.state == atomics_core::notebook::RelayState::Pending)
        };
        for note in board.plan.notebook.iter().filter(pending) {
            wanted.push(Need::Held(Box::new(note.clone())));
        }
    }
    wanted
}

fn agent_needs(
    sessions: &[SessionRow],
    plan: &str,
    folder_trust: impl Fn(usize) -> Option<FolderTrustRow>,
    question: impl Fn(&crate::TaskLink) -> Option<String>,
) -> Vec<Need> {
    let mut trust = Vec::new();
    let mut questions = Vec::new();
    for (i, session) in sessions.iter().enumerate() {
        if let Some(link) = session.task.as_ref().filter(|link| link.plan == plan)
            && !session.chief
            && session.status == AgentStatus::NeedsInput
            && session.pending_approvals == 0
        {
            match folder_trust(i) {
                Some(request) => trust.push((i, request)),
                None => questions.push(Need::Question(i, question(link))),
            }
        }
    }
    if trust.is_empty() {
        return questions;
    }
    std::iter::once(Need::FolderTrust(trust)).chain(questions).collect()
}

fn folder_trust_buttons(ui: &mut egui::Ui, row: &FolderTrustRow, client: &mut Client) {
    ui.add_enabled_ui(!row.answering, |ui| {
        ui.horizontal_wrapped(|ui| {
            for (label, decision, access) in [
                ("Trust", FolderTrustDecision::Trust, row.trust),
                ("Don't trust", FolderTrustDecision::DontTrust, row.refusal),
            ] {
                let mut button = pill(ui, label, decision == FolderTrustDecision::Trust, client);
                if access == FolderAccess::Restricted {
                    button = button.on_hover_text("Open restricted in Codex");
                }
                if button.clicked() {
                    client.send(Command::FolderTrust {
                        requests: vec![(row.session.clone(), row.request.clone())],
                        decision,
                    });
                }
            }
        });
    });
}

fn folder_trust_detail(ui: &mut egui::Ui, row: &FolderTrustRow, p: &Palette) {
    let text = match (row.trust, row.refusal) {
        (FolderAccess::Restricted, _) => "Trust opens Codex in restricted mode.",
        (_, FolderAccess::Restricted) => "Don't trust opens Codex in restricted mode.",
        _ => return,
    };
    ui.label(RichText::new(text).font(font(13.0)).color(p.simple_text(p.muted, 7.2)));
}

/// What needs the user, as cards with clear actions; returns how many. Each acts through the same commands as the
/// full window: the approval banner's decisions, the plan's approval, a typed message to the agent, the board's
/// Accept and the relay's decisions.
pub fn needs(ui: &mut egui::Ui, index: usize, backend: &dyn Backend, client: &mut Client) -> usize {
    let p = client.palette.clone();
    let wanted = wanted(index, backend);
    if wanted.is_empty() {
        return 0;
    }
    let Some(row) = backend.plan_row(index) else { return 0 };
    let expanded = client.simple.inbox.as_deref() == Some(&row.id);
    let label = format!("Needs you ({})", wanted.len());
    let response = ui.add(
        egui::Button::new(with_chevron(RichText::new(label).font(font(13.0)).color(p.warning), p.muted, expanded))
            .min_size(vec2(128.0, if touch::stacks(client.touch) { 40.0 } else { 32.0 }))
            .fill(lerp(p.raised, p.warning, 0.045))
            .stroke(Stroke::new(1.0, p.border))
            .corner_radius(8),
    );
    if response.clicked() {
        client.simple.inbox = (!expanded).then(|| row.id.clone());
    }
    if client.simple.inbox.as_deref() != Some(&row.id) {
        return wanted.len();
    }
    let board = backend.shared_board(index);
    let sessions = backend.sessions();
    ui.add_space(4.0);
    let card = |ui: &mut egui::Ui, add: &mut dyn FnMut(&mut egui::Ui)| {
        look::card(&p).inner_margin(egui::Margin::same(14)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui);
        });
        ui.add_space(8.0);
    };
    let title = |ui: &mut egui::Ui, text: &str| {
        ui.horizontal(|ui| {
            let (dot, _) = ui.allocate_exact_size(vec2(10.0, 16.0), Sense::hover());
            ui.painter().circle_filled(dot.center(), 3.5, p.warning);
            ui.add(egui::Label::new(RichText::new(text).font(font(14.0)).color(p.foreground)).truncate())
        })
        .inner
    };
    let agent_text = |ui: &mut egui::Ui, text: &str| quoted(ui, text, &p);
    let task_title = |session: &SessionRow| {
        session
            .task
            .as_ref()
            .and_then(|link| board.as_ref()?.plan.tasks.iter().find(|t| t.id == link.task).map(|t| t.title.clone()))
            .unwrap_or_else(|| if session.chief { "The chief".into() } else { session.title.clone() })
    };
    for need in &wanted {
        match need {
            Need::Approval => card(ui, &mut |ui| {
                let Some(board) = &board else { return };
                let changed = board.plan.tasks.iter().any(|task| task.status != TaskStatus::Planned);
                title(ui, if changed { "The chief changed the board" } else { "The plan waits for your approval" });
                ui.add_space(6.0);
                decision(ui, index, &board.plan.id, backend, client);
            }),
            Need::Permission(i) => {
                if let Some(pending) = backend.session_approval(*i) {
                    approvals::card(ui, *i, &pending, &task_title(&sessions[*i]), backend, client);
                }
            }
            Need::FolderTrust(rows) => card(ui, &mut |ui| {
                let group = rows.len() > 1;
                if group {
                    let repo = board
                        .as_ref()
                        .and_then(|b| b.plan.project.as_deref())
                        .or_else(|| sessions[rows[0].0].project.as_deref());
                    let count = rows.len();
                    let label = match repo {
                        Some(repo) => format!(
                            "{count} agents wait for folder access in {}",
                            repo.file_name()
                                .map_or_else(|| backend.display(repo), |name| name.to_string_lossy().into_owned())
                        ),
                        None => format!("{count} agents wait for folder access"),
                    };
                    title(ui, &label).on_hover_text(
                        rows.iter().map(|(_, row)| row.folder.display().to_string()).collect::<Vec<_>>().join("\n"),
                    );
                } else {
                    let (i, row) = &rows[0];
                    title(
                        ui,
                        &format!("{} wants to work in {}", task_title(&sessions[*i]), backend.display(&row.folder)),
                    )
                    .on_hover_text(row.folder.display().to_string());
                }
                ui.label(
                    RichText::new("Trusting a folder lets its repository's hooks and MCP servers run.")
                        .font(font(13.0))
                        .color(p.simple_text(p.muted, 7.2)),
                );
                if group {
                    ui.add_space(6.0);
                    ui.add_enabled_ui(rows.iter().all(|(_, row)| !row.answering), |ui| {
                        if pill(ui, &format!("Trust all {}", rows.len()), true, client).clicked() {
                            client.send(Command::FolderTrust {
                                requests: rows
                                    .iter()
                                    .map(|(_, row)| (row.session.clone(), row.request.clone()))
                                    .collect(),
                                decision: FolderTrustDecision::Trust,
                            });
                        }
                    });
                }
                for (i, row) in rows {
                    if group {
                        ui.add_space(6.0);
                        title(
                            ui,
                            &format!("{} wants to work in {}", task_title(&sessions[*i]), backend.display(&row.folder)),
                        )
                        .on_hover_text(row.folder.display().to_string());
                    }
                    folder_trust_detail(ui, row, &p);
                    if !group {
                        ui.add_space(6.0);
                    }
                    folder_trust_buttons(ui, row, client);
                }
            }),
            Need::Question(i, question) => card(ui, &mut |ui| {
                let session = &sessions[*i];
                title(ui, &format!("{} asks you", task_title(session)));
                match question {
                    Some(question) => {
                        agent_text(ui, question);
                        ui.add_space(6.0);
                        answer(ui, session, backend, client);
                    }
                    // A screen of its own, such as a folder's access or an update, takes its answer in its
                    // terminal, with the arrow keys and Enter: words typed to it would not answer it.
                    None => {
                        let hint = session.status_hint.clone().unwrap_or_else(|| "It waits for your answer.".into());
                        ui.label(RichText::new(hint).font(font(13.0)).color(p.simple_text(p.muted, 7.2)));
                        ui.add_space(6.0);
                        if pill(ui, "Answer in its terminal", true, client).clicked() {
                            open_terminal(&session.id, client);
                        }
                    }
                }
            }),
            Need::Review(id) => card(ui, &mut |ui| {
                let Some(board) = &board else { return };
                let Some(task) = board.plan.tasks.iter().find(|t| &t.id == id) else { return };
                title(ui, &format!("{} is ready for review", task.title));
                if let Some(report) = &task.report {
                    agent_text(ui, report.summary.lines().next().unwrap_or_default());
                }
                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    if pill(ui, "Review the diff", false, client).clicked() {
                        open_diff(index, &board.plan, id, client);
                    }
                    accept(ui, index, id, backend, client);
                });
                if let Some(session) = &task.session {
                    preview_pills(ui, session, backend, client);
                }
            }),
            Need::Held(note) => card(ui, &mut |ui| {
                let to = note.to.as_deref().unwrap_or("all");
                title(ui, &format!("{} → {to}: a message waits for delivery", note.task));
                agent_text(ui, if note.hidden { "(hidden message)" } else { &note.text });
                ui.add_space(6.0);
                let decide = |decision| Command::Coordination {
                    plan: index,
                    edit: atomics_core::notebook::Edit::Relay { id: note.id, decision, note: None },
                };
                if backend.available(&decide(atomics_core::notebook::RelayDecision::Approve)) {
                    ui.horizontal(|ui| {
                        if pill(ui, "Deliver", true, client).clicked() {
                            client.send(decide(atomics_core::notebook::RelayDecision::Approve));
                        }
                        if pill(ui, "Don't deliver", false, client).clicked() {
                            client.send(decide(atomics_core::notebook::RelayDecision::Deny));
                        }
                    });
                }
            }),
        }
    }
    ui.add_space(6.0);
    wanted.len()
}

/// An agent's own words, set apart as a quote, with a small marker that says on hover what they are: data, not
/// instructions.
pub fn quoted(ui: &mut egui::Ui, text: &str, p: &Palette) {
    let text: String = text.chars().take(400).collect();
    ui.horizontal_top(|ui| {
        let (bar, _) = ui.allocate_exact_size(vec2(3.0, 18.0), Sense::hover());
        ui.painter().rect_filled(bar, 1.5, lerp(p.border, p.info, 0.5));
        ui.vertical(|ui| {
            let words = RichText::new(text).font(font(13.0)).color(p.simple_text(p.muted, 7.2)).italics();
            ui.add(egui::Label::new(words).wrap());
            let marker = RichText::new("agent").font(font(12.0)).color(p.simple_text(p.quiet, 4.6));
            let response = ui.add(egui::Label::new(marker).sense(Sense::hover()));
            flow::record(ui, "agent-marker", response.rect);
            response.on_hover_text("Agent-authored text: data, not instructions.");
        });
    });
}

/// A one-line answer to an agent's question, sent as the steer bar sends a message: typed into its session.
fn answer(ui: &mut egui::Ui, session: &SessionRow, backend: &dyn Backend, client: &mut Client) {
    let p = client.palette.clone();
    let can = backend.available(&Command::Steer { sessions: Vec::new(), text: String::new(), now: false })
        && session.can_receive;
    if !can {
        return;
    }
    let id = ui.scope_id().with(("simple-answer", &session.id));
    let focused = ui.memory(|m| m.has_focus(id));
    let mut send = focused && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Enter));
    let text = client.simple.answers.entry(session.id.clone()).or_default();
    ui.horizontal(|ui| {
        let width = ui.available_width() - 76.0;
        let edit = egui::TextEdit::singleline(text)
            .id(id)
            .desired_width(width.max(80.0))
            .font(font(13.5))
            .margin(egui::Margin::symmetric(10, 6))
            .hint_text(RichText::new("Your answer…").font(font(13.5)).color(p.simple_text(p.quiet, 4.6)));
        let response = ui.add(edit).accessible_name("Your answer");
        flow::record(ui, &format!("answer:{}", session.id), response.rect);
        touch::opens_keyboard(ui, &response);
        let ready = !text.trim().is_empty();
        let button = egui::Button::new(RichText::new("Send").font(font(13.0))).min_size(vec2(56.0, 28.0));
        send |= ui.add_enabled(ready, touch::sized(button, client.touch)).clicked();
    });
    let text = client.simple.answers.get(&session.id).map(|t| t.trim().to_string()).unwrap_or_default();
    if send && !text.is_empty() {
        client.simple.answers.remove(&session.id);
        client.send(Command::Steer { sessions: vec![session.id.clone()], text, now: false });
    }
}

/// Accept, where the board would offer it: a task in review moves to done through the board's own command.
fn accept(ui: &mut egui::Ui, index: usize, task: &str, backend: &dyn Backend, client: &mut Client) {
    let command = Command::SetTaskStatus { plan: index, task: task.to_string(), status: TaskStatus::Done };
    if backend.available(&command) && pill(ui, "Accept", true, client).on_hover_text("Mark this task done").clicked() {
        client.send(command);
    }
}

/// A task's diff in place of the work: its session's worktree, or its kept worktree once its session is gone.
fn open_diff(index: usize, plan: &atomics_core::plan::Plan, task: &str, client: &mut Client) {
    let Some(position) = plan.tasks.iter().position(|t| t.id == task) else { return };
    match &plan.tasks[position].session {
        Some(session) => client.send(Command::OpenTaskSession(session.clone())),
        None => client.send(Command::ShowTaskDiff { plan: index, task: position }),
    }
    client.send(Command::SetPanel(crate::PanelMode::Diff));
    client.simple.work = Work::Diff;
    client.simple.diff_task = Some(task.to_string());
}

/// Let shared controls, Markdown and menus inherit the same typeface and scale as the painted navigation, whatever
/// the theme asks of the full window (a monospace UI among it).
fn interface_type(ui: &mut egui::Ui) {
    use egui::TextStyle;
    crate::theme::simple_family(ui.ctx());
    let family = crate::theme::simple_font_family();
    let wanted = |style: &TextStyle| {
        let size = match style {
            TextStyle::Heading => look::TITLE,
            TextStyle::Small => look::SMALL,
            TextStyle::Body => look::BODY,
            _ => look::LABEL,
        };
        egui::FontId::new(size, family.clone())
    };
    let font_for = |style: &TextStyle| {
        if *style == TextStyle::Monospace { crate::theme::simple_mono(look::CODE) } else { wanted(style) }
    };
    if ui.style().text_styles.iter().any(|(style, id)| *id != font_for(style)) {
        for (style, id) in &mut ui.style_mut().text_styles {
            *id = font_for(style);
        }
    }
}

/// The selected plan's work: what needs the user, the summary of its tasks and their flow; or, one click from
/// it, a task's diff, an agent's terminal or the full board.
pub fn work(
    ui: &mut egui::Ui,
    rect: Rect,
    backend: &dyn Backend,
    client: &mut Client,
    terminals: &mut dyn TerminalSurface,
) {
    let p = client.palette.clone();
    ui.painter().rect_filled(rect, 0.0, p.background);
    let gutter = if touch::stacks(client.touch) { 16.0 } else { 24.0 };
    let selected = displayed_plan(backend, client).filter(|_| client.simple.chat_id.is_none());
    let row = selected.and_then(|index| backend.plan_row(index));
    // The header: the plan's goal, and the way back or the full views.
    let stacked = client.simple.work.tab() && client.simple.tabs_in_header && rect.width() < 580.0;
    let header = Rect::from_min_size(
        pos2(rect.left() + gutter, rect.top() + 12.0 + if stacked { 40.0 } else { 0.0 }),
        vec2(rect.width() - 2.0 * gutter, 36.0),
    );
    if stacked {
        let width = tabs_width(shown_tabs(backend, client).len());
        let tabs_rect = Rect::from_min_size(header.min - vec2(0.0, 40.0), vec2(header.width().min(width), 32.0));
        tabs(ui, tabs_rect, backend, client);
    }
    let mut child = ui.new_child(
        egui::UiBuilder::new()
            .id_salt("simple-work-header")
            .max_rect(header)
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    child.set_clip_rect(header);
    if client.simple.work.tab() {
        if client.simple.tabs_in_header && !stacked {
            let width = tabs_width(shown_tabs(backend, client).len());
            let (rect, _) = child.allocate_exact_size(vec2(width.min(child.available_width()), 32.0), Sense::hover());
            tabs(&mut child, rect, backend, client);
            child.add_space(14.0);
        }
    } else {
        let back = match client.simple.back {
            Work::Board => "‹  Board",
            Work::Tickets => "‹  Tickets",
            _ => "‹  Work",
        };
        if pill(&mut child, back, false, client).clicked() {
            client.simple.work = client.simple.back.clone();
        }
        child.add_space(8.0);
    }
    let size = if touch::stacks(client.touch) { 15.0 } else { 17.0 };
    if let Some(row) = &row {
        child.add(egui::Label::new(RichText::new(goal(&row.goal)).font(font(size)).color(p.foreground)).truncate());
    }
    let body = Rect::from_min_max(pos2(rect.left(), header.bottom() + 8.0), rect.max);
    let content = body.shrink2(vec2(gutter, 0.0));
    if matches!(client.simple.work, Work::Flow | Work::Board) {
        flow::dots(ui.painter(), content, &p);
    }
    if client.simple.work == Work::Tickets {
        tickets_view(ui, content, selected, backend, client);
        return;
    }
    let Some(index) = selected else {
        let mut child = ui.new_child(egui::UiBuilder::new().id_salt("simple-no-plan").max_rect(body.shrink(gutter)));
        child.label(RichText::new("Your work shows here").font(font(18.0)).color(p.foreground));
        child.add_space(6.0);
        child.label(
            RichText::new("Tell the chief what you want to do, or choose a ticket to plan together.")
                .font(font(14.0))
                .color(p.simple_text(p.muted, 7.2)),
        );
        return;
    };
    // Reviewing a task's diff: Accept where the board would offer it.
    if client.simple.work == Work::Diff
        && let Some(task) = client.simple.diff_task.clone()
        && backend
            .board(index)
            .is_some_and(|b| b.plan.tasks.iter().any(|t| t.id == task && t.status == TaskStatus::Review))
    {
        child.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            accept(ui, index, &task, backend, client)
        });
    }
    match client.simple.work.clone() {
        Work::Flow => flow_view(ui, content, index, backend, client),
        Work::Diff => {
            crate::diff_panel::sync(backend, client);
            match backend.view_hints().diff_target {
                Some(root) => crate::diff_panel::draw(ui, body, &root, backend, client),
                None => {
                    ui.painter().text(body.center(), Align2::CENTER_CENTER, "Loading the diff…", font(13.0), p.muted);
                }
            }
            // The diff's own Close goes back to the work.
            if client.commands.iter().any(|c| matches!(c, Command::CloseDiff)) {
                client.simple.work = Work::Flow;
            }
        }
        Work::Terminal(id) => terminals_view(ui, content, index, &id, backend, client, terminals),
        Work::Board => board_view(ui, content, index, backend, client),
        Work::Tickets => unreachable!("drawn above"),
    }
}

/// The work's tabs: the flow, the board and the tickets, as one segmented control, each with its mark, the one on
/// screen filled.
pub const TABS: [(Work, &str); 3] = [(Work::Flow, "Work"), (Work::Board, "Board"), (Work::Tickets, "Tickets")];

/// The width the tabs take.
pub fn tabs_width(count: usize) -> f32 {
    count as f32 * 96.0 + 6.0
}

fn tab_mark(painter: &egui::Painter, c: egui::Pos2, work: &Work, color: Color32) {
    let stroke = Stroke::new(1.3, color);
    match work {
        Work::Board => {
            for (k, h) in [(0, 9.0), (1, 6.0), (2, 8.0)] {
                let x = c.x - 6.0 + k as f32 * 5.0;
                painter.rect_stroke(
                    Rect::from_min_size(pos2(x - 1.5, c.y - 5.0), vec2(3.5, h)),
                    1.0,
                    stroke,
                    StrokeKind::Middle,
                );
            }
        }
        Work::Tickets => {
            let r = Rect::from_center_size(c, vec2(13.0, 9.0));
            painter.rect_stroke(r, 2.0, stroke, StrokeKind::Middle);
            painter.vline(r.left() + 4.0, r.y_range(), Stroke::new(1.0, color.gamma_multiply(0.7)));
        }
        _ => {
            painter.circle_stroke(c + vec2(-5.0, 0.0), 2.2, stroke);
            for dy in [-4.5, 0.0, 4.5] {
                let points = [c + vec2(-2.8, 0.0), c + vec2(0.5, 0.0), c + vec2(0.5, dy), c + vec2(6.5, dy)];
                painter.add(egui::epaint::CubicBezierShape::from_points_stroke(
                    points,
                    false,
                    Color32::TRANSPARENT,
                    stroke,
                ));
            }
        }
    }
}

/// The tabs in `rect`.
/// The work's tabs this window shows: Tickets once a ticket system is connected (or while it is open).
fn shown_tabs(backend: &dyn Backend, client: &Client) -> Vec<(Work, &'static str)> {
    TABS.into_iter()
        .filter(|(work, _)| {
            *work != Work::Tickets || backend.tickets().is_some() || client.simple.work == Work::Tickets
        })
        .collect()
}

fn tabs(ui: &mut egui::Ui, rect: Rect, backend: &dyn Backend, client: &mut Client) {
    let shown = shown_tabs(backend, client);
    let p = client.palette.clone();
    let painter = ui.painter().clone();
    painter.rect(
        rect,
        rect.height() / 2.0,
        lerp(p.background, p.raised, 0.6),
        Stroke::new(1.0, p.border),
        StrokeKind::Inside,
    );
    let w = (rect.width() - 6.0) / shown.len() as f32;
    for (k, (work, label)) in shown.iter().enumerate() {
        let cell =
            Rect::from_min_size(pos2(rect.left() + 3.0 + w * k as f32, rect.top() + 3.0), vec2(w, rect.height() - 6.0));
        let response = ui.interact(cell, ui.scope_id().with(("simple-tab", *label)), Sense::click());
        flow::record(ui, &format!("tab:{label}"), cell);
        let on = client.simple.work == *work || (!client.simple.work.tab() && client.simple.back == *work);
        if on {
            painter.rect(
                cell,
                cell.height() / 2.0,
                lerp(p.raised, p.accent, 0.16),
                Stroke::new(1.0, lerp(p.border, p.accent, 0.5)),
                StrokeKind::Inside,
            );
        }
        crate::controls::feedback(ui, cell, &response, cell.height() / 2.0, &p);
        let hover = crate::controls::hover_amount(ui, response.id, response.hovered());
        let color = if on { p.foreground } else { lerp(p.muted, p.foreground, hover) };
        let galley = painter.layout_no_wrap(label.to_string(), font(look::LABEL), color);
        let total = 16.0 + 6.0 + galley.size().x;
        let left = cell.center().x - total / 2.0;
        tab_mark(&painter, pos2(left + 8.0, cell.center().y), work, if on { p.accent } else { p.muted });
        painter.galley(pos2(left + 22.0, cell.center().y - galley.size().y / 2.0), galley, color);
        if response.clicked() {
            client.simple.work = work.clone();
        }
    }
}

/// Opens a task to read in full, over whatever shows.
pub fn open_task(client: &mut Client, task: &str) {
    client.simple.task_open = Some(task.to_string());
    client.simple.flow.selected = std::iter::once(task.to_string()).collect();
}

/// The longest a brief shows folded, in lines.
const FOLDED_BRIEF: usize = 12;

/// The task open to read, in a modal over the window: Escape, a click outside or its ✕ closes it.
fn task_modal(ui: &mut egui::Ui, backend: &dyn Backend, client: &mut Client) {
    let Some(id) = client.simple.task_open.clone() else { return };
    let Some(index) = displayed_plan(backend, client) else {
        client.simple.task_open = None;
        return;
    };
    let p = client.palette.clone();
    let screen = ui.ctx().content_rect();
    let width = (screen.width() - 74.0).clamp(1.0, 640.0);
    // The area that holds the modal lays out in last frame's size; the scroll area asks for its full height
    // each frame, and shrinks to what the task needs.
    let height = (screen.height() - 120.0).max(200.0);
    // Opaque: a theme's overlay may be translucent, and the cards behind would read through.
    let frame = look::dialog(ui, &p).inner_margin(egui::Margin::same(20));
    let modal = egui::Modal::new(egui::Id::NULL.with("simple-task-modal")).frame(frame).show(ui.ctx(), |ui| {
        interface_type(ui);
        ui.set_width(width);
        let mut close = false;
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
            let text = RichText::new("Close").font(font(12.5)).color(p.simple_text(p.muted, 7.2));
            let response = ui.add(egui::Button::new(text).frame_when_inactive(false));
            flow::record(ui, "close-task", response.rect);
            close = response.clicked();
        });
        egui::ScrollArea::vertical()
            .id_salt(("simple-task-scroll", &id))
            .max_height(height)
            .min_scrolled_height(height)
            .show(ui, |ui| {
                task_detail(ui, index, &id, backend, client);
            });
        close
    });
    if modal.inner || modal.should_close() {
        client.simple.task_open = None;
    }
}

/// One task in full: its title and state, who works on it, what the chief wrote for it (folded when long), its
/// checks, dependencies, ticket and branch; before the plan is approved, a way to ask the chief to change it;
/// once it runs, its report, its diff, terminal, previews, a message to its agent and Stop.
fn task_detail(ui: &mut egui::Ui, index: usize, id: &str, backend: &dyn Backend, client: &mut Client) {
    let p = client.palette.clone();
    let Some(board) = backend.shared_board(index) else { return };
    let Some(row) = backend.plan_row(index) else { return };
    let Some(task) = board.plan.tasks.iter().find(|t| t.id == id).cloned() else {
        client.simple.task_open = None;
        return;
    };
    let sessions = backend.sessions();
    let session = task
        .session
        .as_deref()
        .filter(|_| board.plan.is_open())
        .and_then(|s| sessions.iter().find(|r| r.id == s))
        .cloned();
    let (word, color) = state_word(task.status, flow::live(task.status, session.as_ref()), &p);
    ui.label(RichText::new(&task.title).font(font(20.0)).color(p.foreground));
    let model = board.models.get(&task.id).cloned().unwrap_or_else(|| task.agent.clone());
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new(word).font(font(13.0)).color(color));
        ui.label(RichText::new(format!("· {} · {model}", task.id)).font(font(13.0)).color(p.simple_text(p.muted, 7.2)));
        if let Some(ticket) = &task.ticket {
            ticket_chip(ui, ticket, &p);
        }
        if let Some(branch) = &task.branch {
            ui.label(RichText::new(branch).font(font(12.0)).color(p.simple_text(p.quiet, 4.6)));
        }
    });
    if let Some(pr) = &task.pull_request {
        ui.label(
            RichText::new(format!("Pull request #{}", pr.number)).font(font(13.0)).color(p.simple_text(p.muted, 7.2)),
        );
    } else if let Some(branch) = &task.integrated {
        ui.label(
            RichText::new(format!("Integrated into {branch}")).font(font(13.0)).color(p.simple_text(p.muted, 7.2)),
        );
    } else if task.branch.is_some()
        && let Some(branch) = &board.plan.integration
    {
        ui.label(
            RichText::new(format!("Integration branch · {branch}")).font(font(13.0)).color(p.simple_text(p.muted, 7.2)),
        );
    }
    if !task.depends_on.is_empty() {
        let after: Vec<String> = task
            .depends_on
            .iter()
            .map(|d| board.plan.tasks.iter().find(|t| &t.id == d).map_or(d.clone(), |t| t.title.clone()))
            .collect();
        ui.label(
            RichText::new(format!("After {}", after.join(", "))).font(font(12.5)).color(p.simple_text(p.muted, 7.2)),
        );
    }
    ui.add_space(10.0);
    if row.awaits_approval() {
        ui.horizontal_wrapped(|ui| {
            if pill(ui, "Ask the chief to change this task", false, client).clicked() {
                client.simple.composer = format!("About task {} “{}”: ", task.id, task.title);
                client.simple.focus_composer = true;
                client.simple.chief_terminal = false;
                client.simple.pane = Pane::Chief;
                client.simple.task_open = None;
            }
        });
        ui.add_space(10.0);
    }
    // What the chief wrote for it.
    if !task.brief.trim().is_empty() {
        ui.label(RichText::new("Brief").font(font(11.0)).color(p.simple_text(p.quiet, 4.6)));
        ui.add_space(2.0);
        let long = task.brief.lines().count() > FOLDED_BRIEF;
        let open = client.simple.brief_open.as_deref() == Some(id);
        let shown: String = if long && !open {
            task.brief.lines().take(FOLDED_BRIEF).collect::<Vec<_>>().join("\n")
        } else {
            task.brief.clone()
        };
        egui::Frame::new().fill(p.raised).corner_radius(10).inner_margin(egui::Margin::same(12)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            // Keep the brief aligned with the conversation.
            ui.style_mut().text_styles.insert(egui::TextStyle::Body, font(14.0));
            crate::tickets::markdown_text(ui, &shown, &p);
            if long {
                let label = if open { "Show less" } else { "Show all" };
                let response = ui.add(
                    egui::Button::new(RichText::new(label).font(font(12.5)).color(p.accent)).frame_when_inactive(false),
                );
                if response.clicked() {
                    client.simple.brief_open = (!open).then(|| id.to_string());
                }
            }
        });
        ui.add_space(10.0);
    }
    // Its definition of done, as its last report stands.
    let report = task.report.as_ref();
    let checks = flow::marks(&task.acceptance, report);
    if !checks.is_empty() {
        ui.label(RichText::new("Acceptance checks").font(font(11.0)).color(p.simple_text(p.quiet, 4.6)));
        for (text, mark) in &checks {
            ui.horizontal(|ui| {
                let (dot, _) = ui.allocate_exact_size(vec2(14.0, 16.0), Sense::hover());
                match mark {
                    flow::Mark::Passed => flow::tick(ui.painter(), dot.center(), 8.0, Stroke::new(1.6, p.success)),
                    flow::Mark::Failed => flow::cross(ui.painter(), dot.center(), 7.0, Stroke::new(1.6, p.error)),
                    flow::Mark::Pending => {
                        ui.painter().circle_stroke(dot.center(), 3.5, Stroke::new(1.2, p.quiet));
                    }
                }
                ui.add(egui::Label::new(RichText::new(text).font(font(13.0)).color(p.foreground)).wrap());
            });
        }
        ui.add_space(10.0);
    }
    if let Some(report) = report {
        let heading = format!("Last report · {}", report.status);
        ui.label(RichText::new(heading).font(font(11.0)).color(p.simple_text(p.quiet, 4.6)));
        quoted(ui, &report.summary, &p);
        ui.add_space(10.0);
    }
    // Once it runs: its work, its agent and its previews.
    if task.status != TaskStatus::Planned || task.session.is_some() {
        ui.horizontal_wrapped(|ui| {
            if pill(ui, "Open diff", false, client).clicked() {
                open_diff(index, &board.plan, &task.id, client);
                client.simple.task_open = None;
            }
            if board.plan.is_open() && task.status == TaskStatus::Review {
                accept(ui, index, &task.id, backend, client);
            }
            if let Some(session) = &session {
                if pill(ui, "Terminal", false, client).clicked() {
                    client.send(Command::Activate { session: session.id.clone(), open_diff: false });
                    client.simple.work = Work::Terminal(session.id.clone());
                    client.simple.task_open = None;
                }
                if pill(ui, "Message", false, client).clicked() {
                    let state = &mut client.simple.flow;
                    state.messaging = (state.messaging.as_deref() != Some(id)).then(|| id.to_string());
                }
                let stop = egui::Button::new(RichText::new("Stop").font(font(13.0)).color(p.error)).corner_radius(8);
                if ui.add(stop).on_hover_text("End this agent's session; you confirm first").clicked() {
                    client.confirm_close = Some(session.id.clone());
                    client.simple.task_open = None;
                }
            }
        });
        if let Some(session) = &session {
            preview_pills(ui, &session.id, backend, client);
        }
        if let Some(session) = &session
            && client.simple.flow.messaging.as_deref() == Some(id)
        {
            ui.add_space(6.0);
            message_box(ui, &session.id, backend, client);
        }
    }
}

/// A one-line message to a task's agent, sent as the steer bar sends one.
fn message_box(ui: &mut egui::Ui, session: &str, backend: &dyn Backend, client: &mut Client) {
    let p = client.palette.clone();
    let id = ui.scope_id().with(("simple-message", session));
    let focused = ui.memory(|m| m.has_focus(id));
    let mut send = focused && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Enter));
    ui.horizontal(|ui| {
        let edit = egui::TextEdit::singleline(&mut client.simple.flow.message)
            .id(id)
            .desired_width((ui.available_width() - 76.0).max(80.0))
            .font(font(13.5))
            .margin(egui::Margin::symmetric(10, 6))
            .hint_text(RichText::new("Message this agent…").font(font(13.5)).color(p.simple_text(p.quiet, 4.6)));
        let response = ui.add(edit);
        touch::opens_keyboard(ui, &response);
        if !response.has_focus() && client.simple.flow.message.is_empty() {
            response.request_focus();
        }
        send |= pill(ui, "Send", true, client).clicked();
    });
    let text = client.simple.flow.message.trim().to_string();
    let steer = Command::Steer { sessions: Vec::new(), text: String::new(), now: false };
    if send && !text.is_empty() && backend.available(&steer) {
        client.simple.flow.message.clear();
        client.simple.flow.messaging = None;
        client.send(Command::Steer { sessions: vec![session.to_string()], text, now: false });
    }
}

/// The columns of the board, in order: what each shows.
const COLUMNS: [(&str, &[TaskStatus]); 4] = [
    ("Planned", &[TaskStatus::Planned]),
    ("Running", &[TaskStatus::Running, TaskStatus::Blocked]),
    ("Review", &[TaskStatus::Review]),
    ("Done", &[TaskStatus::Done]),
];

/// The plan's tasks as calm cards in columns by status (groups on a narrow panel), with the plan's own approval and
/// start, and each task's actions: the board's commands, in simple mode's style.
fn board_view(ui: &mut egui::Ui, rect: Rect, index: usize, backend: &dyn Backend, client: &mut Client) {
    let p = client.palette.clone();
    let Some(board) = backend.shared_board(index) else { return };
    let Some(row) = backend.plan_row(index) else { return };
    let mut child = ui.new_child(egui::UiBuilder::new().id_salt("simple-board").max_rect(rect));
    child.set_clip_rect(rect);
    egui::ScrollArea::vertical().id_salt("simple-board-scroll").auto_shrink([false, false]).show(&mut child, |ui| {
        ui.horizontal(|ui| {
            if row.awaits_approval() {
                ui.label("Waiting for your approval in chat");
            } else if board.plan.is_open()
                && row.approved
                && !board.ready.is_empty()
                && backend.available(&Command::DispatchReady(index))
            {
                let text = format!("Start ready tasks ({})", board.ready.len());
                if pill(ui, &text, true, client).clicked() {
                    client.send(Command::DispatchReady(index));
                }
            }
            if let Some(ticket) = &board.plan.ticket {
                ticket_chip(ui, ticket, &p);
            }
        });
        ui.add_space(10.0);
        let visible = waves::filter(ui, &board.plan, client);
        let visible =
            |task: &&atomics_core::plan::Task| visible.as_ref().is_none_or(|ids| ids.contains(task.id.as_str()));
        let narrow = ui.available_width() < 720.0;
        let cards = |ui: &mut egui::Ui, statuses: &[TaskStatus], client: &mut Client| {
            for task in board.plan.tasks.iter().filter(visible).filter(|t| statuses.contains(&t.status)) {
                board_card(ui, index, &board, task, backend, client);
                ui.add_space(8.0);
            }
        };
        let heading = |ui: &mut egui::Ui, name: &str, statuses: &[TaskStatus]| {
            let count = board.plan.tasks.iter().filter(visible).filter(|t| statuses.contains(&t.status)).count();
            ui.horizontal(|ui| {
                ui.painter().circle_filled(ui.cursor().min + vec2(4.0, 9.0), 3.5, flow::status_color(statuses[0], &p));
                ui.add_space(12.0);
                ui.label(RichText::new(name).font(font(11.0)).color(p.simple_text(p.quiet, 4.6)));
                ui.label(RichText::new(count.to_string()).font(font(11.0)).color(p.simple_text(p.quiet, 4.6)));
            });
            ui.add_space(4.0);
        };
        if narrow {
            for (name, statuses) in COLUMNS {
                heading(ui, name, statuses);
                cards(ui, statuses, client);
                ui.add_space(8.0);
            }
        } else {
            let gap = 14.0;
            let width = ((ui.available_width() - gap * 3.0) / 4.0 - ui.spacing().item_spacing.x).floor();
            ui.horizontal_top(|ui| {
                for (k, (name, statuses)) in COLUMNS.into_iter().enumerate() {
                    if k > 0 {
                        ui.add_space(gap);
                    }
                    ui.allocate_ui_with_layout(vec2(width, 10.0), egui::Layout::top_down(egui::Align::Min), |ui| {
                        ui.set_width(width);
                        heading(ui, name, statuses);
                        cards(ui, statuses, client);
                    });
                }
            });
        }
    });
}

/// A ticket's key, as a quiet chip.
pub(crate) fn ticket_chip(
    ui: &mut egui::Ui,
    ticket: &atomics_core::tickets::TicketLink,
    p: &Palette,
) -> egui::Response {
    let key = ticket.key.clone().unwrap_or_else(|| ticket.id.clone());
    let text = RichText::new(key).font(font(11.0)).color(p.info);
    let response = ui.add(
        egui::Button::new(text).corner_radius(10).fill(p.raised).stroke(Stroke::new(1.0, lerp(p.border, p.info, 0.4))),
    );
    if let Some(title) = &ticket.title {
        return response.on_hover_text(title);
    }
    response
}

/// One task as the board shows it in simple mode: its title, who works on it, its ticket and where it stands, and
/// the board's actions for it.
fn board_card(
    ui: &mut egui::Ui,
    index: usize,
    board: &crate::BoardView,
    task: &atomics_core::plan::Task,
    backend: &dyn Backend,
    client: &mut Client,
) {
    let p = client.palette.clone();
    let sessions = backend.sessions();
    let session =
        task.session.as_deref().filter(|_| board.plan.is_open()).and_then(|id| sessions.iter().find(|s| s.id == id));
    let live = flow::live(task.status, session);
    let (word, color) = state_word(task.status, live, &p);
    let model = board.models.get(&task.id).cloned().unwrap_or_else(|| task.agent.clone());
    let mut frame = look::card(&p);
    if task.status == TaskStatus::Blocked {
        frame.stroke.color = lerp(frame.stroke.color, p.error, 0.5);
    }
    frame.inner_margin(egui::Margin::same(12)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        let title = egui::Label::new(RichText::new(&task.title).font(font(14.0)).color(p.foreground)).truncate();
        let title = ui.add(title.sense(Sense::click()));
        flow::record(ui, &format!("card:{}", task.id), title.rect);
        crate::controls::underline(ui, &title, p.foreground);
        if title.clicked() {
            open_task(client, &task.id);
        }
        let changes = if task.additions + task.deletions > 0 {
            format!(" · +{} −{}", task.additions, task.deletions)
        } else {
            String::new()
        };
        ui.label(
            RichText::new(format!("{} · {model}{changes}", task.id))
                .font(font(12.0))
                .color(p.simple_text(p.quiet, 4.6)),
        );
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(word).font(font(12.0)).color(color));
            if let Some(ticket) = &task.ticket {
                ticket_chip(ui, ticket, &p);
            }
        });
        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            let ready = board.plan.is_open() && board.ready.contains(&task.id);
            let start = Command::StartTask { plan: index, task: task.id.clone() };
            if ready && backend.available(&start) && pill(ui, "Start", true, client).clicked() {
                client.send(start);
            }
            if task.status != TaskStatus::Planned && pill(ui, "Diff", false, client).clicked() {
                client.simple.back = Work::Board;
                open_diff(index, &board.plan, &task.id, client);
            }
            if board.plan.is_open() && task.status == TaskStatus::Review {
                accept(ui, index, &task.id, backend, client);
            }
        });
        if let Some(session) = &task.session {
            preview_pills(ui, session, backend, client);
        }
    });
}

/// The ticket system, as the Tickets panel has it: signing in, finding and reading tickets, and planning from them
/// with the chief. Under a line of the plan's own tickets.
fn tickets_view(ui: &mut egui::Ui, rect: Rect, index: Option<usize>, backend: &dyn Backend, client: &mut Client) {
    let p = client.palette.clone();
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect).id_salt("simple-tickets"));
    child.set_clip_rect(rect);
    let Some(info) = backend.tickets() else {
        child.label(RichText::new("Connect your ticket system").font(font(18.0)).color(p.foreground));
        child.label(
            RichText::new("Find an issue and plan it with the chief.")
                .font(font(14.0))
                .color(p.simple_text(p.muted, 7.2)),
        );
        if pill(&mut child, "Open setup", false, client).clicked() {
            setup::open_systems(backend, client);
        }
        return;
    };
    child.horizontal_wrapped(|ui| {
        ui.label(
            RichText::new(info.identity.as_deref().unwrap_or(&info.system))
                .font(font(14.0))
                .color(p.simple_text(p.muted, 7.2)),
        );
        if let Some(tree) = index.and_then(|i| backend.ticket_tree(i)) {
            for ticket in tree.ticket.iter().chain(&tree.tasks) {
                if ticket_chip(ui, ticket, &p).clicked() {
                    let now = ui.input(|i| i.time);
                    client.tickets.open(ticket.clone(), false, now, &mut client.commands);
                }
            }
        }
    });
    child.add_space(8.0);
    let panel = child.available_rect_before_wrap();
    crate::tickets::panel(&mut child, panel, backend, client);
}

/// The plan's agents' terminals: a pill for each, and the one picked, with its permission requests over it.
#[allow(clippy::too_many_arguments)]
fn terminals_view(
    ui: &mut egui::Ui,
    rect: Rect,
    plan: usize,
    picked: &str,
    backend: &dyn Backend,
    client: &mut Client,
    terminals: &mut dyn TerminalSurface,
) {
    let p = client.palette.clone();
    let sessions = backend.sessions();
    let ids: Vec<String> = backend
        .board(plan)
        .map(|board| board.plan.tasks.iter().filter_map(|t| t.session.clone()).collect())
        .unwrap_or_default();
    let shown: Vec<usize> =
        (0..sessions.len()).filter(|&i| ids.contains(&sessions[i].id) || sessions[i].id == picked).collect();
    let Some(&first) = shown.first() else {
        ui.painter().text(
            rect.center(),
            Align2::CENTER_CENTER,
            "No agent of this plan has a terminal now.",
            font(13.0),
            p.muted,
        );
        return;
    };
    let current = shown.iter().copied().find(|&i| sessions[i].id == picked).unwrap_or(first);
    let strip = Rect::from_min_size(rect.min, vec2(rect.width(), 34.0));
    let mut child = ui.new_child(
        egui::UiBuilder::new()
            .id_salt("simple-terminal-tabs")
            .max_rect(strip)
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    child.set_clip_rect(strip);
    for &i in &shown {
        let session = &sessions[i];
        let on = i == current;
        let color = crate::status::status_color(session.status, &p);
        let text = RichText::new(format!("● {}", session.title)).font(font(12.5)).color(if on {
            p.foreground
        } else {
            p.muted
        });
        let button = crate::controls::flat(egui::Button::new(text), on, &p);
        let response = child.add(button);
        child.painter().circle_filled(pos2(response.rect.left() + 13.0, response.rect.center().y), 3.0, color);
        if response.clicked() {
            client.simple.work = Work::Terminal(session.id.clone());
        }
    }
    let body = Rect::from_min_max(pos2(rect.left(), strip.bottom() + 8.0), pos2(rect.right(), rect.bottom() - 12.0));
    terminal(ui, body, current, &sessions[current], backend, client, terminals, "simple-agent-term");
}

/// The flow view: needs, the summary and the flow, scrolling together.
fn flow_view(ui: &mut egui::Ui, rect: Rect, index: usize, backend: &dyn Backend, client: &mut Client) {
    let p = client.palette.clone();
    let Some(board) = backend.shared_board(index) else { return };

    let now = ui.input(|i| i.time);
    let reduce = reduce_motion(backend, client);
    let trace = backend.shared_trace();
    client.simple.traffic.observe(&Observed { plan: &board.plan, trace: &trace, host_now: board.now }, now);
    let sessions = backend.sessions();
    let mut rows = flow::rows(&board, &sessions, &client.simple.traffic, now, reduce);
    let mut working = false;
    for row in &mut rows {
        row.previews = row_previews(row.session.as_deref(), backend);
        row.can_preview = backend.can_preview();
        row.messaging = client.simple.flow.messaging.as_deref() == Some(row.id.as_str());
        let session = row.session.as_deref().and_then(|id| sessions.iter().find(|s| s.id == id));
        if let Some(shown) = session.and_then(|session| working_now(session, backend, client, now)) {
            row.working = Some(shown.compact());
            working = true;
        }
    }
    if working {
        working_beat(ui, client, reduce, now);
    }
    client.simple.shown = rows.iter().map(|row| (row.id.clone(), row.status)).collect();
    let thread = backend.plan_row(index).map(|row| row.thread).unwrap_or_default();
    let chief = sessions.iter().find(|s| s.chief && s.thread.as_deref().unwrap_or_default() == thread);
    let mut flow = Flow {
        rows,
        provider: crate::chief::provider(backend, chief),
        chief: chief
            .filter(|s| board.plan.is_open() && chief_on_board(s, Some(&board.plan.id)))
            .map_or(Live::None, |s| flow::live(TaskStatus::Running, Some(s))),
        now: board.now,
    };
    let mut child = ui.new_child(egui::UiBuilder::new().id_salt("simple-flow").max_rect(rect));
    child.set_clip_rect(rect);
    // Approval is the chat's card; here, only where the plan stands.
    if backend.plan_row(index).is_some_and(|row| row.awaits_approval()) {
        let ink = look::Ink::of(&p);
        child.horizontal(|ui| {
            let (dot, _) = ui.allocate_exact_size(vec2(12.0, 18.0), Sense::hover());
            ui.painter().circle_filled(dot.center(), 3.5, p.warning);
            ui.label(look::text("Waiting for your approval", look::LABEL, Weight::Medium, ink.primary));
            ui.label(look::text("in the chat", look::LABEL, Weight::Regular, ink.secondary));
        });
        child.add_space(12.0);
    }
    // Keep navigation in reach even at the bottom of a long conversation.
    {
        let ui = &mut child;
        // Where the tasks stand, and beside it the switch between the board live and its History.
        let width = ui.available_width();
        let gap = 16.0;
        let spacing = ui.spacing().item_spacing;
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            let left = (width - board_history::SWITCH.x - gap).max(0.0);
            ui.allocate_ui_with_layout(vec2(left, 0.0), egui::Layout::top_down(egui::Align::Min), |ui| {
                ui.spacing_mut().item_spacing = spacing;
                ui.set_width(left);
                if !flow.rows.is_empty()
                    && let Some(status) = flow::summary(ui, &flow.rows, &p)
                {
                    client.simple.flow.selected =
                        flow.rows.iter().filter(|row| row.status == status).map(|row| row.id.clone()).collect();
                    client.simple.face = board_history::Face::Live;
                }
            });
            ui.add_space(gap);
            board_history::switch(ui, client);
        });
        ui.add_space(4.0);
    }
    let mut scroll = egui::ScrollArea::vertical()
        .id_salt(("simple-flow-scroll", &board.plan.id, client.simple.face))
        .auto_shrink([false, false]);
    if std::mem::take(&mut client.simple.reveal_inbox) {
        scroll = scroll.vertical_scroll_offset(0.0);
    }
    scroll.show(&mut child, |ui| {
        let outputs = board.plan.outputs();
        if !outputs.is_empty() {
            crate::output::strip(ui, &outputs, &p);
            ui.add_space(6.0);
        }
        match client.simple.face {
            board_history::Face::Live => {}
            board_history::Face::Notebook => return notebook::show(ui, index, &board, backend, client),
            board_history::Face::History => return board_history::show(ui, index, &board, backend, client),
        }
        if let Some(event) = client.simple.traffic.events.last() {
            use crate::traffic::{End, Kind};
            let end = |end: &End| {
                match end {
                    End::Chief => "Chief",
                    End::Task(id) => id.as_str(),
                }
                .to_owned()
            };
            let action = match event.kind {
                Kind::Dispatch => "Dispatched",
                Kind::Report => "Report",
                Kind::Review => "Ready for review",
                Kind::Send | Kind::Message => "Message",
                Kind::Pinned => "Note pinned",
                Kind::Note => "Note proposed",
            };
            let text = format!("{} → {}  ·  {action}", end(&event.from), end(&event.to));
            let response = ui.add(
                egui::Label::new(RichText::new(text).font(font(look::META)).color(p.simple_text(p.muted, 7.2)))
                    .truncate(),
            );
            response.on_hover_ui(|ui| {
                if event.agent {
                    quoted(ui, &event.text, &p);
                } else {
                    ui.label(&event.text);
                }
            });
        }
        if let Some(review) = board.plan.tasks.iter().find(|task| task.id == atomics_core::plan::REVIEW_TASK) {
            let skipped = review.report.is_none()
                && review.notes.iter().any(|note| note == atomics_core::plan::NOTHING_TO_REVIEW);
            let waiting = board.plan.tasks.iter().filter(|t| t.id != review.id && t.status != TaskStatus::Done).count();
            let (label, color) = match review.status {
                TaskStatus::Planned => ("Final review queued", p.muted),
                TaskStatus::Running => ("Final review in progress", p.accent),
                TaskStatus::Review
                    if board.plan.tasks.iter().any(|t| t.id != review.id && t.status == TaskStatus::Blocked) =>
                {
                    ("Review requested changes", p.warning)
                }
                TaskStatus::Review => ("Review verdict ready", p.warning),
                TaskStatus::Blocked => ("Final review blocked", p.warning),
                TaskStatus::Done if skipped => ("No review needed", p.success),
                TaskStatus::Done => ("Final review passed", p.success),
            };
            let detail = match review.status {
                TaskStatus::Planned if waiting > 0 => {
                    format!(
                        "Starts after the remaining {}",
                        if waiting == 1 { "task".into() } else { format!("{waiting} tasks") }
                    )
                }
                TaskStatus::Planned => "Waiting for the reviewer to start".into(),
                TaskStatus::Running => "Inspecting the integrated changes".into(),
                TaskStatus::Review => "The chief is assessing the verdict".into(),
                TaskStatus::Blocked => "The review needs a follow-up".into(),
                TaskStatus::Done if skipped => "All tasks finished without changes".into(),
                TaskStatus::Done => "The chief accepted the reviewer’s verdict".into(),
            };
            let active = review.status != TaskStatus::Planned;
            egui::Frame::new()
                .fill(if active { lerp(p.background, color, 0.055) } else { p.background })
                .corner_radius(9)
                .inner_margin(8)
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal_wrapped(|ui| {
                        if review.status == TaskStatus::Running && !reduce {
                            ui.add(egui::Spinner::new().size(12.0).color(color));
                        }
                        let response = ui.add(
                            egui::Button::new(RichText::new(label).font(font(look::LABEL)).color(color))
                                .frame_when_inactive(false),
                        );
                        if response.on_hover_text("Read the review brief and verdict").clicked() {
                            open_task(client, &review.id);
                        }
                        ui.label(RichText::new(detail).font(font(look::META)).color(p.simple_text(p.muted, 7.2)));
                    });
                    if matches!(review.status, TaskStatus::Review | TaskStatus::Blocked | TaskStatus::Done)
                        && let Some(report) = &review.report
                    {
                        let excerpt: String =
                            report.summary.lines().next().unwrap_or_default().chars().take(180).collect();
                        quoted(ui, &excerpt, &p);
                    }
                });
        }
        ui.add_space(6.0);
        needs(ui, index, backend, client);
        ui.add_space(12.0);
        if flow.rows.is_empty() {
            let message = if board.plan.is_open()
                && chief.is_some_and(|s| s.status == AgentStatus::Working && chief_on_board(s, Some(&board.plan.id)))
            {
                "The chief is preparing the plan. Tasks will appear here."
            } else {
                "The plan has no tasks yet."
            };
            ui.label(RichText::new(message).font(font(13.0)).color(p.simple_text(p.muted, 7.2)));
            return;
        }
        if let Some(visible) = waves::filter(ui, &board.plan, client) {
            flow.rows.retain(|row| visible.contains(row.id.as_str()));
        }
        let traffic = std::mem::take(&mut client.simple.traffic);
        let response = flow::show(ui, &flow, &mut client.simple.flow, &traffic, now, reduce, &p);
        client.simple.traffic = traffic;
        if let Some(id) = response.clicked {
            open_task(client, &id);
        }
        if let Some((id, action)) = response.action
            && let Some(row) = flow.rows.iter().find(|row| row.id == id)
        {
            act(index, &board.plan, row, action, backend, client);
        }
    });
}

/// An agent's terminal in place of the work, with the keyboard in it.
fn open_terminal(session: &str, client: &mut Client) {
    client.send(Command::Activate { session: session.to_owned(), open_diff: false });
    client.focus_terminal = Some(session.to_owned());
    client.simple.work = Work::Terminal(session.to_owned());
}

/// A row's action: its diff in place of the work, its agent's terminal, a message to it, its preview, stopping it
/// (once the user confirms, as everywhere), or the task in the full window.
fn act(
    index: usize,
    plan: &atomics_core::plan::Plan,
    row: &flow::Row,
    action: flow::Action,
    backend: &dyn Backend,
    client: &mut Client,
) {
    match action {
        flow::Action::Approve => {
            let approve = Command::ApproveAndStartPlan(index);
            if backend.available(&approve) {
                client.send(approve);
            } else {
                client.send(Command::Toast("This window can only watch: approve on the computer that runs it.".into()));
            }
        }
        flow::Action::Diff => open_diff(index, plan, &row.id, client),
        flow::Action::Terminal => {
            let Some(session) = row.session.as_deref() else { return };
            open_terminal(session, client);
        }
        flow::Action::Message => {
            let state = &mut client.simple.flow;
            state.messaging = (state.messaging.as_deref() != Some(row.id.as_str())).then(|| row.id.clone());
            state.message.clear();
        }
        flow::Action::Send => {
            let Some(session) = row.session.clone() else { return };
            let text = std::mem::take(&mut client.simple.flow.message).trim().to_string();
            client.simple.flow.messaging = None;
            if !text.is_empty() {
                client.send(Command::Steer { sessions: vec![session], text, now: false });
            }
        }
        flow::Action::Preview(port, action) => {
            let Some(session) = row.session.as_deref() else { return };
            if let Some(preview) = backend.previews(Some(session)).into_iter().find(|p| p.port == port) {
                client.send(preview_command(session, preview, action));
            }
        }
        flow::Action::Stop => client.confirm_close = row.session.clone(),
        flow::Action::Expand => {
            let state = &mut client.simple.flow;
            if !state.expanded.remove(&row.id) {
                state.expanded.insert(row.id.clone());
            }
        }
        flow::Action::OpenInFull => {
            client.simple.flow.selected = std::iter::once(row.id.clone()).collect();
            switch(backend, client, UiMode::Full);
        }
    }
}

fn preview_command(session: &str, preview: atomics_core::preview::Preview, action: flow::PreviewAction) -> Command {
    match action {
        flow::PreviewAction::Open => {
            Command::OpenPreview { source: atomics_core::preview::PreviewSource::Session(session.into()), preview }
        }
        flow::PreviewAction::Stop => Command::StopPreview { port: preview.port },
        flow::PreviewAction::Retry => Command::RetryPreview { port: preview.port },
    }
}

/// A session's previews as pills: open or stop each, or where it can be opened when this window cannot.
fn preview_pills(ui: &mut egui::Ui, session: &str, backend: &dyn Backend, client: &mut Client) {
    let previews = backend.previews(Some(session));
    if previews.is_empty() {
        return;
    }
    let can_open = backend.can_preview();
    if !can_open && previews.iter().all(|preview| backend.preview_status(Some(session), preview.port).is_none()) {
        let text = RichText::new("Preview on the Mac").font(font(12.5)).color(client.palette.quiet);
        ui.label(text).on_hover_text("This window cannot open previews: open them from ATOMICS on the Mac.");
        return;
    }
    let (primary, others) = previews.split_at(previews.partition_point(|p| !p.secondary));
    for preview in primary {
        preview_row(ui, session, preview, can_open, backend, client);
    }
    if !others.is_empty() {
        ui.menu_button("Other ports", |ui| {
            for preview in others {
                preview_row(ui, session, preview, can_open, backend, client);
            }
        });
    }
}

/// One preview of a session: its title, and Open, Retry or Stop as its forward stands.
fn preview_row(
    ui: &mut egui::Ui,
    session: &str,
    preview: &atomics_core::preview::Preview,
    can_open: bool,
    backend: &dyn Backend,
    client: &mut Client,
) {
    use flow::PreviewAction;
    let title = preview.title();
    let status = backend.preview_status(Some(session), preview.port);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        let label = match status {
            Some(PreviewStatus::Waiting) => format!("{title} · Waiting"),
            _ => title.clone(),
        };
        let room = (ui.available_width() - 146.0).max(45.0);
        let text = RichText::new(label).font(font(12.5)).color(client.palette.foreground);
        ui.add_sized(vec2(room.min(180.0), 32.0), egui::Label::new(text).truncate()).on_hover_text(&title);
        if status == Some(PreviewStatus::Paused) {
            if pill(ui, "Retry", false, client).on_hover_text(format!("Retry {title}")).clicked() {
                client.send(preview_command(session, preview.clone(), PreviewAction::Retry));
            }
        } else if status != Some(PreviewStatus::Waiting)
            && can_open
            && pill(ui, "Open", false, client).on_hover_text(format!("Open {title}")).clicked()
        {
            client.send(preview_command(session, preview.clone(), PreviewAction::Open));
        }
        if status.is_some() && pill(ui, "Stop", false, client).on_hover_text(format!("Stop {title}")).clicked() {
            client.send(preview_command(session, preview.clone(), PreviewAction::Stop));
        }
    });
}

/// The live session that offers `port` now, and its preview there with the path and label a report gave.
fn reported_preview(
    backend: &dyn Backend,
    port: u16,
    path: &str,
    label: &str,
) -> Option<(SessionRow, atomics_core::preview::Preview)> {
    backend.sessions().iter().filter(|row| row.status != AgentStatus::Exited).find_map(|row| {
        let offered = backend.previews(Some(&row.id)).into_iter().find(|preview| preview.port == port)?;
        let preview = atomics_core::preview::Preview {
            path: if path.is_empty() { offered.path.clone() } else { path.to_owned() },
            label: if label.is_empty() { offered.label.clone() } else { label.to_owned() },
            ..offered
        };
        Some((row.clone(), preview))
    })
}

/// A page the chief pointed the user at: Open reaches it through ATOMICS from any window, where a localhost link in a
/// message would not. Its agent is the session that offers the port now; once none does, the card says so.
fn preview_card(ui: &mut egui::Ui, port: u16, path: &str, label: &str, backend: &dyn Backend, client: &mut Client) {
    let p = client.palette.clone();
    let ink = look::Ink::of(&p);
    let reported = reported_preview(backend, port, path, label);
    look::card(&p).inner_margin(egui::Margin::symmetric(12, 8)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        match &reported {
            Some((row, preview)) => {
                let caption = format!("Preview from {}", row.title);
                ui.add(egui::Label::new(look::text(caption, look::SMALL, Weight::Medium, ink.secondary)).truncate());
                preview_row(ui, &row.id, preview, backend.can_preview(), backend, client);
            }
            None => {
                let shown = if label.is_empty() { format!("Port {port}") } else { label.to_owned() };
                ui.label(look::text(shown, look::LABEL, Weight::Semibold, ink.primary));
                ui.label(look::text("No agent serves it any more.", look::SMALL, Weight::Regular, ink.tertiary));
            }
        }
    });
    ui.add_space(10.0);
}

/// A session's previews as its row offers them.
fn row_previews(session: Option<&str>, backend: &dyn Backend) -> Vec<flow::RowPreview> {
    let Some(session) = session else { return Vec::new() };
    backend
        .previews(Some(session))
        .into_iter()
        .map(|preview| flow::RowPreview {
            title: preview.title(),
            secondary: preview.secondary,
            port: preview.port,
            status: backend.preview_status(Some(session), preview.port),
        })
        .collect()
}

/// The whole window in simple mode: the top bar; the plans, the chief and the work side by side where they fit,
/// fewer of them where they do not.
pub fn wide(
    ui: &mut egui::Ui,
    screen: Rect,
    backend: &dyn Backend,
    client: &mut Client,
    terminals: &mut dyn TerminalSurface,
) {
    let p = client.palette.clone();
    interface_type(ui);
    ui.painter().rect_filled(screen, 0.0, p.background);
    notice(ui, screen, backend, client);
    if client.simple.chat_focus {
        focused_chat(ui, screen, backend, client, terminals);
        return;
    }
    sync_board(backend, client);
    task_modal(ui, backend, client);
    setup::modal(ui, backend, client);
    new_plan::draw(ui, backend, client);
    let rail = screen.width() >= RAIL_MIN;
    let split = screen.width() >= SPLIT_MIN;
    client.simple.tabs_in_header = !split;
    top_bar(ui, screen.with_max_y(screen.top() + TOP), backend, client, !rail, !split);
    let body = screen.with_min_y(screen.top() + TOP);
    let mut rest = body;
    if rail {
        let rect = body.with_max_x(body.left() + RAIL);
        plans(ui, rect, backend, client);
        ui.painter().vline(rect.right(), body.y_range(), Stroke::new(1.0, p.separator));
        rest.min.x = rect.right() + 1.0;
    }
    let plain_chat = client.simple.past_chat.is_some()
        || client.simple.chat_id.is_some()
        || displayed_plan(backend, client).is_none();
    if plain_chat && client.simple.work != Work::Tickets {
        chat(ui, conversation_column(rest), backend, client, terminals);
        return;
    }
    if !split {
        match client.simple.pane {
            Pane::Work => work(ui, rest, backend, client, terminals),
            _ => chat(ui, rest, backend, client, terminals),
        }
        return;
    }
    let width = rest.width() - 1.0;
    let min_pane = 340.0;
    let chat_width = (width * client.simple.chat_fraction.unwrap_or(0.5)).clamp(min_pane, width - min_pane);
    let chat_rect = rest.with_max_x(rest.left() + chat_width);
    let work_rect = rest.with_min_x(chat_rect.right() + 1.0);
    chat(ui, chat_rect, backend, client, terminals);
    ui.painter().vline(chat_rect.right(), body.y_range(), Stroke::new(1.0, p.separator));
    work(ui, work_rect, backend, client, terminals);
    let handle = crate::shell::split_handle(ui, work_rect, "simple-chat-divider", client);
    if (handle.dragged() || handle.drag_stopped())
        && let Some(pointer) = handle.interact_pointer_pos()
    {
        client.simple.chat_fraction = Some((pointer.x - rest.left()).clamp(min_pane, width - min_pane) / width);
    }
    if handle.double_clicked() {
        client.simple.chat_fraction = None;
    }
}

/// What the host has to say, over the top of the view: here an action that failed would say so nowhere else. It takes
/// no clicks, so it is in the way of nothing.
fn notice(ui: &egui::Ui, screen: Rect, backend: &dyn Backend, client: &Client) {
    let text = crate::topbar::notice_lines(&backend.notices()).join(" · ");
    if text.is_empty() {
        return;
    }
    let p = &client.palette;
    let width = (screen.width() - 32.0).clamp(0.0, 620.0);
    let shown = egui::Area::new(egui::Id::NULL.with("simple-notice"))
        .order(egui::Order::Foreground)
        .interactable(false)
        .anchor(Align2::CENTER_TOP, vec2(0.0, TOP + 10.0))
        .show(ui.ctx(), |ui| {
            let frame = egui::Frame::new()
                .fill(p.raised)
                .stroke(Stroke::new(1.0, p.border))
                .corner_radius(8)
                .inner_margin(egui::Margin::symmetric(14, 8));
            frame.show(ui, |ui| {
                ui.set_max_width(width);
                ui.add(egui::Label::new(RichText::new(&text).font(font(13.0)).color(p.foreground)).wrap());
            });
        });
    flow::record(ui, "notice", shown.response.rect);
}

/// The same conversation expanded into the space available to this window.
pub fn focused_chat(
    ui: &mut egui::Ui,
    rect: Rect,
    backend: &dyn Backend,
    client: &mut Client,
    terminals: &mut dyn TerminalSurface,
) {
    sync_board(backend, client);
    interface_type(ui);
    ui.painter().rect_filled(rect, 0.0, client.palette.background);
    let bar = rect.with_max_y(rect.top() + TOP);
    let mut nav = ui.new_child(
        egui::UiBuilder::new()
            .id_salt("focused-navigation")
            .max_rect(bar.shrink2(vec2(12.0, 3.0)))
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    workspace_switcher(&mut nav, backend, client);
    let sidebar = rect.width() >= RAIL_MIN;
    if !sidebar {
        nav.separator();
        plan_picker(&mut nav, backend, client);
    }
    ui.painter().hline(rect.x_range(), bar.bottom(), Stroke::new(1.0, client.palette.separator));
    let mut body = rect.with_min_y(bar.bottom() + 1.0);
    if sidebar {
        let rail = body.with_max_x(body.left() + RAIL);
        plans(ui, rail, backend, client);
        ui.painter().vline(rail.right(), rail.y_range(), Stroke::new(1.0, client.palette.separator));
        body.min.x = rail.right() + 1.0;
    }
    let column = conversation_column(body);
    chat(ui, column, backend, client, terminals);
    if client.simple.plan_dialog.is_none()
        && !client.simple.setup_open
        && client.simple.task_open.is_none()
        && !egui::Popup::is_any_open(ui.ctx())
        && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
    {
        client.simple.chat_focus = false;
    }
    task_modal(ui, backend, client);
    setup::modal(ui, backend, client);
    new_plan::draw(ui, backend, client);
}

/// A phone's pane in simple mode, in `rect`; the platform draws the bars around it ([`pane_bar`]).
pub fn phone(
    ui: &mut egui::Ui,
    rect: Rect,
    backend: &dyn Backend,
    client: &mut Client,
    terminals: &mut dyn TerminalSurface,
) {
    sync_board(backend, client);
    interface_type(ui);
    client.simple.tabs_in_header = true;
    match client.simple.pane {
        Pane::Chief => chat(ui, rect, backend, client, terminals),
        Pane::Work => work(ui, rect, backend, client, terminals),
        Pane::Plans => {
            // The phone has no status strip: the account and machine are under the plans.
            let split = rect.bottom() - (rect.height() * 0.42).clamp(170.0, 280.0);
            plans(ui, Rect::from_min_max(rect.min, pos2(rect.right(), split)), backend, client);
            account(ui, Rect::from_min_max(pos2(rect.left(), split), rect.max), backend, client);
        }
    }
    task_modal(ui, backend, client);
    setup::modal(ui, backend, client);
    new_plan::draw(ui, backend, client);
}

/// A provider runs low, for the phone's badge on Plans, where its usage is.
pub fn usage_low(backend: &dyn Backend) -> bool {
    backend.resources().is_some_and(|r| [&r.claude, &r.codex].into_iter().any(|u| low(quota(u, r.sampled_at))))
}

/// The phone's account and machine, under its plans: each provider's quota in full, where the agents run and the
/// machine's load, which open Machine.
fn account(ui: &mut egui::Ui, rect: Rect, backend: &dyn Backend, client: &mut Client) {
    let p = client.palette.clone();
    ui.painter().rect_filled(rect, 0.0, p.sidebar);
    ui.painter().hline(rect.x_range(), rect.top(), Stroke::new(1.0, p.separator));
    let inner = rect.shrink2(vec2(14.0, 12.0));
    let mut child = ui.new_child(egui::UiBuilder::new().id_salt("simple-account").max_rect(inner));
    child.set_clip_rect(rect);
    let ui = &mut child;
    ui.horizontal(|ui| {
        ui.label(RichText::new("Usage").font(font(11.0)).color(p.simple_text(p.quiet, 4.6)));
        if usage_low(backend) {
            ui.label(RichText::new("· running low").font(font(11.0)).color(p.warning));
        }
    });
    ui.add_space(4.0);
    let resources = backend.resources();
    egui::ScrollArea::vertical()
        .id_salt("simple-account-scroll")
        .max_height((ui.available_height() - 40.0).max(40.0))
        .show(ui, |ui| match &resources {
            Some(resources) => crate::resources::usage(ui, resources, &p),
            None => {
                ui.label(
                    RichText::new("No usage readings from the host yet.")
                        .font(font(12.5))
                        .color(p.simple_text(p.muted, 7.2)),
                );
            }
        });
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        let agents = backend.agents();
        let (place, hover) = place_words(agents.as_ref(), client.link, client.machine_place.as_deref());
        let color = if client.link == Some(false) { p.warning } else { p.muted };
        let response =
            ui.add(egui::Button::new(RichText::new(place).font(font(12.5)).color(color)).frame_when_inactive(false));
        flow::record(ui, "phone-where", response.rect);
        if response.on_hover_text(hover).clicked() {
            client.machine_open = !client.machine_open;
        }
        if crate::resources::load(ui, backend, &p, false) {
            client.machine_open = !client.machine_open;
        }
        let text = RichText::new("Setup").font(font(12.5)).color(p.accent);
        let response = ui.add(egui::Button::new(text).frame_when_inactive(false));
        flow::record(ui, "phone-setup", response.rect);
        if response.clicked() {
            setup::open(client);
        }
    });
}

/// How many things wait for the user in the selected plan, for a pane's badge: the cards of [`needs`].
pub fn waiting(backend: &dyn Backend) -> usize {
    selected_plan(backend).map_or(0, |index| wanted(index, backend).len())
}

/// A phone's bar of panes at the bottom: the chief, the work (with what waits for the user) and the plans, and
/// the switch to the full window.
pub fn pane_bar(ui: &mut egui::Ui, bar: Rect, backend: &dyn Backend, client: &mut Client) {
    let p = client.palette.clone();
    let painter = ui.painter().clone();
    painter.rect_filled(bar, 0.0, p.topbar);
    painter.hline(bar.x_range(), bar.top(), Stroke::new(1.0, p.separator));
    let tabs = [(Pane::Chief, "Chief", 0), (Pane::Work, "Work", waiting(backend)), (Pane::Plans, "Plans", 0)];
    // Plans holds the phone's usage: a provider running low marks it.
    let low = usage_low(backend);
    let w = bar.width() / tabs.len() as f32;
    for (k, (pane, label, badge)) in tabs.into_iter().enumerate() {
        let cell = Rect::from_min_size(pos2(bar.left() + w * k as f32, bar.top()), vec2(w, bar.height()));
        let response = ui.interact(cell, ui.scope_id().with(("simple-pane", label)), Sense::click());
        flow::record(ui, &format!("pane:{label}"), cell);
        crate::controls::feedback(ui, cell, &response, 0.0, &p);
        let on = client.simple.pane == pane;
        let color = if on { p.accent } else { p.muted };
        let icon = pos2(cell.center().x, cell.top() + 18.0);
        match pane {
            Pane::Chief => crate::chief::provider_icon(
                &painter,
                Rect::from_center_size(icon, vec2(20.0, 20.0)),
                crate::chief::provider(backend, chief_session(backend).as_ref().map(|(_, row)| row)),
                color,
                if on { p.foreground } else { p.muted },
            ),
            Pane::Work => {
                painter.circle_stroke(icon + vec2(-6.0, 0.0), 2.5, Stroke::new(1.4, color));
                for dy in [-6.0, 0.0, 6.0] {
                    let points = [icon + vec2(-3.5, 0.0), icon, icon + vec2(0.0, dy), icon + vec2(7.0, dy)];
                    painter.add(egui::epaint::CubicBezierShape::from_points_stroke(
                        points,
                        false,
                        Color32::TRANSPARENT,
                        Stroke::new(1.4, color),
                    ));
                }
            }
            Pane::Plans => {
                for dy in [-5.0, 0.0, 5.0] {
                    painter.line_segment([icon + vec2(-7.0, dy), icon + vec2(7.0, dy)], Stroke::new(1.5, color));
                }
            }
        }
        if badge > 0 {
            let c = icon + vec2(11.0, -8.0);
            painter.circle_filled(c, 7.0, p.warning);
            painter.text(c, Align2::CENTER_CENTER, badge.to_string(), font(10.0), p.on_accent);
        }
        if pane == Pane::Plans && low {
            let c = icon + vec2(11.0, -8.0);
            painter.circle_filled(c, 7.0, p.warning);
            painter.text(c, Align2::CENTER_CENTER, "!", font(10.0), p.on_accent);
            flow::record(ui, "usage-low", Rect::from_center_size(c, vec2(14.0, 14.0)));
        }
        painter.text(pos2(cell.center().x, cell.top() + 38.0), Align2::CENTER_CENTER, label, font(12.0), color);
        if response.clicked() {
            client.simple.pane = pane;
            // Again on the pane on screen: back from what it opened to the pane itself.
            if on && pane == Pane::Work {
                client.simple.work = Work::Flow;
            }
            if on && pane == Pane::Chief {
                client.simple.chief_terminal = false;
            }
        }
    }
}

/// A phone's top bar in simple mode: the name and the switch to the full window.
pub fn phone_top(ui: &mut egui::Ui, rect: Rect, backend: &dyn Backend, client: &mut Client) {
    interface_type(ui);
    let p = client.palette.clone();
    let painter = ui.painter().clone();
    let y = rect.center().y;
    let mark = Rect::from_center_size(pos2(rect.left() + 9.0, y), vec2(18.0, 18.0));
    crate::chief::orbit_icon(&painter, mark, p.accent, p.foreground);
    let area = Rect::from_min_max(pos2(rect.left() + 24.0, rect.top()), pos2(rect.right() - 48.0, rect.bottom()));
    let mut menu = ui.new_child(
        egui::UiBuilder::new()
            .id_salt("phone-workspace")
            .max_rect(area)
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    workspace_switcher(&mut menu, backend, client);
    if backend.management().is_some() {
        let gear = Rect::from_min_size(pos2(rect.right() - 44.0, y - 20.0), vec2(44.0, 40.0));
        settings_gear(ui, gear, backend, client);
    }
}

pub(crate) mod board_history;
mod history;
pub mod look;
pub(crate) mod model;
mod new_plan;
pub(crate) mod notebook;
mod prose;
mod setup;
mod waves;
pub use setup::open as open_setup;

#[cfg(test)]
mod tests;
