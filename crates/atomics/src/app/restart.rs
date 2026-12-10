use super::*;
use atomics_core::store::RestartState;

pub(super) struct RunningChief {
    original: SessionRecord,
    masked: SessionRecord,
    masks: Arc<atomics_core::tickets::Cleaner>,
}

impl State {
    /// What holds a restart back when nobody in particular asked for it.
    pub(super) fn restart_blockers(&self) -> Vec<String> {
        self.restart_blockers_for(None)
    }

    /// What holds back the restart `caller` asked for. A chief asking is executing this request, so its own turn is
    /// the handoff; any other session's turn counts, the chief's included when someone else asks.
    pub(super) fn restart_blockers_for(&self, caller: Option<&str>) -> Vec<String> {
        let mut blockers = Vec::new();
        for session in &self.sessions {
            // Nor does a chief that only waits for its agents hold anything back.
            let waits = session.chief && self.waiters.iter().any(|waiter| waiter.chief.as_ref() == Some(&session.id));
            let hands_off = session.chief && caller == Some(session.id.as_str()) || waits;
            if !hands_off && matches!(session.status, AgentStatus::Working | AgentStatus::Starting) {
                blockers.push(format!("agent {} ({}) is {}", session.title, session.id, session.status.label()));
            }
            if session.status == AgentStatus::NeedsInput
                || session.first_run_hint == Some(atomics_core::approvals::FOLDER_ACCESS_HINT)
                || session.approval_hold
                || !session.approvals.is_empty()
            {
                blockers.push(format!("approval or question pending for {} ({})", session.title, session.id));
            }
            if session.pending.is_some() || !session.held.is_empty() {
                blockers.push(format!("undelivered message for {} ({})", session.title, session.id));
            }
        }
        for session in &self.pending_questions {
            blockers.push(format!("question pending for {session}"));
        }
        let (running, waiting) = self.governor.snapshot();
        for ticket in &running {
            blockers.push(format!("queue slot held: {} ({})", ticket.label, ticket.id));
        }
        for ticket in &waiting {
            blockers.push(format!("queued work waiting: {} ({})", ticket.label, ticket.id));
        }
        if let Some(job) = &self.setup_job {
            blockers.push(format!("setup step running: {}", job.progress()));
        }
        if !self.creating.is_empty()
            || !self.pending_codex.is_empty()
            || !self.pending_cli_hooks.is_empty()
            || !self.pending_sandbox.is_empty()
        {
            blockers.push(format!(
                "worktree or agent launch running: {}",
                self.creating.iter().map(|(_, branch, _)| branch.as_str()).collect::<Vec<_>>().join(", ")
            ));
        }
        // The last restart's handoff waits for the repositories found in the working folder; a new one would
        // replace it.
        if self.project_discovery.is_some() && (self.store.restart.is_some() || !self.resume.is_empty()) {
            blockers.push("opening the working folder's repositories".into());
        }
        if self.lifecycle_jobs.iter().any(|job| !job.is_finished()) {
            blockers.push("session or plan cleanup running".into());
        }
        if self.update.installing() {
            blockers.push("an update is being installed".into());
        }
        if self.startup_cleanup.as_ref().is_some_and(|job| !job.is_finished()) {
            blockers.push("startup cleanup running".into());
        }
        if !self.integrating.is_empty() || !self.integration_checks.is_empty() {
            blockers.push("integration running".into());
        }
        if self.cleanup.as_ref().is_some_and(|cleanup| cleanup.busy.is_some() || cleanup.rows.is_none())
            || self.plan_cleanup.as_ref().is_some_and(|cleanup| cleanup.busy)
        {
            blockers.push("worktree cleanup job running".into());
        }
        let connecting = self.connections.busy_names();
        if !connecting.is_empty() {
            blockers.push(format!("MCP connection under way: {}", connecting.join(", ")));
        }
        if self.plan_edit_open {
            blockers.push("unsaved plan edit is open; finish editing the plan first".into());
        }
        for pending in &self.proposals {
            blockers.push(format!("config change {} waits for the user to apply or reject it", pending.id));
        }
        blockers
    }

    /// What the restart after an update waits for: all of [`Self::restart_blockers`], and what only this restart has
    /// to look for, because nobody chose its moment. A turn still on the screen of an agent that already reported, the
    /// background work an agent's footer lists, a command in a shell, and any running editor, whose unsaved work
    /// nothing here can see. What cannot be seen at all is what the countdown is for.
    pub(super) fn update_blockers(&self) -> Vec<String> {
        let mut blockers = self.restart_blockers();
        for session in &self.sessions {
            let Some(terminal) = session.terminal.as_ref().filter(|terminal| !terminal.exited()) else { continue };
            let name = format!("{} ({})", session.title, session.id);
            if !session.is_agent() {
                if terminal.foreground_process() {
                    blockers.push(format!("shell {name} is running a command"));
                }
                continue;
            }
            if session.screen_busy && !matches!(session.status, AgentStatus::Working | AgentStatus::Starting) {
                blockers.push(format!("agent {name} is still in a turn"));
            }
            if let Some(work) = sessions::background_work(&terminal.screen_text(sessions::FOOTER_LINES)) {
                blockers.push(format!("agent {name} has background work: {work}"));
            }
        }
        let mut editors: Vec<_> =
            self.editors.iter().filter(|(_, terminal)| !terminal.exited()).map(|(root, _)| root).collect();
        editors
            .extend(self.parked_editors.iter().filter(|(_, terminal)| !terminal.exited()).map(|((root, _), _)| root));
        editors.sort();
        editors.dedup();
        blockers.extend(editors.into_iter().map(|root| format!("editor open in {}", root.display())));
        blockers
    }

    /// Relaunches with the arguments ATOMICS started with, but the workspace open now.
    pub(super) fn restart(&mut self, force: bool, reason: Option<String>, caller: Option<&str>) -> ControlResponse {
        let workspace = self.workspace.clone();
        self.restart_for(force, reason, caller, move || crate::restart::Target::current(workspace.as_deref()))
    }

    pub(super) fn restart_using(
        &mut self,
        force: bool,
        reason: Option<String>,
        target: impl FnOnce() -> anyhow::Result<crate::restart::Target>,
    ) -> ControlResponse {
        self.restart_for(force, reason, None, target)
    }

    fn restart_for(
        &mut self,
        force: bool,
        reason: Option<String>,
        caller: Option<&str>,
        target: impl FnOnce() -> anyhow::Result<crate::restart::Target>,
    ) -> ControlResponse {
        let result = (|| -> anyhow::Result<()> {
            if self.hook_error.is_some() {
                anyhow::bail!("this instance does not own its control socket");
            }
            let blockers = self.restart_blockers_for(caller);
            if !force && !blockers.is_empty() {
                anyhow::bail!("restart refused:\n- {}", blockers.join("\n- "));
            }
            let target = target()?;
            target.validate()?;
            self.governor.begin_restart(force)?;
            let saved = self.save_restart(reason);
            if let Err(error) = saved.and_then(|()| {
                // Recheck after saving: rebuilding/installing may have replaced the file.
                target.validate()?;
                target.spawn(std::process::id(), &paths::atomics_home()).map(|_| ())
            }) {
                self.governor.cancel_restart();
                self.store.restart = None;
                self.store.save(&paths::store_file())?;
                return Err(error);
            }
            // No further runtime actions may start work after the snapshot. This close
            // is already authorized and must not pass through session-close dialogs.
            self.restarting = true;
            self.client_events.push(ClientEvent::Viewport(egui::ViewportCommand::Close));
            self.window.request_repaint();
            Ok(())
        })();
        match result {
            Ok(()) => ControlResponse::ok(json!({"restarting":true, "old_version":crate::restart::version()})),
            Err(error) => ControlResponse::error(format!("{error:#}")),
        }
    }

    fn save_restart(&mut self, reason: Option<String>) -> anyhow::Result<()> {
        let viewport = self.window.viewport();
        for plan in self.plans.iter().filter(|plan| !plan.id.is_empty()) {
            plan.save_in(&paths::atomics_home())?;
        }
        let sessions: Vec<_> = self
            .running_sessions()
            .map(|(s, id)| self.session_record(s, id, s.last_prompt.as_deref()))
            .filter(|r| {
                !r.chief
                    || self.store.chief_recovery.is_none()
                    || self.sessions.iter().any(|s| s.chief && s.hooks_active && r.pane.as_ref() == Some(&s.id))
            })
            .map(|record| SessionRecord { updated: atomics_core::store::now(), ..record })
            .collect();
        for record in sessions.iter().filter(|r| !r.claude_session_id.is_empty()) {
            self.store.upsert(record.clone());
        }
        self.store.projects = self.open_projects.clone();
        self.store.chief_dock = Some(self.chief_dock());
        self.store.declared_previews = self.previews.declared.clone();
        self.store.restart = Some(RestartState {
            old_version: crate::restart::version().into(),
            reason,
            sessions,
            chief_open: self.chief_open,
            active: self.active.clone(),
            selected_plan: self.plans.get(self.selected_plan).map(|plan| plan.id.clone()),
            plan_view: self.plan_view,
            ungrouped: self.ungrouped,
            diff_open: self.diff_open,
            diff_root: self.diff_root.clone(),
            view: self.view.clone(),
            split: self.desktop_split,
            diff_split: self.desktop_diff_split,
            panel: match self.panel {
                PanelMode::Plan => "plan",
                PanelMode::Editor => "editor",
                PanelMode::Tickets => "tickets",
                PanelMode::Diff => "diff",
            }
            .into(),
            window_size: viewport.and_then(|viewport| viewport.inner),
            maximized: viewport.is_some_and(|viewport| viewport.maximized),
            unplanned: false,
        });
        self.store.save(&paths::store_file())
    }

    pub(super) fn restore_restart(&mut self) {
        let Some(restart) = self.store.restart.take() else { return };
        let previous = self.store.chief_recovery.clone();
        if let Some(record) = restart.sessions.iter().find(|record| record.chief) {
            self.store.chief_recovery = Some(record.clone());
        }
        if let Err(error) = self.store.save(&paths::store_file()) {
            self.store.chief_recovery = previous;
            self.store.restart = Some(restart);
            self.toast(format!("Could not consume restart handoff: {error:#}"));
            return;
        }
        self.event_seq += 1;
        let message = format!(
            "restarted: {} -> {}, reason {}",
            restart.old_version,
            crate::restart::version(),
            restart.reason.as_deref().unwrap_or("not specified")
        );
        self.restart_event = Some(json!({
            "seq":self.event_seq, "status":"restarted", "message":message,
            "old_version":restart.old_version, "new_version":crate::restart::version(),
            "reason":restart.reason, "at":atomics_core::store::now()
        }));
        self.resume = restart.sessions.clone();
        if !self.resume.iter().any(|record| record.chief) {
            self.resume.extend(self.store.chief_recovery.clone());
        }
        self.restart_note = Some(restart.reason.clone().unwrap_or_else(|| "reason not given".into()));
        if restart.unplanned {
            // Nobody handed off: the layout is the one the store keeps, and the launch's --open still applies.
            return;
        }
        // --open belongs to the original launch; the handoff already contains those agents.
        self.pending_open.clear();
        self.chief_open = restart.chief_open;
        self.active = restart.active.clone();
        self.selected_plan = restart
            .selected_plan
            .as_ref()
            .and_then(|id| self.plans.iter().position(|plan| &plan.id == id))
            .unwrap_or(self.selected_plan);
        self.plan_view = restart.plan_view;
        self.ungrouped = restart.ungrouped;
        self.diff_open = restart.diff_open;
        self.diff_root = restart.diff_root.clone();
        self.view = restart.view.clone();
        self.panel = match restart.panel.as_str() {
            "plan" => PanelMode::Plan,
            "tickets" if self.ticket_config().is_some() => PanelMode::Tickets,
            _ => PanelMode::Diff,
        };
        self.desktop_split = restart.split;
        self.desktop_diff_split = restart.diff_split;
        self.restart_layout = Some(restart);
    }

    /// The sessions the last run left running, when it ended without a handoff: a service restart, a kill or a
    /// crash. They are resumed as a restart's are, and the chief gets the restart event.
    pub(super) fn adopt_running(&mut self) {
        if self.store.restart.is_some() {
            return;
        }
        let mut running = self.store.running.clone().unwrap_or_else(|| atomics_core::store::Running {
            version: crate::restart::version().into(),
            sessions: Vec::new(),
        });
        if let Some(record) = &self.store.chief_recovery {
            running.sessions.retain(|session| !session.chief);
            running.sessions.push(record.clone());
        }
        if running.sessions.is_empty() {
            return;
        }
        self.store.restart = Some(RestartState {
            old_version: running.version,
            reason: Some(UNPLANNED.into()),
            sessions: running.sessions,
            unplanned: true,
            ..Default::default()
        });
    }

    /// Keeps [`Store::running`] in step with the sessions a restart would resume, so that a host that stops
    /// without a handoff resumes them too ([`Self::adopt_running`]). Written only when that list changes.
    pub(super) fn record_running(&mut self) {
        if self.hook_error.is_some() || self.restarting || self.shutting_down {
            return;
        }
        // A sandboxed agent reports no turns; the busy line it shows says one started.
        let started: Vec<usize> = (0..self.sessions.len())
            .filter(|&i| self.sessions[i].unsaved.is_some() && self.sessions[i].status == AgentStatus::Working)
            .collect();
        for index in started {
            self.conversation_saved(index);
        }
        // Prompts change every turn; the list changes only when what would be resumed does.
        let tasks = self.session_tasks(self.sessions.iter());
        let title = |s: &Session| self.session_title_for(s, tasks.get(s.id.as_str()).map(|(_, task)| *task));
        let mut sessions: Vec<_> =
            self.running_sessions().map(|(s, id)| self.session_record_titled(s, id, None, title(s))).collect();
        let mut chiefs = sessions.iter_mut().filter(|s| s.chief).peekable();
        if chiefs.peek().is_some() {
            let masks = self.chief_view_cleaner();
            let mut previous = std::mem::take(&mut self.running_chiefs);
            for chief in chiefs {
                let pane = chief.pane.clone().expect("running sessions have a pane");
                let cached = previous
                    .remove(&pane)
                    .filter(|old| Arc::ptr_eq(&old.masks, &masks) && old.original == *chief)
                    .unwrap_or_else(|| {
                        let mut masked = chief.clone();
                        Self::mask_session_record(&mut masked, &masks);
                        RunningChief { original: chief.clone(), masked, masks: masks.clone() }
                    });
                chief.clone_from(&cached.masked);
                self.running_chiefs.insert(pane, cached);
            }
        } else {
            self.running_chiefs.clear();
        }
        let running = (!sessions.is_empty())
            .then(|| atomics_core::store::Running { version: crate::restart::version().into(), sessions });
        if self.store.running != running || self.store.declared_previews != self.previews.declared {
            self.store.declared_previews.clone_from(&self.previews.declared);
            self.store.running = running;
            if let Err(error) = self.store.save_later(&paths::store_file()) {
                eprintln!("ATOMICS: saving the running sessions failed: {error:#}");
            }
        }
    }

    fn running_sessions(&self) -> impl Iterator<Item = (&Session, String)> {
        self.sessions
            .iter()
            .filter(|s| !self.is_chief_replacement(&s.id))
            .filter(|s| s.status != AgentStatus::Exited && s.terminal.as_ref().is_some_and(|t| !t.exited()))
            .filter_map(|s| {
                let id = match &s.claude_id {
                    Some(id) => id.clone(),
                    None if s.chief && !super::chief::session_chief_hooks(s) => String::new(),
                    // Keep this pane on the board even if Codex hasn't identified its conversation.
                    None if !s.chief && self.config.agent(&s.agent).is_some_and(|agent| agent.is_codex()) => {
                        String::new()
                    }
                    // Nor has a Copilot or Cursor CLI that never ran a hook, nor FreeHand, which has none
                    // ([`Self::cli_task_brief`]).
                    None if !s.chief
                        && self
                            .config
                            .agent(&s.agent)
                            .is_some_and(|agent| agent.is_copilot() || agent.is_cursor() || agent.is_freehand()) =>
                    {
                        String::new()
                    }
                    None => return None,
                };
                Some((s, id))
            })
    }

    pub(super) fn resume_record(&mut self, record: SessionRecord) {
        if record.chief || record.agent == "chief" {
            self.toast("Chief conversations can only be restored by the chief");
            return;
        }
        self.restore_record(record);
    }

    pub(super) fn restore_record(&mut self, mut record: SessionRecord) {
        record.thread = self.thread_of_record(&record);
        if record.chief && (self.chief_switch.is_some() || self.chief_of(&record.thread).is_some()) {
            return;
        }
        if !record.chief
            && (record.claude_session_id.trim().is_empty() || record.claude_session_id.starts_with('-'))
            && self.cli_task_brief(&record).is_none()
        {
            record.claude_session_id.clear();
            self.resume_failed(
                record,
                "No conversation ID was recorded. Select Resume to choose a conversation".into(),
            );
            return;
        }
        self.resume_conversation(record);
    }

    pub(super) fn resume_conversation(&mut self, record: SessionRecord) {
        if let Err(error) = self.start_restored_session(&record, ControlOrigin::Local) {
            self.resume_failed(record, error);
        }
    }

    /// The brief of the plan task a Copilot, Cursor or FreeHand agent ran, when its CLI never reported the
    /// conversation (it ran no hook; FreeHand has none). None can resume an unknown conversation without asking in
    /// its own picker, so such a task agent starts again from its brief, in the worktree that holds its work so far.
    /// A pane that is no task's waits on the board for Resume, which continues FreeHand's latest conversation in
    /// that folder and opens the others' pickers.
    fn cli_task_brief(&self, record: &SessionRecord) -> Option<String> {
        if record.chief || !record.claude_session_id.is_empty() {
            return None;
        }
        let agent = self.config.agent(&record.agent)?;
        if !(agent.is_copilot() || agent.is_cursor() || agent.is_freehand()) {
            return None;
        }
        let pane = record.pane.as_deref()?;
        self.plans.iter().filter(|plan| plan.is_open()).find_map(|plan| {
            let task = plan.tasks.iter().find(|task| task.session.as_deref() == Some(pane))?;
            Some(format!(
                "{}\n\nATOMICS restarted and could not resume your earlier conversation on this task. Its work so far \
                 may already be in this worktree: check git status and the log before you continue.",
                task.compose_brief_for(&plan.goal, None)
            ))
        })
    }

    pub(super) fn start_restored_session(
        &mut self,
        record: &SessionRecord,
        origin: ControlOrigin,
    ) -> Result<String, String> {
        let brief = self.cli_task_brief(record);
        let handoff = self.restart_event.is_some();
        let selection = (self.active.clone(), self.diff_root.clone(), self.focus_terminal.clone());
        // A plan or chat keeps its own provider and model through recovery, just as when its
        // resting chief is started again. The workspace default belongs only to its own thread.
        let selected = self.thread_start(&record.thread).0;
        let previous = ChiefAgent::from_name(&record.agent).unwrap_or(ChiefAgent::Claude);
        let different_chief = record.chief && previous != selected.agent;
        let args = if record.chief { self.chief_arguments(&selected) } else { Vec::new() };
        // A prompt starts a new turn: the chief's can call atomics_wait immediately, and an agent learns
        // that whatever it was running ended with ATOMICS. A scratch session not yet named had no first prompt,
        // so nothing ran in it; it would take the note for its name.
        let unprompted = paths::scratch_of(&record.cwd).is_some() && !record.named;
        let prompt = match (&self.restart_note, record.chief) {
            _ if brief.is_some() => brief.clone(),
            (Some(reason), false) if !unprompted => Some(format!(
                "ATOMICS restarted ({reason}) and resumed this session in its conversation. Anything still running \
                 here when ATOMICS stopped was ended. Check where your task stands, then carry on; if it was \
                 already done and reported, reply in one line and wait."
            )),
            _ => None,
        };
        // Task edits apply at explicit relaunch. Recovery uses the isolation of the saved session.
        let role = if different_chief
            && previous.supports_live_chief_switch()
            && selected.agent.supports_live_chief_switch()
        {
            Role::ChiefHandoff { provider: previous, conversation: record.claude_session_id.clone(), origin }
        } else if record.chief && handoff && selected.agent.supports_live_chief_switch() {
            Role::ChiefRestart(origin)
        } else if record.chief {
            Role::Chief(origin)
        } else {
            Role::Recover { sandbox: record.sandbox.as_deref(), managed_worktree: record.managed_worktree }
        };
        let cwd = if record.chief { self.chief_cwd().unwrap_or(record.cwd.clone()) } else { record.cwd.clone() };
        // It keeps its id: its plan task, the chief and whoever else kept the id still reach it.
        self.next_session_id = record.pane.clone().filter(|pane| !pane.starts_with(sessions::EXTERNAL));
        let agent = if record.chief { selected.agent.name() } else { &record.agent };
        let resume = if brief.is_some() {
            None
        } else if record.chief && !selected.agent.supports_live_chief_switch() {
            (!different_chief && !record.claude_session_id.is_empty())
                .then(|| record.claude_session_id.clone())
                .or_else(|| self.chief_resume(selected.agent))
        } else {
            (!different_chief && (!record.chief || !record.claude_session_id.is_empty()))
                .then(|| record.claude_session_id.clone())
        };
        self.next_chief_thread = record.chief.then(|| record.thread.clone());
        let started = self.start_as(agent, cwd, resume, args, prompt, role);
        self.next_session_id = None;
        self.next_chief_thread = None;
        let id = started?;
        if let Some(session) = self.sessions.iter_mut().find(|s| s.id == id) {
            if self.restart_note.is_some()
                        && record.pane.as_ref() == Some(&id)
                        && record.sandbox.is_none()
                        && session.sandbox.is_none()
                        // A starting session learns its sandbox name only once its terminal is attached.
                        && !self.pending_sandbox.iter().any(|(launch, _)| launch.id == id && matches!(launch.runtime, AgentRuntime::Sandbox(_)))
                        && let Some(ports) = self.store.declared_previews.get(&id)
            {
                self.previews.declared.insert(id.clone(), ports.clone());
            }
            if !record.chief {
                session.sandbox.clone_from(&record.sandbox);
                session.claude_id = Some(record.claude_session_id.clone()).filter(|id| !id.is_empty());
            }
            session.last_prompt = record.last_prompt.clone();
            session.resumed_at = Some(Instant::now());
            if record.named {
                session.rename(&record.title);
            }
        }
        self.relink_tasks(record, &id);
        if handoff {
            (self.active, self.diff_root, self.focus_terminal) = selection;
            if self.active == record.pane && record.pane.is_some() {
                self.active = Some(id.clone());
            }
        }
        if record.chief {
            if let Some(event) = &mut self.restart_event {
                event["session"] = json!(id);
            }
            self.focus_terminal = self.chief_open.then(|| id.clone());
        }
        Ok(id)
    }

    /// Points the plan tasks `record`'s session worked on at session `id`.
    fn relink_tasks(&mut self, record: &SessionRecord, id: &str) {
        for plan in &mut self.plans {
            let mut changed = false;
            for task in &mut plan.tasks {
                if record.pane.is_some() && task.session == record.pane && task.session.as_deref() != Some(id) {
                    task.session = Some(id.to_string());
                    changed = true;
                }
            }
            if changed && let Err(error) = plan.save_later_in(&paths::atomics_home()) {
                eprintln!("ATOMICS: saving resumed task session failed: {error:#}");
            }
        }
    }

    /// A session that could not be resumed stays on the board, exited, under its id: its tile says why and
    /// offers to resume it again.
    fn resume_failed(&mut self, record: SessionRecord, error: String) {
        let id = record
            .pane
            .clone()
            .filter(|pane| !pane.starts_with(sessions::EXTERNAL) && !self.sessions.iter().any(|s| &s.id == pane))
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        let agent = match self.config.agent(&record.agent) {
            Some(agent) if !record.chief => agent.clone(),
            _ => atomics_core::config::AgentConfig {
                name: record.agent.clone(),
                command: Vec::new(),
                kind: if record.chief { AgentKind::Claude } else { AgentKind::Generic },
                busy_text: None,
                isolation: None,
            },
        };
        let input_access =
            if record.sandbox.is_some() { InputAccess::Controller } else { self.bare_input_access(&agent) };
        let mut session = Session::starting(
            id.clone(),
            &agent,
            record.cwd.clone(),
            record.chief,
            record.managed_worktree,
            &self.wake,
            input_access,
        );
        session.status = AgentStatus::Exited;
        session.claude_id = Some(record.claude_session_id.clone()).filter(|id| !id.is_empty());
        session.sandbox = record.sandbox.clone();
        session.unsaved = record.unsaved.clone();
        session.last_prompt = record.last_prompt.clone();
        if record.named {
            session.rename(&record.title);
        }
        session.last_message = Some(format!("Could not resume it: {error}"));
        session.warning = session.last_message.clone();
        self.sessions.push(session);
        self.relink_tasks(&record, &id);
        self.toast(format!("Could not resume {}: {error}", record.title));
    }
}

/// Why sessions resume when the last run left no handoff.
const UNPLANNED: &str = "the host stopped without a handoff: its service was restarted, or it was killed or crashed";

#[cfg(test)]
mod tests {
    use super::super::tests::{request, session, with_app};
    use super::*;

    fn refused(app: &mut Desktop<'_>, expected: &str) {
        let response = request(app, json!({"cmd":"restart"}));
        assert!(!response.ok);
        assert!(response.error.unwrap().contains(expected), "expected {expected}");
        assert!(!app.runtime.restarting);
        assert!(app.runtime.store.restart.is_none());
        let forced = app.runtime.restart_using(true, None, || {
            Ok(crate::restart::Target { executable: PathBuf::from("/missing/atomics"), command: vec![] })
        });
        assert!(
            forced.error.unwrap().contains("target is missing"),
            "force must bypass {expected}, but validate the binary"
        );
    }

    #[test]
    fn restart_refuses_each_busy_condition_and_allows_idle_accepted_and_chief_turns() {
        with_app(
            "app::restart::tests::restart_refuses_each_busy_condition_and_allows_idle_accepted_and_chief_turns",
            |app, _| {
                for status in [AgentStatus::Working, AgentStatus::Starting, AgentStatus::NeedsInput] {
                    app.runtime.sessions = vec![session("worker", AgentKind::Claude, status, &app.runtime.launch_dir)];
                    refused(
                        app,
                        if status == AgentStatus::NeedsInput { "approval or question" } else { status.label() },
                    );
                }
                app.runtime.sessions[0].status = AgentStatus::Idle;
                app.runtime.sessions[0].approval_hold = true;
                refused(app, "approval or question");
                app.runtime.sessions[0].approval_hold = false;
                app.runtime.sessions[0].approvals.push(PendingApproval {
                    id: "approval".into(),
                    reply: None,
                    request: ApprovalRequest {
                        tool: "Bash".into(),
                        command: None,
                        cwd: app.runtime.launch_dir.clone(),
                        reason: None,
                        input: json!({}),
                        warning: None,
                    },
                    native: None,
                    stash: Default::default(),
                });
                refused(app, "approval or question");
                app.runtime.sessions[0].approvals.clear();
                app.runtime.pending_questions.insert("worker".into());
                refused(app, "question pending for worker");
                app.runtime.pending_questions.clear();
                app.runtime.creating.push((PathBuf::new(), "branch".into(), PathBuf::new()));
                refused(app, "worktree");
                app.runtime.creating.clear();
                app.runtime.integrating.insert(("plan".into(), "task".into()));
                refused(app, "integration");
                app.runtime.integrating.clear();
                app.runtime
                    .integration_checks
                    .insert(("plan".into(), "task".into()), (1, Instant::now() + Duration::from_secs(60)));
                refused(app, "integration");
                app.runtime.integration_checks.clear();
                app.runtime.plan_edit_open = true;
                refused(app, "unsaved plan edit");
                app.runtime.plan_edit_open = false;
                app.runtime.sessions[0].held.push("message awaiting permission".into());
                refused(app, "undelivered message");
                app.runtime.sessions[0].held.clear();
                let (tx, rx) = app.runtime.wake.channel();
                app.runtime.cleanup = Some(Cleanup {
                    repo: app.runtime.launch_dir.clone(),
                    rows: None,
                    sandboxes: Default::default(),
                    busy: None,
                    log: vec![],
                    tx,
                    rx,
                });
                refused(app, "cleanup job");
                app.runtime.cleanup = None;
                let (client, server) = std::os::unix::net::UnixStream::pair().unwrap();
                client.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
                let governor = app.runtime.governor.clone();
                let queue =
                    std::thread::spawn(move || governor.serve(&server, &json!({"cmd":"queue", "label":"test suite"})));
                let mut line = String::new();
                std::io::BufRead::read_line(&mut std::io::BufReader::new(&client), &mut line).unwrap();
                assert!(line.contains("granted"));
                refused(app, "queue slot held: test suite");
                drop(client);
                queue.join().unwrap().unwrap();
                for status in [AgentStatus::Idle, AgentStatus::Done, AgentStatus::Exited] {
                    app.runtime.sessions[0].status = status;
                    assert!(app.runtime.restart_blockers().is_empty());
                }
                app.runtime.sessions[0].chief = true;
                app.runtime.sessions[0].status = AgentStatus::Working;
                let chief = app.runtime.sessions[0].id.clone();
                assert!(app.runtime.restart_blockers_for(Some(&chief)).is_empty(), "the chief that asks hands off");
                assert_eq!(app.runtime.restart_blockers_for(Some("someone-else")).len(), 1, "anyone else waits for it");
                assert_eq!(app.runtime.restart_blockers().len(), 1, "as a request from nobody does");
                refused(app, "is working");
                let response = request(app, json!({"cmd":"restart", "pane":"someone-else"}));
                assert!(response.error.unwrap().contains("is working"), "another session is not the chief");
                app.runtime.sessions[0].approval_hold = true;
                assert!(!app.runtime.restart_blockers_for(Some(&chief)).is_empty(), "what is the user's still counts");
                refused(app, "approval or question");
            },
        );
    }

    /// While the working folder's repositories are discovered, the handoff of the restart that started this
    /// instance waits to be restored: a new restart would replace it, so it waits too.
    #[test]
    fn restart_waits_for_working_folder_discovery_with_a_handoff_waiting() {
        with_app("app::restart::tests::restart_waits_for_working_folder_discovery_with_a_handoff_waiting", |app, _| {
            let folder = crate::test_support::tempdir().unwrap();
            let repo = folder.path().join("service");
            std::fs::create_dir(&repo).unwrap();
            git::git(&repo, &["init", "-q", "-b", "main"]).unwrap();
            app.runtime.start_initial_projects(vec![folder.path().to_path_buf()], None);
            assert!(app.runtime.project_discovery.is_some(), "a folder that is no repository is searched");
            assert!(!app.runtime.restart_blockers().iter().any(|b| b.contains("working folder")), "no handoff waits");
            app.runtime.store.restart = Some(RestartState { old_version: "earlier".into(), ..Default::default() });
            let response = request(app, json!({"cmd":"restart"}));
            assert!(response.error.unwrap().contains("opening the working folder's repositories"));
            assert!(!app.runtime.restarting);
            assert_eq!(app.runtime.store.restart.as_ref().unwrap().old_version, "earlier", "the handoff stays");
            app.runtime.wait_for_project_discovery();
            assert!(app.runtime.project_discovery.is_none());
            assert!(!app.runtime.restart_blockers().iter().any(|b| b.contains("working folder")));
        });
    }

    #[test]
    fn the_chief_that_asks_restarts_over_its_own_turn() {
        with_app("app::restart::tests::the_chief_that_asks_restarts_over_its_own_turn", |app, _| {
            let mut chief = session("chief", AgentKind::Claude, AgentStatus::Working, &app.runtime.launch_dir);
            chief.chief = true;
            app.runtime.sessions = vec![chief];
            let exe = paths::atomics_home().join("version-probe");
            crate::test_support::write_program(&exe, "#!/bin/sh\ntest \"$1\" = --version\n");
            let target = || {
                Ok(crate::restart::Target {
                    executable: exe.clone(),
                    command: vec![crate::test_support::program("true").into()],
                })
            };
            let refused = app.runtime.restart_for(false, None, Some("someone-else"), target);
            assert!(refused.error.unwrap().contains("chief"));
            assert!(!app.runtime.restarting);
            let handed_off = app.runtime.restart_for(false, None, Some("chief"), target);
            assert!(handed_off.ok, "{handed_off:?}");
            assert!(app.runtime.restarting);
        });
    }

    #[test]
    fn restart_snapshot_saves_all_plans_live_session_ids_and_layout() {
        with_app("app::restart::tests::restart_snapshot_saves_all_plans_live_session_ids_and_layout", |app, _ctx| {
            app.runtime.config.chief.command = vec!["/bin/sh".into(), "-c".into(), "exec sleep 30".into()];
            app.runtime.config.chief.args.clear();
            let id = app.runtime.start_chief(None).unwrap();
            super::super::tests::wait_started(app.runtime, &id);
            let claude_id = app.runtime.sessions[0].claude_id.clone().unwrap();
            app.runtime.plans =
                vec![Plan { id: "saved-plan".into(), goal: "save all plans".into(), ..Default::default() }];
            app.runtime.chief_open = true;
            app.runtime.store.chief_dock = Some(ChiefDock::Docked);
            app.runtime.desktop_split = Some(700.0);
            app.runtime.save_restart(Some("snapshot test".into())).unwrap();
            let saved = Store::load(&paths::store_file());
            assert_eq!(saved.sessions[0].claude_session_id, claude_id);
            assert!(saved.sessions[0].chief);
            let handoff = saved.restart.unwrap();
            assert_eq!(handoff.sessions.len(), 1);
            assert_eq!(handoff.sessions[0].pane.as_deref(), Some(id.as_str()));
            assert_eq!(handoff.sessions[0].claude_session_id, claude_id);
            assert!(handoff.chief_open);
            assert_eq!(handoff.split, Some(700.0));
            assert_eq!(plan::load_plans(&paths::atomics_home()).unwrap().0[0].goal, "save all plans");
            app.runtime.shutdown();
        });
    }

    #[test]
    fn restart_force_bypasses_busy_checks_but_never_validation_or_save_failures() {
        with_app(
            "app::restart::tests::restart_force_bypasses_busy_checks_but_never_validation_or_save_failures",
            |app, _| {
                app.runtime.plan_edit_open = true;
                let missing = || {
                    Ok(crate::restart::Target {
                        executable: PathBuf::from("/missing/atomics"),
                        command: vec![crate::test_support::program("true").into()],
                    })
                };
                let refused = app.runtime.restart_using(false, None, missing);
                assert!(refused.error.unwrap().contains("unsaved plan edit"));
                let forced = app.runtime.restart_using(true, None, missing);
                assert!(forced.error.unwrap().contains("target is missing"));
                assert!(!app.runtime.restarting);
                let exe = paths::atomics_home().join("version-probe");
                crate::test_support::write_program(&exe, "#!/bin/sh\ntest \"$1\" = --version\n");
                let target = || {
                    Ok(crate::restart::Target {
                        executable: exe.clone(),
                        command: vec![crate::test_support::program("true").into()],
                    })
                };
                let store_path = paths::store_file();
                std::fs::remove_file(&store_path).unwrap();
                std::fs::create_dir(&store_path).unwrap();
                assert!(!app.runtime.restart_using(true, None, target).ok);
                assert!(!app.runtime.restarting);
                assert!(!app.runtime.governor.admissions_paused());
                std::fs::remove_dir(&store_path).unwrap();
                let forced = app.runtime.restart_using(true, Some("force test".into()), target);
                assert!(forced.ok, "{forced:?}");
                assert!(app.runtime.restarting);
                assert!(app.runtime.governor.admissions_paused());
                assert!(
                    app.runtime
                        .client_events
                        .iter()
                        .any(|event| matches!(event, ClientEvent::Viewport(egui::ViewportCommand::Close)))
                );
                assert_eq!(Store::load(&store_path).restart.unwrap().reason.as_deref(), Some("force test"));
            },
        );
    }

    #[test]
    fn restart_startup_resumes_chief_role_ids_layout_and_delivers_event_once() {
        with_app(
            "app::restart::tests::restart_startup_resumes_chief_role_ids_layout_and_delivers_event_once",
            |app, ctx| {
                std::fs::write(
                    paths::config_file(),
                    "[chief]\ncommand = [\"/bin/sh\", \"-c\", \"exec sleep 30\"]\nargs = []\n",
                )
                .unwrap();
                let record = SessionRecord {
                    thread: String::new(),
                    chief: true,
                    pane: Some("old-pane".into()),
                    claude_session_id: "saved-claude-id".into(),
                    agent: "chief".into(),
                    cwd: app.runtime.launch_dir.clone(),
                    title: "chief".into(),
                    last_prompt: Some("carry on".into()),
                    updated: 0,
                    sandbox: None,
                    managed_worktree: None,
                    named: false,
                    unsaved: None,
                };
                app.runtime.store.chief_dock = Some(ChiefDock::Docked);
                app.runtime.store.chief_width = Some(500.0);
                app.runtime.store.restart = Some(RestartState {
                    old_version: "old-commit".into(),
                    reason: Some("new build".into()),
                    sessions: vec![record],
                    chief_open: true,
                    active: Some("old-pane".into()),
                    diff_open: true,
                    split: Some(600.0),
                    diff_split: Some(DiffSplit::Never),
                    ..Default::default()
                });
                app.runtime.store.save(&paths::store_file()).unwrap();
                app.runtime.shutdown();
                let cc = eframe::CreationContext::_new_kittest(ctx.clone());
                let mut reopened = State::new(&cc, Options::default(), &crate::load_icon());
                reopened.relay = app.runtime.relay.clone();
                reopened.runtime_tick();
                assert_eq!(reopened.sessions.len(), 1);
                let id = reopened.sessions[0].id.clone();
                super::super::tests::wait_started(&mut reopened, &id);
                let chief = &reopened.sessions[0];
                assert!(chief.chief);
                assert_eq!(chief.id, "old-pane", "the chief keeps its id across a restart");
                assert_eq!(chief.claude_id.as_deref(), Some("saved-claude-id"));
                assert_eq!(chief.last_prompt.as_deref(), Some("carry on"));
                assert_eq!(reopened.active.as_deref(), Some(chief.id.as_str()));
                assert!(reopened.chief_open);
                assert_eq!(reopened.chief_dock(), ChiefDock::Docked);
                assert_eq!(reopened.store.chief_width, Some(500.0));
                assert_eq!(reopened.desktop_split, Some(600.0));
                assert_eq!(reopened.desktop_diff_split, Some(DiffSplit::Never));
                let (tx, rx) = channel();
                reopened.control(
                    serde_json::from_value(
                        json!({"cmd":"wait", "after":999999, "statuses":["heartbeat"], "timeout_secs":0}),
                    )
                    .unwrap(),
                    tx,
                );
                let ControlOutcome::Done(response) = rx.recv().unwrap() else { panic!("wait response") };
                let event = &response.result["events"][0];
                assert_eq!(event["status"], "restarted");
                assert!(event["message"].as_str().unwrap().starts_with("restarted: old-commit -> "));
                assert!(event["message"].as_str().unwrap().ends_with(", reason new build"));
                assert!(reopened.restart_event.is_none());
                assert!(Store::load(&paths::store_file()).restart.is_none());
                reopened.shutdown();
            },
        );
    }

    #[test]
    fn autostart_continues_the_configured_chief_in_its_folder_once() {
        with_app("app::restart::tests::autostart_continues_the_configured_chief_in_its_folder_once", |app, ctx| {
            let home = app.runtime.launch_dir.join("chief-home");
            std::fs::create_dir_all(&home).unwrap();
            std::fs::write(
                paths::config_file(),
                format!(
                    "[chief]\ncommand = [\"/bin/sh\", \"-c\", \"exec sleep 30\"]\nargs = []\ncwd = {:?}\nresume = \"pinned-claude-id\"\nautostart = true\n",
                    home.display().to_string()
                ),
            )
            .unwrap();
            app.runtime.shutdown();
            let cc = eframe::CreationContext::_new_kittest(ctx.clone());
            let mut started = State::new(&cc, Options::default(), &crate::load_icon());
            started.runtime_tick();
            started.runtime_tick();
            assert_eq!(started.sessions.iter().filter(|s| s.chief).count(), 1);
            let id = started.sessions.iter().find(|s| s.chief).unwrap().id.clone();
            super::super::tests::wait_started(&mut started, &id);
            let chief = started.sessions.iter().find(|s| s.chief).unwrap();
            assert_eq!(chief.claude_id.as_deref(), Some("pinned-claude-id"));
            assert_eq!(chief.cwd, home);
            assert!(started.chief_open);

            // A restart that brings the chief back gets no second one.
            started.store.restart = Some(RestartState {
                old_version: "old-commit".into(),
                sessions: vec![SessionRecord {
                    thread: String::new(),
                    chief: true,
                    pane: Some("old-pane".into()),
                    claude_session_id: "restarted-claude-id".into(),
                    agent: "chief".into(),
                    // Where its shell last was: the restart still resumes it in `[chief] cwd`.
                    cwd: started.launch_dir.clone(),
                    title: "chief".into(),
                    last_prompt: None,
                    updated: 0,
                    sandbox: None,
                    managed_worktree: None,
                    named: false,
                    unsaved: None,
                }],
                chief_open: true,
                ..Default::default()
            });
            started.store.save(&paths::store_file()).unwrap();
            started.shutdown();
            let mut restarted = State::new(&cc, Options::default(), &crate::load_icon());
            restarted.runtime_tick();
            restarted.runtime_tick();
            let id = restarted.sessions.iter().find(|s| s.chief).unwrap().id.clone();
            super::super::tests::wait_started(&mut restarted, &id);
            let chiefs: Vec<_> = restarted.sessions.iter().filter(|s| s.chief).collect();
            assert_eq!(chiefs.len(), 1);
            assert_eq!(chiefs[0].claude_id.as_deref(), Some("restarted-claude-id"));
            assert_eq!(chiefs[0].cwd, home);
            restarted.shutdown();
        });
    }

    #[test]
    fn a_restart_resumes_scratch_sessions_in_their_folders_with_their_names() {
        with_app(
            "app::restart::tests::a_restart_resumes_scratch_sessions_in_their_folders_with_their_names",
            |app, ctx| {
                // Stands in for Claude: a resumable agent. Agents are sandboxed; this session is bare.
                let agent = "\n[[agents]]\nname = \"stand-in\"\ncommand = [\"/bin/sh\", \"-c\", \"exec sleep 600\"]\nkind = \"claude\"\n";
                let config = std::fs::read_to_string(paths::config_file()).unwrap();
                let config = config.replace("mode = \"bare\"", "mode = \"sandbox\"") + agent;
                std::fs::write(paths::config_file(), config).unwrap();
                app.runtime.config = Config::load_or_create(&paths::config_file()).unwrap();
                assert_eq!(app.runtime.config.isolation.mode, atomics_core::isolation::IsolationMode::Sandbox);
                let start =
                    json!({"cmd":"start","agent":"stand-in","prompt":"Plan the offsite agenda","isolation":"bare"});
                let response = request(app, start);
                assert!(response.ok, "{:?}", response.error);
                super::super::tests::wait_started(app.runtime, response.result["id"].as_str().unwrap());
                let scratch = paths::scratch_of(Path::new(response.result["folder"].as_str().unwrap())).unwrap();
                let orphan = paths::scratch_dir().join("orphan1");
                std::fs::create_dir(&orphan).unwrap();
                std::fs::File::open(&orphan)
                    .unwrap()
                    .set_modified(SystemTime::now() - Duration::from_secs(3600))
                    .unwrap();
                app.runtime.show_ungrouped();
                app.runtime.save_restart(Some("new build".into())).unwrap();
                app.runtime.restarting = true;
                app.runtime.shutdown();
                assert!(scratch.is_dir(), "a restart keeps scratch folders");

                let cc = eframe::CreationContext::_new_kittest(ctx.clone());
                let mut reopened = State::new(&cc, Options::default(), &crate::load_icon());
                reopened.relay = app.runtime.relay.clone();
                reopened.startup_cleanup.take().unwrap().join().unwrap();
                assert!(scratch.is_dir() && !orphan.exists(), "only the handoff's scratch folders survive startup");
                reopened.runtime_tick();
                let id = reopened.sessions[0].id.clone();
                super::super::tests::wait_started(&mut reopened, &id);
                let [session] = &reopened.sessions[..] else { panic!("one resumed session") };
                assert_eq!(session.scratch.as_ref(), Some(&scratch));
                assert_eq!(session.cwd, scratch);
                assert_eq!(session.title, "Plan the offsite agenda");
                assert_eq!(session.naming, Naming::Named);
                assert!(session.sandbox.is_none() && session.terminal.is_some(), "it resumes bare, where it ran");
                assert!(reopened.ungrouped && reopened.visible_sessions() == [0]);
                reopened.shutdown();
                assert!(!scratch.exists(), "quitting after the restart ends it");
            },
        );
    }

    /// The Claude stand-in's log of how it was started, one JSON object per start (tests/fixtures/claude).
    fn starts() -> Vec<serde_json::Value> {
        let log = crate::setup::agent_claude_dir().join("stand-in.log");
        std::fs::read_to_string(log)
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
            .filter(|start| start.get("sent_now").is_none())
            .collect()
    }

    fn until(what: &str, state: &mut State, mut done: impl FnMut(&mut State) -> bool) {
        let deadline = Instant::now() + crate::test_support::scaled_timeout(Duration::from_secs(20));
        while !done(state) {
            let screens: Vec<_> = state.sessions.iter().map(|s| screen(state, &s.id)).collect();
            assert!(Instant::now() < deadline, "timed out waiting for {what}: {screens:#?}");
            state.runtime_tick();
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn screen(state: &State, id: &str) -> String {
        let session = state.sessions.iter().find(|s| s.id == id).unwrap();
        session.terminal.as_ref().map(|terminal| terminal.screen_text(40)).unwrap_or_default()
    }

    /// A Claude agent in a folder Claude had not opened waited at the folder-trust question, so Claude never
    /// saved its conversation, and ATOMICS restarted. It used to be resumed with `--resume` for that id, and Claude
    /// died with "No conversation found with session ID". It starts again under its id with its prompt instead;
    /// once a turn started, a resume continues the saved conversation.
    #[test]
    fn a_claude_conversation_never_saved_starts_again_under_its_id_with_its_prompt() {
        with_app(
            "app::restart::tests::a_claude_conversation_never_saved_starts_again_under_its_id_with_its_prompt",
            |app, ctx| {
                let program = super::super::tests::fixture_agent("claude");
                let agent =
                    format!("\n[[agents]]\nname = \"stand-in\"\ncommand = [{:?}]\nkind = \"claude\"\n", program);
                let config = std::fs::read_to_string(paths::config_file()).unwrap() + &agent;
                std::fs::write(paths::config_file(), config).unwrap();
                app.runtime.config = Config::load_or_create(&paths::config_file()).unwrap();
                let folder = app.runtime.launch_dir.join("new-repository");
                std::fs::create_dir_all(&folder).unwrap();
                let start = json!({"cmd":"start","agent":"stand-in","folder":folder,"prompt":"Write the parser"});
                let response = request(app, start);
                assert!(response.ok, "{:?}", response.error);
                let id = response.result["id"].as_str().unwrap().to_string();
                super::super::tests::wait_started(app.runtime, &id);
                until("the folder-trust question", app.runtime, |state| screen(state, &id).contains("Do you trust"));
                let session = app.runtime.sessions.iter().find(|s| s.id == id).unwrap();
                let conversation = session.claude_id.clone().unwrap();
                let record = app.runtime.store.sessions.iter().find(|r| r.claude_session_id == conversation).unwrap();
                assert_eq!(record.unsaved.as_ref().unwrap().prompt.as_deref(), Some("Write the parser"));

                // ATOMICS restarts while the question waits: Claude saved nothing.
                app.runtime.save_restart(Some("new build".into())).unwrap();
                app.runtime.restarting = true;
                app.runtime.shutdown();
                let cc = eframe::CreationContext::_new_kittest(ctx.clone());
                let mut reopened = State::new(&cc, Options::default(), &crate::load_icon());
                reopened.relay = app.runtime.relay.clone();
                reopened.runtime_tick();
                super::super::tests::wait_started(&mut reopened, &id);
                until("the folder-trust question again", &mut reopened, |state| {
                    screen(state, &id).contains("Do you trust") || screen(state, &id).contains("No conversation")
                });
                let resumed = starts().pop().unwrap();
                assert_eq!(resumed["resume"], serde_json::Value::Null, "never --resume a conversation never saved");
                assert_eq!(resumed["session_id"], conversation.as_str(), "it starts again under its id");
                assert_eq!(resumed["prompt"], "Write the parser", "with the prompt it was started with");
                let session = reopened.sessions.iter().find(|s| s.id == id).unwrap();
                session.terminal.as_ref().unwrap().write(b"1".to_vec());
                until("its first turn", &mut reopened, |state| screen(state, &id).contains("> Write the parser"));
                assert!(crate::setup::claude_conversation_saved(&conversation));

                // Its first turn started: Claude saved it, and a Resume continues it.
                let event = json!({"hook_event_name":"UserPromptSubmit", "session_id":conversation, "cwd":folder,
                                   "prompt":"Write the parser"});
                reopened.on_hook(HookMessage {
                    pane: Some(id.clone()),
                    ancestors: vec![],
                    delivered: Vec::new(),
                    approval_reply: None,
                    event: atomics_core::hook::HookEvent::from_payload(&event).unwrap(),
                });
                let record = reopened.store.sessions.iter().find(|r| r.claude_session_id == conversation).unwrap();
                assert!(record.unsaved.is_none(), "a turn started: the conversation is saved");
                reopened.resume_exited(&id);
                reopened.runtime_tick();
                super::super::tests::wait_started(&mut reopened, &id);
                until("the resumed conversation", &mut reopened, |_| starts().len() == 3);
                let resumed = starts().pop().unwrap();
                assert_eq!(resumed["resume"], conversation.as_str());
                assert_eq!(resumed["session_id"], serde_json::Value::Null);
                reopened.shutdown();
            },
        );
    }

    /// A host that stopped without a handoff (its service restarted it, or it was killed) left what ran in the
    /// store: the next start resumes those sessions under their ids, tells the agents, and gives the chief the
    /// restart event. Quitting the window ends them for good instead.
    #[test]
    fn sessions_running_when_the_host_stopped_without_a_handoff_resume_under_their_ids() {
        with_app(
            "app::restart::tests::sessions_running_when_the_host_stopped_without_a_handoff_resume_under_their_ids",
            |app, ctx| {
                let program = super::super::tests::fixture_agent("claude");
                let agent =
                    format!("\n[[agents]]\nname = \"stand-in\"\ncommand = [{:?}]\nkind = \"claude\"\n", program);
                let config = std::fs::read_to_string(paths::config_file()).unwrap() + &agent;
                std::fs::write(paths::config_file(), config).unwrap();
                app.runtime.config = Config::load_or_create(&paths::config_file()).unwrap();
                let folder = app.runtime.launch_dir.clone();
                let trusted = crate::setup::agent_claude_dir().join("trusted-folders");
                std::fs::create_dir_all(trusted.parent().unwrap()).unwrap();
                std::fs::write(&trusted, format!("{}\n", folder.canonicalize().unwrap().display())).unwrap();
                let start = json!({"cmd":"start","agent":"stand-in","folder":folder,"prompt":"Write the parser"});
                let response = request(app, start);
                assert!(response.ok, "{:?}", response.error);
                let id = response.result["id"].as_str().unwrap().to_string();
                super::super::tests::wait_started(app.runtime, &id);
                until("its first turn", app.runtime, |state| screen(state, &id).contains("> Write the parser"));
                let conversation = app.runtime.sessions.iter().find(|s| s.id == id).unwrap().claude_id.clone().unwrap();
                let preview = atomics_core::preview::Preview {
                    port: 5173,
                    path: "/demo".into(),
                    label: "Web".into(),
                    ..Default::default()
                };
                app.runtime.previews.declared.insert(id.clone(), vec![preview.clone()]);
                app.runtime.runtime_tick();
                let running = Store::load(&paths::store_file()).running.expect("what runs is recorded as it starts");
                assert_eq!(running.sessions.len(), 1);
                assert_eq!(running.sessions[0].pane.as_deref(), Some(id.as_str()));

                // The host is gone without a word: no handoff, no quit. What it left on disk is what it last wrote.
                let left = std::fs::read(paths::store_file()).unwrap();
                app.runtime.shutdown();
                std::fs::write(paths::store_file(), left).unwrap();
                let cc = eframe::CreationContext::_new_kittest(ctx.clone());
                let mut reopened = State::new(&cc, Options::default(), &crate::load_icon());
                reopened.relay = app.runtime.relay.clone();
                reopened.runtime_tick();
                super::super::tests::wait_started(&mut reopened, &id);
                until("the resumed start", &mut reopened, |_| starts().len() == 2);
                let session = reopened.sessions.iter().find(|s| s.claude_id.is_some()).unwrap();
                assert_eq!(session.id, id, "a resumed session keeps its id");
                assert_eq!(session.claude_id.as_deref(), Some(conversation.as_str()));
                assert_eq!(
                    reopened.previews.list(&id),
                    vec![preview.for_storage()],
                    "the host restores the saved declaration"
                );
                let resumed = starts().pop().unwrap();
                assert_eq!(resumed["resume"], conversation.as_str());
                let note = resumed["prompt"].as_str().unwrap();
                assert!(note.starts_with("ATOMICS restarted (the host stopped without a handoff"), "{note}");
                let event = reopened.restart_event.as_ref().expect("the chief's restart event");
                assert!(event["message"].as_str().unwrap().contains("without a handoff"), "{event}");
                // A Resume pressed later is not a restart: nothing more is said.
                reopened.runtime_tick();
                assert!(reopened.restart_note.is_none());

                // Quitting the window ends what ran: nothing resumes at the next start.
                reopened.shutdown();
                assert!(Store::load(&paths::store_file()).running.is_none());
            },
        );
    }

    #[test]
    fn recovery_keeps_the_recorded_sandbox_after_a_task_edit() {
        with_app("app::restart::tests::recovery_keeps_the_recorded_sandbox_after_a_task_edit", |app, _| {
            let (_dir, repo) = super::super::tests::repository();
            let bin = crate::test_support::tempdir().unwrap();
            app.runtime.sbx = crate::sandbox::fake::install(bin.path()).display().to_string();
            let mut worker = session("worker", AgentKind::Claude, AgentStatus::Idle, &repo);
            worker.agent = "claude".into();
            worker.sandbox = Some("atomics-original".into());
            let record = app.runtime.session_record(&worker, "conversation".into(), None);
            app.runtime.plans = vec![Plan {
                tasks: vec![Task {
                    session: Some(worker.id),
                    approved: Some(false),
                    isolation: Some(atomics_core::isolation::IsolationMode::Bare),
                    ..Default::default()
                }],
                ..Default::default()
            }];
            app.runtime.resume_record(record);
            let launch = &app.runtime.pending_sandbox[0].0;
            assert!(matches!(&launch.runtime, AgentRuntime::Sandbox(sandbox) if sandbox.name == "atomics-original"));
            assert_eq!(app.runtime.plans[0].tasks[0].approved, Some(false));
        });
    }

    #[test]
    fn recovery_requires_a_conversation_id_before_resuming_codex() {
        with_app("app::restart::tests::recovery_requires_a_conversation_id_before_resuming_codex", |app, _| {
            let folder = app.runtime.launch_dir.clone();
            let bin = crate::test_support::tempdir().unwrap();
            let program = bin.path().join("codex");
            crate::test_support::write_program(
                &program,
                r#"#!/bin/sh
if [ "$1" = --version ]; then echo 'codex-cli 0.164.0'; exit 0; fi
for arg do last=$arg; done
if [ "$last" = resume ]; then echo 'choose a conversation'; fi
exec sleep 60
"#,
            );
            app.runtime.config.agents.iter_mut().find(|agent| agent.name == "codex").unwrap().command =
                vec![program.display().to_string()];
            super::super::tests::persist_config(app.runtime);
            let known = app.runtime.start("codex", folder.clone(), None, vec![], None).unwrap();
            let unknown = app.runtime.start("codex", folder.clone(), None, vec![], None).unwrap();
            for id in [&known, &unknown] {
                super::super::tests::wait_started(app.runtime, id);
            }
            let event = json!({"hook_event_name":"SessionStart", "session_id":"thread-one", "cwd":folder});
            app.runtime.on_hook(HookMessage {
                pane: Some(known.clone()),
                ancestors: vec![],
                delivered: vec![],
                approval_reply: None,
                event: atomics_core::hook::HookEvent::from_payload(&event).unwrap(),
            });
            app.runtime.record_running();
            app.runtime.sessions.clear();
            app.runtime.store = Store::load(&paths::store_file());
            app.runtime.adopt_running();
            app.runtime.restore_restart();
            for record in std::mem::take(&mut app.runtime.resume) {
                app.runtime.resume_record(record);
            }
            let tile = app.runtime.backend().tile(app.runtime.find(&unknown).unwrap()).unwrap();
            assert!(tile.exited && tile.resumable, "offer a recovery choice on the original tile");
            assert!(tile.warning.unwrap().contains("conversation"));
            assert_eq!(app.runtime.pending_sandbox.len(), 1);
            let launch = &app.runtime.pending_sandbox[0].0;
            assert_eq!(launch.id, known);
            assert_eq!(launch.resume.as_deref(), Some("thread-one"));
            app.runtime.resume_exited(&unknown);
            until("the explicit Codex picker", app.runtime, |state| {
                screen(state, &unknown).contains("choose a conversation")
            });
        });
    }

    /// A session that cannot be resumed stays on the board under its id, exited, saying why, with Resume.
    #[test]
    fn a_session_that_cannot_be_resumed_stays_on_the_board_and_offers_resume() {
        with_app(
            "app::restart::tests::a_session_that_cannot_be_resumed_stays_on_the_board_and_offers_resume",
            |app, _| {
                let record = SessionRecord {
                    thread: String::new(),
                    chief: false,
                    pane: Some("kept-id".into()),
                    claude_session_id: "conversation".into(),
                    agent: "claude".into(),
                    cwd: app.runtime.launch_dir.join("gone"),
                    title: "parser".into(),
                    last_prompt: None,
                    updated: 0,
                    sandbox: None,
                    managed_worktree: None,
                    named: true,
                    unsaved: None,
                };
                app.runtime.restart_note = Some("new build".into());
                app.runtime.resume_record(record);
                let session = app.runtime.sessions.iter().find(|s| s.id == "kept-id").expect("a tile under its id");
                assert_eq!(session.status, AgentStatus::Exited);
                assert!(
                    session.warning.as_deref().unwrap().starts_with("Could not resume it: "),
                    "{:?}",
                    session.warning
                );
                assert_eq!(session.title, "parser");
                let tile = app.runtime.backend().tile(0).unwrap();
                assert!(tile.exited && tile.resumable, "it offers Resume");
                assert!(!app.runtime.backend().session_list()[0].outside, "it is not running anywhere else");
            },
        );
    }

    /// A Copilot CLI too old for hooks never says which conversation it runs. While its hook check is under way it
    /// holds a restart back and the running list keeps what it last recorded; once it runs, it is recorded without
    /// a conversation and, as a plan task, starts again from its brief in its worktree after a restart (Copilot
    /// cannot resume a conversation nobody named except through its own picker).
    #[test]
    fn a_copilot_task_agent_without_hooks_is_recorded_and_restarts_from_its_brief() {
        with_app(
            "app::restart::tests::a_copilot_task_agent_without_hooks_is_recorded_and_restarts_from_its_brief",
            |app, _| {
                let folder = app.runtime.launch_dir.clone();
                let bin = crate::test_support::tempdir().unwrap();
                let program = bin.path().join("copilot");
                let log = bin.path().join("starts.log");
                crate::test_support::write_program(
                    &program,
                    format!(
                        r#"#!/bin/sh
if [ "$1" = --version ]; then sleep 1; echo 'GitHub Copilot CLI 0.9.8.'; exit 0; fi
echo "$*" | tr '\n' ' ' >> {log:?}; echo >> {log:?}
echo 'copilot ready'
exec sleep 60
"#
                    ),
                );
                app.runtime.config.agents.push(atomics_core::config::AgentConfig {
                    name: "copilot".into(),
                    command: vec![program.display().to_string()],
                    kind: AgentKind::Generic,
                    busy_text: None,
                    isolation: Some(atomics_core::isolation::IsolationMode::Bare),
                });
                super::super::tests::persist_config(app.runtime);
                let id =
                    app.runtime.start("copilot", folder.clone(), None, vec![], Some("first brief".into())).unwrap();
                until("its hook check", app.runtime, |state| !state.pending_cli_hooks.is_empty());
                assert!(app.runtime.restart_blockers().iter().any(|b| b.starts_with("worktree or agent launch")));
                app.runtime.plans = vec![Plan {
                    id: "plan".into(),
                    status: PlanStatus::Open,
                    goal: "Ship the parser".into(),
                    tasks: vec![Task {
                        id: "parse".into(),
                        title: "Parser".into(),
                        brief: "Write the parser.".into(),
                        session: Some(id.clone()),
                        ..Default::default()
                    }],
                    ..Default::default()
                }];
                app.runtime.runtime_tick();
                assert!(
                    Store::load(&paths::store_file()).running.is_none(),
                    "nothing is recorded while a launch is pending"
                );
                super::super::tests::wait_started(app.runtime, &id);
                until("Copilot", app.runtime, |state| screen(state, &id).contains("copilot ready"));
                assert!(app.runtime.find(&id).is_some_and(|i| app.runtime.sessions[i].claude_id.is_none()));
                app.runtime.record_running();
                let running = Store::load(&paths::store_file()).running.expect("the Copilot agent is recorded");
                assert_eq!(running.sessions[0].pane.as_deref(), Some(id.as_str()));
                assert_eq!(running.sessions[0].claude_session_id, "");

                app.runtime.sessions.clear();
                app.runtime.store = Store::load(&paths::store_file());
                app.runtime.adopt_running();
                app.runtime.restore_restart();
                for record in std::mem::take(&mut app.runtime.resume) {
                    app.runtime.resume_record(record);
                }
                super::super::tests::wait_started(app.runtime, &id);
                until("the second start", app.runtime, |_| {
                    std::fs::read_to_string(&log).unwrap_or_default().lines().count() == 2
                });
                let starts = std::fs::read_to_string(&log).unwrap();
                let restarted = starts.lines().nth(1).unwrap();
                assert!(!restarted.contains("--resume"), "{restarted}");
                // A long first prompt reaches the agent as a brief file.
                let brief = restarted.split_once("--interactive=Your task brief is in ").unwrap().1;
                let brief = std::fs::read_to_string(&brief[..brief.find(".md").unwrap() + 3]).unwrap();
                assert!(brief.starts_with("Task parse: Parser"), "{brief}");
                assert!(brief.contains("Write the parser."), "{brief}");
                assert!(brief.contains("could not resume your earlier conversation"), "{brief}");
            },
        );
    }
}
