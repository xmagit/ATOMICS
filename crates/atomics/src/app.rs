use crate::ipc::HookMessage;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(test)]
use std::sync::mpsc::channel;
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, LazyLock, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use atomics_core::config::{AgentKind, ChiefDock, Config, UiMode, VoiceTarget};
use atomics_core::git::{self, Integration, Merge, Worktree, WorktreeEntry};
use atomics_core::layout::{self, DiffPlacement, DiffSplit, Layout};
use atomics_core::session::{AgentStatus, UNTITLED, prompt_title, title_for};
use atomics_core::store::{SessionRecord, Store};
use atomics_core::{paths, steer, theme};
use egui::{Color32, Key, Pos2, Rect, RichText, Sense, Stroke, Vec2, pos2, vec2};

use crate::diff_view::{self, DiffState};
use crate::diff_worker::{DiffData, DiffWorker, WorkerResult};
use crate::governor::{Governor, Jobserver};
use crate::highlight::Highlighter;
use crate::ipc::{self, Channels, ControlMessage, ControlOutcome, Hub};
use crate::lifecycle::Scope;
use crate::protocol::InputAccess;
use crate::sandbox::AgentRuntime;
use crate::setup::{SHELL_PATH, env_var, global_hooks_installed, install_global_hooks, resolve_program};
use crate::terminal::{Metrics, Terminal, TerminalView};
use crate::theme::{Palette, SystemFonts, Theme, shortcut, shortcut_label};
use crate::voice::{MAX_RECORDING, Recorder};
use crate::watcher::{Change, Watcher};
use atomics_core::approvals::{ApprovalRequest, Decision};
use atomics_core::control::{ControlRequest, ControlResponse};
use atomics_core::governor::{SlotClass, Ticket};
use atomics_core::hook::HookReply;
use atomics_core::plan::{self, Plan, PlanStatus, Report, Task, TaskStatus};
use atomics_core::wire::{Disposition, ErrorCode, WireError};
use atomics_core::workspace::{self, Workspace};
#[cfg(test)]
use atomics_ui::chief::SteerTarget;
use atomics_ui::status::PULSE_STEP;
use atomics_ui::text::truncate;
use atomics_ui::{Backend, Command, PanelMode};
use serde_json::json;

mod agent_cleanup;
mod approvals;
pub(crate) mod attachments;
use approvals::DecisionSource;
mod backend;
mod background;
mod board;
mod build_cache;
mod chief;
mod chief_provider;
mod cli_agent;
mod freehand_agent;
use atomics_core::config::ChiefAgent;
#[cfg(test)]
mod chief_provider_tests;
mod chief_tools;
mod commands;
mod connections;
mod control;
mod coordination;
#[cfg(test)]
mod credentials;
mod editor;
mod fleet;
mod frame;
mod github;
mod heartbeat;
mod held;
mod input;
mod integrations;
mod landing;
pub(crate) mod management;
mod mutations;
mod open_link;
mod output;
mod plan_cleanup;
mod plan_read;
mod plan_view;
mod plans;
pub(crate) mod projection;
mod projects;
mod publish;
mod ref_guard;
mod remote;
mod repo_workflow;
mod restart;
mod sandbox_settings;
mod selfconfig;
mod sessions;
mod setup_screen;
mod sidebar;
mod simple_setup;
mod themes;
mod threads;
mod tickets;
mod tickets_panel;
mod tickets_signin;
mod topbar;
mod trace;
mod trace_lane;
mod update;
mod voice;
mod workflow;
mod worktrees;

use chief::CHIEF_ALLOWED_TOOLS;
use editor::save_png;
use fleet::queue_note;

const WORKTREE_REFRESH: Duration = Duration::from_secs(30);
const BACKGROUND_REFRESH: Duration = Duration::from_secs(5);
const FALLBACK_REFRESH: Duration = Duration::from_secs(30);
/// Up to this many open repositories, worktree/identity/workflow refreshes eagerly cover every one.
/// Beyond it (e.g. a working folder of dozens of repos), only focused and active projects refresh eagerly.
const EAGER_REPO_LIMIT: usize = 8;
/// The answer to a request only a desktop window can serve, in the headless host.
const NO_WINDOW: &str = "no local window: this is the headless host (atomics host); window control commands are not forwarded to connected clients; use the client's UI";
/// Untracked content kept for a diff off screen; the rest is counted, not loaded.
const OFF_SCREEN_UNTRACKED: u64 = 1024 * 1024;

#[derive(Default)]
pub struct Options {
    /// Projects to open, from `atomics <path>`; empty means the launch folder or the last session.
    pub projects: Vec<PathBuf>,
    pub workspace: Option<String>,
    pub open: Vec<(String, PathBuf)>,
    pub screenshot: Option<PathBuf>,
    pub screenshot_delay: f32,
    pub migration_errors: Vec<String>,
    /// An `atomics://open` link the launch was given, handled once the app has loaded.
    pub link: Option<crate::open_link::Incoming>,
    /// `atomics host --remote-port`: `[remote]` on, on this port, whatever the config file says.
    pub remote_port: Option<u16>,
    /// The desktop was started from an interactive terminal, so a bare start in a folder that is not a
    /// repository opens the repositories beneath it. A Dock, launcher or service start never does.
    pub discover_launch_folder: bool,
}

pub struct Session {
    pub id: String,
    pub agent: String,
    pub kind: AgentKind,
    /// Fixed at launch so a configuration reload cannot authorize a running host process.
    input_access: InputAccess,
    /// A chief's thread ([`threads`]); empty for the workspace's own, and for other sessions.
    thread: String,
    /// How many tokens its conversation holds, as its provider last said.
    context: Option<u64>,
    pub terminal: Option<Terminal>,
    pub claude_id: Option<String>,
    pub cwd: PathBuf,
    pub worktree: Option<Worktree>,
    worktree_ready: Option<Receiver<Option<Worktree>>>,
    pub title: String,
    pub status: AgentStatus,
    pub last_prompt: Option<String>,
    /// The CLI receives a brief pointer for a long opening message. Keep what the user actually wrote until its hook.
    chief_launch_brief: Option<(String, String)>,
    /// Explicit Simple-mode board for the current chief turn and its provider conversation.
    simple_turn_plan: Option<(String, String)>,
    simple_chat: Option<(String, String)>,
    /// Conversation waiting for the Simple prompt context and the chief's send masks.
    simple_context_for: Option<String>,
    pub last_message: Option<String>,
    hooks_active: bool,
    /// True when session-local hooks were wired at launch (Claude, supported Codex/Copilot/Cursor).
    hooks_configured: bool,
    /// True once a `Stop` hook has been observed for this session.
    stop_hook_seen: bool,
    /// Last startup screen sampled by track_busy; drawing a row never reads the terminal.
    first_run_hint: Option<&'static str>,
    folder_trust: Option<approvals::FolderTrustPrompt>,
    activity: heartbeat::Activity,
    /// What its agent did in its own threads, from its hooks: the simple view's flow shows it.
    work: atomics_core::projection::ActivityInfo,
    /// When `work.live` last took a reading of the agent's status line.
    live_read: Option<Instant>,
    approvals: Vec<PendingApproval>,
    allowed: Vec<ApprovalRequest>,
    held: Vec<String>,
    approval_hold: bool,
    menu_absent_since: Option<Instant>,
    /// The command menu just answered with keys, and when: still on screen until the agent redraws,
    /// it is not asked again.
    answered_menu: Option<(atomics_core::approvals::NativeMenu, Instant)>,
    /// The chief agent stays outside the agent fleet.
    pub chief: bool,
    chief_selection: Option<atomics_core::projection::ChiefSelection>,
    chief_model_label: Option<String>,
    chief_send_masks: ChiefSendMasks,
    managed_worktree: Option<bool>,
    /// Present only if this Codex launch marked its project folders untrusted.
    restricted_entry: Option<sessions::RestrictedEntry>,
    /// A message typed into the terminal that the agent has not visibly picked up yet.
    pending: Option<Pending>,
    /// The sandbox a sandboxed agent runs in.
    sandbox: Option<String>,
    cache_env: Vec<(String, String)>,
    /// Its placeholder for the Claude subscription, revoked when its agent exits or it closes.
    relay: Option<crate::relay::Granted>,
    screen_busy: bool,
    busy_absent_since: Option<Instant>,
    ref_guard: Option<crate::ref_guard::Shared>,
    /// The scratch folder this session works in, outside any project; it goes when the session closes.
    scratch: Option<PathBuf>,
    naming: Naming,
    /// MCP servers this sandboxed agent needs that are not connected: its tile offers to connect them.
    mcp_needed: Vec<connections::Needed>,
    /// Something about how its agent runs that its tile warns of, such as Codex started without hooks.
    warning: Option<String>,
    /// A Claude conversation started but not saved yet: no turn has started in it ([`SessionRecord::unsaved`]).
    unsaved: Option<atomics_core::store::Unsaved>,
    /// A message sent with `now` that waits for the agent's own queue to show it, to be sent from there at once.
    send_now: Option<SendNow>,
    /// Whether the next held delivery should go at once.
    held_now: bool,
    /// Simple needs a separate receipt for each held message.
    held_separately: bool,
    chief_interrupt: Option<ChiefInterrupt>,
    /// When it was resumed, so that an agent that exits right after resuming says so on its tile.
    resumed_at: Option<Instant>,
}

#[derive(Default)]
enum ChiefSendMasks {
    #[default]
    Unchecked,
    Reading,
    Failed,
    Ready(Arc<atomics_core::tickets::TicketConfig>),
}

/// Where a session's title comes from. Only a folder's title changes by itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Naming {
    /// Its branch or folder name, following the session's folder.
    Folder,
    /// A scratch session waits for its first prompt to name it.
    FirstPrompt,
    /// Named by its first prompt or the user, and kept.
    Named,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Delivery {
    Sent,
    Pending,
    Queued,
    Held,
    Paused,
    Unavailable,
}

impl Delivery {
    fn accepted(self) -> bool {
        !matches!(self, Self::Paused | Self::Unavailable)
    }
}

struct PendingApproval {
    id: String,
    request: ApprovalRequest,
    reply: Option<Arc<ipc::ApprovalReply>>,
    /// The command menu the agent drew with no hook asking; only its keys answer it, and only
    /// while the screen still shows it.
    native: Option<atomics_core::approvals::NativeMenu>,
    /// The stash entries the request's warning named, by commit; empty unless its command drops some.
    stash: approvals::StashPins,
}

/// Keep the authenticated credential through queued work so a revoked grant cannot start an agent.
#[derive(Clone, Debug, PartialEq, Eq)]
enum ControlOrigin {
    Local,
    Controller,
    HostDevice(String),
}

/// Who a session is started as, and the isolation selected for a plan task.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Role<'a> {
    Chief(ControlOrigin),
    Agent(Option<atomics_core::isolation::IsolationMode>, ControlOrigin),
    WorktreeAgent(Option<atomics_core::isolation::IsolationMode>, ControlOrigin),
    ChiefRestart(ControlOrigin),
    ChiefHandoff { provider: ChiefAgent, conversation: String, origin: ControlOrigin },
    Recover { sandbox: Option<&'a str>, managed_worktree: Option<bool> },
}

struct AgentLaunch {
    origin: ControlOrigin,
    id: String,
    agent: atomics_core::config::AgentConfig,
    cwd: PathBuf,
    resume: Option<String>,
    extra_args: Vec<String>,
    prompt: Option<String>,
    chief: bool,
    restart_notice: bool,
    managed_worktree: bool,
    handoff: Option<(ChiefAgent, String)>,
    chief_masks_from: Option<Arc<atomics_core::tickets::TicketConfig>>,
    runtime: AgentRuntime,
    /// A sandboxed session's ref guard, opened and checked before its agent starts.
    ref_guard: Option<crate::ref_guard::Shared>,
    /// A sandboxed Claude's placeholder for the Claude subscription.
    relay: Option<crate::relay::Granted>,
    /// A person pressed Start for it.
    interactive: bool,
}

/// What preparing a sandbox gives its launch: the ref guard with what its first check found, the
/// session's relay placeholder and the MCP servers it needs that are not connected.
type Prepared = Result<PreparedLaunch, NotPrepared>;

#[derive(Default)]
struct PreparedLaunch {
    guard: crate::ref_guard::Opened,
    grant: Option<crate::relay::Granted>,
    connections: Vec<String>,
    cache_env: Vec<(String, String)>,
    masks: Vec<String>,
}

/// Why a launch did not get as far as starting its agent.
#[derive(Debug)]
enum NotPrepared {
    /// No sandbox could be had for it: what a person who pressed Start gets asked about.
    Sandbox(String),
    Other(String),
}

impl From<NotPrepared> for String {
    fn from(failure: NotPrepared) -> String {
        match failure {
            NotPrepared::Sandbox(why) | NotPrepared::Other(why) => why,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SendNowAgent {
    Claude,
    Codex,
    Cursor,
}

/// A message sent with `now` to a busy agent, until its screen shows the message waiting and the key that
/// sends it at once is pressed ([`State::send_now_keys`]).
struct SendNow {
    agent: SendNowAgent,
    /// The start of the message's first line, which leaves the agent's composer once it waits.
    snippet: String,
    since: Instant,
}

/// An Escape sent by Stop. Some chief providers only acknowledge it on screen.
struct ChiefInterrupt {
    sent: Instant,
    saw_busy: bool,
}

struct Pending {
    attachment: Option<Arc<attachments::DeliveryTicket>>,
    text: String,
    sent: Instant,
    attempts: u8,
    was_working: bool,
    codex: bool,
    screen_before: String,
    paste_seen: bool,
    queued: bool,
    reply: Option<Sender<ControlOutcome>>,
}

type CodexVersion = Arc<OnceLock<Option<bool>>>;
/// Session folders mapped to their projects, and each listed repository with its worktrees and git identity.
type ListedWorktrees = (Vec<(PathBuf, PathBuf)>, Vec<(PathBuf, Vec<WorktreeEntry>, atomics_core::identity::Identity)>);

const APPROVAL_CHECK_INTERVAL: Duration = Duration::from_millis(250);
const APPROVAL_MENU_GRACE: Duration = Duration::from_secs(1);
const NEEDS_INPUT_CHECK_INTERVAL: Duration = Duration::from_secs(30);

const DELIVERY_TIMEOUT: Duration = Duration::from_secs(4);
const DELIVERY_ATTEMPTS: u8 = 3;
const CODEX_VERSION_TIMEOUT: Duration = Duration::from_secs(30);
/// What a Codex tile says when its version probe failed, so it runs without ATOMICS's hooks.
const CODEX_HOOKS_UNKNOWN: &str = "Started without ATOMICS hooks: `codex --version` failed, so hook support is \
                                   unknown. Approvals stay in this terminal; ATOMICS checks again at the next start.";
/// How long a quit waits for sandboxes being prepared, and then again for those whose creation it
/// stopped to clean up.
const QUIT_WAIT: Duration = Duration::from_secs(10);
/// How long a quit waits for sandbox and worktree cleanup still running.
const QUIT_JOBS_WAIT: Duration = Duration::from_secs(60);

struct NewDialog {
    agent: String,
    place: Place,
    folder: String,
    repo: String,
    branch: String,
    /// The first prompt, which also names a scratch session.
    prompt: String,
    /// This session's own isolation; `None` follows the settings.
    isolation: Option<atomics_core::isolation::IsolationMode>,
    error: Option<String>,
}

/// Where a new session works.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Place {
    /// A new folder of its own, outside any project.
    Scratch,
    Folder,
    Worktree,
}

/// A session being renamed and the title typed so far.
struct Rename {
    session: String,
    title: String,
    focus: bool,
}

/// An agent to start once its new worktree is checked out.
struct Launch {
    agent: String,
    prompt: Option<String>,
    args: Vec<String>,
    reply: Option<Sender<ControlOutcome>>,
    /// Plan task this agent works on.
    task: Option<(String, String)>,
    role: Role<'static>,
    /// A person pressed Start for it.
    interactive: bool,
}

/// A background worktree job completed all preparation needed before launch.
struct PreparedWorktree {
    path: PathBuf,
    /// The context applied on the serial identity worker, checked again before launch.
    identity: Option<atomics_core::identity::Identity>,
    warmed: bool,
    /// The commit the branch was created at, when this made it.
    start: Option<String>,
    /// Why it may start behind the remote: the fetch before it failed.
    warning: Option<String>,
}

/// A finished plan integration, to note on its task and answer.
struct Integrated {
    commit: Option<String>,
    plan: String,
    task: String,
    branch: String,
    into: String,
    result: Result<Integration, String>,
    reply: Option<Sender<ControlOutcome>>,
}

struct CheckedIntegration {
    /// Which check of the task this is: one that ran past its time limit no longer counts.
    id: u64,
    commit: Option<String>,
    revision: u64,
    plan: String,
    task: Task,
    into: String,
    /// `None` means git could not verify ancestry; keep the integration marker.
    valid: Option<bool>,
    /// Why git could not tell, or did not run or finish: shown on the task, and checked again after a
    /// while, not only when refs change.
    problem: Option<String>,
}

/// A dispatch held until the integration checks of the dependencies it waits on report.
struct DispatchWaiter {
    origin: ControlOrigin,
    plan: String,
    only: Option<String>,
    /// `None` for the board's buttons, which toast an error instead.
    reply: Option<Sender<ControlOutcome>>,
    deadline: Instant,
}

/// The worktree clean-up dialog for one project.
struct Cleanup {
    repo: PathBuf,
    rows: Option<Vec<git::WorktreeHealth>>,
    sandboxes: crate::sandbox::RepoSandboxes,
    busy: Option<String>,
    log: Vec<String>,
    tx: crate::host::Sender<CleanupEvent>,
    rx: Receiver<CleanupEvent>,
}

enum CleanupEvent {
    Loaded(Result<Vec<git::WorktreeHealth>, String>),
    Sandboxes(Result<crate::sandbox::RepoSandboxes, String>),
    Removed(PathBuf, Result<(), String>),
    SandboxRemoved(String, Result<(), String>),
    Finished(String),
}

/// A status change, kept so `wait` can answer "what happened since cursor N".
struct StatusEvent {
    seq: u64,
    session: String,
    title: String,
    status: AgentStatus,
    at: u64,
    plan: Option<String>,
    task: Option<String>,
    /// Set for a `atomics_report` from the agent: (status, summary, task, agent).
    report: Option<(String, String, Option<String>, String)>,
    /// The pending request the event is about, with its id (`approval_json`).
    approval: Option<serde_json::Value>,
    findings: Option<Vec<atomics_core::heartbeat::Finding>>,
    /// Set when someone changed a linked ticket in its system.
    ticket: Option<serde_json::Value>,
    /// Set when the user applied or rejected a proposed config change.
    config: Option<serde_json::Value>,
    /// A plan milestone, message delivery or startup action.
    change: Option<&'static str>,
}

impl StatusEvent {
    /// What `wait` matches on: the agent's status, "reported", "heartbeat", "ticket", "config" or "plan".
    fn kind(&self) -> &str {
        if self.findings.is_some() {
            "heartbeat"
        } else if self.ticket.is_some() {
            "ticket"
        } else if self.config.is_some() {
            "config"
        } else if self.change == Some("message_delivered") {
            "delivery"
        } else if self.change == Some(sessions::CODEX_OPENED_RESTRICTED) {
            "startup"
        } else if self.change.is_some() {
            "plan"
        } else if self.report.is_some() {
            "reported"
        } else {
            self.status.label()
        }
    }

    fn to_json(&self) -> serde_json::Value {
        let mut value = json!({ "seq": self.seq, "session": self.session, "title": self.title, "status": self.kind(), "at": self.at });
        value["plan"] = json!(self.plan);
        value["task"] = json!(self.task);
        if let Some((status, summary, task, agent)) = &self.report {
            value["report"] = json!({ "status": status, "summary": summary, "task": task,
                "data_notice": plan::REPORT_DATA_NOTICE, "provenance": plan::agent_provenance("report", task.as_deref(), agent, self.at) });
        }
        if let Some(findings) = &self.findings {
            value["findings"] = json!(findings);
        }
        if let Some(ticket) = &self.ticket {
            value["ticket"] = ticket.clone();
        }
        if let Some(config) = &self.config {
            value["config"] = config.clone();
        }
        if let Some(change) = self.change {
            value["change"] = json!(change);
            if change == "message_delivered" {
                value["sent"] = json!(true);
            }
        }
        if let Some(request) = &self.approval {
            value["approval"] = request.clone();
        }
        value
    }
}

/// A `wait` request held until a matching event or its deadline.
struct Waiter {
    sessions: Vec<String>,
    statuses: Vec<String>,
    after: u64,
    filtered: bool,
    compact: bool,
    full_sessions: bool,
    deadline: Instant,
    reply: Sender<ControlOutcome>,
    /// The chief that waits, by its session: it hears of its own boards.
    chief: Option<String>,
}

impl Waiter {
    fn matches(&self, event: &StatusEvent) -> bool {
        (event.findings.is_some()
            || event.ticket.is_some()
            || event.config.is_some()
            || event.kind() == "plan"
            || self.sessions.is_empty()
            || self.sessions.contains(&event.session))
            && self.statuses.iter().any(|status| status == event.kind())
    }
}

struct QuickOpen {
    query: String,
    selected: usize,
    focus: bool,
}

/// Push-to-talk: recording from the microphone, then waiting for the transcript.
enum Voice {
    Idle,
    Opening(Arc<AtomicBool>),
    Recording(Recorder),
    Transcribing,
}

enum VoiceEvent {
    Opened(Arc<AtomicBool>, Result<Recorder, String>),
    Transcript(Result<String, String>),
}

struct Screenshot {
    path: PathBuf,
    at: f64,
    requested: bool,
    done: Arc<AtomicBool>,
}

/// The host's native model and services. The desktop borrows the model to read
/// content and publish view hints; runtime effects run through its action queue.
/// Drafts, selections, dialogs, terminal painting and microphone capture are client-owned.
pub(crate) struct State {
    attachments: OnceLock<Arc<attachments::Service>>,
    pending_receipts: Vec<attachments::PendingReceipt>,
    pub(crate) trace_writes: Vec<Box<dyn FnOnce() + Send>>,
    trace_loads: Vec<trace::TraceLoad>,
    /// What each chief writes, by its session.
    chief_transcripts: HashMap<String, trace::ChiefTranscript>,
    /// The desktop's window, or none in the headless host.
    window: crate::host::Window,
    /// The protocol server and rendezvous as the host started them, for the top bar and ctl.
    remote: crate::host::RemoteView,
    folder_cache: Vec<atomics_core::projection::FolderInfo>,
    /// The config as settings show it, with whether the hooks and the Copy policy are installed: read from disk at
    /// most once a second (reload_config clears it), not on each runtime pass, which every keystroke wakes.
    management_config: std::sync::OnceLock<(serde_json::Value, bool, Option<String>)>,
    /// When the settings document was last made anew.
    management_read: Instant,
    /// What the window's frame reads of the state many times over, each taken once. Only while one is drawn.
    shown: std::cell::RefCell<backend::Shown>,
    /// What [`State::coordination_shown`] said of each project, and when.
    coordination_kept: std::cell::RefCell<HashMap<Option<PathBuf>, (Instant, atomics_core::config::CoordinationMode)>>,
    drawing: bool,
    /// Counts up with every pass that changed what the window shows.
    view_revision: u64,
    /// Counts up with every pass that published something else than the one before.
    published: Arc<std::sync::atomic::AtomicU64>,
    credential_status: serde_json::Value,
    credential_busy: bool,
    /// `[remote]` as `atomics host --remote-port` set it, applied over every config load.
    remote_port: Option<u16>,
    wake: crate::host::Wake,
    control_tx: crate::host::Sender<ControlMessage>,
    client_commands: Vec<ControlRequest>,
    client_events: Vec<ClientEvent>,
    action_tx: crate::host::Sender<commands::Action>,
    action_rx: Receiver<commands::Action>,
    config: Config,
    config_path: PathBuf,
    config_stamp: [Option<u64>; 3],
    repo_workflows: HashMap<PathBuf, atomics_core::repo_workflow::RepoWorkflow>,
    /// The project each folder belongs to, asked of git once per folder.
    project_roots: HashMap<PathBuf, PathBuf>,
    config_checked: Instant,
    /// Why the config no longer loads; the last good one stays in effect.
    config_error: Option<String>,
    /// What the loaded config asks for that cannot work (a `[github]` entry, a shortcut clash);
    /// the rest of it applies.
    config_problems: Option<String>,
    /// What the theme files or `[theme]` could not apply; the rest of the theme still does.
    theme_error: Option<String>,
    /// This machine's config.d file picks a theme, which wins over config.toml's.
    host_theme: bool,
    /// What Settings offers to pick a theme from; read with `host_theme`.
    themes: atomics_core::projection::ThemesInfo,
    theme_chief: Option<ChiefAgent>,
    theme_preview: bool,
    /// The theme as resolved: what terminals answer and the highlighter draws with. Each change is a new
    /// `Arc`, which tells clients to make their palette again.
    theme: Arc<Theme>,
    highlighter: Arc<Highlighter>,
    sessions: Vec<Session>,
    previews: crate::preview::Catalog,
    pub(crate) machine: crate::machine::Collector,
    chief_providers: Vec<atomics_core::projection::ChiefProvider>,
    chief_probe_at: Option<Instant>,
    chief_switch: Option<chief_provider::Switch>,
    chief_masks: atomics_core::tickets::Cleaner,
    codex_versions: HashMap<String, CodexVersion>,
    pending_codex: Vec<(AgentLaunch, CodexVersion)>,
    cli_hook_versions: HashMap<(ChiefAgent, String), CodexVersion>,
    pending_cli_hooks: Vec<(AgentLaunch, ChiefAgent, CodexVersion)>,
    /// The `sbx` program sandboxed agents run with.
    sbx: String,
    sandbox_usage: crate::sandbox_usage::Sampler,
    /// The credential relay sandboxed Claude agents reach the Claude subscription through.
    relay: Arc<crate::relay::Service>,
    /// MCP connections: what sbx and the imported definitions say, and the work under way.
    connections: connections::Connections,
    /// The GitHub counter and controls: what the API last said, sign-in and actions under way.
    github: github::Github,
    publishing: publish::Jobs,
    lifecycle_jobs: Vec<crate::lifecycle::Job>,
    /// Closed plans' worktrees whose removal waits for the processes still using them; kept on disk.
    deferred_cleanup: Vec<crate::lifecycle::Deferred>,
    /// When they were last checked, and whether a check is under way.
    deferred_checked: Option<Instant>,
    deferred_checking: Arc<AtomicBool>,
    /// The plan whose cleanup is closing its sessions, and covers their worktrees itself.
    cleaning_plan: Option<String>,
    startup_cleanup: Option<std::thread::JoinHandle<()>>,
    shutting_down: bool,
    sandbox_check: Option<Receiver<(Vec<String>, Vec<atomics_core::projection::SetupStep>)>>,
    sandbox_lines: Vec<String>,
    sandbox_steps: Vec<atomics_core::projection::SetupStep>,
    programs_check: Option<Receiver<setup_screen::ProgramsChecked>>,
    setup_programs: Vec<atomics_core::projection::SetupProgram>,
    /// Azure's CLI, once it has been looked for.
    setup_azure: crate::relay::azure::Status,
    setup_azure_install: Option<String>,
    setup_job: Option<setup_screen::RunningSetup>,
    simple_setup: crate::vm::simple::State,
    setup_failure: Option<atomics_core::projection::SetupFailure>,
    /// A step finished while a look was under way, whose answer may be from before it.
    setup_look_again: bool,
    /// This program runs from outside where it belongs: from there, and where it would go.
    install_offer: Option<(PathBuf, PathBuf)>,
    /// The folder ATOMICS started in is in a repository, so that its welcome starts agents there.
    launch_project: bool,
    /// A person's start that could not get a sandbox, until they say what to do.
    start_choice: Option<setup_screen::PendingStart>,
    /// The next launch comes from a person pressing Start, and so may ask them about it.
    interactive_start: bool,
    /// The id the next launch takes, when free: a resumed session keeps the one it had.
    next_session_id: Option<String>,
    /// The thread of the chief being started; the one in front without it.
    next_chief_thread: Option<String>,
    /// The chief session the control request being carried out came from.
    control_caller: Option<String>,
    /// Why ATOMICS restarted, while the sessions it ran then are resumed: each agent is told.
    restart_note: Option<String>,
    /// Sandboxed launches waiting for their sandbox, and their ref guard with what its first check found.
    pending_sandbox: Vec<(AgentLaunch, Receiver<Prepared>)>,
    ref_checks: crate::ref_guard::Checks,
    identity_updates: crate::ref_guard::Checks,
    active: Option<String>,
    diff_open: bool,
    /// Worktree picked in the sidebar without an agent; the diff otherwise follows the active session.
    diff_root: Option<PathBuf>,
    diffs: HashMap<PathBuf, DiffData>,
    /// Folders the window asked the diff of while there was none: the next pass reads them.
    diffs_wanted: std::cell::RefCell<HashSet<PathBuf>>,
    /// Chief-only, reduced MCP history. Never contains raw tool responses.
    traces: HashMap<String, Arc<atomics_core::trace::TraceLog>>,
    trace_projections: Option<Arc<atomics_core::projection::Projections>>,
    chief_view_masks: std::cell::RefCell<chief_provider::ChiefViewMasks>,
    /// The plans the last projection snapshot took, kept so an unchanged plan is not copied again on the next pass.
    plan_snapshots: std::cell::RefCell<projection::KeptPlans>,
    chief_mask_epoch: u64,
    running_chiefs: HashMap<String, restart::RunningChief>,
    past_turns: std::cell::RefCell<backend::PastTurns>,
    past_calls: std::cell::RefCell<backend::PastCalls>,
    worker: DiffWorker,
    hub: Arc<Mutex<Hub>>,
    hook_rx: Receiver<ipc::IncomingHook>,
    usage: crate::usage::UsagePoller,
    /// Account usage that sandboxed agents saw, read back from their VMs.
    sandbox_pull: crate::usage::SandboxPull,
    /// The ATOMICS VM on a Mac with its bundle installed, for the top bar (`vm.rs`).
    vm: Option<crate::vm::Monitor>,
    control_rx: Receiver<ControlMessage>,
    /// Mutations from protocol clients, carried out in turn with everything else (`mutations.rs`).
    op_tx: crate::host::Sender<crate::protocol::OpRequest>,
    op_rx: Receiver<crate::protocol::OpRequest>,
    /// The operation journal: in memory, or in a file while the protocol server runs.
    ops: crate::protocol::journal::Journal,
    in_flight: Vec<mutations::InFlight>,
    host_confirmation: Option<mutations::HostConfirmation>,
    op_replies: Vec<(crate::protocol::OpReply, String, atomics_core::ops::Outcome)>,
    /// How approvals ended lately, newest last: for a late decision and `approval_resolved`.
    resolved: std::collections::VecDeque<(String, Disposition)>,
    hook_error: Option<String>,
    hook_socket: Option<ipc::SocketGuard>,
    /// Machine-wide limits for the agents' heavy work.
    pub(crate) governor: Arc<Governor>,
    /// Compiler job pool every agent inherits; None when this instance does not own the socket.
    jobserver: Option<Arc<Jobserver>>,
    /// Account usage and governor state published to every client.
    resources: atomics_core::projection::ResourceInfo,
    resources_checked: Instant,
    build_caches: build_cache::Caches,
    /// What the update check found, and an update under way.
    update: update::Updates,
    busy_checked: Instant,
    output_delay: Option<Duration>,
    approvals_checked: Instant,
    needs_input_checked: Instant,
    store: Store,
    dismissed: HashSet<String>,
    /// Main checkouts of the open projects (plus `repos` from the config).
    repos: Vec<PathBuf>,
    open_projects: Vec<PathBuf>,
    workspace: Option<String>,
    /// The saved workspaces, by name, as last read: the host's state lists them for every client.
    workspace_names: Vec<String>,
    workspace_projects: std::collections::BTreeMap<String, Vec<PathBuf>>,
    /// Worktree folder → its project's main checkout.
    worktree_project: HashMap<PathBuf, PathBuf>,
    git_identities: HashMap<PathBuf, atomics_core::identity::Identity>,
    identity_worktrees: HashSet<PathBuf>,
    title: String,
    /// Diff/editor width set by dragging the divider.
    /// Side by side or unified, picked in the diff header; wins over the config until ATOMICS quits.
    cleanup: Option<Cleanup>,
    plan_cleanup: Option<plan_cleanup::PlanCleanup>,
    panel: PanelMode,
    editors: HashMap<PathBuf, Terminal>,
    editor_files: HashMap<PathBuf, String>,
    parked_editors: HashMap<(PathBuf, Option<String>), Terminal>,
    editor_workspace: Option<tempfile::TempDir>,
    /// Why the editor of a worktree could not start, until it starts: shown in every client's editor panel.
    editor_errors: HashMap<PathBuf, String>,
    events: Vec<StatusEvent>,
    event_seq: u64,
    last_status: HashMap<String, AgentStatus>,
    waiters: Vec<Waiter>,
    heartbeat: heartbeat::Heartbeat,
    agent_cleanup: agent_cleanup::Checks,
    /// Events already summarized in the last automatic chief wake.
    /// Up to which event each chief was woken, by its session.
    chief_wake_cursors: HashMap<String, u64>,
    /// The heartbeat findings each chief's wakes have told it of, by its session: one is not told again until it
    /// changes or gets worse.
    chief_told: HashMap<String, Vec<atomics_core::heartbeat::Finding>>,
    /// The last event each chief was told of, or could have been since it runs.
    chief_heard: HashMap<String, u64>,
    /// Up to which event resting threads were woken for an approval.
    thread_wake_cursor: u64,
    tickets: tickets::Tickets,
    plans: Vec<Plan>,
    selected_plan: usize,
    changed_plans: HashSet<String>,
    /// The project tab on screen; `None` shows every project.
    view: Option<PathBuf>,
    plan_view: bool,
    /// The Ungrouped tab is on screen: every session outside a plan.
    ungrouped: bool,
    /// The chief is shown, either floating or docked (otherwise only the pill).
    chief_open: bool,
    /// `[chief] autostart` waits for the first background tick, after a restart's sessions resume.
    chief_autostart: bool,
    worktree_tx: crate::host::Sender<(String, Result<PreparedWorktree, String>, Launch, PathBuf)>,
    worktree_rx: Receiver<(String, Result<PreparedWorktree, String>, Launch, PathBuf)>,
    creating: Vec<(PathBuf, String, PathBuf)>,
    integrate_tx: crate::host::Sender<Integrated>,
    integrate_rx: Receiver<Integrated>,
    /// Tasks being merged into the integration branch.
    integrating: HashSet<(String, String)>,
    landing: HashMap<String, serde_json::Value>,
    integration_check_tx: crate::host::Sender<CheckedIntegration>,
    integration_check_rx: Receiver<CheckedIntegration>,
    /// Readiness checks running, each with its id and the time it counts as failed by.
    integration_checks: HashMap<(String, String), (u64, Instant)>,
    integration_check_id: u64,
    integration_checked: HashMap<(String, String), (u64, String, Task)>,
    integration_retries: HashMap<(String, String), Instant>,
    /// Why the last check of a task could not tell whether it is integrated.
    integration_problems: HashMap<(String, String), String>,
    identity_context:
        Option<(atomics_core::identity::IdentityConfig, Option<atomics_core::identity::Identity>, Vec<PathBuf>)>,
    dispatch_waiters: Vec<DispatchWaiter>,
    integration_dirty: Arc<AtomicBool>,
    integration_revision: u64,
    worktrees: Vec<WorktreeEntry>,
    worktrees_at: Option<Instant>,
    /// Repositories covered by the most recent worktree/identity refresh.
    worktrees_listed_repos: HashSet<PathBuf>,
    /// The worktrees of each repository, being listed off the UI thread: git can be made to wait.
    worktree_listing: Option<Receiver<ListedWorktrees>>,
    /// Non-repo working folder whose repositories were opened on launch (e.g. `~/work`).
    working_folder: Option<PathBuf>,
    /// Background repository discovery for a non-repo launch folder or `atomics <folder>`.
    project_discovery: Option<projects::PendingDiscovery>,
    /// Whether a bare start in `launch_dir` may discover the repositories beneath it ([`Options::discover_launch_folder`]).
    discover_launch_dir: bool,
    /// Restoring a restart and the chief's autostart wait for initial project discovery, so the
    /// workspace's `[chief]` and `[tickets]` apply to them.
    startup_after_discovery: bool,
    /// Keys sent to Copilot and Cursor menus, until their menus close.
    cli_answers: Vec<approvals::CliAnswer>,
    folder_trust_answers: Vec<approvals::FolderTrustAnswer>,
    focus_terminal: Option<String>,
    last_layout: Option<Layout>,
    watcher: Option<Watcher>,
    watch_tx: crate::host::Sender<PathBuf>,
    watch_rx: Receiver<PathBuf>,
    toast: Option<(String, Instant)>,
    /// A link the launch was given, or macOS delivered, opened once the ticket state is known.
    pending_link: Option<crate::open_link::Incoming>,
    /// When the pending link was first seen waiting; one waiting too long is dropped with a toast.
    pending_link_since: Option<Instant>,
    /// Text for the chief's prompt that is typed but never sent, once the chief is up.
    chief_draft: Option<String>,
    pending_open: Vec<(String, PathBuf)>,
    resume: Vec<SessionRecord>,
    restarting: bool,
    restart_event: Option<serde_json::Value>,
    /// The chiefs that were told of it.
    restart_told: HashSet<String>,
    restart_layout: Option<atomics_core::store::RestartState>,
    plan_edit_open: bool,
    pending_questions: HashSet<String>,
    /// Config changes proposed through the tools, waiting for the user, oldest first.
    proposals: Vec<selfconfig::Pending>,
    proposal_seq: u64,
    desktop_split: Option<f32>,
    desktop_diff_split: Option<DiffSplit>,
    launch_dir: PathBuf,
    /// The layout each client last sent a message from, by who sent it, and when (seconds): `atomics_list` says it.
    client_modes: std::collections::BTreeMap<String, (UiMode, u64)>,
}

/// Native effects delivered to the desktop; these never drive runtime progress.
enum ClientEvent {
    PullRequest(String),
    ApprovalDecided {
        session: String,
        approval: String,
    },
    Cleanup {
        preselect: Option<PathBuf>,
    },
    PlanCleanup,
    PlanCleanupPreview(Vec<(PathBuf, String)>),
    OpenFile {
        root: PathBuf,
        path: String,
        whole_file: bool,
    },
    Edit {
        root: PathBuf,
        path: Option<String>,
    },
    Screenshot {
        path: String,
        reply: Sender<ControlOutcome>,
    },
    VoiceFailed {
        text: String,
        error: String,
    },
    ConfigChanged,
    Viewport(egui::ViewportCommand),
    /// A debug build's synthetic pointer (`ControlRequest::Pointer`).
    Pointer {
        at: egui::Pos2,
        click: bool,
        press: bool,
    },
    /// Open or close the Settings menu, for `show_settings`.
    ShowSettings(bool),
}

/// View data belongs to the desktop, never to the runtime scheduler.
struct Client {
    /// The view state the draw code in atomics-ui keeps; the fields below are the desktop's own.
    ui: atomics_ui::Client,
    ctx: egui::Context,
    /// The host's theme in egui colors and fonts, with the theme it was made from.
    palette_cache: std::cell::RefCell<Option<(Arc<Theme>, Arc<Palette>)>>,
    project_picker: Option<PathBuf>,
    cleanup_open: bool,
    cleanup_selected: HashSet<PathBuf>,
    /// Orphaned sandboxes picked for removal in the clean-up dialog.
    cleanup_sandboxes: HashSet<String>,
    cleanup_delete_branches: bool,
    plan_cleanup_open: bool,
    plan_cleanup_selected: HashSet<(PathBuf, String)>,
    terminal_views: HashMap<egui::Id, TerminalView>,
    new_dialog: Option<NewDialog>,
    rename: Option<Rename>,
    quick_open: Option<QuickOpen>,
    voice: Voice,
    /// The GitHub modal's selection and confirmation, and the pull request diff's view state.
    github: github::GithubUi,
    /// Settings → Connections' fields for adding a remote server.
    #[cfg(test)]
    connection_name: String,
    #[cfg(test)]
    connection_url: String,
    /// Open or close the Settings menu on the next frame.
    show_settings: Option<bool>,
    /// Nothing had the keyboard when the last frame ended: an Escape now is no field's or terminal's.
    keyboard_idle: bool,
    voice_tx: Sender<VoiceEvent>,
    voice_rx: Receiver<VoiceEvent>,
    screenshot: Option<Screenshot>,
    /// A debug build's synthetic pointer: one batch of events per frame, and whether its button is still down.
    pointer: (std::collections::VecDeque<Vec<egui::Event>>, bool),
}

impl Client {
    /// `theme` in egui colors and fonts, made again only when the host's theme changed.
    fn palette(&self, theme: &Arc<Theme>) -> Arc<Palette> {
        let mut made = self.palette_cache.borrow_mut();
        match &*made {
            Some((made_from, palette)) if Arc::ptr_eq(made_from, theme) => palette.clone(),
            _ => {
                let palette = Arc::new(theme.palette());
                *made = Some((theme.clone(), palette.clone()));
                palette
            }
        }
    }

    fn new(ctx: &egui::Context, options: &mut Options, icon: &egui::IconData) -> Self {
        let (voice_tx, voice_rx) = std::sync::mpsc::channel();
        Self {
            ui: atomics_ui::Client {
                icon: Some(ctx.load_texture("atomisk", egui::ColorImage::from(icon), egui::TextureOptions::LINEAR)),
                ..Default::default()
            },
            ctx: ctx.clone(),
            palette_cache: Default::default(),
            project_picker: None,
            cleanup_open: false,
            cleanup_selected: HashSet::new(),
            cleanup_sandboxes: HashSet::new(),
            cleanup_delete_branches: true,
            plan_cleanup_open: false,
            plan_cleanup_selected: HashSet::new(),
            terminal_views: HashMap::new(),
            new_dialog: None,
            rename: None,
            quick_open: None,
            voice: Voice::Idle,
            github: github::GithubUi::default(),
            #[cfg(test)]
            connection_name: String::new(),
            #[cfg(test)]
            connection_url: String::new(),
            show_settings: None,
            keyboard_idle: false,
            voice_tx,
            voice_rx,
            screenshot: options.screenshot.take().map(|path| Screenshot {
                path,
                at: options.screenshot_delay as f64,
                requested: false,
                done: Arc::new(AtomicBool::new(false)),
            }),
            pointer: Default::default(),
        }
    }
}

/// The desktop's code names the fields that moved to atomics-ui as before.
impl std::ops::Deref for Client {
    type Target = atomics_ui::Client;
    fn deref(&self) -> &atomics_ui::Client {
        &self.ui
    }
}
impl std::ops::DerefMut for Client {
    fn deref_mut(&mut self) -> &mut atomics_ui::Client {
        &mut self.ui
    }
}

/// A short-lived desktop borrow. What the user asks for is a [`Command`](atomics_ui::Command), carried out
/// by [`Desktop::send`]. It is also the shim between the draw code that moved to atomics-ui and the host's
/// model: [`Desktop::draw`] runs that code over the in-process [`Backend`] and then sends the commands it
/// recorded.
struct Desktop<'a> {
    runtime: &'a mut State,
    client: &'a mut Client,
}

impl Desktop<'_> {
    /// The window's own choice of simple or full, kept with its other state so that it opens that way again. The
    /// host's `[ui] mode` stays as it is.
    fn remember_mode(&mut self) {
        let folds = self.client.ui.folds.names();
        if self.client.ui.mode != self.runtime.store.ui_mode || folds != self.runtime.store.sidebar_open {
            self.runtime.store.ui_mode = self.client.ui.mode;
            self.runtime.store.sidebar_open = folds;
            // Saved on the runtime's thread: the store takes a while to serialise.
            self.runtime.post(|state| {
                if let Err(error) = state.store.save_later(&paths::store_file()) {
                    eprintln!("atomics: could not remember the layout: {error}");
                }
            });
        }
    }

    /// The colors and fonts to draw with: the host's theme, as this client's palette.
    fn palette(&self) -> Arc<Palette> {
        self.client.palette(&self.runtime.theme)
    }
}

impl std::ops::Deref for Desktop<'_> {
    type Target = State;
    fn deref(&self) -> &State {
        self.runtime
    }
}
impl std::ops::DerefMut for Desktop<'_> {
    fn deref_mut(&mut self) -> &mut State {
        self.runtime
    }
}

pub struct App {
    frame_stats: Option<crate::client::frame_stats::FrameStats>,
    client: Client,
    host: HostSlot,
    replies: Vec<(bool, Receiver<ControlOutcome>)>,
    /// The state, from a frame's input until it is drawn.
    turn: Option<crate::host::Turn>,
    held: held::Held,
    quitting: Option<Quit>,
    /// A folder dialog is open.
    picking: Arc<AtomicBool>,
    /// The revision the last frame showed, where that frame changed nothing.
    drawn: Option<u64>,
}

/// The host stops on a thread of its own, and then the window closes.
enum Quit {
    Stopping(Receiver<()>),
    Stopped,
}

/// The host, until the window hands it to the thread that stops it.
struct HostSlot(Option<crate::host::Host>);

impl std::ops::Deref for HostSlot {
    type Target = crate::host::Host;
    fn deref(&self) -> &crate::host::Host {
        self.0.as_ref().expect("the host runs until the window quits")
    }
}

impl std::ops::DerefMut for HostSlot {
    fn deref_mut(&mut self) -> &mut crate::host::Host {
        self.0.as_mut().expect("the host runs until the window quits")
    }
}

/// How old the settings document may be while no settings file changes.
const MANAGEMENT_AGE: Duration = Duration::from_secs(5);
/// How long frames keep what one of them read where nothing says it changed.
const SHOWN_AGE: Duration = Duration::from_millis(250);

/// Whether the host may have something to do after `event`. The pointer only moving changes nothing it holds, and may
/// move a thousand times a second; what a drag does goes to the host as a command, which wakes it itself.
fn reaches_the_host(event: &egui::Event) -> bool {
    !matches!(event, egui::Event::PointerMoved(_) | egui::Event::MouseMoved(_) | egui::Event::PointerGone)
}

/// Where a picked folder goes; `None` when nothing was picked.
type Picked = Box<dyn FnOnce(Option<PathBuf>) + Send>;

impl App {
    fn with(client: Client, host: crate::host::Host) -> Self {
        Self {
            client,
            host: HostSlot(Some(host)),
            replies: Vec::new(),
            frame_stats: crate::client::frame_stats::FrameStats::from_env(),
            turn: None,
            held: Default::default(),
            quitting: None,
            picking: Default::default(),
            drawn: None,
        }
    }

    /// Draws the window with this frame's state, which it has from [`App::frame_input`]; a test that draws on its own
    /// waits for one.
    fn ui_with_picker(&mut self, ui: &mut egui::Ui, pick: impl FnOnce(PathBuf, Picked)) {
        let mut state = self.turn.take().unwrap_or_else(|| self.host.wait_turn());
        let revision = state.window_revision();
        let shown = state.shown.get_mut();
        if self.drawn != Some(revision) || shown.taken.elapsed() >= SHOWN_AGE {
            *shown = shown.next();
        }
        state.drawing = true;
        Desktop { runtime: &mut state, client: &mut self.client }.paint(ui);
        state.drawing = false;
        if !state.restarting {
            self.held.drawn(ui.ctx());
        }
        if state.sessions.iter().any(|s| s.status == AgentStatus::Working)
            || matches!(self.client.voice, Voice::Recording(_))
        {
            ui.ctx().request_repaint_after(PULSE_STEP);
        }
        let commands = std::mem::take(&mut state.client_commands);
        let told = ui.input(|input| input.events.iter().any(reaches_the_host));
        self.drawn = (!told && commands.is_empty()).then_some(revision);
        let actions = state.action_tx.clone();
        // egui draws a discarded pass again at once, for the same frame.
        if ui.ctx().will_discard() {
            self.turn = Some(state);
        } else {
            drop(state);
        }
        for command in commands {
            let start = matches!(command, ControlRequest::Start { .. });
            self.replies.push((start, self.host.command(command)));
        }
        if told {
            self.host.wake();
        }
        // A native dialog may stay open for minutes: neither the runtime nor the window waits for it.
        if let Some(start) = self.client.project_picker.take() {
            let picked = move |root: Option<PathBuf>| {
                if let Some(root) = root {
                    let _ = actions.send(Box::new(move |state| state.open_project(&root)));
                }
            };
            pick(start, Box::new(picked));
        }
    }

    /// Before egui sees a frame's input: whether the frame has the state ([`held`]).
    fn frame_input(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        if let Some(events) = self.client.pointer.0.pop_front() {
            raw.events.extend(events);
            ctx.request_repaint();
        }
        // Never kept past its frame.
        self.turn = None;
        let wait = self.held.wait();
        self.turn = self.host.0.as_ref().and_then(|host| host.turn(wait));
        if let Some(state) = self.turn.as_ref().filter(|_| !raw.events.is_empty()) {
            state.window().touched();
        }
        self.held.input(ctx, raw, self.turn.is_some());
    }

    fn frame_logic(&mut self, ctx: &egui::Context) {
        let drawn = self.held.begin(ctx);
        self.quit(ctx);
        let Some(mut state) = self.turn.take() else { return };
        self.replies.retain(|(start, reply)| match reply.try_recv() {
            Ok(ControlOutcome::Done(response)) => {
                Desktop { runtime: &mut state, client: &mut self.client }.control_reply(*start, response);
                false
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => true,
            _ => false,
        });
        Desktop { runtime: &mut state, client: &mut self.client }.client_logic(ctx);
        // A window that is not shown runs no `ui`, which is where the turn ends.
        if drawn {
            self.turn = Some(state);
        }
    }

    fn frame_ui(&mut self, ui: &mut egui::Ui) {
        if self.turn.is_none() {
            let closing = self.quitting.is_some().then_some("Closing ATOMICS…");
            self.held.paint(ui.ctx(), &self.client.ui.palette, closing);
            return;
        }
        let picking = self.picking.clone();
        self.ui_with_picker(ui, |start, picked| {
            if picking.swap(true, Ordering::AcqRel) {
                return;
            }
            // Made on this thread, which macOS requires, and waited for on another.
            let dialog = rfd::AsyncFileDialog::new().set_title("Open project").set_directory(start).pick_folder();
            std::thread::spawn(move || {
                picked(async_io::block_on(dialog).map(|folder| folder.path().to_path_buf()));
                picking.store(false, Ordering::Release);
            });
        });
    }

    /// Quitting stops the runtime, the agents and their sandboxes, which can take a while: on a thread of its own,
    /// while the window goes on answering. It closes when that is done.
    fn quit(&mut self, ctx: &egui::Context) {
        if let Some(Quit::Stopping(done)) = &self.quitting
            && !matches!(done.try_recv(), Err(std::sync::mpsc::TryRecvError::Empty))
        {
            self.quitting = Some(Quit::Stopped);
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            ctx.request_repaint();
        }
        if !ctx.input(|i| i.viewport().close_requested()) || matches!(self.quitting, Some(Quit::Stopped)) {
            return;
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
        self.turn = None;
        let Some(mut host) = self.host.0.take() else { return };
        let (done, stopped) = std::sync::mpsc::channel();
        self.quitting = Some(Quit::Stopping(stopped));
        let window = ctx.clone();
        std::thread::spawn(move || {
            host.stop();
            host.state().shutdown();
            drop(host);
            let _ = done.send(());
            window.request_repaint();
        });
    }

    pub fn new(cc: &eframe::CreationContext<'_>, mut options: Options, icon: &egui::IconData) -> Self {
        #[cfg(target_os = "macos")]
        crate::open_link::macos::wake_with(&cc.egui_ctx);
        let mut client = Client::new(&cc.egui_ctx, &mut options, icon);
        let state = State::new(cc, options, icon);
        // The window's own choice of simple or full, as it last made it.
        client.ui.mode = state.store.ui_mode;
        client.ui.folds = atomics_ui::Folds::from_names(&state.store.sidebar_open);
        Self::with(client, state.into_host())
    }
}

impl eframe::App for App {
    fn raw_input_hook(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        self.frame_input(ctx, raw);
    }

    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if let Some(stats) = &mut self.frame_stats {
            stats.begin(Instant::now());
        }
        self.frame_logic(ctx);
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.frame_ui(ui);
        if let Some(stats) = &mut self.frame_stats {
            stats.end(Instant::now());
        }
    }

    /// The window is gone. What stops the host has usually finished by now; a platform that ends without asking the
    /// window to close has not started it.
    fn on_exit(&mut self) {
        self.turn = None;
        if let Some(Quit::Stopping(done)) = self.quitting.take() {
            let _ = done.recv();
        }
        if let Some(mut host) = self.host.0.take() {
            host.stop();
            host.state().shutdown();
        }
    }
}

impl Drop for State {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// The desktop's window as the runtime sees it. egui stays in the desktop: the runtime only
/// asks for repaints, focus and the window's size through [`crate::host::Surface`].
impl crate::host::Surface for egui::Context {
    fn repaint(&self) {
        self.request_repaint();
    }

    fn repaint_after(&self, delay: Duration) {
        self.request_repaint_after(delay);
    }

    fn raise(&self) {
        self.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
        self.send_viewport_cmd(egui::ViewportCommand::Focus);
    }

    fn viewport(&self) -> crate::host::Viewport {
        self.input(|input| {
            let content = input.content_rect().size();
            let viewport = input.viewport();
            crate::host::Viewport {
                content: [content.x, content.y],
                monitor: viewport.monitor_size.map(|size| [size.x, size.y]),
                inner: viewport.inner_rect.map(|rect| [rect.width(), rect.height()]),
                maximized: viewport.maximized.unwrap_or(false),
            }
        })
    }
}

impl State {
    pub(crate) fn into_host(self) -> crate::host::Host {
        let (wake, commands) = (self.wake.clone(), self.control_tx.clone());
        crate::host::Host::start(self, wake, commands)
    }

    /// The desktop's model: its egui window attached and the theme applied to it.
    pub fn new(cc: &eframe::CreationContext<'_>, options: Options, _icon: &egui::IconData) -> State {
        let state = State::build(options, crate::host::Window::attach(cc.egui_ctx.clone()));
        state.theme.palette().apply(&cc.egui_ctx, &SystemFonts);
        state
    }

    /// The runtime model and its services, with `window` attached or (headless) none. Nothing here
    /// needs egui, a display or a GPU.
    pub(crate) fn build(options: Options, window: crate::host::Window) -> State {
        std::thread::spawn(|| LazyLock::force(&SHELL_PATH));
        // Before any git runs in a folder a sandbox has worked in. Records of sandboxes that are gone go after.
        let pin_error = crate::sandbox::load_owned_pins(&paths::atomics_home()).err();
        // Before any project opens: on a Mac that is the VM's client, a folder the VM can write is never one.
        crate::vm::distrust_writable_shares();
        let sbx = if cfg!(test) { "/nonexistent/atomics-test-sbx" } else { "sbx" };
        if !cfg!(test) {
            git::set_transport_mount_inventory(|| crate::sandbox::writable_mounts("sbx"));
        }
        let config_path = paths::config_file();
        // No config yet is a first run, and it stays one until the setup screen is finished or skipped. A config someone
        // named belongs to a test, a QA instance or a managed host, whose runs nobody sets up by hand.
        let first_run = !config_path.exists() && !paths::config_named();
        let (mut config, config_error) = match Config::load_or_create(&config_path) {
            Ok(config) => (config, None),
            Err(err) => (Config::default(), Some(format!("{err:#}"))),
        };
        with_remote_port(&mut config, options.remote_port);
        let config_problems = github::config_problems(&config);
        let (theme, theme_errors) = Theme::load(&config.theme, &theme::themes_dir(&config_path));
        let theme_error = theme_error(&theme_errors);

        let hub = Arc::new(Mutex::new(Hub::default()));
        let wake = crate::host::Wake::default();
        let (hook_tx, hook_rx) = wake.channel();
        let (control_tx, control_rx) = wake.channel();
        let (op_tx, op_rx) = wake.channel();
        let (action_tx, action_rx) = wake.channel();
        let (usage, usage_tx) = crate::usage::UsagePoller::new(window.clone());
        let sandbox_pull = crate::usage::SandboxPull::new(usage_tx.clone());
        let vm = crate::vm::Monitor::start(window.clone());
        let governor = Arc::new(Governor::new(config.resources.clone(), window.clone()));
        let channels =
            Channels { hooks: hook_tx, control: control_tx.clone(), usage: usage_tx, governor: governor.clone() };
        let (hook_socket, hook_error) = match ipc::serve(&paths::socket_path(), hub.clone(), channels, window.clone()) {
            Ok(socket) => (Some(socket), None),
            Err(error) => {
                eprintln!("atomics: the control socket is unavailable: {error:#}");
                (None, Some(format!("{error:#}")))
            }
        };
        // Only the instance that owns the socket owns the pool, so a second ATOMICS never replaces it.
        let mut notices = Vec::new();
        if let Some(error) = pin_error {
            notices.push(format!("{error:#}"));
        }
        let jobserver = match hook_error {
            Some(_) => None,
            None => {
                // Only the instance that owns the socket records its runs, so second instances stay out of the log.
                notices.extend(crate::crash::started(&paths::atomics_home()));
                // The hooks bare Codex agents get run this executable: the doctor checks Codex's trust for it.
                if let Err(error) = crate::setup::record_executable(&paths::atomics_home()) {
                    eprintln!("atomics: recording this executable for the doctor failed: {error}");
                }
                let tokens = config.resources.jobs(governor.cores);
                match (tokens > 0).then(|| Jobserver::create(&Jobserver::path_for(&paths::atomics_home()), tokens)) {
                    None => None,
                    Some(Ok(jobserver)) => {
                        let jobserver = Arc::new(jobserver);
                        jobserver.refill_when_idle();
                        Some(jobserver)
                    }
                    Some(Err(err)) => {
                        notices.push(format!("Compiler job pool unavailable: {err:#}"));
                        None
                    }
                }
            }
        };
        let (watch_tx, watch_rx) = wake.channel();
        let (worktree_tx, worktree_rx) = wake.channel();
        let (integrate_tx, integrate_rx) = wake.channel();
        let (integration_check_tx, integration_check_rx) = wake.channel();
        let launch_dir = std::env::current_dir().unwrap_or_else(|_| paths::home());
        let tickets = tickets::Tickets::new(&wake);

        let (mut plans, plan_error) = match plan::load_plans(&paths::atomics_home()) {
            Ok((plans, errors)) => {
                (plans, (!errors.is_empty()).then(|| format!("Unreadable plan files:\n{}", errors.join("\n"))))
            }
            Err(err) => (Vec::new(), Some(format!("Loading plans failed: {err:#}"))),
        };
        let selected_plan = plans.iter().position(Plan::is_open).unwrap_or_else(|| {
            // The empty board before the first plan is created is never saved.
            plans.push(Plan::default());
            plans.len() - 1
        });
        let update = update::Updates::new(&config);
        let mut app = State {
            attachments: OnceLock::new(),
            pending_receipts: Vec::new(),
            trace_writes: Vec::new(),
            trace_loads: Vec::new(),
            chief_transcripts: HashMap::new(),
            window,
            remote: crate::host::RemoteView::default(),
            folder_cache: Vec::new(),
            management_config: std::sync::OnceLock::new(),
            management_read: Instant::now(),
            shown: Default::default(),
            coordination_kept: Default::default(),
            drawing: false,
            view_revision: 0,
            published: Default::default(),
            credential_status: serde_json::Value::Null,
            credential_busy: false,
            remote_port: options.remote_port,
            wake: wake.clone(),
            control_tx,
            client_commands: Vec::new(),
            client_events: Vec::new(),
            action_tx,
            action_rx,
            highlighter: Arc::new(Highlighter::new(&theme.syntax)),
            theme: Arc::new(theme),
            config_stamp: config_fingerprints(&config_path),
            repo_workflows: HashMap::new(),
            project_roots: HashMap::new(),
            config,
            config_path,
            config_checked: Instant::now(),
            config_error,
            config_problems,
            theme_error,
            host_theme: false,
            themes: Default::default(),
            theme_chief: None,
            theme_preview: false,
            sessions: Vec::new(),
            previews: Default::default(),
            machine: Default::default(),
            chief_providers: Vec::new(),
            chief_probe_at: None,
            chief_switch: None,
            chief_masks: Default::default(),
            codex_versions: HashMap::new(),
            pending_codex: Vec::new(),
            cli_hook_versions: HashMap::new(),
            pending_cli_hooks: Vec::new(),
            // Tests never reach the sbx installed on the machine running them.
            sbx: sbx.into(),
            sandbox_check: None,
            sandbox_lines: Vec::new(),
            sandbox_steps: Vec::new(),
            programs_check: None,
            setup_programs: Vec::new(),
            setup_azure: Default::default(),
            setup_azure_install: None,
            setup_job: None,
            simple_setup: crate::vm::simple::State::load(),
            setup_failure: None,
            setup_look_again: false,
            install_offer: crate::install::offer(),
            launch_project: workspace::project_root(&launch_dir).is_ok(),
            start_choice: None,
            interactive_start: false,
            next_session_id: None,
            next_chief_thread: None,
            control_caller: None,
            restart_note: None,
            pending_sandbox: Vec::new(),
            lifecycle_jobs: Vec::new(),
            deferred_cleanup: crate::lifecycle::deferred(&paths::atomics_home()),
            deferred_checked: None,
            deferred_checking: Arc::default(),
            cleaning_plan: None,
            startup_cleanup: None,
            shutting_down: false,
            ref_checks: crate::ref_guard::Checks::new(),
            identity_updates: crate::ref_guard::Checks::new(),
            sandbox_usage: Default::default(),
            relay: Arc::new(crate::relay::Service::new(paths::atomics_home(), crate::relay::Keychain::current())),
            connections: Default::default(),
            github: Default::default(),
            publishing: Default::default(),
            active: None,
            diff_open: true,
            diff_root: None,
            diffs: HashMap::new(),
            traces: HashMap::new(),
            trace_projections: None,
            chief_view_masks: Default::default(),
            diffs_wanted: Default::default(),
            plan_snapshots: Default::default(),
            chief_mask_epoch: 0,
            running_chiefs: HashMap::new(),
            past_turns: Default::default(),
            past_calls: Default::default(),
            worker: DiffWorker::new(wake),
            hub,
            hook_rx,
            usage,
            vm,
            sandbox_pull,
            control_rx,
            op_tx,
            op_rx,
            ops: crate::protocol::journal::Journal::memory(),
            in_flight: Vec::new(),
            host_confirmation: None,
            op_replies: Vec::new(),
            resolved: Default::default(),
            hook_error,
            hook_socket,
            governor,
            jobserver,
            resources: Default::default(),
            resources_checked: Instant::now() - Duration::from_secs(10),
            build_caches: Default::default(),
            update,
            busy_checked: Instant::now(),
            output_delay: None,
            approvals_checked: Instant::now() - APPROVAL_CHECK_INTERVAL,
            needs_input_checked: Instant::now() - NEEDS_INPUT_CHECK_INTERVAL,
            store: {
                let mut store = Store::load(&paths::store_file());
                if first_run {
                    store.setup_pending = true;
                    if let Err(error) = store.save(&paths::store_file()) {
                        eprintln!("ATOMICS: could not save the first run: {error:#}");
                    }
                }
                store
            },
            dismissed: HashSet::new(),
            repos: Vec::new(),
            open_projects: Vec::new(),
            workspace: options.workspace.clone(),
            workspace_names: Vec::new(),
            workspace_projects: Default::default(),
            worktree_project: HashMap::new(),
            git_identities: HashMap::new(),
            identity_worktrees: HashSet::new(),
            title: String::new(),
            cleanup: None,
            plan_cleanup: None,
            panel: PanelMode::Diff,
            editors: HashMap::new(),
            editor_files: HashMap::new(),
            parked_editors: HashMap::new(),
            editor_workspace: None,
            editor_errors: HashMap::new(),
            events: Vec::new(),
            event_seq: 0,
            last_status: HashMap::new(),
            waiters: Vec::new(),
            heartbeat: heartbeat::Heartbeat::default(),
            chief_wake_cursors: HashMap::new(),
            chief_told: HashMap::new(),
            chief_heard: HashMap::new(),
            thread_wake_cursor: 0,
            agent_cleanup: agent_cleanup::Checks::default(),
            tickets,
            plans,
            selected_plan,
            changed_plans: HashSet::new(),
            view: None,
            plan_view: false,
            ungrouped: false,
            chief_open: false,
            chief_autostart: false,
            worktree_tx,
            worktree_rx,
            creating: Vec::new(),
            integrate_tx,
            integrate_rx,
            integrating: HashSet::new(),
            landing: HashMap::new(),
            integration_check_tx,
            integration_check_rx,
            integration_checks: HashMap::new(),
            integration_check_id: 0,
            integration_checked: HashMap::new(),
            integration_retries: HashMap::new(),
            integration_problems: HashMap::new(),
            identity_context: None,
            dispatch_waiters: Vec::new(),
            integration_dirty: Arc::new(AtomicBool::new(false)),
            integration_revision: 0,
            worktrees: Vec::new(),
            worktrees_at: None,
            worktrees_listed_repos: HashSet::new(),
            worktree_listing: None,
            working_folder: None,
            project_discovery: None,
            discover_launch_dir: options.discover_launch_folder,
            startup_after_discovery: false,
            cli_answers: Vec::new(),
            folder_trust_answers: Vec::new(),
            focus_terminal: None,
            last_layout: None,
            watcher: None,
            watch_tx,
            watch_rx,
            toast: None,
            pending_link: options.link,
            pending_link_since: None,
            chief_draft: None,
            pending_open: options.open,
            resume: Vec::new(),
            restarting: false,
            restart_event: None,
            restart_told: HashSet::new(),
            restart_layout: None,
            plan_edit_open: false,
            pending_questions: HashSet::new(),
            proposals: Vec::new(),
            proposal_seq: 0,
            desktop_split: None,
            desktop_diff_split: None,
            launch_dir,
            client_modes: Default::default(),
        };
        // The view the window's switcher showed last time; a restart's own state wins below.
        app.panel = match app.store.panel_view.as_deref() {
            Some("board") => PanelMode::Plan,
            Some("tickets") => PanelMode::Tickets,
            _ => PanelMode::Diff,
        };
        app.apply_display_theme();
        app.start_initial_projects(options.projects, options.workspace);
        app.refresh_workspace_names();
        app.apply_config();
        if app.hook_error.is_none() {
            if let Err(error) = crate::setup::remove_legacy_chief_auth() {
                notices.push(format!("Could not remove legacy Codex chief credentials: {error}"));
            }
            app.adopt_running();
            app.begin_startup_cleanup();
            app.resume_after_projects();
        }
        // One toast for everything startup has to say, so no notice hides another.
        notices.splice(0..0, options.migration_errors.iter().cloned());
        notices.extend(plan_error);
        if !notices.is_empty() {
            app.toast(notices.join("\n"));
        }
        app
    }

    fn apply_config(&mut self) {
        let saved = self.workspace.as_deref().and_then(|name| Workspace::load(name).ok());
        workspace::register_git_projects(&self.config, saved.as_ref());
        self.management_config.take();
        for index in 0..self.plans.len() {
            if self.plans[index].is_open() && self.plans[index].select_review_agent(&self.config) {
                self.save_plan(index);
            }
        }
        if !self.effective_isolation().sandbox.azure.enabled {
            self.relay.revoke_azure();
        }
        let mut hub = self.hub.lock().unwrap();
        hub.session_context = self.config.fill(&self.config.steer.session_context);
        hub.external_prefix = self.config.steer.external_prefix.clone();
        drop(hub);
        self.governor.set_config(self.config.resources.clone());
        let mut repos = self.open_projects.clone();
        for repo in &self.config.repos {
            let root = workspace::project_root(&paths::expand(repo)).unwrap_or_else(|_| paths::expand(repo));
            if !repos.contains(&root) {
                repos.push(root);
            }
        }
        self.repos = repos;
        self.reload_repo_workflows();
        self.worktrees_at = None;
        self.apply_ticket_config();
        self.refresh_worktree_identities();
    }

    fn resources_json(&self) -> serde_json::Value {
        let (running, waiting) = self.governor.snapshot();
        json!({
            "cores": self.governor.cores,
            "load": crate::governor::load_average(),
            "jobs": self.jobserver.as_ref().map(|j| j.tokens()),
            "slots": { "test": self.governor.slots(SlotClass::Test), "qa": self.governor.slots(SlotClass::Qa) },
            "running": running,
            "waiting": waiting,
            "disk": self.resources.disk,
            "cleanup": { "label": atomics_core::machine::CLEAN_BUILD_CACHES, "tool": "atomics_clean_build_caches" },
        })
    }

    fn toast(&mut self, text: impl Into<String>) {
        let text = text.into();
        // The headless host has nowhere to show a toast; its log is stderr.
        if !self.window.is_attached() {
            eprintln!("atomics host: {text}");
        }
        self.toast = Some((text, Instant::now()));
    }

    pub(crate) fn window(&self) -> &crate::host::Window {
        &self.window
    }

    /// Why the local socket could not be served, when it could not.
    pub(crate) fn hook_error(&self) -> Option<&str> {
        self.hook_error.as_deref()
    }

    pub(crate) fn stop_accepting_control(&self) {
        if let Some(socket) = &self.hook_socket {
            socket.unlink();
        }
    }

    /// With no window attached nothing consumes client events. Answer the ones a caller waits on
    /// and drop the rest, so they never pile up in the headless host.
    pub(crate) fn drop_client_events(&mut self) {
        for event in self.client_events.drain(..) {
            if let ClientEvent::Screenshot { reply, .. } = event {
                let _ = reply.send(ControlOutcome::Done(ControlResponse::error(NO_WINDOW)));
            }
        }
        self.client_commands.clear();
    }

    fn active_index(&self) -> Option<usize> {
        let id = self.active.as_ref()?;
        self.sessions.iter().position(|s| &s.id == id)
    }

    fn diff_target(&self) -> Option<PathBuf> {
        match self.active_index() {
            Some(i) => Some(self.sessions[i].root()),
            None => self.diff_root.clone(),
        }
    }

    /// Makes a session the active one. The diff panel follows it.
    fn activate(&mut self, id: &str, open_diff: bool) {
        self.active = Some(id.to_string());
        self.diff_root = None;
        if open_diff {
            self.diff_open = true;
        }
        if let Some(s) = self.sessions.iter_mut().find(|s| s.id == id) {
            if s.status == AgentStatus::Done {
                s.status = AgentStatus::Idle;
            }
            if s.terminal.is_some() || s.status == AgentStatus::Starting {
                self.focus_terminal = Some(id.to_string());
                self.window.request_repaint();
            }
        }
    }

    // ── drawing ───────────────────────────────────────────────────────────
}

impl State {
    fn begin_startup_cleanup(&mut self) {
        let (home, config, sbx, actions) =
            (paths::atomics_home(), self.config.clone(), self.sbx.clone(), self.action_tx.clone());
        // Before the sweep thread and restored agents start, so nothing they create is a candidate.
        let cutoff = crate::lifecycle::Cutoff::mark(&home);
        // Read before the handoff is consumed: the scratch sessions a restart resumes keep their folders.
        let resumed: HashSet<PathBuf> =
            self.store.restart.iter().flat_map(|r| &r.sessions).filter_map(|r| paths::scratch_of(&r.cwd)).collect();
        self.startup_cleanup = Some(std::thread::spawn(move || {
            let sbx = resolve_program(&sbx);
            let kept = crate::lifecycle::kept_leftovers(&home);
            let scratch_before = cutoff.as_ref().ok().map(crate::lifecycle::Cutoff::files);
            let swept = cutoff.and_then(|cutoff| crate::lifecycle::sweep_before(&home, &config, &sbx, cutoff));
            let pins_loaded = swept.is_ok();
            let mut notes = swept.unwrap_or_else(|err| vec![format!("Startup cleanup skipped: {err:#}")]);
            if let Some(before) = scratch_before {
                notes.extend(crate::lifecycle::sweep_scratch(&home, &resumed, before));
            }
            crate::sandbox::prune_pins(&home, &home.join("git-pins"), &sbx);
            // Replaces the previous start's notes: what this sweep no longer finds is fixed.
            crate::lifecycle::record_sweep(&home, &notes, pins_loaded, &kept);
            if !notes.is_empty() {
                let _ = actions.send(Box::new(move |state| state.toast(notes.join("\n"))));
            }
        }));
    }

    /// Starts lifecycle work in the background; see [`crate::lifecycle::Job`].
    pub(super) fn lifecycle(&mut self, scope: Scope, work: impl FnOnce() + Send + 'static) {
        self.lifecycle_jobs.retain(|job| !job.is_finished());
        self.lifecycle_jobs.push(crate::lifecycle::Job::spawn(scope, work));
    }

    /// The lifecycle jobs still running, for a background thread to wait for what it must.
    pub(super) fn running_lifecycle(&mut self) -> Vec<crate::lifecycle::Job> {
        self.lifecycle_jobs.retain(|job| !job.is_finished());
        self.lifecycle_jobs.clone()
    }

    /// Waits for every lifecycle job. Tests only: the UI thread never waits for them, and a quit
    /// waits a bounded time.
    #[cfg(test)]
    fn finish_lifecycle_jobs(&mut self) {
        for job in self.lifecycle_jobs.drain(..) {
            job.wait();
        }
    }

    pub(crate) fn shutdown(&mut self) {
        if self.shutting_down {
            return;
        }
        self.shutting_down = true;
        // macOS never returns from the event loop after Cmd+Q, so the clean exit is recorded here.
        crate::crash::exited(&paths::atomics_home());
        // Quitting the window ends its sessions for good. A headless host's service stopping it does not: the
        // next start resumes what ran, as it does after a crash.
        if !self.restarting && self.window.is_attached() && self.hook_error.is_none() && self.store.running.is_some() {
            self.store.running = None;
            if let Err(error) = self.store.save(&paths::store_file()) {
                eprintln!("ATOMICS: saving the store at quit failed: {error:#}");
            }
        }
        self.stop_tickets();
        for editor in self.editors.values().chain(self.parked_editors.values()) {
            editor.shutdown();
        }
        for session in &self.sessions {
            if let Some(terminal) = &session.terminal {
                terminal.shutdown();
            }
        }
        // Preparation can finish after the window closes. Wait before stopping those sandboxes, but not
        // for sbx to make one, which can take 15 minutes: that stops, and its preparation removes what
        // sbx made of it.
        let mut names: HashSet<String> = self.sessions.iter().filter_map(|s| s.sandbox.clone()).collect();
        let mut scratch: Vec<(PathBuf, Option<String>)> =
            self.sessions.iter().filter_map(|s| Some((s.scratch.clone()?, s.sandbox.clone()))).collect();
        let mut pending = std::mem::take(&mut self.pending_sandbox);
        for round in 0..2 {
            let deadline = Instant::now() + QUIT_WAIT;
            pending.retain(|(launch, ready)| {
                let left = deadline.saturating_duration_since(Instant::now());
                if let Err(std::sync::mpsc::RecvTimeoutError::Timeout) = ready.recv_timeout(left) {
                    return true;
                }
                if let AgentRuntime::Sandbox(sandbox) = &launch.runtime {
                    if let Some(dir) = paths::scratch_of(&launch.cwd) {
                        scratch.push((dir, Some(sandbox.name.clone())));
                    }
                    names.insert(sandbox.name.clone());
                }
                false
            });
            // Also one a closed plan's cleanup waits for, which is not pending here.
            if round == 0 {
                crate::sandbox::stop_creating();
            }
        }
        // A scratch folder whose sandbox is still being made goes too; its preparation removes what
        // sbx made of the sandbox.
        scratch.extend(pending.iter().filter_map(|(launch, _)| Some((paths::scratch_of(&launch.cwd)?, None))));
        let mut notes: Vec<String> = pending
            .iter()
            .filter_map(|(launch, _)| match &launch.runtime {
                AgentRuntime::Sandbox(sandbox) => {
                    Some(format!("Sandbox {} was still being made at quit", sandbox.name))
                }
                AgentRuntime::Bare => None,
            })
            .collect();
        for name in names {
            self.stop_sandbox(name);
        }
        // Work still running after that ends with ATOMICS, as in a crash; the next start's sweep finds
        // what it left.
        let deadline = Instant::now() + QUIT_JOBS_WAIT;
        let unfinished = self.lifecycle_jobs.drain(..).filter(|job| !job.wait_until(deadline)).count();
        if unfinished > 0 {
            notes.push(format!("{unfinished}{}", crate::lifecycle::UNFINISHED_AT_QUIT));
        }
        crate::lifecycle::record_leftovers(&paths::atomics_home(), &notes);
        // Quitting ends scratch sessions for good; a restart resumes them in their folders.
        if !self.restarting {
            self.remove_scratch_sessions(scratch);
        }
        self.check_all_refs(&self.exempt_branches());
        // Like the jobs above, checks still running then end with ATOMICS; the window does not wait on them for ever.
        let deadline = Instant::now() + QUIT_JOBS_WAIT;
        if !self.ref_checks.finish_by(deadline) || !self.identity_updates.finish_by(deadline) {
            eprintln!("ATOMICS: ref and identity checks were still running at quit");
        }
        if let Some(job) = self.startup_cleanup.take() {
            let deadline = Instant::now() + QUIT_JOBS_WAIT;
            while !job.is_finished() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
            if job.is_finished() {
                let _ = job.join();
            } else {
                eprintln!("ATOMICS: the startup cleanup was still running at quit");
            }
        }
        // What the runtime saved last is on disk before ATOMICS stops.
        atomics_core::store::flush_writes();
        // Remove our socket name while still holding its ownership lock.
        self.hook_socket.take();
    }

    /// Removes scratch folders and the sandboxes that worked in them, once their agents are stopped.
    fn remove_scratch_sessions(&mut self, scratch: Vec<(PathBuf, Option<String>)>) {
        let (home, sbx) = (paths::atomics_home(), resolve_program(&self.sbx));
        let mut notes = Vec::new();
        for (dir, sandbox) in scratch {
            let removed = sandbox
                .map_or(Ok(()), |name| crate::sandbox::remove(&home, &sbx, &name))
                .and_then(|()| crate::lifecycle::remove_scratch(&home, &dir));
            notes.extend(removed.err().map(|err| format!("Scratch session {}: {err:#}", dir.display())));
        }
        crate::lifecycle::record_leftovers(&home, &notes);
    }
}

/// `atomics host --remote-port`: the protocol server on that port, on loopback as always, whatever the
/// config file says, so a service can rely on it (the NixOS VM's host, docs/nixos-vm.md).
pub(crate) fn with_remote_port(config: &mut Config, port: Option<u16>) {
    if let Some(port) = port {
        config.remote.enabled = true;
        config.remote.port = port;
    }
}

fn state_refresh(state: &mut DiffData) {
    state.dirty_since = Some(Instant::now() - Duration::from_secs(1));
}

fn modified(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

/// The config files and, last, every theme file, so editing a theme reloads it too.
fn config_fingerprints(path: &Path) -> [Option<u64>; 3] {
    let [config, host] = Config::source_paths(path).map(|file| file_fingerprint(&file));
    [config, host, themes_fingerprint(&theme::themes_dir(path))]
}

fn themes_fingerprint(dir: &Path) -> Option<u64> {
    use std::hash::{DefaultHasher, Hash, Hasher};

    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .ok()?
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| path.extension().is_some_and(|extension| extension == "toml"))
        .collect();
    files.sort();
    let mut hasher = DefaultHasher::new();
    for file in files {
        file.hash(&mut hasher);
        file_fingerprint(&file).hash(&mut hasher);
    }
    Some(hasher.finish())
}

/// Theme problems, shown in the top bar beside config errors.
fn theme_error(errors: &[String]) -> Option<String> {
    (!errors.is_empty()).then(|| errors.join("; "))
}

/// A small config file's content as a hash, `None` when it cannot be read. Rapid edits
/// can share a modification timestamp on Linux filesystems, so polling compares content.
/// These files are polled once per second off the UI thread.
/// What changes with a file's contents, told without reading it.
fn file_stamp(file: &Path) -> Option<[i64; 4]> {
    use std::os::unix::fs::MetadataExt;

    let meta = std::fs::metadata(file).ok()?;
    Some([meta.ino() as i64, meta.size() as i64, meta.mtime(), meta.mtime_nsec()])
}

fn file_fingerprint(file: &Path) -> Option<u64> {
    use std::hash::{DefaultHasher, Hash, Hasher};

    let bytes = std::fs::read(file).ok()?;
    let mut hasher = DefaultHasher::new();
    bytes.hash(&mut hasher);
    Some(hasher.finish())
}

impl Desktop<'_> {
    fn apply_client_events(&mut self, ctx: &egui::Context) {
        if let Some(layout) = self.runtime.restart_layout.take() {
            self.client.split = layout.split;
            self.client.diff_split = layout.diff_split;
            ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(crate::startup_maximized(layout.maximized)));
            if !layout.maximized
                && let Some([width, height]) = layout.window_size
            {
                ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(vec2(width, height)));
            }
        }
        if self.runtime.restarting {
            self.client.confirm_close = None;
            self.client.confirm_plan_close = None;
        }
        if let Some(id) = self.runtime.focus_terminal.take() {
            self.client.focus_terminal = Some(id);
        }
        for event in std::mem::take(&mut self.runtime.client_events) {
            match event {
                ClientEvent::ApprovalDecided { session, approval } => {
                    self.client.approval_decisions.remove(&(session, approval));
                }
                ClientEvent::Cleanup { preselect } => {
                    self.client.cleanup_open = true;
                    self.client.cleanup_selected = preselect.into_iter().collect();
                    self.client.cleanup_sandboxes.clear();
                    self.client.cleanup_delete_branches = true;
                }
                ClientEvent::PlanCleanup => {
                    self.client.plan_cleanup_open = true;
                    self.client.plan_cleanup_selected.clear();
                }
                ClientEvent::PlanCleanupPreview(selected) => {
                    self.client.plan_cleanup_selected = selected.into_iter().collect()
                }
                ClientEvent::OpenFile { root, path, whole_file } => {
                    self.client.diff_views.entry(root).or_default().open_resolved(&path, whole_file);
                }
                ClientEvent::Screenshot { path, reply } => {
                    if !crate::qa_background() {
                        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                    }
                    ctx.send_viewport_cmd(egui::ViewportCommand::RequestPaintWhileHidden);
                    let path = paths::expand(&path);
                    let reply = reply.clone();
                    ctx.request_screenshot(move |image| {
                        let response = match save_png(&path, &image) {
                            Ok(()) => ControlResponse::ok(json!({ "path": path, "size": image.size })),
                            Err(err) => ControlResponse::error(format!("{err:#}")),
                        };
                        let _ = reply.send(ControlOutcome::Done(response));
                    });
                    ctx.request_repaint();
                }
                ClientEvent::ConfigChanged => self.palette().apply(ctx, &SystemFonts),
                ClientEvent::Viewport(command) => ctx.send_viewport_cmd(command),
                ClientEvent::Pointer { at, click, press } => {
                    let button = |pressed| egui::Event::PointerButton {
                        pos: at,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    };
                    let (batches, down) = &mut self.client.pointer;
                    if std::mem::take(down) {
                        batches.push_back(vec![button(false)]);
                    }
                    batches.push_back(vec![egui::Event::PointerMoved(at)]);
                    if click || press {
                        batches.push_back(vec![button(true)]);
                        *down = press && !click;
                    }
                    if click {
                        batches.push_back(vec![button(false)]);
                    }
                    ctx.request_repaint();
                }
                ClientEvent::ShowSettings(open) => self.client.show_settings = Some(open),
                ClientEvent::VoiceFailed { text, error } => self.voice_failed(&text, &error),
                ClientEvent::PullRequest(key) => {
                    self.client.ui.pr_view = Some((key, DiffState::default()));
                    self.client.ui.pr_target = None;
                }
                ClientEvent::Edit { root, path } => {
                    self.client.ui.focus_editor = true;
                    if let Some(path) = path {
                        self.client.editor_file.insert(root, path);
                    }
                }
            }
        }
    }

    fn sync_diffs(&mut self) {
        self.draw(atomics_ui::diff_panel::sync);
    }

    fn client_logic(&mut self, ctx: &egui::Context) {
        self.sync_diffs();
        self.apply_client_events(ctx);
        while let Ok(event) = self.client.voice_rx.try_recv() {
            match event {
                VoiceEvent::Opened(cancelled, result) => {
                    if matches!(&self.client.voice, Voice::Opening(current) if Arc::ptr_eq(current, &cancelled)) {
                        match result {
                            Ok(recorder) => self.client.voice = Voice::Recording(recorder),
                            Err(err) => {
                                self.client.voice = Voice::Idle;
                                self.runtime.toast(format!("Voice: {err}"));
                            }
                        }
                    }
                }
                VoiceEvent::Transcript(result) => {
                    self.client.voice = Voice::Idle;
                    match result {
                        Ok(text) => self.send_voice(ctx, &text),
                        Err(err) => self.runtime.toast(format!("Voice: {err}")),
                    }
                }
            }
        }
        if let Voice::Recording(recorder) = &self.client.voice
            && recorder.elapsed() >= MAX_RECORDING
        {
            self.stop_voice();
            self.runtime.toast("Voice: stopped after 5 minutes, transcribing");
        }

        self.screenshot(ctx);
    }

    fn terminal_clipboard(&mut self, ctx: &egui::Context) {
        let focused = ctx.memory(|m| m.focused()).and_then(|id| self.client.terminal_views.get(&id));
        let policy = self.runtime.config.terminal.clipboard;
        let window_focused = ctx.input(|i| i.focused);
        let mut notice = None;
        for session in &self.runtime.sessions {
            let Some(terminal) = &session.terminal else { continue };
            let allowed = policy.allows(
                window_focused && focused.is_some_and(|view| view.shows_in_frame(terminal, ctx)),
                session.sandbox.is_some(),
            );
            if let Some(text) = terminal.take_clipboard(allowed) {
                ctx.copy_text(text);
                notice = Some(format!(
                    "Clipboard set by {} ({})",
                    truncate(&session.title.escape_debug().to_string(), 48),
                    truncate(&session.id, 12),
                ));
            }
        }
        for (root, terminal) in &self.runtime.editors {
            let allowed =
                policy.allows(window_focused && focused.is_some_and(|view| view.shows_in_frame(terminal, ctx)), false);
            if let Some(text) = terminal.take_clipboard(allowed) {
                ctx.copy_text(text);
                notice = Some(format!("Clipboard set by editor: {}", truncate(&paths::display(root), 60)));
            }
        }
        if let Some(notice) = notice {
            self.runtime.toast(notice);
        }
    }

    fn paint(&mut self, ui: &mut egui::Ui) {
        self.runtime.plan_edit_open = false;
        self.sync_diffs();
        self.apply_client_events(ui.ctx());
        if self.runtime.restarting {
            self.terminal_clipboard(ui.ctx());
            return;
        }
        let ctx = ui.ctx().clone();
        self.shortcuts(&ctx);
        self.runtime.last_layout = None;
        atomics_ui::shell::frame(ui, self);
        self.draw(|backend, client| atomics_ui::board::settle_briefs(&ctx, backend, client));
        self.remember_mode();
        self.runtime.desktop_split = self.client.split;
        self.runtime.desktop_diff_split = self.client.diff_split;
        self.dialogs(&ctx);
        self.github_modal(&ctx);
        // egui lets go of a text field on Escape before the next frame's shortcuts see the key.
        self.client.keyboard_idle = ctx.memory(|m| m.focused().is_none());
        atomics_ui::panel_nav::settle_focus(&ctx);
        // Apply focus changes from this draw before any more PTY output may request a copy.
        self.terminal_clipboard(&ctx);
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod frame_benchmark;

#[cfg(test)]
mod calm_tests;

#[cfg(test)]
mod chief_tools_tests;

#[cfg(test)]
mod board_tests;

#[cfg(test)]
mod key_tests;

#[cfg(test)]
mod host_tests;

#[cfg(test)]
mod client_tests;

#[cfg(test)]
mod sandbox_tests;

#[cfg(test)]
mod setup_tests;

#[cfg(test)]
mod ungrouped_tests;
