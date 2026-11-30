//! The UI's [`Backend`] over a remote host. The board is `atomics.v1`'s, kept in an
//! `atomics_core::mirror::Mirror`; diffs are fetched file by file with `diff_get`; and the UI's commands
//! become mutations through [`Command::remote`], each only when the host's `welcome` grants it. I/O free:
//! frames come in through [`RemoteBackend::receive`] and go out through [`RemoteBackend::take_outgoing`].
//!
//! The browser offers what atomics.v1 can carry: a command is available when [`Command::remote`] has mutations
//! for it and `welcome` grants them all, and it follows and types into terminals ([`crate::screens`]) where
//! it grants `type`. The views draw no action for any other command; one sent anyway says so on the notice
//! line, and so does a mutation the host refuses or cannot confirm, whose optimistic effects are undone.
//!
//! What a host keeps of its own window and atomics.v1 does not send (the tab, the active session, the
//! right panel, the chief's window) is the page's, set by the views from their [`crate::desk::Desk`]
//! ([`RemoteBackend::set_view`], [`RemoteBackend::set_chief_window`]); what the host cannot send at all
//! (its config and sandboxes) reads as absent, so the frame's host-only items stay
//! empty. What it says of itself with `host` (the workspace open there, the saved ones,
//! the ticket sign-in, usage and governor load) supplies the shared resource displays,
//! workspace and sign-in items, and their commands go as
//! `host_command`.
//! With `explorer`, its projects and worktrees come in host state and visible folders are subscribed to,
//! one bounded page at a time. Whole-file previews use `file_get`, changed files their diff hunks.

use atomics_core::preview::{Preview as AgentPreview, PreviewSource};
use std::cell::{Cell, RefCell, RefMut};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use atomics_core::config::{AgentKind, ChiefDock, FontConfig, KeyConfig};
use atomics_core::diff::{FileDiff, WorktreeDiff};
use atomics_core::diff_data::Prepared;
use atomics_core::layout::LayoutConfig;
use atomics_core::lease::GridSize;
use atomics_core::mirror::Mirror;
use atomics_core::ops::{
    self, Grant, Outcome, Pending, PlanAction, PlanCommand, ReviewAction, ReviewCommand, SessionAction, SessionCommand,
};
use atomics_core::plan::{Plan, PlanStatus, Report, Task, TaskStatus};
use atomics_core::projection::{DiffFileBody, DiffFileSummary, DiffSummary, PlanInfo, SessionInfo, TaskInfo};
use atomics_core::repo_workflow::RepoWorkflow;
use atomics_core::screen::Screen;
use atomics_core::session::AgentStatus;
use atomics_core::steer::ReviewComment;
use atomics_core::tickets::TicketLink;
use atomics_core::wire::{self, Envelope, ErrorCode, Message, Role, Seq, VERSION};
use atomics_ui::signin::SignInView;
use atomics_ui::{
    ApprovalRow, Backend, BoardView, ChiefView, Command, CompletedTile, DiffHeading, DiffSnapshot, Notices, PanelMode,
    PlanRow, PlanState, ProjectMenu, RecentSession, Remote, SandboxLoad, SessionRow, TileView, UiConfig, ViewHints,
    WorktreeRow,
};
use atomics_ui::{PreviewForward, PreviewStatus};

use crate::desk::{self, ChiefWindow};
use crate::screens::{Lease, Refused, Screens};

/// What this client asks the host for.
pub const CAPABILITIES: &[&str] = &[
    "board",
    "plans",
    "approvals",
    "diffs",
    wire::TERMINALS,
    wire::INPUT,
    wire::MUTATIONS,
    wire::HOST,
    wire::PANELS,
    wire::EXPLORER,
    wire::PLAN_COMPLETE,
    wire::TRACE,
    wire::TRACE_TURNS,
    wire::TURNS,
    wire::PLAN_TURNS,
    wire::OPEN_PLAN_TURNS,
    wire::START_PLAN,
    wire::CHIEF_THREADS,
    wire::CHIEF_MODEL_SWITCH,
    wire::THEME_PICK,
    wire::CHIEF_CHOICE,
    wire::CHIEF_TURN_CONTROLS,
    wire::TICKET_LOOKUP,
    wire::FIT,
    wire::MACHINE,
    wire::ATTACHMENTS,
];
/// Files of one worktree whose hunks are asked for at once.
const MAX_IN_FLIGHT: usize = 4;
/// Pages of one file's diff read before the rest is left out.
const MAX_PAGES: u32 = 16;
const MAX_FILE_PREVIEWS: usize = 8;
/// The agent name a host gives a plain shell. The mirror has no agent kinds, so this is only the usual shell, for
/// counting agents and for whether a worktree has one to review; nothing that types can rely on it.
const SHELL: &str = "shell";
/// What a command says when the channel is down, until it is back.
const NOT_CONNECTED: &str = "Not connected to the host. Try again once it is back.";

/// What the host's `welcome` said about this client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Welcome {
    pub role: Role,
    pub may: Vec<Grant>,
    pub capabilities: Vec<String>,
}

impl Welcome {
    fn allows_tunnels(&self) -> bool {
        self.role == Role::Controller && self.capabilities.iter().any(|c| c == wire::TUNNEL)
    }
}

struct PastPlan {
    plan: String,
    request: String,
    turns: Option<Arc<Vec<atomics_core::trace::TraceEntry>>>,
}

pub struct RemoteBackend {
    attachment_source: RefCell<std::sync::Arc<dyn atomics_ui::attachments::Source>>,
    native_previews: Cell<bool>,
    /// The page shows simple mode: its messages to the chief say so.
    simple: Cell<bool>,
    native_credentials: RefCell<Option<NativeCredentials>>,
    state: RefCell<State>,
    built: RefCell<Built>,
    /// Operation IDs: this client's random prefix and a counter.
    prefix: String,
    ops: Cell<u64>,
}

/// Enabled only by the native VM client. Values wait here only until its worker takes the
/// command; they never enter the mirror, pending mutation journal or outgoing protocol frames.
struct NativeCredentials {
    status: serde_json::Value,
    busy: bool,
    copy_unavailable: Option<String>,
    commands: Vec<Command>,
}

fn credential_command(command: &Command) -> bool {
    use atomics_core::ops::{HostAction, SettingsTool};
    matches!(
        command,
        Command::ConnectGithub
            | Command::CopySecret(_)
            | Command::Manage(HostAction::SettingsTool {
                tool: SettingsTool::RefreshCredentials
                    | SettingsTool::AddSecret { .. }
                    | SettingsTool::RemoveSecret { .. }
                    | SettingsTool::SetGithubPolicy { .. }
                    | SettingsTool::PutCredential { .. }
                    | SettingsTool::RemoveCredential { .. }
                    | SettingsTool::CleanCredentials
            })
    )
}

struct State {
    machine: Option<atomics_core::machine::Machine>,
    machine_open: bool,
    restore_previews: bool,
    preview_needs_machine: bool,
    machine_subscribed: bool,
    preview_actions: Vec<Command>,
    tunnel_messages: Vec<Message>,
    preview_forwards: Vec<PreviewForward>,
    folders: HashMap<(String, String), Folder>,
    shown_folders: HashSet<(String, String)>,
    /// Whole-file previews, one per worktree, requested explicitly by this client.
    files: HashMap<String, Preview>,
    mirror: Mirror,
    welcome: Option<Welcome>,
    attachment_replies: std::collections::VecDeque<atomics_core::attachments::Reply>,
    attachment_request: Option<String>,
    ttl_secs: u32,
    /// A `resync` is on its way: gaps until its snapshot lands are not reported again.
    resyncing: bool,
    pending: Pending,
    /// What a mutation in flight changed on screen, by operation.
    flights: HashMap<String, Flight>,
    /// Decisions the host refused or could not confirm, which the approval banner may offer again.
    refused: Vec<(String, String)>,
    /// The steers on their way, by number, and the last number given.
    steers: HashMap<u64, Steering>,
    last_steer: u64,
    /// A steer that reached none of its targets: its text, for the steer bar to hold again.
    unsent: Option<String>,
    /// Comments that did not go through, by worktree, for their boxes to hold again.
    unsent_comments: Vec<(PathBuf, ReviewComment)>,
    local_ticket_replies: Vec<atomics_core::ticket_ui::TicketReply>,
    /// The host started a session this page asked for.
    started: bool,
    /// Diffs as fetched, by worktree.
    diffs: BTreeMap<String, Fetched>,
    /// The worktrees whose files' hunks to fetch: those on screen.
    wanted: BTreeSet<String>,
    /// `diff_get` requests in flight, by request ID: the worktree, path and revision, to place the answer.
    requests: HashMap<String, (String, String, u64)>,
    next_request: u64,
    outgoing: Vec<Envelope>,
    notice: Option<String>,
    now_ms: u64,
    view: ViewHints,
    /// The chief's window in this page, and whether the page draws the wide layout, where it has one.
    chief: ChiefWindow,
    wide: bool,
    screens: Screens,
    /// The chief's trace as last received whole. One `Arc` per trace received, so what a frame makes of it (the
    /// Simple conversation) holds until the next one arrives instead of being rebuilt every frame.
    trace: std::sync::Arc<atomics_core::trace_feed::TraceData>,
    past_plan: Option<PastPlan>,
    trace_loading: TraceLoading,
    trace_revision: Option<u64>,
    trace_wanted: Option<u64>,
    /// One page request at a time. Superseded replies never reach the visible trace.
    trace_request: Option<(String, u32)>,
    /// Counts the changes to what [`Built`] is built from: the board, the ticket replies that failed here and this
    /// client's own credentials.
    revision: u64,
}

/// What the views read many times a frame, built once for each [`State::revision`] instead of at every read.
#[derive(Default)]
struct Built {
    revision: u64,
    plans: Option<Vec<PlanRow>>,
    sessions: Option<Vec<SessionRow>>,
    /// By plan, without what changes between reads: the tasks being merged and the clock.
    boards: HashMap<usize, Option<BoardView>>,
    management: Option<Option<Arc<atomics_core::projection::ManagementInfo>>>,
    tickets: Option<Option<Arc<atomics_core::ticket_ui::TicketsInfo>>>,
    theme: Option<Option<atomics_core::theme::ThemeTokens>>,
}

/// The pages of the chief's trace read so far, and the serialized size of their entries, so that each page is
/// checked alone instead of with all those before it.
#[derive(Default)]
struct TraceLoading {
    data: atomics_core::trace_feed::TraceData,
    bytes: usize,
}

#[derive(Default)]
struct Folder {
    page: Option<atomics_core::folder::Page>,
    loading: bool,
    error: Option<String>,
    request: Option<String>,
}

struct Preview {
    path: String,
    file: Option<Arc<atomics_core::diff_data::FileView>>,
    error: Option<String>,
    request: String,
}

/// What a mutation in flight changed on screen: gone with its outcome, and undone if that is not `done`.
enum Flight {
    Ticket(String),
    /// An approval decided here, by session and request: the banner hides it meanwhile.
    Decision(String, String),
    /// One target of a steer ([`Steering`]), by the steer's number and the target's title at send time.
    Steer(u64, String),
    /// A comment that left its box, by worktree.
    Comment(PathBuf, ReviewComment),
    /// A session being started.
    Start,
    /// A task being merged, by plan and task: its card says so meanwhile.
    Integrate(String, String),
}

/// A steer on its way, until each of its targets has answered.
struct Steering {
    text: String,
    waiting: usize,
    reached_any: bool,
    /// The targets it missed, each title once, and why the last of them did.
    missed: Vec<String>,
    why: Option<String>,
}

/// What a mutation that went through did not do yet, where the screen does not show it. The rest shows.
fn delivery_note(result: &serde_json::Value) -> Option<String> {
    let yes = |field: &str| result.get(field).and_then(serde_json::Value::as_bool).unwrap_or(false);
    if yes("held") {
        Some("Held until the session is ready.".into())
    } else if yes("queued_until_next_hook") {
        Some("Queued for an agent outside ATOMICS: it reads it at its next tool call or turn end.".into())
    } else {
        None
    }
}

/// One worktree's diff at one revision.
struct Fetched {
    revision: u64,
    bytes: usize,
    lines: usize,
    partial: bool,
    /// How each file's read at this revision goes.
    files: BTreeMap<String, Body>,
    /// Each file's last whole body from an earlier read. The summary cannot say which files a new revision
    /// changed, so all are read again, and this stays on screen until the new body is whole.
    kept: BTreeMap<String, FileDiff>,
    /// Built from the summary and the bodies so far; cleared when either changes.
    prepared: Option<Arc<Prepared>>,
}

enum Body {
    Asked,
    Got { file: FileDiff, pages: u32, more: bool },
    Failed,
}

impl Fetched {
    fn new(revision: u64) -> Self {
        Self {
            revision,
            bytes: 0,
            lines: 0,
            partial: false,
            files: BTreeMap::new(),
            kept: BTreeMap::new(),
            prepared: None,
        }
    }

    /// Starts reading every file again at `revision`, keeping what is whole on screen.
    fn read_again(&mut self, revision: u64) {
        self.revision = revision;
        self.bytes = 0;
        self.lines = 0;
        self.partial = false;
        for (path, body) in std::mem::take(&mut self.files) {
            if let Body::Got { file, more: false, .. } = body {
                self.kept.insert(path, file);
            }
        }
        self.prepared = None;
    }

    /// Moves to the summary's revision. A file it no longer lists, or lists as binary, has no body to keep.
    fn follow(&mut self, summary: &DiffSummary) {
        if self.revision == summary.revision {
            return;
        }
        self.read_again(summary.revision);
        let readable: BTreeSet<String> = summary.files.iter().filter(|f| !f.binary).map(summary_path).collect();
        self.kept.retain(|path, _| readable.contains(path));
    }

    /// What the diff shows of a file: this read's body once whole, else the body kept from an earlier read, else
    /// the pages of a first read so far.
    fn shown(&self, path: &str) -> Option<&FileDiff> {
        let read = match self.files.get(path) {
            Some(Body::Got { file, more, .. }) => Some((file, *more)),
            _ => None,
        };
        read.filter(|(_, more)| !more)
            .map(|(file, _)| file)
            .or_else(|| self.kept.get(path))
            .or(read.map(|(file, _)| file))
    }
}

/// The path a file's diff is asked for and answered by.
fn summary_path(file: &DiffFileSummary) -> String {
    file.new_path.clone().or_else(|| file.old_path.clone()).unwrap_or_default()
}

fn file_path(file: &FileDiff) -> String {
    file.new_path.clone().or_else(|| file.old_path.clone()).unwrap_or_default()
}

fn default_hints() -> ViewHints {
    ViewHints {
        active: None,
        diff_target: None,
        plan_view: true,
        ungrouped: false,
        project: None,
        selected_plan: 0,
        diff_open: false,
        panel: PanelMode::Plan,
    }
}

impl RemoteBackend {
    pub fn set_attachment_source(&self, source: std::sync::Arc<dyn atomics_ui::attachments::Source>) {
        *self.attachment_source.borrow_mut() = source;
    }

    fn has_capability(&self, capability: &str) -> bool {
        self.state.borrow().welcome.as_ref().is_some_and(|w| w.capabilities.iter().any(|c| c == capability))
    }

    /// Changed files open at their hunks; unchanged files use the host's bounded whole-file preview.
    /// The diff view moved to another file or hunk: no file of `root` shows whole any more.
    pub fn leave_file(&self, root: &Path) {
        self.state.borrow_mut().files.remove(root.to_string_lossy().as_ref());
    }

    pub fn open_file(&self, root: &Path, path: &str) -> bool {
        let mut s = self.state.borrow_mut();
        let worktree = root.to_string_lossy().into_owned();
        let partial = s
            .diffs
            .get(&worktree)
            .is_some_and(|fetched| fetched.partial || fetched.prepared.as_ref().is_some_and(|p| p.diff.partial));
        let changed = !partial
            && s.mirror
                .diffs
                .get(&worktree)
                .is_some_and(|diff| !diff.partial && diff.files.iter().any(|f| summary_path(f) == path));
        if changed {
            s.files.remove(&worktree);
            return false;
        }
        if s.welcome.as_ref().is_some_and(|w| w.capabilities.iter().any(|c| c == wire::EXPLORER)) {
            if !s.files.contains_key(&worktree)
                && s.files.len() >= MAX_FILE_PREVIEWS
                && let Some(key) = s.files.keys().next().cloned()
            {
                s.files.remove(&key);
            }
            s.next_request += 1;
            let request = format!("file-{}", s.next_request);
            s.files.insert(
                worktree.clone(),
                Preview { path: path.into(), file: None, error: None, request: request.clone() },
            );
            s.outgoing.push(
                Envelope::new(Message::FileGet { worktree: worktree.clone(), path: path.into() })
                    .reply_to(Some(request)),
            );
        }
        true
    }
    /// A backend with nothing in it yet. `prefix` starts every operation ID this client makes; give each
    /// page a random one, so two pages never reuse an ID.
    /// Whether the page shows simple mode now, which its messages to the chief carry.
    pub fn set_simple(&self, simple: bool) {
        self.simple.set(simple);
    }

    pub fn new(prefix: &str) -> Self {
        let state = State {
            machine: None,
            machine_open: false,
            restore_previews: false,
            preview_needs_machine: false,
            machine_subscribed: false,
            preview_actions: Vec::new(),
            tunnel_messages: Vec::new(),
            preview_forwards: Vec::new(),
            folders: HashMap::new(),
            shown_folders: HashSet::new(),
            files: HashMap::new(),
            mirror: Mirror::default(),
            welcome: None,
            attachment_replies: Default::default(),
            attachment_request: None,
            ttl_secs: ops::OP_TTL_SECS,
            resyncing: false,
            pending: Pending::default(),
            flights: HashMap::new(),
            refused: Vec::new(),
            steers: HashMap::new(),
            last_steer: 0,
            unsent: None,
            unsent_comments: Vec::new(),
            local_ticket_replies: Vec::new(),
            started: false,
            diffs: BTreeMap::new(),
            wanted: BTreeSet::new(),
            requests: HashMap::new(),
            next_request: 0,
            outgoing: Vec::new(),
            notice: None,
            now_ms: 0,
            view: default_hints(),
            chief: ChiefWindow { open: false, dock: ChiefDock::Floating, width: None },
            wide: false,
            screens: Screens::default(),
            trace: Default::default(),
            past_plan: None,
            trace_loading: Default::default(),
            trace_revision: None,
            trace_wanted: None,
            trace_request: None,
            revision: 0,
        };
        Self {
            attachment_source: RefCell::new(std::sync::Arc::new(atomics_ui::attachments::UnavailableSource)),
            native_previews: Cell::new(false),
            simple: Cell::new(false),
            native_credentials: RefCell::new(None),
            state: RefCell::new(state),
            built: RefCell::default(),
            prefix: prefix.to_string(),
            ops: Cell::new(0),
        }
    }

    /// Whether a dashboard forward is still present in the latest host sample.
    pub fn machine_previewable(&self, port: u16) -> bool {
        self.machine_available() && self.state.borrow().machine.as_ref().is_some_and(|m| m.previewable(port))
    }

    pub fn preview_interest(&self, restoring: bool, machine: bool) {
        let mut s = self.state.borrow_mut();
        s.restore_previews = restoring;
        if s.preview_needs_machine != machine {
            s.preview_needs_machine = machine;
            let open = s.machine_open;
            drop(s);
            self.watch_machine(open);
        }
    }

    /// A saved choice must match the current source, even when a different agent now owns that port.
    pub fn offers_preview(&self, source: &PreviewSource, port: u16) -> bool {
        if !self.tunnels() {
            return false;
        }
        let id = match source {
            PreviewSource::Session(id) => id,
            PreviewSource::Machine(listener) => {
                return self.machine_available()
                    && self.state.borrow().machine.as_ref().is_some_and(|m| m.offers(listener, port));
            }
        };
        let s = self.state.borrow();
        !s.resyncing
            && s.mirror.epoch.is_some()
            && s.mirror.sessions.get(id).is_some_and(|agent| {
                agent.status != atomics_core::session::AgentStatus::Exited
                    && agent.previews.iter().any(|p| p.port == port)
            })
    }

    /// Whether the board says the agent behind `source` is gone: `None` while it cannot say, offline, before the
    /// board is synced, or for a source that is not an agent's session.
    pub fn preview_source_gone(&self, source: &PreviewSource) -> Option<bool> {
        let PreviewSource::Session(id) = source else { return None };
        if !self.tunnels() {
            return None;
        }
        let s = self.state.borrow();
        if s.resyncing || s.mirror.epoch.is_none() {
            return None;
        }
        Some(s.mirror.sessions.get(id).is_none_or(|agent| agent.status == atomics_core::session::AgentStatus::Exited))
    }

    /// Set only by a native platform that implements local TCP listeners.
    pub fn enable_native_previews(&self) {
        self.native_previews.set(true);
    }

    pub fn enable_native_credentials(&self, copy_unavailable: Option<String>) {
        *self.native_credentials.borrow_mut() = Some(NativeCredentials {
            status: serde_json::json!({}),
            busy: false,
            copy_unavailable,
            commands: Vec::new(),
        });
        self.state.borrow_mut().revision += 1;
    }

    pub fn set_native_credentials(&self, status: serde_json::Value, busy: bool) {
        if let Some(local) = self.native_credentials.borrow_mut().as_mut()
            && (local.status != status || local.busy != busy)
        {
            local.status = status;
            local.busy = busy;
            self.state.borrow_mut().revision += 1;
        }
    }

    pub fn take_native_credentials(&self) -> Vec<Command> {
        self.native_credentials
            .borrow_mut()
            .as_mut()
            .map(|local| std::mem::take(&mut local.commands))
            .unwrap_or_default()
    }
    pub fn tunnels(&self) -> bool {
        self.native_previews.get() && self.state.borrow().welcome.as_ref().is_some_and(Welcome::allows_tunnels)
    }
    pub fn take_preview_actions(&self) -> Vec<Command> {
        std::mem::take(&mut self.state.borrow_mut().preview_actions)
    }
    pub fn take_tunnel_messages(&self) -> Vec<Message> {
        std::mem::take(&mut self.state.borrow_mut().tunnel_messages)
    }
    pub fn send_tunnel(&self, message: Message) {
        if self.tunnels() {
            self.state.borrow_mut().outgoing.push(Envelope::new(message));
        }
    }
    pub fn set_preview_forwards(&self, forwards: Vec<PreviewForward>) {
        self.state.borrow_mut().preview_forwards = forwards;
    }
    pub fn preview_error(&self, error: String) {
        self.say(&error);
    }

    fn next_op(&self) -> String {
        let n = self.ops.get() + 1;
        self.ops.set(n);
        format!("{}-{n}", self.prefix)
    }

    /// The clock, in milliseconds on any clock that only goes forward: how old an operation is.
    pub fn set_now(&self, now_ms: u64) {
        self.state.borrow_mut().now_ms = now_ms;
    }

    /// The first frame on a new channel: `hello`, resuming from what the board holds.
    pub fn hello(&self, client_id: &str) -> Envelope {
        let s = self.state.borrow();
        // A reconnect restoring a forward needs a current board, including removals while offline.
        let (prior_epoch, prior_cursor) = if s.restore_previews { (None, None) } else { s.mirror.resume_point() };
        Envelope::new(Message::Hello {
            client_id: client_id.to_string(),
            versions: vec![VERSION],
            capabilities: CAPABILITIES
                .iter()
                .copied()
                .chain(self.native_previews.get().then_some(wire::TUNNEL))
                .map(str::to_string)
                .collect(),
            prior_epoch,
            prior_cursor: prior_cursor.map(Seq),
        })
    }

    /// The channel ended. The board stays as it was, to be resumed; frames not sent yet are dropped, and
    /// operations in flight are sent again after the next `welcome` if they are young enough.
    pub fn disconnected(&self) {
        let mut s = self.state.borrow_mut();
        s.welcome = None;
        s.attachment_request = None;
        s.attachment_replies.clear();
        s.attachment_replies.push_back(atomics_core::attachments::Reply {
            retrying: false,
            queued: false,
            limits: None,
            id: String::new(),
            error: Some("Connection lost; drop the files again".into()),
            complete: true,
            files: vec![],
        });
        s.preview_actions.clear();
        s.tunnel_messages.clear();
        for forward in &mut s.preview_forwards {
            if forward.status == PreviewStatus::Open {
                forward.status = PreviewStatus::Waiting;
            }
        }
        s.machine = None;
        s.machine_subscribed = false;
        s.resyncing = false;
        s.outgoing.clear();
        s.requests.clear();
        s.folders.clear();
        s.shown_folders.clear();
        s.screens.disconnected();
        s.past_plan = None;
        s.trace_request = None;
        s.trace_revision = None;
        s.trace_wanted = None;
        s.trace_loading = Default::default();
        for fetched in s.diffs.values_mut() {
            fetched.files.retain(|_, body| matches!(body, Body::Got { more: false, .. } | Body::Failed));
        }
    }

    /// What the host's `welcome` said, while connected.
    pub fn welcome(&self) -> Option<Welcome> {
        self.state.borrow().welcome.clone()
    }

    /// Whether the host lets this client do `grant`.
    pub fn may(&self, grant: Grant) -> bool {
        self.state.borrow().welcome.as_ref().is_some_and(|w| w.may.contains(&grant))
    }

    fn may_send(&self, mutation: &ops::Command) -> bool {
        self.may(mutation.grant())
            || (matches!(mutation, ops::Command::HostCommand(c) if c.action.is_ticket_lookup())
                && self.has_capability(wire::TICKET_LOOKUP)
                && self.may(Grant::Session))
            || (matches!(mutation, ops::Command::HostCommand(c) if matches!(c.action, ops::HostAction::SetChiefModel { .. }))
                && self.has_capability(wire::CHIEF_MODEL_SWITCH)
                && self.may(Grant::Session))
            || (matches!(mutation, ops::Command::HostCommand(c) if c.action.is_theme_pick())
                && self.has_capability(wire::THEME_PICK)
                && self.may(Grant::Session))
    }

    /// Whether this client may give the host's terminals their own size: the host has no desktop of its own
    /// (`fit`), and this client may type.
    pub fn fits(&self) -> bool {
        self.may(Grant::Type)
            && self.state.borrow().welcome.as_ref().is_some_and(|w| w.capabilities.iter().any(|c| c == wire::FIT))
    }

    /// A read of the board as the mirror holds it.
    pub fn with_mirror<R>(&self, read: impl FnOnce(&Mirror) -> R) -> R {
        read(&self.state.borrow().mirror)
    }

    /// The frames to send, in order.
    pub fn take_outgoing(&self) -> Vec<Envelope> {
        std::mem::take(&mut self.state.borrow_mut().outgoing)
    }

    /// The approvals decided here that the host refused or could not confirm, by session and request.
    pub fn take_refused(&self) -> Vec<(String, String)> {
        std::mem::take(&mut self.state.borrow_mut().refused)
    }

    /// The text of a steer that reached none of its targets, for the steer bar to hold again.
    pub fn take_unsent(&self) -> Option<String> {
        self.state.borrow_mut().unsent.take()
    }

    /// The comments that did not go through, by worktree, for their boxes to hold again.
    pub fn take_unsent_comments(&self) -> Vec<(PathBuf, ReviewComment)> {
        std::mem::take(&mut self.state.borrow_mut().unsent_comments)
    }

    /// Whether the host started a session this page asked for since the last time this was asked.
    pub fn take_started(&self) -> bool {
        std::mem::take(&mut self.state.borrow_mut().started)
    }

    pub fn notice(&self) -> Option<String> {
        self.state.borrow().notice.clone()
    }

    pub fn dismiss_notice(&self) {
        self.state.borrow_mut().notice = None;
    }

    /// Say something on the notice line.
    pub fn say(&self, notice: impl Into<String>) {
        self.state.borrow_mut().notice = Some(notice.into());
    }

    /// What is on screen, which the UI reads back through [`Backend::view_hints`].
    pub fn set_view(&self, hints: ViewHints) {
        self.state.borrow_mut().view = hints;
    }

    /// The chief's window in this page, which the UI reads back through [`Backend::chief`], and whether the
    /// page draws the wide layout, the only one with a window to show, dock or resize.
    pub fn set_chief_window(&self, chief: ChiefWindow, wide: bool) {
        let mut s = self.state.borrow_mut();
        (s.chief, s.wide) = (chief, wide);
    }

    /// Fetch the hunks of `worktree`'s files, the diff on screen, and of no other worktree.
    pub fn set_wanted(&self, worktree: Option<&Path>) {
        let mut s = self.state.borrow_mut();
        let wanted: BTreeSet<String> = worktree.map(|w| w.to_string_lossy().into_owned()).into_iter().collect();
        if s.wanted != wanted {
            s.wanted = wanted;
            s.fetch();
        }
    }

    /// Fetch the hunks of `worktree`'s changed files: its diff is on screen.
    pub fn want_diff(&self, worktree: &Path) {
        let mut s = self.state.borrow_mut();
        s.wanted.insert(worktree.to_string_lossy().into_owned());
        s.fetch();
    }

    /// Stop fetching `worktree`'s files.
    pub fn unwant_diff(&self, worktree: &Path) {
        self.state.borrow_mut().wanted.remove(worktree.to_string_lossy().as_ref());
    }

    /// Fetch `worktree`'s files again.
    pub fn refetch(&self, worktree: &Path) {
        let mut s = self.state.borrow_mut();
        let key = worktree.to_string_lossy().into_owned();
        if let Some(fetched) = s.diffs.get_mut(&key) {
            fetched.read_again(fetched.revision);
        }
        s.requests.retain(|_, (w, _, _)| *w != key);
        s.wanted.insert(key);
        s.fetch();
    }

    /// One frame from the host.
    pub fn receive(&self, envelope: Envelope) {
        let mut s = self.state.borrow_mut();
        let s = &mut *s;
        if s.screens.receive(&envelope, &mut s.outgoing) {
            return;
        }
        // A session that changed may have a terminal now that it had not when its screen was asked for.
        match &envelope.message {
            message @ (Message::TunnelOpened { .. }
            | Message::TunnelRefused { .. }
            | Message::TunnelData { .. }
            | Message::TunnelAck { .. }
            | Message::TunnelClose { .. }) => {
                if self.native_previews.get() && s.welcome.as_ref().is_some_and(Welcome::allows_tunnels) {
                    if s.tunnel_messages.len() < wire::MAX_QUEUED_FRAMES {
                        s.tunnel_messages.push(message.clone());
                    } else {
                        s.welcome = None;
                        s.notice = Some("Preview peer exceeded the receive queue".into());
                    }
                }
                return;
            }
            Message::SessionUpsert { session, .. } => s.screens.session_changed(Some(&session.id)),
            Message::StateSnapshot { .. } => s.screens.session_changed(None),
            Message::HostUpsert { host, .. } => {
                for editor in &host.editors {
                    s.screens.session_changed(Some(&editor.terminal));
                }
            }
            _ => {}
        }
        // Only these can change a diff or what was asked of one: other frames leave nothing new to fetch.
        let diffs = matches!(
            envelope.message,
            Message::Welcome { .. }
                | Message::StateSnapshot { .. }
                | Message::DiffSummary { .. }
                | Message::DiffFile { .. }
                | Message::Error { .. }
        );
        s.receive(envelope);
        if diffs {
            s.fetch();
        }
    }

    /// The plan a ticket key names, by its place in the plan list: an open plan that follows the ticket,
    /// else an open plan with a task for it, else a closed plan that does either. Keys compare without
    /// regard to ASCII case. `None` when no plan names it.
    pub fn plan_for_ticket(&self, key: &str) -> Option<usize> {
        let s = self.state.borrow();
        let names = |ticket: &Option<String>| ticket.as_deref().is_some_and(|t| t.eq_ignore_ascii_case(key));
        let own = |p: &PlanInfo| names(&p.ticket);
        let task = |p: &PlanInfo| p.tasks.iter().any(|t| names(&t.ticket));
        let open = |p: &PlanInfo| p.status == PlanStatus::Open;
        let rules: [&dyn Fn(&PlanInfo) -> bool; 3] =
            [&|p| open(p) && own(p), &|p| open(p) && task(p), &|p| own(p) || task(p)];
        rules.iter().find_map(|rule| s.mirror.plans.values().position(rule))
    }

    /// The folders this page can name for a new session, sorted: the open plans' projects and where the host's
    /// sessions run. The host's own list of projects and worktrees stays on the host.
    pub fn folders(&self) -> Vec<PathBuf> {
        let s = self.state.borrow();
        let projects =
            s.mirror.plans.values().filter(|p| p.status == PlanStatus::Open).filter_map(|p| p.project.as_ref());
        let known: BTreeSet<PathBuf> = projects
            .map(PathBuf::from)
            .chain(s.mirror.sessions.values().map(root))
            .chain(s.mirror.host.projects.iter().flat_map(|p| {
                std::iter::once(PathBuf::from(&p.root)).chain(p.worktrees.iter().map(|w| PathBuf::from(&w.path)))
            }))
            .collect();
        known.into_iter().collect()
    }

    /// Connected and greeted: frames sent now are read.
    pub fn live(&self) -> bool {
        self.state.borrow().welcome.is_some()
    }

    /// The UI shows `session`'s terminal this frame ([`Screens::show`]).
    pub fn show_screen(&self, session: &str, focused: bool) {
        let mut s = self.state.borrow_mut();
        let s = &mut *s;
        let live = s.welcome.is_some();
        s.screens.show(session, focused, live, &mut s.outgoing);
    }

    /// After each frame: stop following the screens it did not show.
    pub fn end_frame(&self) {
        let mut s = self.state.borrow_mut();
        let s = &mut *s;
        s.screens.end_frame(&mut s.outgoing);
        let shown = std::mem::take(&mut s.shown_folders);
        let gone: Vec<_> = s.folders.keys().filter(|key| !shown.contains(*key)).cloned().collect();
        for (worktree, path) in gone {
            s.folders.remove(&(worktree.clone(), path.clone()));
            s.outgoing
                .push(Envelope::new(Message::Unsubscribe { topics: vec![wire::Topic::Folder { worktree, path }] }));
        }
    }

    /// A read of `session`'s screen as received, with whether it is from before a disconnect.
    pub fn with_screen<R>(&self, session: &str, read: impl FnOnce(Option<(&Screen, bool)>) -> R) -> R {
        read(self.state.borrow().screens.view(session))
    }

    /// Fill `view` with `rows` lines of `session` from line ID `top` on, asking for the history it reaches and up to
    /// `ahead` lines on either side of it ([`Screens::fill`]).
    pub fn fill_screen(&self, session: &str, top: u64, rows: u16, ahead: u64, view: &mut Screen) -> bool {
        let mut s = self.state.borrow_mut();
        let s = &mut *s;
        s.screens.fill(session, top, rows, ahead, view, &mut s.outgoing).is_some()
    }

    pub fn lease(&self, session: &str) -> Lease {
        self.state.borrow().screens.lease(session)
    }

    /// Ask for `session`'s lease; `takeover` only for the user's explicit act. Not for a view-only device.
    pub fn acquire(&self, session: &str, takeover: bool) {
        if !self.may(Grant::Type) {
            return;
        }
        let mut s = self.state.borrow_mut();
        let s = &mut *s;
        s.screens.acquire(session, takeover, &mut s.outgoing);
    }

    /// The input left `session`'s terminal: let go of its lease ([`Screens::release`]).
    pub fn release(&self, session: &str) {
        let mut s = self.state.borrow_mut();
        let s = &mut *s;
        s.screens.release(session, &mut s.outgoing);
    }

    /// Type `data` into `session`, already encoded for its modes, while this client holds the lease or is
    /// asking for it ([`Screens::type_text`]). Nothing is sent without the `type` grant or a channel, and
    /// nothing refused is kept for later: typing never asks for the lease.
    pub fn type_text(&self, session: &str, data: &str) -> Result<(), Refused> {
        if !self.may(Grant::Type) {
            return Err(Refused::NoLease);
        }
        let mut s = self.state.borrow_mut();
        let s = &mut *s;
        s.screens.type_text(session, data, &mut s.outgoing)
    }

    /// A read of the terminals' own state, for tests.
    #[cfg(test)]
    pub(crate) fn with_screens<R>(&self, read: impl FnOnce(&Screens) -> R) -> R {
        read(&self.state.borrow().screens)
    }

    pub fn renew(&self, session: &str) {
        let mut s = self.state.borrow_mut();
        let s = &mut *s;
        s.screens.renew(session, &mut s.outgoing);
    }

    /// Fit `session` to this screen with a size, or give it back the computer's size with `None`.
    pub fn resize(&self, session: &str, size: Option<GridSize>) {
        let mut s = self.state.borrow_mut();
        let s = &mut *s;
        s.screens.resize(session, size, &mut s.outgoing);
    }

    /// Give `session`'s terminal the pane's `size` as its own, where this client [`fits`](Self::fits) them.
    pub fn fit(&self, session: &str, size: GridSize) {
        if !self.fits() {
            return;
        }
        let mut s = self.state.borrow_mut();
        let s = &mut *s;
        s.screens.fit(session, size, &mut s.outgoing);
    }
}

impl State {
    fn keep_ticket_reply(&mut self, reply: atomics_core::ticket_ui::TicketReply) {
        self.local_ticket_replies.push(reply);
        if self.local_ticket_replies.len() > 32 {
            self.local_ticket_replies.remove(0);
        }
        self.revision += 1;
    }

    /// An operation ended: what it changed on screen goes, undone unless it is `done`.
    fn land(&mut self, op: &str, done: bool) {
        match self.flights.remove(op) {
            Some(Flight::Decision(session, approval)) if !done => self.refused.push((session, approval)),
            Some(Flight::Steer(steer, title)) => self.steer_answered(steer, &title, done),
            Some(Flight::Comment(root, comment)) if !done => self.unsent_comments.push((root, comment)),
            Some(Flight::Start) if done => self.started = true,
            Some(Flight::Ticket(request)) if !done => {
                let mut reply = atomics_core::ticket_ui::TicketReply::new(request);
                reply.error = Some(
                    self.notice
                        .clone()
                        .unwrap_or_else(|| "The ticket request could not be confirmed. Try again.".into()),
                );
                self.keep_ticket_reply(reply);
            }
            _ => {}
        }
    }

    /// One target of a steer answered, with the reason on the notice line if it was missed. Once all have: reached
    /// by none, the text goes back to the bar. Reached by some, the bar stays empty, since Enter would reach those
    /// again, and the note names the others.
    fn steer_answered(&mut self, steer: u64, title: &str, done: bool) {
        let Some(steering) = self.steers.get_mut(&steer) else { return };
        steering.waiting -= 1;
        if done {
            steering.reached_any = true;
        } else {
            steering.why = self.notice.clone();
            if !steering.missed.iter().any(|missed| missed == title) {
                steering.missed.push(title.to_string());
            }
        }
        if steering.waiting > 0 {
            return;
        }
        let Some(steering) = self.steers.remove(&steer) else { return };
        if !steering.reached_any {
            self.unsent = Some(steering.text);
        } else if !steering.missed.is_empty() {
            let why = steering.why.unwrap_or_default();
            self.notice = Some(format!("Missed by {}. {why}", steering.missed.join(", ")));
        }
    }

    fn resync(&mut self) {
        if !self.resyncing {
            self.resyncing = true;
            self.outgoing.push(Envelope::new(Message::Resync { reason: Some("gap".into()), screens: Vec::new() }));
        }
    }

    fn receive(&mut self, envelope: Envelope) {
        match &envelope.message {
            Message::FolderPage(page) => {
                let key = (page.worktree.clone(), page.path.clone());
                let Some(folder) = self.folders.get_mut(&key) else { return };
                let applies = if page.offset == 0 {
                    folder.page.as_ref().is_none_or(|old| old.revision <= page.revision)
                } else {
                    folder
                        .page
                        .as_ref()
                        .is_some_and(|old| old.revision == page.revision && old.next_offset == Some(page.offset))
                };
                if !applies {
                    return;
                }
                folder.page = Some(page.clone());
                folder.loading = false;
                folder.error = None;
            }
            Message::FileContent { worktree, path, content, truncated } => {
                if let Some(preview) = self.files.get_mut(worktree)
                    && preview.path == *path
                    && envelope.request_id.as_deref() == Some(preview.request.as_str())
                {
                    let mut partial = *truncated || content.lines().count() > atomics_core::diff::MAX_PREVIEW_LINES;
                    let lines: Vec<String> = content
                        .lines()
                        .take(atomics_core::diff::MAX_PREVIEW_LINES)
                        .map(|line| {
                            let end = line.floor_char_boundary(atomics_core::diff::MAX_LINE_BYTES);
                            partial |= end < line.len();
                            line[..end].to_string()
                        })
                        .collect();
                    let longest_line = lines.iter().map(|line| line.chars().count()).max().unwrap_or_default();
                    preview.file = Some(Arc::new(atomics_core::diff_data::FileView {
                        lines,
                        longest_line,
                        highlights: Vec::new(),
                        note: partial
                            .then(|| "Partial file preview. Open this file in the editor to read more.".into()),
                    }));
                    preview.error = None;
                }
            }
            Message::Machine { snapshot } => {
                if self.machine_subscribed
                    && self.welcome.as_ref().is_some_and(|w| w.capabilities.iter().any(|c| c == wire::MACHINE))
                {
                    self.machine = Some(snapshot.clone());
                }
            }
            Message::AttachmentReply(reply) => {
                if self.attachment_request.is_some() && envelope.request_id == self.attachment_request {
                    self.attachment_request = None;
                    if self.attachment_replies.len() < 4 {
                        self.attachment_replies.push_back(reply.clone());
                    }
                }
            }
            Message::Welcome { capabilities, limits, role, may, .. } => {
                self.welcome = Some(Welcome { role: *role, may: may.clone(), capabilities: capabilities.clone() });
                self.machine = None;
                self.machine_subscribed = (self.machine_open || self.preview_needs_machine)
                    && may.contains(&Grant::Host)
                    && capabilities.iter().any(|c| c == wire::MACHINE);
                if self.machine_subscribed {
                    self.outgoing.push(Envelope::new(Message::Subscribe { topics: vec![wire::Topic::Machine] }));
                }
                self.trace_revision = None;
                self.trace_wanted = None;
                self.trace_request = None;
                self.trace_loading = Default::default();
                if capabilities.iter().any(|c| c == wire::TRACE) {
                    self.outgoing.push(Envelope::new(Message::Subscribe { topics: vec![wire::Topic::Trace] }));
                } else {
                    self.trace = Default::default();
                }
                if limits.op_ttl_secs > 0 {
                    self.ttl_secs = limits.op_ttl_secs;
                }
                self.resyncing = false;
                self.revision += 1;
                if self.mirror.apply(&envelope).is_err() {
                    // A replay that does not follow the board held: start again from a snapshot.
                    self.resync();
                }
                // The connection is back, so what said it was not goes.
                if self.notice.as_deref() == Some(NOT_CONNECTED) {
                    self.notice = None;
                }
                let (again, expired) = self.pending.resend(self.now_ms, self.ttl_secs);
                self.outgoing.extend(again.into_iter().map(Envelope::new));
                if !expired.is_empty() {
                    self.notice = Some(
                        "Some earlier actions may not have reached the host. Check the board before trying again."
                            .into(),
                    );
                }
                for command in &expired {
                    self.land(command.op(), false);
                }
                if capabilities.iter().any(|c| c == wire::EXPLORER) {
                    for (worktree, preview) in &mut self.files {
                        self.next_request += 1;
                        preview.request = format!("file-{}", self.next_request);
                        self.outgoing.push(
                            Envelope::new(Message::FileGet { worktree: worktree.clone(), path: preview.path.clone() })
                                .reply_to(Some(preview.request.clone())),
                        );
                    }
                }
            }
            Message::TraceChanged { revision } => {
                if self.welcome.as_ref().is_some_and(|w| w.capabilities.iter().any(|c| c == wire::TRACE))
                    && self.trace_wanted.is_none_or(|wanted| revision.0 > wanted)
                {
                    self.trace_wanted = Some(revision.0);
                    if self.trace_request.is_none() {
                        self.start_trace(revision.0);
                    }
                }
            }
            Message::TracePage(page) => {
                if let Some(past) = &mut self.past_plan
                    && Some(past.request.as_str()) == envelope.request_id.as_deref()
                {
                    if page.checked_bytes().is_ok()
                        && page.offset == 0
                        && page.data.entries.iter().all(|e| e.turn.is_some() && e.plan_id.as_ref() == Some(&past.plan))
                    {
                        past.turns = Some(Arc::new(page.data.entries.clone()));
                    }
                } else {
                    self.trace_page(page, envelope.request_id.as_deref());
                }
            }
            Message::DiffFile { body, truncated, next_offset } => {
                // A refresh forgets what it asked before: such a page would land among the new read's.
                if envelope.request_id.as_deref().and_then(|id| self.requests.remove(id)).is_some() {
                    self.diff_page(body, *truncated, *next_offset);
                }
            }
            Message::CommandResult(result) => {
                let Some(outcome) = self.pending.apply(result) else { return };
                match &outcome {
                    Outcome::Refused { code: ErrorCode::AlreadyResolved, message } => {
                        self.notice = Some(format!("That request was already answered: {message}"));
                    }
                    Outcome::Refused { code: ErrorCode::Unauthorised, .. } => {
                        self.notice = Some("The host does not let this device do that.".into());
                    }
                    Outcome::Refused { message, .. } => self.notice = Some(format!("The host refused: {message}")),
                    Outcome::Uncertain { message } => {
                        self.notice = Some(format!(
                            "The host could not confirm it ({message}). Check the board before trying again."
                        ));
                    }
                    Outcome::Done { .. } | Outcome::Accepted | Outcome::Unknown => {}
                }
                if let Some(Flight::Ticket(request)) = self.flights.get(&result.op)
                    && let Outcome::Done { result } = &outcome
                    && let Some(value) = result.get("ticket_reply")
                    && let Ok(reply) = serde_json::from_value::<atomics_core::ticket_ui::TicketReply>(value.clone())
                    && reply.request == *request
                {
                    self.keep_ticket_reply(reply);
                }
                self.land(&result.op, matches!(outcome, Outcome::Done { .. }));
                // It never takes the place of what went wrong with another.
                if let Outcome::Done { result } = &outcome {
                    self.notice = self.notice.take().or_else(|| delivery_note(result));
                }
            }
            Message::Ping { nonce } => {
                let pong = Envelope::new(Message::Pong { nonce: nonce.clone() }).reply_to(envelope.request_id.clone());
                self.outgoing.push(pong);
            }
            Message::Error { code, message } => {
                if self.attachment_request.is_some() && envelope.request_id == self.attachment_request {
                    self.attachment_request = None;
                    self.attachment_replies.push_back(atomics_core::attachments::Reply {
                        retrying: false,
                        queued: false,
                        limits: None,
                        id: String::new(),
                        error: Some(message.clone()),
                        complete: true,
                        files: vec![],
                    });
                    return;
                }
                if let Some(past) = &mut self.past_plan
                    && Some(&past.request) == envelope.request_id.as_ref()
                {
                    past.turns = Some(Arc::default());
                    return;
                }
                if let Some(id) = envelope.request_id.as_deref() {
                    if let Some((key, folder)) =
                        self.folders.iter_mut().find(|(_, folder)| folder.request.as_deref() == Some(id))
                    {
                        folder.loading = false;
                        if *code == ErrorCode::StaleRevision {
                            folder.loading = true;
                            self.outgoing.push(
                                Envelope::new(Message::Subscribe {
                                    topics: vec![wire::Topic::Folder { worktree: key.0.clone(), path: key.1.clone() }],
                                })
                                .reply_to(Some(id.into())),
                            );
                        } else {
                            folder.error = Some(message.clone());
                        }
                        return;
                    }
                    if let Some(preview) = self.files.values_mut().find(|preview| preview.request == id) {
                        preview.error = Some(message.clone());
                        return;
                    }
                }
                if envelope.request_id.as_ref().is_some_and(|id| id.starts_with("trace-")) {
                    if self.trace_request.as_ref().is_some_and(|(id, _)| Some(id) == envelope.request_id.as_ref()) {
                        self.trace_request = None;
                        self.trace_loading = Default::default();
                        if *code != ErrorCode::StaleRevision {
                            self.notice = Some(format!("Could not read trace: {message}"));
                        } else if self.trace_wanted != self.trace_revision
                            && let Some(wanted) = self.trace_wanted
                        {
                            self.start_trace(wanted);
                        }
                    }
                    return;
                }
                let request = envelope.request_id.as_deref().and_then(|id| self.requests.remove(id));
                match request {
                    Some((worktree, path, revision)) => {
                        let Some(fetched) = self.diffs.get_mut(&worktree) else { return };
                        // An answer to an earlier read says nothing about this one.
                        if revision != fetched.revision {
                            return;
                        }
                        if *code == ErrorCode::StaleRevision {
                            // The diff moved on; its new summary brings a revision to ask at.
                            fetched.files.remove(&path);
                        } else {
                            fetched.files.insert(path, Body::Failed);
                        }
                        fetched.prepared = None;
                    }
                    None => self.notice = Some(format!("The host refused a request: {message}")),
                }
            }
            _ => {
                let snapshot = matches!(envelope.message, Message::StateSnapshot { .. });
                self.revision += 1;
                match self.mirror.apply_owned(envelope) {
                    Ok(atomics_core::mirror::Applied::Changed) if snapshot => self.resyncing = false,
                    Ok(_) => {}
                    Err(_) => self.resync(),
                }
            }
        }
    }

    fn start_trace(&mut self, revision: u64) {
        self.trace_revision = Some(revision);
        self.trace_loading = Default::default();
        self.ask_trace(0);
    }

    fn ask_trace(&mut self, offset: u32) {
        let Some(revision) = self.trace_revision else { return };
        self.next_request += 1;
        let id = format!("trace-{}", self.next_request);
        self.trace_request = Some((id.clone(), offset));
        self.outgoing.push(
            Envelope::new(Message::TraceGet {
                revision: Seq(revision),
                offset,
                limit: atomics_core::trace_feed::MAX_PAGE_ENTRIES as u32,
            })
            .reply_to(Some(id)),
        );
    }

    fn trace_page(&mut self, page: &atomics_core::trace_feed::TracePage, id: Option<&str>) {
        let Some((request, offset)) = &self.trace_request else { return };
        if Some(request.as_str()) != id || page.revision.0 != self.trace_revision.unwrap_or(0) || page.offset != *offset
        {
            return;
        }
        self.trace_request = None;
        // Transport decoders validate too; this backend also supports direct in-process callers.
        let Ok(bytes) = page.checked_bytes() else { return };
        let loading = &mut self.trace_loading;
        if page.offset as usize != loading.data.entries.len()
            || (page.offset > 0 && page.data.session != loading.data.session)
        {
            return;
        }
        if page.offset == 0 {
            loading.data.session = page.data.session.clone();
            loading.data.states = page.data.states.clone();
        }
        loading.data.entries.extend(page.data.entries.iter().cloned());
        loading.bytes += bytes;
        // The page's own bounds are checked; together, the pages keep the trace's.
        if loading.data.entries.len() > atomics_core::trace::MAX_ENTRIES
            || loading.bytes > atomics_core::trace::MAX_LOG_BYTES
        {
            self.trace_loading = Default::default();
            return;
        }
        if let Some(next) = page.next_offset {
            self.ask_trace(next);
        } else {
            self.trace = std::sync::Arc::new(std::mem::take(&mut self.trace_loading).data);
            if let Some(wanted) = self.trace_wanted.filter(|wanted| *wanted != page.revision.0) {
                self.start_trace(wanted);
            }
        }
    }

    /// One page of a file's hunks.
    fn diff_page(&mut self, body: &DiffFileBody, truncated: bool, next_offset: Option<u32>) {
        let Some(fetched) = self.diffs.get_mut(&body.worktree) else { return };
        if body.revision != fetched.revision {
            return;
        }
        let path = file_path(&body.file);
        let Some(entry) = fetched.files.get_mut(&path) else { return };
        let pages = match entry {
            Body::Asked => {
                *entry = Body::Got { file: body.file.clone(), pages: 1, more: false };
                1
            }
            Body::Got { file, pages, more } if *more => {
                *more = false;
                *pages += 1;
                // A hunk cut at a page boundary goes on under the same header.
                let mut hunks = body.file.hunks.iter().cloned();
                if let (Some(last), Some(first)) = (file.hunks.last_mut(), body.file.hunks.first())
                    && last.header == first.header
                {
                    last.lines.extend(first.lines.iter().cloned());
                    hunks.next();
                }
                file.hunks.extend(hunks);
                *pages
            }
            _ => return,
        };
        fetched.lines += body.file.hunks.iter().map(|h| h.lines.len()).sum::<usize>();
        fetched.bytes += body.file.hunks.iter().flat_map(|h| &h.lines).map(|l| l.text.len().max(1)).sum::<usize>();
        let next = next_offset.filter(|_| {
            truncated
                && pages < MAX_PAGES
                && fetched.bytes < atomics_core::diff::MAX_PREVIEW_BYTES
                && fetched.lines < atomics_core::diff::MAX_PREVIEW_LINES
        });
        fetched.partial |= truncated && next.is_none();
        let Some(Body::Got { file, more, .. }) = fetched.files.get_mut(&path) else { return };
        *more = next.is_some();
        // A file already on screen changes once, when all of it is in, and not at all if it is the same.
        let shown = fetched.kept.get(&path);
        let redraw = if *more { shown.is_none() } else { shown != Some(&*file) };
        if redraw {
            fetched.prepared = None;
        }
        if !*more {
            fetched.kept.remove(&path);
        }
        if let Some(offset) = next {
            self.ask(body.worktree.clone(), path, body.revision, Some(offset));
        }
    }

    /// Asks for a page of a file's hunks at `revision`.
    fn ask(&mut self, worktree: String, path: String, revision: u64, offset: Option<u32>) {
        self.next_request += 1;
        let id = format!("diff-{}", self.next_request);
        let message =
            Message::DiffGet { worktree: worktree.clone(), path: path.clone(), revision: Some(Seq(revision)), offset };
        self.requests.insert(id.clone(), (worktree, path, revision));
        self.outgoing.push(Envelope::new(message).reply_to(Some(id)));
    }

    /// Ask for the hunks of the wanted worktrees' files, a few at a time per worktree.
    fn fetch(&mut self) {
        if self.welcome.is_none() {
            return;
        }
        let mut asks = Vec::new();
        for worktree in &self.wanted {
            let Some(summary) = self.mirror.diffs.get(worktree) else { continue };
            let fetched = self.diffs.entry(worktree.clone()).or_insert_with(|| Fetched::new(summary.revision));
            fetched.follow(summary);
            let mut in_flight =
                fetched.files.values().filter(|b| matches!(b, Body::Asked | Body::Got { more: true, .. })).count();
            // What shows nothing yet goes before what only refreshes.
            let (refreshing, empty): (Vec<_>, Vec<_>) =
                summary.files.iter().partition(|file| fetched.kept.contains_key(&summary_path(file)));
            for file in empty.into_iter().chain(refreshing) {
                if fetched.bytes >= atomics_core::diff::MAX_PREVIEW_BYTES
                    || fetched.lines >= atomics_core::diff::MAX_PREVIEW_LINES
                {
                    fetched.partial = true;
                    break;
                }
                if in_flight >= MAX_IN_FLIGHT {
                    break;
                }
                let path = summary_path(file);
                if file.binary || path.is_empty() || fetched.files.contains_key(&path) {
                    continue;
                }
                fetched.files.insert(path.clone(), Body::Asked);
                in_flight += 1;
                asks.push((worktree.clone(), path, summary.revision));
            }
        }
        for (worktree, path, revision) in asks {
            self.ask(worktree, path, revision, None);
        }
    }

    fn snapshot(&mut self, worktree: &str) -> Option<DiffSnapshot> {
        let summary = self.mirror.diffs.get(worktree)?;
        let fetched = self.diffs.entry(worktree.to_string()).or_insert_with(|| Fetched::new(summary.revision));
        fetched.follow(summary);
        let prepared = match &fetched.prepared {
            Some(prepared) => prepared.clone(),
            None => {
                let files: Vec<FileDiff> = summary
                    .files
                    .iter()
                    .map(|f| match fetched.shown(&summary_path(f)) {
                        Some(file) => file.clone(),
                        None => FileDiff {
                            old_path: f.old_path.clone(),
                            new_path: f.new_path.clone(),
                            status: f.status,
                            binary: f.binary,
                            hunks: Vec::new(),
                            omitted: f.omitted,
                        },
                    })
                    .collect();
                let mut diff = WorktreeDiff {
                    base_ref: summary.base_ref.clone(),
                    base: summary.base.clone(),
                    files,
                    partial: summary.partial || fetched.partial,
                };
                diff.bound_preview();
                let files = &diff.files;
                let longest_line = files
                    .iter()
                    .flat_map(|f| f.hunks.iter().flat_map(|h| h.lines.iter()))
                    .map(|l| l.text.chars().count() + l.text.matches('\t').count() * 3)
                    .chain(files.iter().map(|f| f.path().len() + 20))
                    .max()
                    .unwrap_or(0);
                let prepared = Arc::new(Prepared {
                    highlights: files.iter().map(|_| Arc::new(Vec::new())).collect(),
                    longest_line,
                    additions: summary.additions(),
                    deletions: summary.deletions(),
                    all_files: Arc::default(),
                    diff,
                });
                fetched.prepared = Some(prepared.clone());
                prepared
            }
        };
        let loading = !fetched.partial
            && self.wanted.contains(worktree)
            && summary.files.iter().any(|f| {
                !f.binary
                    && !matches!(
                        fetched.files.get(&summary_path(f)),
                        Some(Body::Got { more: false, .. } | Body::Failed)
                    )
            });
        let failed = fetched.files.values().filter(|b| matches!(b, Body::Failed)).count();
        Some(DiffSnapshot {
            revision: summary.revision,
            prepared: Some(prepared),
            error: (failed > 0).then(|| format!("{failed} file(s) could not be read from the host")),
            loading,
            comments: summary.comments.clone(),
            viewing: self.files.get(worktree).map(|p| p.path.clone()),
            file: self.files.get(worktree).and_then(|p| p.file.clone()),
            file_error: self.files.get(worktree).and_then(|p| p.error.clone()),
        })
    }
}

fn plan_state(plan: &PlanInfo, mirror: &Mirror) -> PlanState {
    match plan.status {
        PlanStatus::Completed => return PlanState::Completed,
        PlanStatus::Archived => return PlanState::Archived,
        PlanStatus::Open => {}
    }
    let linked = || {
        mirror.sessions.values().filter(move |s| !s.chief && s.task.as_ref().is_some_and(|link| link.plan == plan.id))
    };
    let stuck = plan.tasks.iter().any(|task| {
        task.status == TaskStatus::Blocked
            || task.status != TaskStatus::Done && task.report.as_ref().is_some_and(|r| r.status == "question")
    });
    if stuck || linked().any(|s| s.status == AgentStatus::NeedsInput || s.pending_approvals > 0) {
        return PlanState::NeedsYou;
    }
    match linked().filter(|s| s.status == AgentStatus::Working).count() {
        0 => PlanState::Idle,
        working => PlanState::Running(working),
    }
}

fn plan_row(plan: &PlanInfo, mirror: &Mirror) -> PlanRow {
    let count = |status| plan.tasks.iter().filter(|t| t.status == status).count();
    PlanRow {
        thread: plan.thread.clone(),
        created_at: plan.created_at,
        first_message: plan.first_message.clone(),

        id: plan.id.clone(),
        goal: plan.goal.clone(),
        tab_name: plan.goal.clone(),
        status: plan.status,
        state: plan_state(plan, mirror),
        approved: plan.approved,
        changed: false,
        done: count(TaskStatus::Done),
        total: plan.tasks.len(),
        attention: count(TaskStatus::Review) + count(TaskStatus::Blocked),
        last_active: plan
            .tasks
            .iter()
            .filter_map(|t| t.report.as_ref().map(|r| r.at))
            .fold((plan.created_at / 1000).max(plan.closed_at), u64::max),
        sessions: plan.tasks.iter().filter_map(|t| t.session.clone()).collect(),
    }
}

/// The board of the plan at `index`, but the tasks being merged and the clock, which [`Backend::board`] adds.
fn board(mirror: &Mirror, index: usize) -> Option<BoardView> {
    let info = mirror.plans.values().nth(index)?;
    let plan = plan(info);
    Some(BoardView {
        coordination_enabled: info.coordination_enabled,
        coordination_mode: info.coordination_mode,
        integrating: HashSet::new(),
        state: plan_state(info, mirror),
        ready: plan.ready().iter().map(|t| t.id.clone()).collect(),
        sessions: mirror.sessions.values().map(|x| (x.id.clone(), (x.title.clone(), x.status))).collect(),
        integration_notes: HashMap::new(),
        checking: false,
        ticket_config: None,
        board_counts: None,
        worktrees: HashSet::new(),
        codex: HashSet::new(),
        now: 0,
        models: info.tasks.iter().filter_map(|t| Some((t.id.clone(), t.model.clone()?))).collect(),
        plan,
    })
}

/// A ticket as the projection names it, by its key or else its id. The rest of it stays on the host, so its
/// chip shows the key and offers no action.
fn ticket(key: &Option<String>) -> Option<TicketLink> {
    key.as_ref().map(|key| TicketLink { id: key.clone(), ..TicketLink::default() })
}

fn task(info: &TaskInfo) -> Task {
    Task {
        pull_request: info.pull_request.clone(),
        id: info.id.clone(),
        title: info.title.clone(),
        depends_on: info.depends_on.clone(),
        agent: info.agent.clone(),
        reviewer_reason: info.reviewer_reason.clone(),
        branch: info.branch.clone(),
        status: info.status,
        integrated: info.integrated.clone(),
        // The host checks whether its branch still holds the task; the mirror says what it last found.
        integration_verified: info.integrated.is_some(),
        session: info.session.clone(),
        additions: info.additions,
        deletions: info.deletions,
        report: info.report.as_ref().map(|r| Report {
            status: r.status.clone(),
            summary: r.summary.clone(),
            at: r.at,
            checks: r.checks.clone(),
        }),
        ticket: ticket(&info.ticket),
        acceptance: info.acceptance.clone(),
        brief: info.brief.clone(),
        reviews: info.reviews.clone(),
        ..Task::default()
    }
}

/// The plan as its projection carries it: briefs, acceptance and the host's own bookkeeping stay there.
fn plan(info: &PlanInfo) -> Plan {
    Plan {
        notebook: info.notebook.clone(),
        coordination: info.coordination.clone(),
        rules: info.rules.clone(),
        publish: info.publish.clone(),
        output: info.output.clone(),
        pull_request: info.pull_request.clone(),
        id: info.id.clone(),
        status: info.status,
        goal: info.goal.clone(),
        project: info.project.as_ref().map(PathBuf::from),
        tasks: info.tasks.iter().map(task).collect(),
        approved: info.approved,
        integration: info.integration.clone(),
        ticket: ticket(&info.ticket),
        ..Plan::default()
    }
}

fn root(session: &SessionInfo) -> PathBuf {
    PathBuf::from(session.worktree.as_deref().unwrap_or(&session.cwd))
}

fn project_of(mirror: &Mirror, dir: &Path) -> Option<PathBuf> {
    mirror
        .host
        .projects
        .iter()
        .find(|p| dir.starts_with(&p.root) || p.worktrees.iter().any(|w| dir.starts_with(&w.path)))
        .map(|p| PathBuf::from(&p.root))
}

/// Whether `session` is the chief of the thread in front: the only one of a host that keeps one.
fn chief_in_front(mirror: &Mirror, session: &SessionInfo) -> bool {
    let front = mirror.host.active_chief_chat.as_deref().unwrap_or_default();
    session.chief && session.thread.as_deref().is_none_or(|thread| thread == front)
}

fn session_row(session: &SessionInfo, mirror: &Mirror) -> SessionRow {
    let root = root(session);
    SessionRow {
        context: session.context,
        thread: session.thread.clone(),
        status_hint: session.status_hint.clone(),
        id: session.id.clone(),
        title: session.title.clone(),
        agent: session.agent.clone(),
        kind: if session.agent == SHELL { AgentKind::Shell } else { AgentKind::Generic },
        status: session.status,
        chief: session.chief,
        worktree: session.worktree.as_ref().map(PathBuf::from),
        branch: session.branch.clone(),
        project: project_of(mirror, &root),
        ungrouped: !session.chief && session.task.is_none(),
        task: session.task.clone(),
        scratch: false,
        sandbox: None,
        outside: false,
        can_receive: session.status != AgentStatus::Exited,
        pending_approvals: session.pending_approvals as usize,
        held_messages: 0,
        changes: mirror.diffs.get(root.to_string_lossy().as_ref()).map(|d| (d.additions(), d.deletions())),
        activity: session.activity.clone(),
        root,
    }
}

/// The agents this page can name for a new session, sorted: those the host runs and those its open plans use.
/// The configured agent names, with the session/task names as a fallback for older hosts.
fn known_agents(mirror: &Mirror) -> Vec<String> {
    if let Some(agents) =
        mirror.host.management.as_ref().and_then(|info| info.config["values"]["agents"]["value"].as_array())
    {
        let names: BTreeSet<String> = agents
            .iter()
            .filter_map(|agent| agent["name"].as_str())
            .filter(|name| !name.is_empty())
            .map(str::to_string)
            .collect();
        if !names.is_empty() {
            return names.into_iter().collect();
        }
    }
    let tasks = mirror.plans.values().filter(|p| p.status == PlanStatus::Open).flat_map(|p| &p.tasks);
    let names = mirror.sessions.values().map(|s| &s.agent).chain(tasks.map(|t| &t.agent));
    let known: BTreeSet<&String> = names.filter(|name| !name.is_empty()).collect();
    known.into_iter().cloned().collect()
}

impl Backend for RemoteBackend {
    fn can_attach(&self) -> bool {
        self.state.borrow().welcome.as_ref().is_some_and(|w| {
            w.role == Role::Controller
                && w.may.contains(&Grant::Session)
                && w.capabilities.iter().any(|c| c == wire::ATTACHMENTS)
        })
    }
    fn attachment_source(&self) -> Option<std::sync::Arc<dyn atomics_ui::attachments::Source>> {
        Some(self.attachment_source.borrow().clone())
    }
    fn attachment_request(&self, request: atomics_core::attachments::Request) {
        if self.can_attach() {
            let mut state = self.state.borrow_mut();
            state.next_request += 1;
            let id = format!("attachment-{}", state.next_request);
            state.attachment_request = Some(id.clone());
            state.outgoing.push(Envelope::new(Message::Attachment(request)).reply_to(Some(id)));
        }
    }
    fn attachment_reply(&self) -> Option<atomics_core::attachments::Reply> {
        self.state.borrow_mut().attachment_replies.pop_front()
    }

    fn machine_available(&self) -> bool {
        self.state
            .borrow()
            .welcome
            .as_ref()
            .is_some_and(|w| w.capabilities.iter().any(|c| c == wire::MACHINE) && w.may.contains(&Grant::Host))
    }
    fn machine(&self) -> Option<atomics_core::machine::Machine> {
        self.state.borrow().machine.clone()
    }
    fn watch_machine(&self, open: bool) {
        let available = self.machine_available();
        let mut s = self.state.borrow_mut();
        s.machine_open = open;
        let subscribe = (open || s.preview_needs_machine) && available;
        if s.machine_subscribed != subscribe {
            s.machine_subscribed = subscribe;
            let topics = vec![wire::Topic::Machine];
            s.outgoing.push(Envelope::new(if subscribe {
                Message::Subscribe { topics }
            } else {
                Message::Unsubscribe { topics }
            }));
        }
    }
    fn can_preview(&self) -> bool {
        self.tunnels()
    }
    fn preview_status(&self, session: Option<&str>, port: u16) -> Option<PreviewStatus> {
        self.state
            .borrow()
            .preview_forwards
            .iter()
            .find(|forward| forward.preview.port == port && forward.session() == session)
            .map(|forward| forward.status)
    }
    fn machine_forwards(&self) -> Vec<PreviewForward> {
        self.state.borrow().preview_forwards.iter().filter(|forward| forward.session().is_none()).cloned().collect()
    }
    fn previews(&self, session: Option<&str>) -> Vec<AgentPreview> {
        let Some(id) = session else { return Vec::new() };
        let state = self.state.borrow();
        let mut previews = state.mirror.sessions.get(id).map_or_else(Vec::new, |s| s.previews.clone());
        for forward in &state.preview_forwards {
            if forward.session() == session && !previews.iter().any(|p| p.port == forward.preview.port) {
                previews.push(forward.preview.clone());
            }
        }
        // Restored or paused forwards can outlive their entry in the session projection.
        previews.sort_by_key(|p| p.secondary);
        if let Some(first) = previews.first_mut() {
            first.secondary = false;
        }
        previews
    }
    fn editors(&self) -> Vec<atomics_core::projection::EditorInfo> {
        self.state.borrow().mirror.host.editors.clone()
    }

    fn pull_requests(&self) -> Vec<atomics_core::projection::PullRequestInfo> {
        self.state.borrow().mirror.host.pull_requests.clone()
    }
    fn trace_now_ms(&self) -> u64 {
        #[cfg(target_arch = "wasm32")]
        {
            js_sys::Date::now() as u64
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis()
                .min(u64::MAX as u128) as u64
        }
    }

    fn past_turns(&self, plan: &str) -> Option<Arc<Vec<atomics_core::trace::TraceEntry>>> {
        self.welcome()?;
        if !self.has_capability(wire::PLAN_TURNS) || !self.has_capability(wire::TURNS) {
            return Some(Arc::default());
        }
        if !self.has_capability(wire::OPEN_PLAN_TURNS)
            && self.state.borrow().mirror.plans.values().any(|p| p.id == plan && p.status == PlanStatus::Open)
        {
            return Some(Arc::default());
        }
        let mut state = self.state.borrow_mut();
        if let Some(past) = &state.past_plan
            && past.plan == plan
        {
            return past.turns.clone();
        }
        state.next_request += 1;
        let request = format!("past-turns-{}", state.next_request);
        state.past_plan = Some(PastPlan { plan: plan.to_owned(), request: request.clone(), turns: None });
        state.outgoing.push(Envelope::new(Message::PlanTurnsGet { plan: plan.to_owned() }).reply_to(Some(request)));
        None
    }

    fn trace(&self) -> atomics_core::trace_feed::TraceData {
        (*self.state.borrow().trace).clone()
    }

    fn shared_trace(&self) -> std::sync::Arc<atomics_core::trace_feed::TraceData> {
        self.state.borrow().trace.clone()
    }

    fn simple_client(&self) -> bool {
        self.simple.get()
    }

    /// A host that sends the chief's prompts and answers: one that offered `turns`.
    fn chat(&self) -> bool {
        self.welcome().is_some_and(|w| w.capabilities.iter().any(|c| c == wire::TURNS))
    }

    fn send(&self, mut command: Command) {
        if credential_command(&command)
            && let Some(local) = self.native_credentials.borrow_mut().as_mut()
        {
            local.commands.push(command);
            return;
        }
        if matches!(command, Command::OpenPreview { .. } | Command::StopPreview { .. } | Command::RetryPreview { .. }) {
            // Stopping or retrying a saved choice is local, including while the host is offline.
            if self.native_previews.get() && (!matches!(command, Command::OpenPreview { .. }) || self.tunnels()) {
                let mut s = self.state.borrow_mut();
                // A forward opened through Machine before agent-owned ports moved to their agent
                // still needs its original listener identity when reopening the live tunnel.
                if let Command::OpenPreview { source, preview } = &mut command
                    && let PreviewSource::Session(id) = source
                    && let Some(original) = s.preview_forwards.iter().find(|forward| {
                        forward.preview.port == preview.port
                            && forward.status == PreviewStatus::Open
                            && forward.session() == Some(id)
                    })
                    && let Some(PreviewSource::Machine(listener)) = &original.source
                {
                    *source = PreviewSource::Machine(listener.clone());
                }
                if s.preview_actions.len() < wire::MAX_TUNNELS {
                    s.preview_actions.push(command);
                }
            }
            return;
        }
        if let Command::RefreshDiff(root) = &command {
            return self.refetch(root);
        }
        if self.welcome().is_none() {
            self.refuse(&command);
            return self.say(NOT_CONNECTED);
        }
        let mut op = || self.next_op();
        let mutations = match self.remote_of(&command, &mut op) {
            Remote::Send(mutations) => mutations,
            Remote::Client => return,
            // The views do not draw these; this is for a command sent some other way.
            Remote::Unsupported => {
                self.refuse(&command);
                return self.say("That is not available in the browser; use ATOMICS on the computer.");
            }
        };
        if mutations.is_empty() {
            self.refuse(&command);
            return self.say("That is no longer on the host. Check the board.");
        }
        let steer = self.steering(&command, mutations.len());
        for mutation in mutations {
            let refusal = if !self.may_send(&mutation) {
                Some("This device may only view this host. Its owner decides what it may change.".to_string())
            } else if let Err(error) = mutation.validate() {
                // What the host would refuse for its size says so here, and the operation waits for nothing.
                Some(format!("That was not sent: {}.", error.message))
            } else if self.state.borrow().pending.len() >= wire::MAX_PENDING_OPS {
                // As many as the host takes at once (more are `too_many`): what waits stays bounded, offline too.
                Some("Too many changes are still waiting for the host. Try again once they are answered.".to_string())
            } else {
                None
            };
            let mut s = self.state.borrow_mut();
            if let Some(flight) = self.flight(&s.mirror, &mutation, &command, steer) {
                s.flights.insert(mutation.op().to_string(), flight);
            }
            if let Some(refusal) = refusal {
                s.notice = Some(refusal);
                s.land(mutation.op(), false);
                continue;
            }
            let now = s.now_ms;
            let message = s.pending.send(mutation, now);
            s.outgoing.push(Envelope::new(message));
        }
    }

    /// The view commands the frame carries out, a diff's refresh, and what can go to the host now
    /// ([`RemoteBackend::sends`]). Offline nothing can be sent.
    fn available(&self, command: &Command) -> bool {
        if credential_command(command) && self.native_credentials.borrow().is_some() {
            return true;
        }
        if matches!(
            command,
            Command::OpenTicket(_) | Command::SetPanel(PanelMode::Tickets) | Command::ToggleView(PanelMode::Tickets)
        ) {
            return self.offers_tickets();
        }
        if matches!(command, Command::Ticket { .. }) && !self.offers_tickets() {
            return false;
        }
        let start = || Command::Start { agent: String::new(), folder: None };
        match command {
            Command::RefreshDiff(_) => return true,
            Command::PickProject => {
                return self.management().is_some()
                    && self
                        .sends(&Command::Manage(atomics_core::ops::HostAction::BrowseFolder { path: String::new() }));
            }
            // The changed-files column, beside the wide layout's diff: a click scrolls to the file there.
            Command::OpenFile { .. } => return self.live(),
            Command::SetPanel(PanelMode::Editor) | Command::ToggleView(PanelMode::Editor) => {
                return self
                    .state
                    .borrow()
                    .welcome
                    .as_ref()
                    .is_some_and(|w| w.capabilities.iter().any(|c| c == wire::PANELS));
            }
            Command::ToggleChief if !self.chief_runs() => return self.sends(command),
            // The wide layout's picker, of what the mirror names.
            Command::NewSession => return self.sends(&start()),
            Command::ClosePlan { status: PlanStatus::Completed, .. } if !self.has_capability(wire::PLAN_COMPLETE) => {
                return false;
            }
            // An open board's row asks, and archives. A finished one's offers no Archive; its board's Archive does that.
            Command::ClosePlanTab(plan) => {
                let open = self.plan_row(*plan).is_some_and(|row| row.status == PlanStatus::Open);
                return open
                    && self.sends(&Command::ClosePlan { plan: *plan, status: PlanStatus::Archived, force: false });
            }
            _ => {}
        }
        if command.is_view() || desk::window_command(command) {
            let s = self.state.borrow();
            let chief = || s.mirror.sessions.values().any(|x| chief_in_front(&s.mirror, x));
            // The plan's board and button need a plan to show: a host may have none, or none open.
            let plan = matches!(
                command,
                Command::TogglePlan | Command::SetPanel(PanelMode::Plan) | Command::ToggleView(PanelMode::Plan)
            );
            return desk::carries_out(command, s.wide)
                && (!desk::window_command(command) || chief())
                && (!plan || s.mirror.plans.values().nth(s.view.selected_plan).is_some());
        }
        self.sends(command)
    }

    /// The mirror has no agent kinds: a shell can run under any name.
    fn tells_agents_from_shells(&self) -> bool {
        false
    }

    /// A page has no keyboard chords of its own: the keyboard goes to the terminal or to the browser.
    fn has_shortcuts(&self) -> bool {
        false
    }

    fn plan_list(&self) -> Vec<PlanRow> {
        self.plan_rows().clone()
    }

    fn plan_row(&self, index: usize) -> Option<PlanRow> {
        self.plan_rows().get(index).cloned()
    }

    fn board(&self, index: usize) -> Option<BoardView> {
        let mut board = {
            let mut built = self.built();
            let board = built.boards.entry(index).or_insert_with(|| board(&self.state.borrow().mirror, index));
            board.clone()?
        };
        let s = self.state.borrow();
        board.integrating = s
            .flights
            .values()
            .filter_map(|flight| match flight {
                Flight::Integrate(plan, task) if *plan == board.plan.id => Some(task.clone()),
                _ => None,
            })
            .collect();
        board.now = s.now_ms / 1000;
        Some(board)
    }

    fn plan_digest(&self, index: usize) -> Option<String> {
        let s = self.state.borrow();
        s.mirror.plans.values().nth(index).map(|p| p.digest.clone()).filter(|d| !d.is_empty())
    }

    fn session_list(&self) -> Vec<SessionRow> {
        self.session_rows().clone()
    }

    fn session_row(&self, index: usize) -> Option<SessionRow> {
        self.session_rows().get(index).cloned()
    }

    fn session_root(&self, id: &str) -> Option<PathBuf> {
        self.state.borrow().mirror.sessions.get(id).map(root)
    }

    fn session_approval(&self, index: usize) -> Option<ApprovalRow> {
        let s = self.state.borrow();
        let session = s.mirror.sessions.values().nth(index)?;
        let approval = s.mirror.approvals.values().find(|a| a.session == session.id)?;
        Some(ApprovalRow { session: session.id.clone(), id: approval.id.clone(), request: approval.request() })
    }

    /// The mirror says only whether the session exited and where it runs; reports, the sandbox, the slot
    /// queue and MCP servers are the host's.
    fn tile(&self, index: usize) -> Option<TileView> {
        let s = self.state.borrow();
        let session = s.mirror.sessions.values().nth(index)?;
        Some(TileView {
            exited: session.status == AgentStatus::Exited,
            folder: session.cwd.clone(),
            ..TileView::default()
        })
    }

    /// None: whether a finished task's worktree is still there is the host's to know.
    fn completed_tasks(&self) -> Vec<CompletedTile> {
        Vec::new()
    }

    fn diff_roots(&self) -> Vec<PathBuf> {
        self.state.borrow().mirror.diffs.keys().filter(|k| !k.starts_with("pull:")).map(PathBuf::from).collect()
    }

    fn diff(&self, root: &Path) -> Option<DiffSnapshot> {
        self.state.borrow_mut().snapshot(root.to_string_lossy().as_ref())
    }

    /// The chief's session as the mirror has it, in this page's window ([`RemoteBackend::set_chief_window`]).
    /// The host's heartbeat is not sent.
    fn chief(&self) -> ChiefView {
        let s = self.state.borrow();
        let session = s.mirror.sessions.values().position(|x| chief_in_front(&s.mirror, x));
        let ChiefWindow { open, dock, width } = s.chief;
        ChiefView { session, open: open && session.is_some(), dock, width, heartbeat: None }
    }

    fn diff_heading(&self, root: &Path) -> DiffHeading {
        let s = self.state.borrow();
        let here = |x: &&SessionInfo| self::root(x) == root;
        let session = s
            .view
            .active
            .as_ref()
            .and_then(|id| s.mirror.sessions.get(id))
            .filter(here)
            .or_else(|| s.mirror.sessions.values().find(here));
        let title = session
            .map(|x| x.title.clone())
            .unwrap_or_else(|| root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
        let branch = session.and_then(|x| x.branch.clone()).filter(|b| *b != title);
        let can_send =
            s.mirror.sessions.values().filter(here).any(|x| x.agent != SHELL && x.status != AgentStatus::Exited);
        DiffHeading { title, branch, can_send }
    }

    fn ui_config(&self) -> UiConfig {
        let state = self.state.borrow();
        let mut keys = KeyConfig::default();
        if let Some(binding) =
            state.mirror.host.management.as_ref().and_then(|m| m.config["values"]["keys.github"]["value"].as_str())
        {
            keys.github = binding.to_owned();
        }
        // The host's `[ui]`, as its settings say; an older host's windows open in full.
        let values = state.mirror.host.management.as_ref().map(|m| &m.config["values"]);
        let value = |key: &str| values.map(|values| values[key]["value"].clone()).unwrap_or_default();
        UiConfig {
            keys,
            font: FontConfig::default(),
            layout: LayoutConfig::default(),
            agents: known_agents(&state.mirror),
            mode: serde_json::from_value(value("ui.mode")).unwrap_or_default(),
            reduce_motion: value("ui.reduce_motion").as_bool().unwrap_or(false),
        }
    }

    fn view_hints(&self) -> ViewHints {
        self.state.borrow().view.clone()
    }

    /// The tab's sessions, as the desktop's rule picks them: a plan's tab its tasks' sessions, the Ungrouped
    /// tab every session outside a plan, else all; never the chief.
    fn visible_sessions(&self) -> Vec<usize> {
        let s = self.state.borrow();
        let plan = s.view.plan_view.then(|| s.mirror.plans.values().nth(s.view.selected_plan)).flatten();
        let in_plan = |x: &SessionInfo, plan: &PlanInfo| {
            x.task.as_ref().is_some_and(|link| link.plan == plan.id)
                || plan.tasks.iter().any(|t| t.session.as_deref() == Some(x.id.as_str()))
        };
        let shown = |x: &SessionInfo| match plan {
            Some(plan) => in_plan(x, plan),
            None if s.view.ungrouped => x.task.is_none(),
            None => {
                s.view.project.as_ref().is_none_or(|project| project_of(&s.mirror, &root(x)).as_ref() == Some(project))
            }
        };
        s.mirror.sessions.values().enumerate().filter(|(_, x)| !x.chief && shown(x)).map(|(i, _)| i).collect()
    }

    fn checkouts(&self) -> Vec<String> {
        Vec::new()
    }

    fn recent_sessions(&self) -> Vec<RecentSession> {
        Vec::new()
    }

    fn repos(&self) -> Vec<PathBuf> {
        self.state.borrow().mirror.host.projects.iter().map(|p| PathBuf::from(&p.root)).collect()
    }

    fn project_of(&self, dir: &Path) -> Option<PathBuf> {
        project_of(&self.state.borrow().mirror, dir)
    }

    fn repo_workflow(&self, _project: &Path) -> Option<RepoWorkflow> {
        None
    }

    fn worktrees(&self, project: &Path) -> Vec<WorktreeRow> {
        self.state
            .borrow()
            .mirror
            .host
            .projects
            .iter()
            .find(|p| Path::new(&p.root) == project)
            .map(|p| {
                p.worktrees
                    .iter()
                    .map(|w| WorktreeRow { path: w.path.clone().into(), branch: w.branch.clone() })
                    .collect()
            })
            .unwrap_or_default()
    }

    fn paged_folders(&self) -> bool {
        self.has_capability(wire::EXPLORER)
    }

    fn folder(&self, root: &Path, path: &str) -> atomics_ui::FolderSnapshot {
        let mut s = self.state.borrow_mut();
        let key = (root.to_string_lossy().into_owned(), path.to_string());
        s.shown_folders.insert(key.clone());
        if s.welcome.is_some() && !s.folders.contains_key(&key) && s.folders.len() < wire::MAX_SUBSCRIPTIONS {
            s.next_request += 1;
            let request = format!("folder-{}", s.next_request);
            s.folders
                .insert(key.clone(), Folder { loading: true, request: Some(request.clone()), ..Default::default() });
            s.outgoing.push(
                Envelope::new(Message::Subscribe {
                    topics: vec![wire::Topic::Folder { worktree: key.0.clone(), path: key.1.clone() }],
                })
                .reply_to(Some(request)),
            );
        }
        let Some(folder) = s.folders.get(&key) else { return atomics_ui::FolderSnapshot::default() };
        atomics_ui::FolderSnapshot {
            entries: folder.page.as_ref().map(|p| p.entries.clone()).unwrap_or_default(),
            loading: folder.loading,
            more: folder.page.as_ref().is_some_and(|p| p.next_offset.is_some()),
            first: folder.page.as_ref().is_none_or(|p| p.offset == 0),
            error: folder.error.clone(),
        }
    }

    fn more_folder(&self, root: &Path, path: &str) {
        let mut s = self.state.borrow_mut();
        if s.welcome.is_none() {
            return;
        }
        let key = (root.to_string_lossy().into_owned(), path.to_string());
        s.next_request += 1;
        let request = format!("folder-{}", s.next_request);
        let Some(folder) = s.folders.get_mut(&key).filter(|folder| !folder.loading) else { return };
        let Some(page) = &folder.page else { return };
        let Some(offset) = page.next_offset else { return };
        let message =
            Message::FolderGet { worktree: key.0.clone(), path: key.1.clone(), revision: page.revision, offset };
        folder.loading = true;
        folder.request = Some(request.clone());
        s.outgoing.push(Envelope::new(message).reply_to(Some(request)));
    }

    fn first_folder(&self, root: &Path, path: &str) {
        let mut s = self.state.borrow_mut();
        if s.welcome.is_none() {
            return;
        }
        let worktree = root.to_string_lossy().into_owned();
        let key = (worktree.clone(), path.to_string());
        s.next_request += 1;
        let request = format!("folder-{}", s.next_request);
        let Some(folder) = s.folders.get_mut(&key) else { return };
        folder.loading = true;
        folder.request = Some(request.clone());
        s.outgoing.push(
            Envelope::new(Message::Subscribe { topics: vec![wire::Topic::Folder { worktree, path: path.into() }] })
                .reply_to(Some(request)),
        );
    }

    fn display(&self, path: &Path) -> String {
        path.to_string_lossy().into_owned()
    }

    fn plan_date(&self, _index: usize) -> String {
        String::new()
    }

    /// None: the top bar's narrow slot would cut them. The page shows them whole ([`RemoteBackend::notice`]).
    fn notices(&self) -> Notices {
        Notices::default()
    }

    fn sandbox_load(&self) -> SandboxLoad {
        SandboxLoad::default()
    }

    /// The host's saved workspaces and the one open there, which `host_command` opens. Its recent projects are
    /// folders on the host, and a page saves no workspace.
    fn management(&self) -> Option<Arc<atomics_core::projection::ManagementInfo>> {
        let mut built = self.built();
        let management = built.management.get_or_insert_with(|| {
            let mut info = self.state.borrow().mirror.host.management.clone()?;
            if let Some(local) = self.native_credentials.borrow().as_ref() {
                let host_azure = info.tools["credentials"]["azure"].clone();
                info.tools["credentials"] = local.status.clone();
                info.tools["credentials"]["azure"] = host_azure;
                info.tools["credential_busy"] = serde_json::json!(local.busy);
                info.tools["secret_copy_unavailable"] = serde_json::json!(local.copy_unavailable);
                info.tools["credentials_local"] = serde_json::json!(true);
            }
            Some(Arc::new(info))
        });
        management.clone()
    }

    fn project_menu(&self) -> ProjectMenu {
        let s = self.state.borrow();
        let host = &s.mirror.host;
        ProjectMenu {
            recent: host
                .management
                .as_ref()
                .map(|info| info.recent.iter().map(|p| (PathBuf::from(p), p.clone())).collect())
                .unwrap_or_default(),
            workspaces: host.workspaces.clone(),
            current: host.workspace.clone(),
            can_save: host.management.is_some() && !host.projects.is_empty(),
        }
    }

    fn ticket_tree(&self, plan: usize) -> Option<atomics_core::ticket_ui::TicketTree> {
        if !self.offers_tickets() {
            return None;
        }
        self.state.borrow().mirror.plans.values().nth(plan)?.ticket_tree.clone()
    }

    fn tickets(&self) -> Option<Arc<atomics_core::ticket_ui::TicketsInfo>> {
        if !self.has_capability(wire::HOST) {
            return None;
        }
        let mut built = self.built();
        let tickets = built.tickets.get_or_insert_with(|| {
            let s = self.state.borrow();
            let mut info = s.mirror.host.tickets.clone()?;
            info.replies.extend(s.local_ticket_replies.clone());
            Some(Arc::new(info))
        });
        tickets.clone()
    }

    fn tickets_panel(&self) -> Option<atomics_ui::TicketsPanel> {
        self.offers_tickets().then_some(atomics_ui::TicketsPanel { signed_out: false })
    }

    /// The one sign-in's banner; the person opens its link and pastes back where the browser ended.
    fn sign_in(&self) -> Option<SignInView> {
        let info = self.state.borrow().mirror.host.sign_in.clone()?;
        Some(SignInView { info, opens_browser: false, seconds_left: None })
    }

    fn update(&self) -> Option<atomics_core::projection::UpdateInfo> {
        self.state.borrow().mirror.host.update.clone()
    }

    fn chief_threads(&self) -> bool {
        self.has_capability(wire::CHIEF_THREADS) && self.state.borrow().mirror.host.active_chief_chat.is_some()
    }

    fn chief_choice(&self) -> bool {
        self.chief_threads() && self.has_capability(wire::CHIEF_CHOICE)
    }

    fn active_chief_chat(&self) -> Option<String> {
        self.state.borrow().mirror.host.active_chief_chat.clone()
    }

    fn available_chiefs(&self) -> Option<atomics_core::projection::AvailableChiefs> {
        self.state.borrow().mirror.host.available_chiefs.clone()
    }

    fn plan_scout(&self) -> Option<bool> {
        self.state.borrow().mirror.host.plan_scout
    }

    fn thread_chief(&self, thread: &str) -> Option<atomics_core::projection::ChiefSelection> {
        self.state.borrow().mirror.host.thread_chiefs.get(thread).cloned()
    }

    fn resources(&self) -> Option<atomics_core::projection::ResourceInfo> {
        self.state.borrow().mirror.host.resources.clone()
    }

    fn agents(&self) -> Option<atomics_core::projection::AgentsInfo> {
        self.state.borrow().mirror.host.agents.clone()
    }

    /// The host's folders are its own.
    fn launch_dir(&self) -> Option<PathBuf> {
        None
    }
}

impl RemoteBackend {
    /// What is built at the current [`State::revision`], all of it built again after a change.
    fn built(&self) -> RefMut<'_, Built> {
        let revision = self.state.borrow().revision;
        let mut built = self.built.borrow_mut();
        if built.revision != revision {
            *built = Built { revision, ..Built::default() };
        }
        built
    }

    fn plan_rows(&self) -> RefMut<'_, Vec<PlanRow>> {
        RefMut::map(self.built(), |built| {
            built.plans.get_or_insert_with(|| {
                let s = self.state.borrow();
                s.mirror.plans.values().map(|p| plan_row(p, &s.mirror)).collect()
            })
        })
    }

    fn session_rows(&self) -> RefMut<'_, Vec<SessionRow>> {
        RefMut::map(self.built(), |built| {
            built.sessions.get_or_insert_with(|| {
                let s = self.state.borrow();
                s.mirror.sessions.values().map(|x| session_row(x, &s.mirror)).collect()
            })
        })
    }

    /// The host's theme, as its settings carry it.
    pub fn theme_tokens(&self) -> Option<atomics_core::theme::ThemeTokens> {
        let mut built = self.built();
        let theme = built.theme.get_or_insert_with(|| {
            let s = self.state.borrow();
            serde_json::from_value(s.mirror.host.management.as_ref()?.config["theme_tokens"].clone()).ok()
        });
        theme.clone()
    }

    /// Whether the chief runs: one that has not exited.
    pub(crate) fn chief_runs(&self) -> bool {
        let s = self.state.borrow();
        s.mirror.sessions.values().any(|x| chief_in_front(&s.mirror, x) && x.status != AgentStatus::Exited)
    }

    fn offers_tickets(&self) -> bool {
        let s = self.state.borrow();
        s.mirror.host.tickets.is_some()
            && s.welcome
                .as_ref()
                .is_some_and(|welcome| welcome.capabilities.iter().any(|capability| capability == wire::HOST))
    }

    fn session_row_in(&self, mirror: &Mirror, index: usize) -> Option<SessionRow> {
        mirror.sessions.values().nth(index).map(|x| session_row(x, mirror))
    }

    /// What the browser does with `command`: [`Command::remote`], but it has no microphone for a voice's.
    fn remote_of(&self, command: &Command, op: &mut dyn FnMut() -> String) -> Remote {
        match command {
            Command::SendChiefNow { .. } | Command::StopChief(_) if !self.has_capability(wire::CHIEF_TURN_CONTROLS) => {
                Remote::Unsupported
            }
            Command::Manage(atomics_core::ops::HostAction::StartPlan { .. }) => {
                if self.has_capability(wire::START_PLAN) { command.remote(self, op) } else { Remote::Unsupported }
            }
            Command::Manage(atomics_core::ops::HostAction::GrantDeviceHost { .. }) => Remote::Unsupported,
            Command::Manage(ops::HostAction::SetChiefModel { .. } | ops::HostAction::OpenChiefChat { .. }) => {
                if self.has_capability(wire::HOST) && self.has_capability(wire::PANELS) {
                    command.remote(self, op)
                } else {
                    Remote::Unsupported
                }
            }
            Command::Manage(_)
            | Command::OpenProject(_)
            | Command::CloseProject(_)
            | Command::SaveWorkspace(_)
            | Command::DecideProposal { .. }
                if self.state.borrow().mirror.host.management.is_none() =>
            {
                Remote::Unsupported
            }
            Command::VoiceToSession { .. } => Remote::Unsupported,
            _ => command.remote(self, op),
        }
    }

    /// Whether `command` can go to the host now: connected, with mutations for it, each of them granted. The
    /// views ask with what they have in hand, a steer with no target yet or a review with no comment yet, so
    /// these ask as what they will send. A command that names what is gone cannot go.
    fn sends(&self, command: &Command) -> bool {
        if credential_command(command) && self.native_credentials.borrow().is_some() {
            return true;
        }
        if matches!(
            command,
            Command::Edit { .. } | Command::EditorHints(_) | Command::LoadPullRequest(_) | Command::ToggleChief
        ) && !self.state.borrow().welcome.as_ref().is_some_and(|w| w.capabilities.iter().any(|c| c == wire::PANELS))
        {
            return false;
        }

        if !self.live() {
            return false;
        }
        let asked;
        let command = match command {
            Command::Steer { .. } => {
                asked = Command::Steer { sessions: vec![String::new()], text: String::new(), now: false };
                &asked
            }
            Command::EditComments { root, .. } => {
                asked = Command::SendReview(root.clone());
                &asked
            }
            Command::IntegrateAccepted(plan) => {
                asked = Command::IntegrateTask { plan: *plan, task: String::new() };
                &asked
            }
            Command::Start { .. } | Command::StartAgent { .. }
                if known_agents(&self.state.borrow().mirror).is_empty() =>
            {
                return false;
            }
            command => command,
        };
        match self.remote_of(command, &mut String::new) {
            Remote::Send(mutations) => !mutations.is_empty() && mutations.iter().all(|m| self.may_send(m)),
            Remote::Client | Remote::Unsupported => false,
        }
    }

    /// The number of `command` if it is a steer, to `targets` targets; none is 0.
    fn steering(&self, command: &Command, targets: usize) -> u64 {
        let Command::Steer { text, .. } = command else { return 0 };
        let mut s = self.state.borrow_mut();
        s.last_steer += 1;
        let steer = s.last_steer;
        let steering =
            Steering { text: text.clone(), waiting: targets, reached_any: false, missed: Vec::new(), why: None };
        s.steers.insert(steer, steering);
        steer
    }

    /// What `mutation` of `command` changes on screen while it is in flight; `steer` is the number of a steer.
    fn flight(&self, mirror: &Mirror, mutation: &ops::Command, command: &Command, steer: u64) -> Option<Flight> {
        match (mutation, command) {
            (_, Command::Ticket { request, .. }) => Some(Flight::Ticket(request.clone())),
            (ops::Command::ApprovalDecide(decide), Command::Decide { session, .. }) => {
                let row = self.session_row_in(mirror, *session)?;
                Some(Flight::Decision(row.id, decide.approval.clone()))
            }
            (
                ops::Command::SessionCommand(SessionCommand { action: SessionAction::Steer { session, .. }, .. }),
                Command::Steer { .. },
            ) => Some(Flight::Steer(
                steer,
                mirror.sessions.get(session).map_or_else(|| session.clone(), |target| target.title.clone()),
            )),
            (
                ops::Command::SessionCommand(SessionCommand { action: SessionAction::Start { .. }, .. }),
                Command::Start { .. },
            ) => Some(Flight::Start),
            (
                ops::Command::ReviewCommand(ReviewCommand {
                    worktree,
                    action: ReviewAction::Add { path, line, removed, text, .. },
                    ..
                }),
                _,
            ) => {
                let comment = ReviewComment {
                    path: path.clone(),
                    line: *line,
                    removed: *removed,
                    excerpt: String::new(),
                    body: text.clone(),
                };
                Some(Flight::Comment(PathBuf::from(worktree), comment))
            }
            (
                ops::Command::PlanCommand(PlanCommand {
                    plan: Some(plan), action: PlanAction::Integrate { task }, ..
                }),
                _,
            ) => Some(Flight::Integrate(plan.clone(), task.clone())),
            _ => None,
        }
    }

    /// A command that will not be sent: an approval the banner may offer again, a steer the bar holds again, and
    /// comments their boxes hold again.
    fn refuse(&self, command: &Command) {
        let mut s = self.state.borrow_mut();
        match command {
            Command::Decide { session, approval, .. } => {
                if let Some(id) = s.mirror.sessions.values().nth(*session).map(|x| x.id.clone()) {
                    s.refused.push((id, approval.clone()));
                }
            }
            Command::Ticket { request, .. } => {
                let mut reply = atomics_core::ticket_ui::TicketReply::new(request.clone());
                reply.error = Some(NOT_CONNECTED.into());
                s.keep_ticket_reply(reply);
            }
            Command::Steer { text, .. } => s.unsent = Some(text.clone()),
            Command::EditComments { root, before, after } => {
                let unsent = after.iter().filter(|comment| !before.contains(comment));
                let unsent: Vec<_> = unsent.map(|comment| (root.clone(), comment.clone())).collect();
                s.unsent_comments.extend(unsent);
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests;
