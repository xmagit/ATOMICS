use super::*;
use atomics_core::heartbeat::{Finding, Kind};

pub(super) const CLI_CHIEF_INPUT: &str = "Send messages in the chief terminal for Copilot and Cursor";

/// Whether `session` has active or configured chief hooks so ATOMICS can safely send prompts,
/// wake it, and track its conversation ID. Claude and Codex always require hooks; Copilot and
/// Cursor enable them when the CLI version probe confirms support (or once a hook arrives).
/// FreeHand has no hooks and asks no permission, so Enter in its input always sends a message, except at its
/// startup question about trusting the folder, which the person answers first.
pub(super) fn session_chief_hooks(session: &Session) -> bool {
    match super::chief_provider::session_provider(session) {
        ChiefAgent::Claude | ChiefAgent::Codex => true,
        ChiefAgent::Copilot | ChiefAgent::Cursor => session.hooks_configured || session.hooks_active,
        ChiefAgent::Freehand => session.first_run_hint.is_none(),
        ChiefAgent::Opencode => false,
    }
}

/// Whether messages to this chief can be accepted: it has hooks, or it is still starting and its CLI's hook check
/// has not answered yet. Until it runs, messages wait as they do for any chief starting up.
pub(super) fn chief_takes_messages(session: &Session) -> bool {
    session_chief_hooks(session) || session.status == AgentStatus::Starting && session.terminal.is_none()
}

const APPROVED_WAKE: &str = "ATOMICS wake: A plan was approved. Find approved plans with atomics_plan_get and dispatch ready tasks with atomics_plan_dispatch.";

struct WakeConditions {
    wake_secs: u64,
    status: Option<AgentStatus>,
    work_open: bool,
    plan_approved: bool,
    approval_pending: bool,
    input_age: Option<Duration>,
    input_empty: bool,
    elapsed: Option<Duration>,
}

impl WakeConditions {
    fn should_wake(&self) -> bool {
        matches!(self.status, Some(AgentStatus::Idle | AgentStatus::Done))
            && !self.approval_pending
            && self.input_empty
            && (self.plan_approved
                || self.wake_secs != 0
                    && self.work_open
                    && self.input_age.is_none_or(|age| age >= Duration::from_secs(60))
                    && self.elapsed.is_some_and(|elapsed| elapsed >= Duration::from_secs(self.wake_secs)))
    }
}

fn wake_message(events: usize, findings: &[Finding], cleanup: &[String]) -> String {
    let kinds: Vec<_> = [
        (Kind::LowDisk, "low_disk"),
        (Kind::AgentGone, "agent_gone"),
        (Kind::Unreported, "unreported"),
        (Kind::Approval, "approval"),
        (Kind::HeldMessages, "held_messages"),
        (Kind::StuckWorking, "stuck_working"),
    ]
    .into_iter()
    .filter_map(|(kind, label)| findings.iter().any(|finding| finding.kind == kind).then_some(label))
    .collect();
    let kinds = if kinds.is_empty() { "none".into() } else { kinds.join(", ") };
    let mut message = format!(
        "ATOMICS wake: {events} new events, {} heartbeat findings ({kinds}). Call atomics_wait and act; if nothing changed, post one short line.",
        findings.len()
    );
    for finding in findings.iter().filter(|finding| finding.kind == Kind::LowDisk) {
        if let Some(detail) = &finding.message {
            message.push_str(&format!("\n{detail} Use atomics_list and atomics_clean_build_caches."));
        }
    }
    if !cleanup.is_empty() {
        let listed = cleanup.iter().take(5).cloned().collect::<Vec<_>>().join(", ");
        let more = if cleanup.len() > 5 { format!(" (+{} more)", cleanup.len() - 5) } else { String::new() };
        message.push_str(&format!(
            " Cleanup: {listed}{more}. Close each listed agent with atomics_close or say why it should stay open."
        ));
    }
    message
}

/// The findings a wake tells, those not yet told or since changed or worse, and what the chief knows after it:
/// a finding still repeating keeps the state it was told in, so that a slow decline adds up; one that is gone is
/// forgotten, and told again if it comes back.
fn untold(findings: Vec<Finding>, told: &[Finding]) -> (Vec<Finding>, Vec<Finding>) {
    let mut fresh = Vec::new();
    let known = findings
        .into_iter()
        .map(|finding| match told.iter().find(|before| finding.repeats(before)) {
            Some(before) => before.clone(),
            None => {
                fresh.push(finding.clone());
                finding
            }
        })
        .collect();
    (fresh, known)
}

impl State {
    /// Blocking wait limits `(default, max)` for the active chief provider's MCP client timeout.
    pub(super) fn chief_wait_limits(&self) -> (Duration, Duration) {
        let provider = self
            .calling_chief()
            .or_else(|| self.chief())
            .map(super::chief_provider::session_provider)
            .unwrap_or_else(|| self.preferred_chief().agent);
        let (default, max) = provider.wait_limits();
        (Duration::from_secs(default), Duration::from_secs(max))
    }

    /// Runs on the host's background tick, including while the chief is hidden or no client is drawing.
    pub(super) fn wake_chiefs(&mut self) {
        for index in 0..self.sessions.len() {
            let session = &self.sessions[index];
            if session.chief && !self.is_chief_replacement(&session.id) {
                self.wake_chief(index);
            }
        }
        self.wake_resting();
    }

    /// Starts the chief of a thread that rests when the user approved one of its boards.
    fn wake_resting(&mut self) {
        let approved = self.events.iter().rev().take_while(|event| event.seq > self.thread_wake_cursor);
        let threads: HashSet<String> = approved
            .filter(|event| event.change == Some("approved"))
            .filter_map(|event| self.plans.iter().find(|plan| event.plan.as_ref() == Some(&plan.id)))
            .filter(|plan| plan.approved && plan.is_open() && !plan.ready().is_empty())
            .map(|plan| self.thread_of_plan(plan).to_owned())
            .filter(|thread| self.chief_of(thread).is_none() && self.store.chief_threads.contains_key(thread))
            .collect();
        self.thread_wake_cursor = self.event_seq;
        for thread in threads {
            if let Err(error) = self.start_thread(&thread, Some(APPROVED_WAKE.into()), ControlOrigin::Local) {
                self.toast(format!("Could not start the chief of the approved board: {error}"));
            }
        }
    }

    fn wake_chief(&mut self, index: usize) {
        let chief = &self.sessions[index];
        if !session_chief_hooks(chief) || !matches!(chief.status, AgentStatus::Idle | AgentStatus::Done) {
            return;
        }
        let Some(terminal) = chief.terminal.as_ref().filter(|t| !t.exited()) else { return };
        // Another message must be picked up before adding an automatic one.
        if chief.pending.is_some() || !chief.held.is_empty() {
            return;
        }
        let thread = chief.thread.as_str();
        let cursor = self.chief_wake_cursors.get(&chief.id).copied().unwrap_or(0);
        let recent_events =
            self.events.iter().rev().take_while(|event| event.seq > cursor).filter(|event| self.hears(thread, event));
        let plan_approved = recent_events.clone().any(|event| {
            event.change == Some("approved")
                && self.plans.iter().any(|plan| {
                    event.plan.as_ref() == Some(&plan.id) && plan.approved && plan.is_open() && !plan.ready().is_empty()
                })
        });
        if !plan_approved && self.config.chief.wake_secs == 0 {
            return;
        }
        let screen = terminal.screen_text(60);
        let conditions = WakeConditions {
            wake_secs: self.config.chief.wake_secs,
            status: Some(chief.status),
            work_open: self.thread_works(thread),
            plan_approved,
            approval_pending: chief.approval_hold
                || !chief.approvals.is_empty()
                || atomics_core::approvals::menu_visible(&screen)
                || terminal.permission_pending(),
            input_age: terminal.last_typed().map(|at| at.elapsed()),
            input_empty: terminal.input_empty_since(chief.activity.turn_ended),
            elapsed: chief.activity.wake_since.map(|at| at.elapsed()),
        };
        if !conditions.should_wake() {
            return;
        }
        let (message, told) = if plan_approved {
            (APPROVED_WAKE.into(), None)
        } else {
            let events = recent_events.filter(|event| event.session != chief.id).count();
            let findings: Vec<Finding> = self
                .heartbeat
                .last
                .iter()
                .flat_map(|(_, findings)| findings)
                .filter(|finding| self.hears_finding(thread, finding))
                .cloned()
                .collect();
            let (fresh, told) = untold(findings, self.chief_told.get(&chief.id).map_or(&[], Vec::as_slice));
            (wake_message(events, &fresh, &self.agent_cleanup_candidates()), Some(told))
        };
        if self.deliver(index, &message).accepted() {
            self.sessions[index].activity.wake_since = Some(Instant::now());
            let id = self.sessions[index].id.clone();
            self.chief_wake_cursors.insert(id.clone(), self.event_seq);
            if let Some(told) = told {
                self.chief_told.insert(id, told);
            }
        }
    }

    /// Starts the chief agent in `[chief] cwd`, else in the main checkout of the project on screen,
    /// continuing the `[chief] resume` conversation when one is named. The workspace file's values
    /// win over the main and host config's.
    pub(super) fn start_chief(&mut self, prompt: Option<String>) -> Result<String, String> {
        self.start_chief_from(prompt, ControlOrigin::Local)
    }

    pub(super) fn ensure_chief(&mut self, origin: ControlOrigin) -> Result<serde_json::Value, WireError> {
        if !self.chief().is_some_and(Session::current_chief) {
            self.start_chief_from(None, origin).map_err(|e| WireError::new(ErrorCode::Rejected, e))?;
        }
        Ok(json!({ "started": true }))
    }

    fn start_chief_from(&mut self, prompt: Option<String>, origin: ControlOrigin) -> Result<String, String> {
        let thread = self.store.active_chief_chat.clone();
        self.start_thread(&thread, prompt, origin)
    }

    /// Starts the chief of `thread`, continuing its conversation.
    pub(super) fn start_thread(
        &mut self,
        thread: &str,
        prompt: Option<String>,
        origin: ControlOrigin,
    ) -> Result<String, String> {
        let running = self.chief_of(thread);
        if self.chief_switch.is_some() || running.is_some_and(|index| self.sessions[index].current_chief()) {
            return Err("A chief session already exists".into());
        }
        if let Some(index) = running {
            let id = self.sessions[index].id.clone();
            self.close_session(&id, false);
        }
        if thread.is_empty()
            && let Some(record) = self.store.chief_recovery.clone()
        {
            if prompt.is_some() && !self.preferred_chief().agent.has_chief_hooks() {
                return Err(CLI_CHIEF_INPUT.into());
            }
            let id = self.start_restored_session(&record, origin)?;
            if let Some((prompt, index)) = prompt.zip(self.find(&id)) {
                self.deliver(index, &prompt);
            }
            return Ok(id);
        }
        let cwd = self.chief_cwd().unwrap_or_else(|| {
            self.view
                .clone()
                .or_else(|| self.working_folder.clone())
                .or_else(|| self.repos.first().cloned())
                .unwrap_or_else(|| self.launch_dir.clone())
        });
        let (choice, resume) = self.thread_start(thread);
        self.next_chief_thread = Some(thread.to_owned());
        let started =
            self.start_as(choice.agent.name(), cwd, resume, self.chief_arguments(&choice), prompt, Role::Chief(origin));
        self.next_chief_thread = None;
        started
    }

    pub(super) fn chief_resume(&self, agent: ChiefAgent) -> Option<String> {
        if agent != self.config.chief.agent {
            return None;
        }
        let launch = self.tickets.workspace_chief.as_ref().and_then(|chief| chief.resume.clone());
        setting(launch).or_else(|| setting(self.config.chief.resume.clone()))
    }

    /// `[chief] cwd`, the workspace file's over the main and host config's. A restart resumes the
    /// chief there too, and without one in the folder it was started in.
    pub(super) fn chief_cwd(&self) -> Option<PathBuf> {
        let launch = self.tickets.workspace_chief.as_ref().and_then(|chief| chief.cwd.clone());
        setting(launch).or_else(|| setting(self.config.chief.cwd.clone())).map(|dir| paths::expand(&dir))
    }

    /// `[chief] autostart`, the workspace file's over the main and host config's.
    pub(super) fn chief_autostarts(&self) -> bool {
        self.tickets.workspace_chief.as_ref().and_then(|chief| chief.autostart).unwrap_or(self.config.chief.autostart)
    }

    pub(super) fn chief_dock(&self) -> ChiefDock {
        self.store.chief_dock.unwrap_or(self.config.chief.dock)
    }

    pub(super) fn save_chief_preferences(&mut self) {
        if let Err(err) = self.store.save_later(&paths::store_file()) {
            self.toast(format!("Could not save chief preferences: {err:#}"));
        }
    }

    pub(super) fn set_chief_dock(&mut self, dock: ChiefDock) {
        self.store.chief_dock = Some(dock);
        self.save_chief_preferences();
        if self.chief_open {
            self.focus_terminal = self.chief_session_id().map(str::to_owned);
        }
    }

    /// Sends `text` to the chief, starting it with `text` as its first prompt when it is not
    /// running, and opens its window with the terminal focused.
    pub(super) fn send_to_chief(&mut self, text: &str) -> Result<(), String> {
        match self.chief_delivery(text)? {
            Delivery::Held => self.toast("Your message will be sent when the chief is ready"),
            Delivery::Queued => self.toast("Message queued for the chief"),
            _ => {}
        }
        self.chief_open = true;
        self.focus_terminal = self.chief_session_id().map(str::to_owned);
        Ok(())
    }

    /// Delivers `text` to the chief, starting it with `text` as its first prompt when it is not
    /// running, without opening its window. Unavailable is an error; the other outcomes are returned.
    pub(super) fn chief_delivery(&mut self, text: &str) -> Result<Delivery, String> {
        self.chief_delivery_with(text, false)
    }

    /// [`Self::chief_delivery`], taken at once by a busy chief when `now` ([`Self::deliver_with`]).
    pub(super) fn chief_delivery_with(&mut self, text: &str, now: bool) -> Result<Delivery, String> {
        let thread = self.store.active_chief_chat.clone();
        self.deliver_to_thread(&thread, text, now)
    }

    /// Shows the chief, starting one when there is none.
    pub(super) fn open_chief(&mut self) {
        if !self.chief_open || !self.chief().is_some_and(Session::current_chief) {
            self.chief_open = false;
            self.toggle_chief();
        }
    }

    pub(super) fn toggle_chief(&mut self) {
        if !self.chief().is_some_and(Session::current_chief) {
            if let Err(err) = self.start_chief(None) {
                self.chief_open = true;
                self.toast(err);
                return;
            }
            self.chief_open = true;
        } else {
            self.chief_open = !self.chief_open;
        }
        if self.chief_open
            && let Some(chief) = self.chief().map(|s| s.id.clone())
        {
            self.focus_terminal = Some(chief);
        }
    }
}

/// Tools the chief may use without asking: reading, planning, reviewing, and running the
/// plan the user approved. Starting agents, typing into terminals and closing sessions ask
/// first. Config tools only read or propose: a proposed change waits for the user to apply it.
/// Checks with atomics_exec run in an agent's sandbox, which reaches no more than its agent does.
pub(super) const CHIEF_ALLOWED_TOOLS: &[&str] = &[
    "mcp__atomics__atomics_plan_rules",
    "mcp__atomics__atomics_plan_broadcast",
    "mcp__atomics__atomics_relay_approve",
    "mcp__atomics__atomics_list",
    "mcp__atomics__atomics_clean_build_caches",
    "mcp__atomics__atomics_plan_cleanup",
    "mcp__atomics__atomics_attachments",
    "mcp__atomics__atomics_trace_get",
    "mcp__atomics__atomics_wait",
    "mcp__atomics__atomics_restart",
    "mcp__atomics__atomics_approve",
    "mcp__atomics__atomics_result",
    "mcp__atomics__atomics_read",
    "mcp__atomics__atomics_diff",
    "mcp__atomics__atomics_exec",
    "mcp__atomics__atomics_plan_get",
    "mcp__atomics__atomics_plan_notebook",
    "mcp__atomics__atomics_plan_close",
    "mcp__atomics__atomics_plan_set",
    "mcp__atomics__atomics_start_plan",
    "mcp__atomics__atomics_open_chat",
    "mcp__atomics__atomics_plan_patch",
    "mcp__atomics__atomics_plan_add",
    "mcp__atomics__atomics_plan_update",
    "mcp__atomics__atomics_plan_dispatch",
    "mcp__atomics__atomics_plan_integrate",
    "mcp__atomics__atomics_plan_land",
    "mcp__atomics__atomics_plan_stage",
    "mcp__atomics__atomics_stage_event",
    "mcp__atomics__atomics_comment",
    "mcp__atomics__atomics_send_review",
    "mcp__atomics__atomics_focus",
    "mcp__atomics__atomics_open",
    "mcp__atomics__atomics_report_preview",
    "mcp__atomics__atomics_ticket_link",
    "mcp__atomics__atomics_ticket_sync",
    "mcp__atomics__atomics_ticket_comment",
    "mcp__atomics__atomics_ticket_search",
    "mcp__atomics__atomics_ticket_read",
    "mcp__atomics__atomics_ticket_children",
    "mcp__atomics__atomics_ticket_related",
    "mcp__atomics__atomics_config_get",
    "mcp__atomics__atomics_config_propose",
    "mcp__atomics__atomics_doctor",
];

#[cfg(test)]
impl Desktop<'_> {
    pub(super) fn chief_content(&mut self, ui: &mut egui::Ui) {
        self.draw_terminals(|backend, client, terminals| atomics_ui::chief::draw(ui, backend, client, terminals));
    }
}

/// A set config value: trimmed, and unset when empty.
fn setting(value: Option<String>) -> Option<String> {
    value.map(|value| value.trim().to_string()).filter(|value| !value.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn eligible() -> WakeConditions {
        WakeConditions {
            wake_secs: 180,
            status: Some(AgentStatus::Idle),
            work_open: true,
            plan_approved: false,
            approval_pending: false,
            input_age: None,
            input_empty: true,
            elapsed: Some(Duration::from_secs(180)),
        }
    }

    #[test]
    fn wakes_idle_or_turn_done_even_without_new_events_or_findings() {
        for status in [AgentStatus::Idle, AgentStatus::Done] {
            assert!(WakeConditions { status: Some(status), ..eligible() }.should_wake());
        }
    }

    #[test]
    fn wake_disabled() {
        assert!(!WakeConditions { wake_secs: 0, ..eligible() }.should_wake());
    }

    #[test]
    fn wake_requires_chief_session() {
        assert!(!WakeConditions { status: None, ..eligible() }.should_wake());
    }

    #[test]
    fn wake_never_interrupts_working_chief() {
        assert!(!WakeConditions { status: Some(AgentStatus::Working), ..eligible() }.should_wake());
    }

    #[test]
    fn wake_suppressed_while_starting_exited_or_needing_input() {
        for status in [AgentStatus::Starting, AgentStatus::Exited, AgentStatus::NeedsInput] {
            assert!(!WakeConditions { status: Some(status), ..eligible() }.should_wake());
        }
    }

    #[test]
    fn wake_requires_open_work() {
        assert!(!WakeConditions { work_open: false, ..eligible() }.should_wake());
    }

    #[test]
    fn wake_suppressed_by_pending_permission_or_approval() {
        assert!(!WakeConditions { approval_pending: true, ..eligible() }.should_wake());
    }

    #[test]
    fn wake_suppressed_for_sixty_seconds_after_typing() {
        assert!(!WakeConditions { input_age: Some(Duration::from_millis(59_999)), ..eligible() }.should_wake());
        assert!(WakeConditions { input_age: Some(Duration::from_secs(60)), ..eligible() }.should_wake());
    }

    #[test]
    fn wake_suppressed_by_unsubmitted_input() {
        assert!(!WakeConditions { input_empty: false, ..eligible() }.should_wake());
    }

    #[test]
    fn wake_waits_full_interval_after_turn_end_or_last_wake() {
        assert!(!WakeConditions { elapsed: Some(Duration::from_millis(179_999)), ..eligible() }.should_wake());
        assert!(!WakeConditions { elapsed: None, ..eligible() }.should_wake());
        assert!(eligible().should_wake());
    }

    #[test]
    fn wake_line_is_exact_and_summarizes_unique_short_kinds() {
        assert_eq!(
            wake_message(0, &[], &[]),
            "ATOMICS wake: 0 new events, 0 heartbeat findings (none). Call atomics_wait and act; if nothing changed, post one short line."
        );
        let findings: Vec<_> = [
            Kind::StuckWorking,
            Kind::AgentGone,
            Kind::AgentGone,
            Kind::Approval,
            Kind::Unreported,
            Kind::HeldMessages,
        ]
        .into_iter()
        .map(|kind| Finding {
            plan: "plan".into(),
            task: "task".into(),
            session: None,
            kind,
            message: None,
            disk: None,
        })
        .collect();
        assert_eq!(
            wake_message(3, &findings, &[]),
            "ATOMICS wake: 3 new events, 6 heartbeat findings (agent_gone, unreported, approval, held_messages, stuck_working). Call atomics_wait and act; if nothing changed, post one short line."
        );
    }

    #[test]
    fn a_finding_is_told_once_and_again_only_when_it_changes_or_gets_worse() {
        let gib = 1024u64.pow(3);
        let low = |tenths: u64| {
            let warning = atomics_core::machine::DiskWarning {
                path: "/srv".into(),
                free: tenths * gib / 10,
                blocked: false,
                largest: vec![],
            };
            Finding {
                plan: String::new(),
                task: String::new(),
                session: None,
                kind: Kind::LowDisk,
                message: Some(warning.message()),
                disk: Some(warning),
            }
        };
        let gone = Finding {
            plan: "plan".into(),
            task: "task".into(),
            session: None,
            kind: Kind::AgentGone,
            message: None,
            disk: None,
        };
        let (fresh, told) = untold(vec![low(200), gone.clone()], &[]);
        assert_eq!(fresh.len(), 2);
        let first = wake_message(0, &fresh, &[]);
        assert!(first.contains("2 heartbeat findings (low_disk, agent_gone)"));
        assert!(first.contains("\nLow disk space at /srv: 20.0 GiB free."));
        // The same findings again, with the free space moving as builds come and go: nothing to tell.
        let (fresh, told) = untold(vec![low(195), gone.clone()], &told);
        assert!(fresh.is_empty());
        assert_eq!(
            wake_message(0, &fresh, &[]),
            "ATOMICS wake: 0 new events, 0 heartbeat findings (none). Call atomics_wait and act; if nothing changed, post one short line."
        );
        // A slow decline adds up from what the chief was told, and is told once it is a tenth worse.
        let (fresh, told) = untold(vec![low(190), gone.clone()], &told);
        assert!(fresh.is_empty());
        let (fresh, told) = untold(vec![low(180), gone.clone()], &told);
        assert_eq!(fresh, [low(180)]);
        assert!(wake_message(0, &fresh, &[]).contains("Low disk space at /srv: 18.0 GiB free."));
        // A finding that went away is told again when it comes back.
        let (fresh, told) = untold(vec![low(180)], &told);
        assert!(fresh.is_empty());
        let (fresh, _) = untold(vec![low(180), gone.clone()], &told);
        assert_eq!(fresh, [gone]);
    }

    #[test]
    fn wake_names_cleanup_candidates_and_asks_for_a_decision_on_each() {
        let cleanup: Vec<_> = (0..7).map(|i| format!("agent-{i} (merged branch)")).collect();
        let message = wake_message(0, &[], &cleanup);
        assert!(message.contains("Cleanup: agent-0 (merged branch), agent-1 (merged branch)"));
        assert!(message.contains("agent-4 (merged branch) (+2 more)."));
        assert!(!message.contains("agent-5"));
        assert!(message.ends_with("Close each listed agent with atomics_close or say why it should stay open."));
        assert_eq!(message.lines().count(), 1);
    }

    #[test]
    fn ticket_tools_are_preapproved_for_the_chief() {
        for tool in ["search", "read", "children", "related"] {
            assert!(CHIEF_ALLOWED_TOOLS.contains(&format!("mcp__atomics__atomics_ticket_{tool}").as_str()));
        }
    }

    #[test]
    fn chief_approval_access_and_read_only_defaults_are_documented() {
        assert!(CHIEF_ALLOWED_TOOLS.contains(&"mcp__atomics__atomics_approve"));
        // Starting a board or a chat on a chief of its own asks nobody: its board still waits for the user's approval.
        for tool in ["start_plan", "open_chat"] {
            assert!(CHIEF_ALLOWED_TOOLS.contains(&format!("mcp__atomics__atomics_{tool}").as_str()));
        }
        let readme = include_str!("../../../../README.md");
        assert!(readme.contains("pre-approved `atomics_approve`"));
        assert!(readme.contains("`allow_always` for the rest"));
        assert!(!readme.contains("or answer other agents'"));
        assert!(readme.contains("outside Codex's sandbox"));
        assert!(CHIEF_ALLOWED_TOOLS.contains(&"mcp__atomics__atomics_exec"));
        assert!(readme.contains("pre-approved `atomics_exec`"));
    }

    #[test]
    fn hooked_cursor_and_copilot_chiefs_wake_and_unhooked_ones_do_not() {
        use atomics_core::config::AgentKind;
        use atomics_core::session::AgentStatus;
        use std::path::Path;

        for name in ["cursor", "copilot"] {
            let mut chief =
                crate::app::tests::session("chief", AgentKind::Generic, AgentStatus::Idle, Path::new("/tmp"));
            chief.chief = true;
            chief.agent = name.into();
            // Old CLI without hooks: wake is disabled.
            chief.hooks_configured = false;
            chief.hooks_active = false;
            assert!(!session_chief_hooks(&chief), "{name} without hooks must not wake");
            // Supported CLI with hooks configured: wake is enabled.
            chief.hooks_configured = true;
            assert!(session_chief_hooks(&chief), "{name} with configured hooks must wake");
            // Or hooks already active from a live hook event.
            chief.hooks_configured = false;
            chief.hooks_active = true;
            assert!(session_chief_hooks(&chief), "{name} with active hooks must wake");
        }
    }

    /// A FreeHand chief has no hooks and asks no permission: it takes typed messages and wakes, except while its
    /// first start in a folder asks whether to trust it.
    #[test]
    fn a_freehand_chief_takes_messages_except_at_its_trust_question() {
        use atomics_core::session::AgentStatus;
        use std::path::Path;

        let mut chief = crate::app::tests::session("chief", AgentKind::Generic, AgentStatus::Idle, Path::new("/tmp"));
        chief.chief = true;
        chief.agent = "freehand".into();
        assert_eq!(super::super::chief_provider::session_provider(&chief), ChiefAgent::Freehand);
        assert!(session_chief_hooks(&chief) && chief_takes_messages(&chief));
        chief.first_run_hint = Some("first-run setup");
        assert!(!session_chief_hooks(&chief), "Enter would answer FreeHand's trust question");
        chief.first_run_hint = None;
        chief.agent = "opencode".into();
        assert!(!session_chief_hooks(&chief));
    }

    /// While a Copilot or Cursor chief starts (its CLI's hook check included), messages and files for it wait as
    /// they do for a Claude or Codex chief starting up. One whose CLI then runs without hooks takes none.
    #[test]
    fn a_starting_copilot_or_cursor_chief_holds_messages() {
        use crate::app::tests::{request, session, with_app};
        with_app("app::chief::tests::a_starting_copilot_or_cursor_chief_holds_messages", |app, _| {
            for name in ["copilot", "cursor"] {
                let mut chief = session("chief", AgentKind::Generic, AgentStatus::Starting, &app.runtime.launch_dir);
                chief.chief = true;
                chief.agent = name.into();
                chief.claude_id = None;
                app.runtime.sessions = vec![chief];
                assert!(
                    chief_takes_messages(&app.runtime.sessions[0]) && !session_chief_hooks(&app.runtime.sessions[0])
                );
                let sent = request(app, serde_json::json!({"cmd":"send", "session":"chief", "text":"plan the parser"}));
                assert!(sent.ok && sent.result["held"] == true, "{name}: {sent:?}");
                assert_eq!(app.runtime.chief_delivery("and the tests"), Ok(Delivery::Held));
                assert_eq!(app.runtime.sessions[0].held, ["plan the parser", "and the tests"]);

                // It ran, without hooks: nothing more can be typed into it.
                app.runtime.sessions[0].held.clear();
                app.runtime.sessions[0].status = AgentStatus::Idle;
                app.runtime.sessions[0].terminal = Some(
                    Terminal::spawn(
                        app.runtime.wake.clone(),
                        app.runtime.theme.terminal_colors(),
                        "/bin/sh".into(),
                        vec!["-c".into(), "exec sleep 30".into()],
                        &app.runtime.launch_dir,
                        std::collections::HashMap::new(),
                        100,
                    )
                    .unwrap(),
                );
                assert!(!chief_takes_messages(&app.runtime.sessions[0]));
                assert_eq!(app.runtime.chief_delivery("plan the parser"), Err(CLI_CHIEF_INPUT.into()));
            }
            app.runtime.sessions.clear();
        });
    }
}
