use super::*;
use atomics_core::hook::HookThread;

/// How soon after a resume an agent that exits is said to have failed to resume.
const RESUME_GRACE: Duration = Duration::from_secs(30);

/// Producers can refill a queue faster than the host consumes it. Give each queue a turn,
/// leaving the rest in order for the next pass so the window can get a fresh view.
struct Batch {
    started: Instant,
    taken: usize,
}

impl Batch {
    fn new() -> Self {
        Self { started: Instant::now(), taken: 0 }
    }

    fn next<T>(&mut self, queue: &Receiver<T>, wake: &crate::host::Wake) -> Option<T> {
        if self.taken >= 128 || (self.taken > 0 && self.started.elapsed() >= Duration::from_millis(2)) {
            wake.notify();
            return None;
        }
        let item = queue.try_recv().ok()?;
        self.taken += 1;
        Some(item)
    }
}

impl State {
    // ── background events ─────────────────────────────────────────────────

    pub(crate) fn runtime_tick(&mut self) -> bool {
        if self.restarting || self.shutting_down {
            return false;
        }
        let before = self.runtime_view_revision();
        let mut changed = self.drain_actions();
        changed |= self.poll_project_discovery();
        // What a restart resumes and what the launch asked to open wait for the projects, and so for the
        // workspace whose settings they start with.
        let projects_known = self.project_discovery.is_none();
        self.refresh_chief_providers();
        changed |= self.expire_notebook_relays();
        let roots = self
            .sessions
            .iter()
            .filter(|s| s.status != AgentStatus::Exited)
            .map(|s| (s.id.clone(), s.terminal.as_ref().map(|t| t.process_id())))
            .collect();
        changed |= self.previews.tick(roots, self.wake.clone());
        let machine_roots = self
            .sessions
            .iter()
            .filter(|s| s.status != AgentStatus::Exited && s.sandbox.is_none())
            .map(|s| (s.id.clone(), s.terminal.as_ref().map(|t| t.process_id())))
            .collect();
        let mut machine_paths = self.open_projects.clone();
        machine_paths.push(paths::atomics_home());
        changed |= self.machine.tick(machine_paths, machine_roots, self.wake.clone());
        changed |= self.poll_sandbox_check();
        changed |= self.poll_programs_check();
        changed |= self.poll_setup_look_again();
        changed |= self.poll_connections();
        changed |= self.github_tick();
        if projects_known {
            for record in std::mem::take(&mut self.resume) {
                self.restore_record(record);
                changed = true;
            }
            // Only the sessions a restart resumes are told why; a Resume pressed later is not a restart.
            self.restart_note = None;
        }
        changed |= self.poll_build_caches();
        if std::mem::take(&mut self.chief_autostart) && self.chief_index().is_none() {
            match self.start_chief(None) {
                Ok(_) => self.chief_open = true,
                Err(error) => self.toast(format!("Could not start the chief: {error}")),
            }
            changed = true;
        }
        // Links from macOS share the slot the command line fills; a newer one replaces an older.
        #[cfg(target_os = "macos")]
        if let Some(url) = crate::open_link::macos::take().pop() {
            self.hold_link(crate::open_link::parse(&url));
        }
        if projects_known {
            changed |= self.release_pending_link();
        }
        self.flush_chief_draft();
        self.refresh_integrations();
        self.serve_dispatches();
        changed |= self.poll_cleanup();
        changed |= self.poll_plan_cleanup();
        self.recheck_deferred_cleanup();
        changed |= self.usage.drain();
        changed |= self.poll_resources();
        changed |= self.poll_update();
        for session in &mut self.sessions {
            if let Some(ready) = &session.worktree_ready
                && let Ok(worktree) = ready.try_recv()
            {
                changed = true;
                session.worktree = worktree;
                session.worktree_ready = None;
                session.follow_folder();
            }
        }
        let opens = if projects_known { std::mem::take(&mut self.pending_open) } else { Vec::new() };
        for (agent, dir) in opens {
            changed = true;
            self.interactive_start = true;
            self.spawn(&agent, dir, None);
            self.interactive_start = false;
        }
        changed |= self.drain_hooks();
        changed |= self.poll_chief_rollout();
        let pending = std::mem::take(&mut self.pending_codex);
        for (launch, ready) in pending {
            if self.find(&launch.id).is_none() {
                if let Some(granted) = &launch.relay {
                    self.relay.revoke(granted);
                }
                continue;
            }
            if let Some(supported) = ready.get().copied() {
                changed = true;
                let id = launch.id.clone();
                let granted = launch.relay.clone();
                if let Err(error) = self.launch_codex(launch, supported) {
                    if let Some(granted) = &granted {
                        self.relay.revoke(granted);
                    }
                    self.discard_chief_replacement(&id);
                    if let Some(index) = self.find(&id) {
                        self.sessions[index].status = AgentStatus::Exited;
                        self.sessions[index].last_message = Some(error.clone());
                    }
                    self.toast(error);
                }
            } else {
                self.pending_codex.push((launch, ready));
            }
        }
        let pending_cli = std::mem::take(&mut self.pending_cli_hooks);
        for (launch, cli, ready) in pending_cli {
            if self.find(&launch.id).is_none() {
                if let Some(granted) = &launch.relay {
                    self.relay.revoke(granted);
                }
                continue;
            }
            if let Some(supported) = ready.get().copied() {
                changed = true;
                let id = launch.id.clone();
                let granted = launch.relay.clone();
                if let Err(error) = self.launch_cli_agent(launch, supported) {
                    if let Some(granted) = &granted {
                        self.relay.revoke(granted);
                    }
                    self.discard_chief_replacement(&id);
                    if let Some(index) = self.find(&id) {
                        self.sessions[index].status = AgentStatus::Exited;
                        self.sessions[index].last_message = Some(error.clone());
                    }
                    self.toast(error);
                } else if let Some(index) = self.find(&id)
                    && self.sessions[index].chief
                    && !super::chief::session_chief_hooks(&self.sessions[index])
                    && !self.sessions[index].held.is_empty()
                {
                    // Messages held while the chief started cannot be typed into a CLI without hooks.
                    let session = &mut self.sessions[index];
                    let count = std::mem::take(&mut session.held).len();
                    session.held_now = false;
                    session.held_separately = false;
                    session.activity.held_since = None;
                    self.toast(format!(
                        "{count} held message{} not sent: {}",
                        if count == 1 { " was" } else { "s were" },
                        super::chief::CLI_CHIEF_INPUT
                    ));
                }
            } else {
                self.pending_cli_hooks.push((launch, cli, ready));
            }
        }
        for (launch, ready) in std::mem::take(&mut self.pending_sandbox) {
            let result = match ready.try_recv() {
                Ok(result) => result,
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    self.pending_sandbox.push((launch, ready));
                    continue;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    Err(super::NotPrepared::Other("Sandbox preparation stopped".into()))
                }
            };
            changed = true;
            if !self.sessions.iter().any(|s| s.id == launch.id) {
                // Closed while its sandbox was made: leave the sandbox stopped for reuse or cleanup,
                // or remove a scratch session's, which nothing resumes. Its placeholder goes either way.
                if let Ok(super::PreparedLaunch { grant: Some(granted), .. }) = &result {
                    self.relay.revoke(granted);
                }
                if let AgentRuntime::Sandbox(sandboxed) = &launch.runtime {
                    match paths::scratch_of(&launch.cwd) {
                        Some(_) => self.remove_sandbox(sandboxed.name.clone()),
                        None => self.stop_sandbox(sandboxed.name.clone()),
                    }
                }
                continue;
            }
            let id = launch.id.clone();
            let name = match &launch.runtime {
                AgentRuntime::Sandbox(sandbox) => Some(sandbox.name.clone()),
                AgentRuntime::Bare => None,
            };
            // A person pressed Start, for this agent alone, and it has no plan task to block: they get to say.
            let result = match result {
                Err(super::NotPrepared::Sandbox(why))
                    if launch.interactive
                        && launch.resume.is_none()
                        && !self
                            .plans
                            .iter()
                            .any(|plan| plan.tasks.iter().any(|t| t.session.as_deref() == Some(&id))) =>
                {
                    self.ask_about_start(launch, why);
                    continue;
                }
                result => result.map_err(String::from),
            };
            let launched = result.and_then(|super::PreparedLaunch { guard, grant, connections, cache_env, masks }| {
                self.remember_chief_masks(&masks);
                let mut launch = launch;
                if let AgentRuntime::Sandbox(sandbox) = &mut launch.runtime {
                    sandbox.cache_env = cache_env;
                } else {
                    launch.host_cache_env = cache_env;
                }
                let (guard, alerts) = guard.unzip();
                if let Some(alerts) = alerts.filter(|alerts| !alerts.is_empty()) {
                    self.ref_alert_at(
                        &id,
                        alerts.join("\n"),
                        guard.as_ref().and_then(|guard| guard.alert_generation()),
                    );
                }
                let relay = grant.clone();
                let launched = self.launch_prepared(AgentLaunch { ref_guard: guard, relay, ..launch });
                if launched.is_err()
                    && let Some(granted) = grant
                {
                    self.relay.revoke(&granted);
                }
                if launched.is_ok()
                    && let Some(index) = self.find(&id)
                {
                    if !connections.is_empty() {
                        // Its banner shows what sbx says about each server.
                        self.refresh_connections();
                    }
                    self.sessions[index].mcp_needed =
                        connections.into_iter().map(super::connections::Needed::missing).collect();
                }
                launched
            });
            if let Err(error) = launched {
                if let Some(name) = name {
                    self.stop_sandbox(name);
                }
                self.launch_failed(&id, error);
            }
        }
        changed |= self.drain_hooks();
        while let Ok((branch, result, launch, common)) = self.worktree_rx.try_recv() {
            changed = true;
            if let Ok(prepared) = &result {
                // Resolve once on the checkout worker, before identity, isolation and launch
                // consult the same project. Its policy is still read afresh at launch.
                if let Some(project) = &prepared.project {
                    self.project_roots.insert(prepared.path.clone(), project.clone());
                }
                let identity = self.project_identity(&prepared.path);
                if prepared.identity.as_ref() != Some(&identity) && self.tickets.workspace_identity_error.is_none() {
                    let tx = self.worktree_tx.clone();
                    self.identity_updates.run(move || {
                        let result = result.and_then(|mut prepared| {
                            atomics_core::identity::sync_worktree_identity(&prepared.path, &identity)
                                .map_err(|e| format!("{e:#}"))?;
                            prepared.identity = Some(identity);
                            Ok(prepared)
                        });
                        let _ = tx.send((branch, result, launch, common));
                    });
                    continue;
                }
                self.identity_worktrees.insert(prepared.path.clone());
            }
            self.worktrees_at = None;
            if let Some(i) = self.creating.iter().position(|(repo, b, _)| *repo == common && *b == branch) {
                self.creating.remove(i);
            }
            if let Some((plan_id, task_id)) = &launch.task
                && let Some(index) = self.plans.iter().position(|p| &p.id == plan_id && !p.is_open())
            {
                if let Ok(prepared) = &result
                    && let Some(task) = self.plans[index].task_mut(task_id)
                {
                    task.worktree = Some(prepared.path.clone());
                    self.save_plan(index);
                }
                self.cleanup_closed_plan(index);
                continue;
            }
            // A control start belongs to its caller; the desktop selects only replies to its own starts.
            let background = launch.reply.is_some()
                || launch
                    .task
                    .as_ref()
                    .is_some_and(|(plan, _)| !self.plan_view || self.plans[self.selected_plan].id != *plan);
            let selection = (self.active.clone(), self.diff_root.clone(), self.focus_terminal.clone());
            let start = result.as_ref().ok().and_then(|prepared| prepared.start.clone());
            let warning = result.as_ref().ok().and_then(|prepared| prepared.warning.clone());
            if let Some(warning) = &warning {
                self.toast(format!("{branch}: {warning}"));
            }
            let outcome = result.and_then(|PreparedWorktree { path, warmed, .. }| {
                let role = match launch.role {
                    Role::Agent(isolation, origin) => Role::WorktreeAgent(isolation, origin),
                    role => role,
                };
                self.interactive_start = launch.interactive;
                let outcome = self.start_as(&launch.agent, path, None, launch.args, launch.prompt, role);
                self.interactive_start = false;
                if warmed && outcome.is_ok() {
                    self.toast("warm cache from main");
                }
                outcome
            });
            if background {
                (self.active, self.diff_root, self.focus_terminal) = selection;
            }
            if let Some((plan_id, task_id)) = &launch.task
                && let Some(index) = self.plans.iter().position(|p| &p.id == plan_id)
                && let Some(task) = self.plans[index].task_mut(task_id)
            {
                let old = task.status;
                match &outcome {
                    Ok(id) => {
                        task.session = Some(id.clone());
                        task.worktree = self.sessions.iter().find(|s| &s.id == id).map(Session::root);
                        if start.is_some() {
                            task.start_commit = start;
                        }
                        if let Some(warning) = &warning {
                            task.notes.push(warning.clone());
                        }
                    }
                    Err(err) => {
                        task.set_status(
                            TaskStatus::Blocked,
                            atomics_core::plan::Moved::by(None, atomics_core::store::now()),
                        );
                        task.notes.push(format!("could not start: {err}"));
                    }
                }
                self.save_plan(index);
                if let Err(err) = &outcome {
                    let note = format!("could not start: {err}");
                    let author = atomics_core::tickets::Author::Atomics;
                    self.ticket_status_changed(index, task_id, old, TaskStatus::Blocked, Some(&note), author);
                }
            }
            let response = match outcome {
                Ok(id) => {
                    let mut started = self.describe(self.find(&id).expect("just started"));
                    if let Some(warning) = warning {
                        started["warning"] = json!(warning);
                    }
                    ControlResponse::ok(started)
                }
                Err(err) => {
                    self.toast(err.clone());
                    ControlResponse::error(err)
                }
            };
            if let Some(reply) = launch.reply {
                let _ = reply.send(ControlOutcome::Done(response));
            }
        }
        while let Ok(integrated) = self.integrate_rx.try_recv() {
            changed = true;
            self.finish_integration(integrated);
        }
        changed |= self.ticket_results();
        self.remote_tick();
        changed |= self.poll_signin();
        self.expire_approvals(Instant::now());
        let mut batch = Batch::new();
        while let Some(message) = batch.next(&self.control_rx, &self.wake) {
            changed = true;
            if message.chief.as_deref().is_some_and(|pane| !self.hub.lock().unwrap().active_chief(pane)) {
                let response = ControlResponse::error("This chief has not been promoted");
                let _ = message.reply.send(ControlOutcome::Done(response));
                continue;
            }
            if matches!(message.request, ControlRequest::FolderTrust { .. })
                && message.chief.is_none()
                && message.peer.is_some_and(|peer| self.folder_trust_from_agent(peer))
            {
                let response = ControlResponse::error(approvals::FOLDER_TRUST_AUTHORITY);
                let _ = message.reply.send(ControlOutcome::Done(response));
                continue;
            }
            self.control_caller = message.chief;
            self.control(message.request, message.reply);
            self.control_caller = None;
            if self.restarting {
                return true;
            }
        }
        let mut batch = Batch::new();
        while let Some(request) = batch.next(&self.op_rx, &self.wake) {
            changed = true;
            self.serve_op(request);
        }
        changed |= self.poll_ops();
        for session in &mut self.sessions {
            let Some(terminal) = &session.terminal else { continue };
            if terminal.shared.changed.swap(false, Ordering::AcqRel) {
                session.activity.last_event = atomics_core::store::now();
                let delay = terminal.repaint_delay();
                self.output_delay = Some(self.output_delay.map_or(delay, |pending| pending.min(delay)));
            }
        }
        for terminal in self.editors.values() {
            if terminal.shared.changed.swap(false, Ordering::AcqRel) {
                let delay = terminal.repaint_delay();
                self.output_delay = Some(self.output_delay.map_or(delay, |pending| pending.min(delay)));
            }
        }
        let exiting =
            |s: &Session| s.status != AgentStatus::Exited && s.terminal.as_ref().is_some_and(Terminal::exited);
        let exited_with_grants: Vec<_> = self
            .sessions
            .iter()
            .enumerate()
            .filter(|(_, s)| s.relay.is_some() && s.terminal.as_ref().is_some_and(Terminal::exited))
            .map(|(index, _)| index)
            .collect();
        for index in exited_with_grants {
            self.keep_pane_masks(index);
        }
        // Gathered while agents that just exited still count as live, so every guard accepts their last commits.
        let exempt = self.sessions.iter().any(exiting).then(|| self.exempt_branches());
        let mut idle = Vec::new();
        for session in &mut self.sessions {
            if let Some(terminal) = session.terminal.as_mut().filter(|terminal| terminal.exited()) {
                terminal.launch_profile.take();
                // A sandbox stops once its agent exits; the next `sbx run` starts it again.
                let credential_error = session
                    .sandbox
                    .as_ref()
                    .and_then(|_| super::sessions::credential_failure(&terminal.screen_text(60)));
                if session.status != AgentStatus::Exited
                    && !(session.status == AgentStatus::NeedsInput && credential_error.is_some())
                {
                    idle.extend(session.sandbox.clone());
                }
                // The agent is gone either way, and its placeholder with it.
                if let Some(granted) = session.relay.take() {
                    self.relay.revoke(&granted);
                }
                if credential_error.is_some() {
                    session.status = AgentStatus::NeedsInput;
                } else {
                    if session.status != AgentStatus::Exited
                        && session.resumed_at.is_some_and(|at| at.elapsed() < RESUME_GRACE)
                    {
                        session.warning = Some(
                            "It exited right after it was resumed: its terminal says why. Resume tries again.".into(),
                        );
                    }
                    session.status = AgentStatus::Exited;
                }
            }
            if let Some(title) = session.terminal.as_ref().and_then(|t| t.shared.title.lock().unwrap().take())
                && session.kind == AgentKind::Shell
                && session.naming == Naming::Folder
                && !title.trim().is_empty()
            {
                session.title = title;
            }
            // Sessions without hooks, sandboxed ones among them, are named after what was typed.
            if session.naming == Naming::FirstPrompt
                && let Some(line) = session.terminal.as_ref().and_then(|t| t.shared.submitted.lock().unwrap().take())
            {
                session.first_prompt(&line);
            }
        }
        if let Some(exempt) = exempt {
            self.check_all_refs(&exempt);
        }
        for name in idle {
            self.stop_sandbox(name);
        }
        let names = self.sessions.iter().filter_map(|s| Some((s.sandbox.clone()?, s.root()))).collect();
        changed |= self.sandbox_usage.poll(names, &self.window);
        // Only sandboxes with an attached agent are running; `sbx exec` would start a stopped one.
        let live = self
            .sessions
            .iter()
            .filter(|s| s.status != AgentStatus::Starting && s.terminal.as_ref().is_some_and(|t| !t.exited()))
            .filter_map(|s| s.sandbox.clone())
            .collect();
        self.sandbox_pull.poll(&self.sbx, live, &self.window);
        self.track_busy();
        changed |= self.drain_hooks();
        for index in 0..self.sessions.len() {
            let session = &self.sessions[index];
            if !session.chief || !session.terminal.as_ref().is_some_and(Terminal::exited) {
                continue;
            }
            let (id, replacing) = (session.id.clone(), self.is_chief_replacement(&session.id));
            let others = self.sessions.iter().any(|s| s.id != id && s.chief && s.can_receive());
            let mut hub = self.hub.lock().unwrap();
            if !hub.retired_chief_pane(&id) {
                hub.retire_chief(&id, session.claude_id.as_deref());
                if !replacing {
                    hub.chief_running = others;
                }
                drop(hub);
                self.forget_unstarted(index);
            }
        }
        changed |= self.poll_chief_replacement();
        changed |= self.follow_chief_theme();
        self.verify_deliveries();
        self.check_cli_answers();
        self.check_folder_trust_answers();
        self.send_now_keys();
        if self.pending_sandbox.is_empty()
            && self.pending_codex.is_empty()
            && self.pending_cli_hooks.is_empty()
            && self.resume.is_empty()
        {
            self.record_running();
        }
        for index in 0..self.sessions.len() {
            self.release_held(index);
        }
        self.record_events();
        self.sync_plan();
        self.heartbeat();
        self.record_threads();
        self.wake_chiefs();
        self.rest_chiefs();
        while let Ok(result) = self.worker.rx.try_recv() {
            changed = true;
            match result {
                WorkerResult::Diff { root, result } => {
                    if !root.is_dir() {
                        continue;
                    }
                    let state = self.diffs.entry(root.clone()).or_default();
                    state.loading = false;
                    state.revision += 1;
                    match result {
                        Ok(prepared) => {
                            for (index, plan) in self.plans.iter_mut().enumerate() {
                                let mut changed = false;
                                for task in &mut plan.tasks {
                                    if task.finished_at.is_some()
                                        && task.worktree.as_ref() == Some(&root)
                                        && (task.additions != prepared.additions
                                            || task.deletions != prepared.deletions)
                                    {
                                        task.additions = prepared.additions;
                                        task.deletions = prepared.deletions;
                                        changed = true;
                                    }
                                }
                                if changed && let Err(err) = plan.save_later_in(&paths::atomics_home()) {
                                    eprintln!("ATOMICS: saving plan {index} failed: {err:#}");
                                }
                            }
                            state.prepared = Some(prepared);
                            state.error = None;
                        }
                        Err(err) => state.error = Some(err),
                    }
                    // A file open in the viewer changes with the worktree too.
                    if let Some(path) = state.viewing.clone() {
                        self.worker.request_file(root, path, self.highlighter.clone());
                    }
                }
                WorkerResult::File { root, path, result } => {
                    if !root.is_dir() {
                        continue;
                    }
                    let state = self.diffs.entry(root).or_default();
                    if state.viewing.as_deref() == Some(path.as_str()) {
                        match result {
                            Ok(file) => state.file = Some(file),
                            Err(err) => state.file_error = Some(err),
                        }
                    }
                }
            }
        }
        let mut batch = Batch::new();
        while let Some(root) = batch.next(&self.watch_rx, &self.wake) {
            changed = true;
            self.diffs.entry(root).or_default().mark_dirty();
        }

        if self.config_checked.elapsed() > Duration::from_secs(1) {
            self.reload_config();
            changed |= self.reload_repo_workflows();
        }

        let active_repos = self.active_repos();
        let unmapped = self.unmapped_session_roots();
        let missing_active =
            !unmapped.is_empty() || active_repos.iter().any(|repo| !self.worktrees_listed_repos.contains(repo));
        // A refresh asked for while a listing runs starts once it is in.
        if self.worktree_listing.is_none()
            && (missing_active || self.worktrees_at.is_none_or(|at| at.elapsed() > WORKTREE_REFRESH))
        {
            self.worktrees_at = Some(Instant::now());
            let (tx, rx) = self.wake.channel();
            let mut repos = active_repos;
            let open = self.repos.clone();
            std::thread::spawn(move || {
                // A session's project, from its folder's git common dir: it makes the project active, so
                // its worktrees, and with them the session's place in the explorer, are listed now.
                let mapped: Vec<(PathBuf, PathBuf)> = unmapped
                    .into_iter()
                    .map(|dir| {
                        let root = workspace::project_root(&dir).unwrap_or_else(|_| dir.clone());
                        (dir, root)
                    })
                    .collect();
                for (_, root) in &mapped {
                    if open.contains(root) && !repos.contains(root) {
                        repos.push(root.clone());
                    }
                }
                let listed = repos
                    .into_iter()
                    .map(|repo| {
                        let identity = git_user_identity(&repo);
                        (repo.clone(), git::list_worktrees(&repo).unwrap_or_default(), identity)
                    })
                    .collect();
                let _ = tx.send((mapped, listed));
            });
            self.worktree_listing = Some(rx);
        }
        let listed = self.worktree_listing.as_ref().map(|listing| listing.try_recv());
        if let Some(Ok(_) | Err(std::sync::mpsc::TryRecvError::Disconnected)) = &listed {
            self.worktree_listing = None;
        }
        if let Some(Ok((mapped, listed))) = listed {
            changed = true;
            self.project_roots.extend(mapped);
            let open: HashSet<&PathBuf> = self.repos.iter().collect();
            let refreshed: HashSet<&PathBuf> = listed.iter().map(|(repo, _, _)| repo).collect();
            self.worktrees_listed_repos.retain(|repo| open.contains(repo));
            self.git_identities.retain(|repo, _| open.contains(repo));
            self.worktree_project.retain(|_, project| open.contains(project) && !refreshed.contains(project));
            self.worktrees.retain(|worktree| {
                self.worktree_project.get(&worktree.path).is_some_and(|project| open.contains(project))
            });
            let focused = self.focused_project();
            for (repo, worktrees, identity) in listed {
                self.worktrees_listed_repos.insert(repo.clone());
                self.git_identities.insert(repo.clone(), identity);
                // One listed from files that do not lead back to it is never opened.
                for worktree in worktrees.into_iter().filter(|worktree| worktree.trusted) {
                    self.worktree_project.insert(worktree.path.clone(), repo.clone());
                    self.worktrees.push(worktree);
                }
                // A checkout's diff is read once something shows it, and then kept current while its project is
                // the focused one: a project nobody looks at costs nothing.
                if focused.as_ref() == Some(&repo)
                    && let Some(state) = self.diffs.get_mut(&repo)
                    && !state.loading
                {
                    state.mark_dirty();
                }
            }
        }
        let title = window_title(self.workspace.as_deref(), self.working_folder.as_deref(), &self.repos);
        if title != self.title {
            self.client_events.push(ClientEvent::Viewport(egui::ViewportCommand::Title(title.clone())));
            self.title = title;
        }

        // Only a diff on show is read and watched; another board's, or one behind the board or the tickets, is read
        // when the window comes to it.
        let target = self.diff_target().filter(|_| self.diff_open && self.panel == PanelMode::Diff);
        self.watch(target.as_deref());
        for root in self.diffs_wanted.take() {
            if root.is_dir() {
                self.diffs.entry(root).or_default().mark_dirty();
            }
        }
        if let Some(root) = &target {
            let state = self.diffs.entry(root.clone()).or_default();
            // Fetch a preview once; a deliberately partial preview must not trigger endless rereads.
            let missing = state.prepared.is_none();
            if missing && !state.loading && state.error.is_none() && state.dirty_since.is_none() {
                state.dirty_since = Some(Instant::now() - Duration::from_secs(1));
            }
        }
        // File changes and hooks keep the diffs of agents off screen current; this
        // catches what they miss while an agent works.
        for session in self.sessions.iter().filter(|session| !session.chief) {
            let state = self.diffs.entry(session.root()).or_default();
            let stale = state.last_request.is_none_or(|at| at.elapsed() > FALLBACK_REFRESH);
            if (session.status == AgentStatus::Working || state.prepared.is_none()) && stale && !state.loading {
                state.mark_dirty();
            }
        }
        self.parked_editors.retain(|_, editor| !editor.exited());
        let before_diffs = self.diffs.len();
        self.diffs.retain(|root, _| root.is_dir());
        changed |= self.diffs.len() != before_diffs;
        let now = Instant::now();
        // The diff on screen follows every change; the others at most every few seconds, with only some of their
        // untracked content.
        let due: Vec<(PathBuf, bool)> = self
            .diffs
            .iter()
            .map(|(root, state)| (root, state, target.as_ref() == Some(root)))
            .filter(|(_, state, on_screen)| {
                let interval = if *on_screen { Duration::ZERO } else { BACKGROUND_REFRESH };
                state.due_at(interval).is_some_and(|at| at <= now)
            })
            .map(|(root, _, on_screen)| (root.clone(), on_screen))
            .collect();
        for (root, on_screen) in due {
            self.resolve_project_root(&root);
            let (base_ref, highlighter) = (self.diff_base_ref(&root), self.highlighter.clone());
            self.diffs.entry(root.clone()).or_default().requested();
            let budget = if on_screen { None } else { Some(OFF_SCREEN_UNTRACKED) };
            self.worker.request(root, base_ref, budget, highlighter);
        }
        if let Some((_, at)) = &self.toast
            && at.elapsed() > Duration::from_secs(5)
        {
            self.toast = None;
        }
        let changed = changed || before != self.runtime_view_revision();
        self.view_revision += u64::from(changed);
        changed
    }

    /// Reads the config files again when they changed, and the workspace's sections.
    pub(super) fn reload_config(&mut self) {
        // The settings document also says what is outside the files, such as the installed hooks.
        if self.management_read.elapsed() >= MANAGEMENT_AGE {
            self.management_read = Instant::now();
            self.management_config.take();
        }
        self.config_checked = Instant::now();
        let stamp = config_fingerprints(&self.config_path);
        self.apply_ticket_config();
        if stamp == self.config_stamp {
            return;
        }
        let themes_changed = stamp[2] != self.config_stamp[2];
        self.config_stamp = stamp;
        self.management_config.take();
        match Config::load(&self.config_path) {
            Ok(mut config) => {
                super::with_remote_port(&mut config, self.remote_port);
                let theme_reloaded = config.theme != self.config.theme || themes_changed;
                if config.terminal.scrollback != self.config.terminal.scrollback {
                    let terminals =
                        self.sessions.iter().filter_map(|s| s.terminal.as_ref()).chain(self.editors.values());
                    for terminal in terminals {
                        terminal.set_scrollback(config.terminal.scrollback);
                    }
                }
                let github_changed = config.github != self.config.github;
                if config.chief.dock != self.config.chief.dock {
                    self.store.chief_dock = None;
                    self.save_chief_preferences();
                }
                self.config = config;
                self.config_error = None;
                self.config_problems = github::config_problems(&self.config);
                if github_changed {
                    self.github_poll_now();
                }
                self.apply_display_theme();
                self.apply_config();
                self.toast(if theme_reloaded { "Theme reloaded" } else { "Config reloaded" });
            }
            Err(err) => self.config_error = Some(format!("{err:#}")),
        }
    }

    /// Filesystem/config and terminal fallback checks have bounded polling
    /// deadlines; messages and worker results wake the host immediately.
    pub(crate) fn take_output_delay(&mut self) -> Option<Duration> {
        self.output_delay.take()
    }

    /// Providers currently in use by this workspace: the chief's provider, configured task agents,
    /// and live (non-exited) sessions, deduplicated in display order. The chief's quota checks and
    /// `atomics_list` read these, so an agent it may dispatch next has its reading too.
    pub(super) fn active_usage_providers(&self) -> Vec<String> {
        let mut active = Vec::new();
        let mut push = |provider: &str| {
            if !active.iter().any(|existing: &String| existing == provider) {
                active.push(provider.to_owned());
            }
        };
        if let Some(provider) = self.chief_selection().agent.usage_provider() {
            push(provider);
        }
        for agent in &self.config.agents {
            if let Some(provider) = agent.usage_provider() {
                push(provider);
            }
        }
        for provider in self.session_usage_providers() {
            push(provider);
        }
        active
    }

    /// The providers USAGE shows: Claude and Codex always, the two main ones; any other while the chief or a live
    /// (non-exited) agent session uses it. Deduplicated in display order.
    pub(super) fn live_usage_providers(&self) -> Vec<String> {
        let mut active = Vec::new();
        let mut push = |provider: &str| {
            if !active.iter().any(|existing: &String| existing == provider) {
                active.push(provider.to_owned());
            }
        };
        push("claude");
        push("codex");
        if let Some(provider) = self.chief_selection().agent.usage_provider() {
            push(provider);
        }
        for provider in self.session_usage_providers() {
            push(provider);
        }
        active
    }

    /// The providers of the live (non-exited) sessions, the chief's included, in session order.
    fn session_usage_providers(&self) -> Vec<&'static str> {
        let mut active = Vec::new();
        for session in &self.sessions {
            if session.status == AgentStatus::Exited || session.kind == AgentKind::Shell {
                continue;
            }
            let provider = if session.chief {
                super::chief_provider::session_provider(session).usage_provider()
            } else {
                self.config
                    .agent(&session.agent)
                    .and_then(atomics_core::config::AgentConfig::usage_provider)
                    .or_else(|| (session.kind == AgentKind::Claude).then_some("claude"))
                    .or_else(|| {
                        atomics_core::config::ChiefAgent::from_name(&session.agent)
                            .and_then(atomics_core::config::ChiefAgent::usage_provider)
                    })
            };
            if let Some(provider) = provider.filter(|provider| !active.contains(provider)) {
                active.push(provider);
            }
        }
        active
    }

    /// Runtime sampling continues with no desktop or remote client attached.
    fn poll_resources(&mut self) -> bool {
        use atomics_core::projection::{ResourceInfo, SlotInfo};
        let before = self.resources.clone();
        if self.resources_checked.elapsed() >= Duration::from_secs(2) {
            self.resources.load = crate::governor::load_average();
            self.resources.sampled_at = crate::usage::now();
            self.resources_checked = Instant::now();
        }
        let active = self.active_usage_providers();
        self.usage.set_active_providers(&active);
        let mut providers = std::collections::BTreeMap::new();
        for provider in &active {
            if !matches!(provider.as_str(), "claude" | "codex") {
                let reading = self.usage.for_provider(provider).cloned().unwrap_or_default();
                providers.insert(provider.clone(), reading);
            }
        }
        let (running, waiting) = self.governor.snapshot();
        let pool = |class| SlotInfo {
            slots: self.governor.slots(class),
            running: running.iter().filter(|ticket| ticket.class == class && ticket.holds_slot()).count(),
            waiting: waiting.iter().filter(|ticket| ticket.class == class).count(),
        };
        self.resources = ResourceInfo {
            claude: self.usage.claude.clone(),
            codex: self.usage.codex.clone(),
            active_providers: Some(active),
            live_providers: Some(self.live_usage_providers()),
            providers,
            cores: self.governor.cores,
            compiler_jobs: self.jobserver.as_ref().map(|pool| pool.tokens()),
            test: pool(SlotClass::Test),
            qa: pool(SlotClass::Qa),
            ..self.resources.clone()
        };
        resources_need_repaint(before, &self.resources)
    }

    pub(crate) fn runtime_deadline(&self) -> Instant {
        let now = Instant::now();
        if self.restarting {
            return now + Duration::from_secs(1);
        }
        let mut next = self.config_checked + Duration::from_secs(1);
        next = next.min(self.resources_checked + Duration::from_secs(2));
        next = next.min(self.heartbeat.deadline(Duration::from_secs(self.config.chief.heartbeat_secs.max(1))));
        for waiter in &self.waiters {
            next = next.min(waiter.deadline);
        }
        if let Some(interval) = self.approval_poll_interval() {
            next = next.min(self.approvals_checked + interval);
        }
        if self.sessions.iter().any(|s| s.pending.is_some()) {
            next = next.min(now + PULSE_STEP);
        }
        if self.sessions.iter().any(|s| s.terminal.is_some()) {
            next = next.min(self.busy_checked + Duration::from_millis(400));
        }
        let target = self.diff_target().filter(|_| self.diff_open && self.panel == PanelMode::Diff);
        for (root, state) in &self.diffs {
            let interval = if target.as_ref() == Some(root) { Duration::ZERO } else { BACKGROUND_REFRESH };
            if let Some(at) = state.due_at(interval) {
                next = next.min(at);
            }
        }
        if let Some((_, at)) = &self.toast {
            next = next.min(*at + Duration::from_secs(5));
        }
        // An already-due timer is serviced on the next turn, without spinning
        // when the sampled clock is exactly equal to its deadline.
        next.max(now + Duration::from_millis(1))
    }

    /// Tells frames apart that may show something else than the last one.
    pub(super) fn window_revision(&self) -> u64 {
        self.view_revision.wrapping_add(self.published.load(Ordering::Acquire))
    }

    pub(crate) fn published_passes(&self) -> Arc<std::sync::atomic::AtomicU64> {
        self.published.clone()
    }

    fn runtime_view_revision(&self) -> impl PartialEq + use<> {
        (
            self.event_seq,
            self.config_stamp,
            self.worktrees_at,
            self.toast.as_ref().map(|(_, at)| *at),
            self.integration_revision,
            self.integration_checks.len(),
            self.agent_cleanup.revision,
            self.sessions
                .iter()
                .map(|s| {
                    (
                        s.id.clone(),
                        s.title.clone(),
                        s.status,
                        s.first_run_hint,
                        s.approvals.len(),
                        s.approval_hold,
                        s.held.len(),
                        s.pending.is_some(),
                    )
                })
                .collect::<Vec<_>>(),
        )
    }

    pub(super) fn drain_hooks(&mut self) -> bool {
        let mut changed = false;
        while let Ok(message) = self.hook_rx.try_recv() {
            let pane = message.message.pane.clone();
            self.process_hook(message);
            if let Some(pane) = pane {
                self.hub.lock().unwrap().chief_hook_processed(&pane);
            }
            changed = true;
        }
        changed
    }

    #[cfg(test)]
    pub(super) fn on_hook(&mut self, message: HookMessage) {
        self.process_hook(ipc::IncomingHook { message, recipient: None, trace_ack: None });
    }

    pub(super) fn process_hook(&mut self, incoming: ipc::IncomingHook) {
        let ipc::IncomingHook { message, recipient, trace_ack } = incoming;
        let event = &message.event;
        // An agent's background threads inherit its pane, but what they do is not the session's.
        if event.thread == HookThread::Background || self.dismissed.contains(&event.session_id) {
            leave_to_agent(message.approval_reply);
            return;
        }
        // Session-local hooks name the exact launch, even when a model switch resumes the same thread.
        if message.pane.as_ref().is_some_and(|pane| self.hub.lock().unwrap().retired_chief_pane(pane)) {
            leave_to_agent(message.approval_reply);
            return;
        }
        let main = event.thread == HookThread::Main;
        let found = message
            .pane
            .as_ref()
            .and_then(|pane| self.sessions.iter().position(|s| &s.id == pane))
            .or_else(|| self.sessions.iter().position(|s| s.claude_id.as_deref() == Some(event.session_id.as_str())))
            .or_else(|| {
                message.ancestors.iter().find_map(|pid| {
                    self.sessions
                        .iter()
                        .position(|s| s.terminal.as_ref().is_some_and(|terminal| terminal.process_id() == *pid))
                })
            });
        if let (Some(index), Some(made)) = (found, &event.made) {
            self.record_made(index, &event.session_id, made);
        }
        let index = match found {
            Some(index) => index,
            None if event.name == "SessionEnd" => return,
            None => {
                let cwd = event.cwd.clone().unwrap_or_else(paths::home);
                let worktree = git::worktree_of(&cwd);
                let title = title_for(worktree.as_ref().and_then(|w| w.branch.as_deref()), &cwd);
                self.sessions.push(Session {
                    context: None,
                    thread: String::new(),
                    input_access: if crate::vm::is_guest() { InputAccess::Controller } else { InputAccess::Host },
                    id: format!("ext:{}", event.session_id),
                    agent: "claude".into(),
                    kind: AgentKind::Claude,
                    terminal: None,
                    claude_id: Some(event.session_id.clone()),
                    cwd,
                    worktree,
                    worktree_ready: None,
                    title,
                    status: AgentStatus::Idle,
                    last_prompt: None,
                    chief_launch_brief: None,
                    simple_turn_plan: None,
                    simple_chat: None,
                    simple_context_for: None,
                    last_message: None,
                    hooks_active: false,
                    hooks_configured: false,
                    stop_hook_seen: false,
                    first_run_hint: None,
                    folder_trust: None,
                    activity: heartbeat::Activity::default(),
                    work: Default::default(),
                    live_read: None,
                    approvals: Vec::new(),
                    allowed: Vec::new(),
                    held: Vec::new(),
                    approval_hold: false,
                    menu_absent_since: None,
                    answered_menu: None,
                    chief: false,
                    chief_selection: None,
                    chief_model_label: None,
                    chief_send_masks: Default::default(),
                    managed_worktree: None,
                    restricted_entry: None,
                    pending: None,
                    sandbox: None,
                    cache_env: Vec::new(),
                    relay: None,
                    screen_busy: false,
                    busy_absent_since: None,
                    ref_guard: None,
                    scratch: None,
                    naming: Naming::Folder,
                    mcp_needed: Vec::new(),
                    warning: None,
                    unsaved: None,
                    send_now: None,
                    held_now: false,
                    held_separately: false,
                    chief_interrupt: None,
                    resumed_at: None,
                });
                if self.active.is_none() {
                    self.active = Some(format!("ext:{}", event.session_id));
                }
                self.sessions.len() - 1
            }
        };

        let session = &self.sessions[index];
        if session.chief
            && (message.pane.as_deref() != Some(session.id.as_str())
                || !ipc::chief_root_event(session.claude_id.as_deref(), event, !self.is_chief_replacement(&session.id)))
        {
            leave_to_agent(message.approval_reply);
            return;
        }
        if self.is_chief_replacement(&session.id) {
            self.replacement_hook(index, message);
            return;
        }
        if session.chief {
            let id = session.id.clone();
            self.note_chief_switch_activity(&id, event);
        }
        let event = message.event;

        // A command that drops shared stash entries says whose, for whoever decides.
        let (stash_warning, stash) = (event.name == "PermissionRequest" && self.sessions[index].sandbox.is_none())
            .then(|| self.stash_warning(index, &ApprovalRequest::from_event(&event)))
            .flatten()
            .unzip();
        let session = &mut self.sessions[index];
        // A sandboxed session's requests are not ATOMICS's to answer, nor are those of a thread it
        // no longer follows.
        if session.sandbox.is_some()
            || (event.name != "SessionStart" && session.claude_id.as_ref().is_some_and(|id| id != &event.session_id))
        {
            leave_to_agent(message.approval_reply);
            return;
        }
        if main && event.name == "SessionStart" && session.claude_id.as_deref() != Some(&event.session_id) {
            self.traces.remove(&session.id);
        }
        if event.heavy_check_warning().is_some() {
            for task in
                self.plans.iter_mut().flat_map(|p| &mut p.tasks).filter(|t| t.session.as_deref() == Some(&session.id))
            {
                task.heavy_check_warnings = task.heavy_check_warnings.saturating_add(1);
            }
        }
        session.claude_id = Some(event.session_id.clone());
        // A turn started: Claude has saved the conversation, and a resume continues it.
        if main && matches!(event.name.as_str(), "UserPromptSubmit" | "PreToolUse" | "PostToolUse" | "Stop") {
            self.conversation_saved(index);
        }
        let session = &mut self.sessions[index];
        session.hooks_active = true;
        session.first_run_hint = None;
        session.activity.last_event = atomics_core::store::now();
        let previously_pending = !session.approvals.is_empty();
        if event.name == "PermissionRequest" {
            let request = ApprovalRequest { warning: stash_warning, ..ApprovalRequest::from_event(&event) };
            if ((!session.chief && self.config.approvals.allows(&request, &session.root()))
                || session.allowed.iter().any(|allowed| allowed.same_permission(&request)))
                && message
                    .approval_reply
                    .as_ref()
                    .is_some_and(|reply| reply.answer(HookReply { stdout: Some(Decision::Allow.output(None)) }))
            {
                return;
            }
            if let Some(terminal) = &session.terminal {
                terminal.permission_requested();
            }
            session.approval_hold = true;
            session.menu_absent_since = None;
            // The hook is the request itself: a menu read off the screen only stood in for it.
            session.approvals.retain(|pending| pending.native.is_none());
            session.approvals.push(PendingApproval {
                id: uuid::Uuid::new_v4().to_string(),
                request,
                reply: message.approval_reply,
                native: None,
                stash: stash.unwrap_or_default(),
            });
            self.last_status.remove(&session.id);
        } else if event.name == "PreToolUse" {
            let running = ApprovalRequest::from_event(&event);
            session.approvals.retain(|pending| {
                if pending.request.same_command(&running) {
                    if let Some(reply) = &pending.reply {
                        reply.answer(HookReply::default());
                    }
                    false
                } else {
                    true
                }
            });
        } else if event.name == "PostToolUse" {
            let completed = ApprovalRequest::from_event(&event);
            session.approvals.retain(|pending| !pending.request.same_command(&completed));
        } else if event.name == "Notification"
            && event.notification_type.as_deref() == Some("permission_prompt")
            && session.terminal.as_ref().is_some_and(Terminal::cli_menus)
        {
            // Copilot says it is about to draw a permission menu of its own: hold typed input from now on.
            session.approval_hold = true;
            session.menu_absent_since = None;
        } else if main && matches!(event.name.as_str(), "Stop" | "SessionEnd" | "Interrupt" | "UserPromptSubmit") {
            session.approvals.clear();
        }
        // An agent's session follows its shell into another folder. The chief's stays where it was
        // started: it looks into agents' worktrees to review them, which never makes their work its own.
        if main
            && !session.chief
            && let Some(cwd) = &event.cwd
            && *cwd != session.cwd
        {
            session.cwd = cwd.clone();
            // Git finds the new folder's worktree on a thread of its own, as for a new session: this runtime holds the
            // lock the window waits on. A later pass takes it in (`worktree_ready`) and follows the folder then.
            let (tx, rx) = self.wake.channel();
            let dir = cwd.clone();
            std::thread::spawn(move || {
                let _ = tx.send(git::worktree_of(&dir));
            });
            session.worktree_ready = Some(rx);
        }
        // A spawned thread moves the status only by asking, and once what it asked is answered.
        if let Some(status) = event.status()
            && (main || session.status == AgentStatus::NeedsInput || !session.approvals.is_empty())
        {
            let status = if main && event.name == "Stop" && session.chief_interrupt.is_some() {
                AgentStatus::Idle
            } else {
                status
            };
            if main && (status != AgentStatus::Working || event.name == "UserPromptSubmit") {
                session.chief_interrupt = None;
            }
            session.status = if session.approvals.is_empty() { status } else { AgentStatus::NeedsInput };
        }
        if main
            && session.chief
            && session.status != AgentStatus::Exited
            && message.pane.as_ref().is_none_or(|pane| pane == &session.id)
            && let Some(recipient) = recipient
        {
            let _ = recipient.send(session.id.clone());
        }
        let mut delivered_queued = false;
        match event.name.as_str() {
            "UserPromptSubmit" if main => {
                self.pending_questions.remove(&session.id);
                let chief_queue = session.pending.as_ref().is_some_and(|pending| session.tracks_chief_queue(pending));
                if let Some(pending) = &mut session.pending
                    && (pending.codex || pending.attachment.is_some() || chief_queue)
                    && event.prompt.as_deref() == Some(&pending.text)
                {
                    if let Some(reply) = pending.reply.take() {
                        let _ = reply.send(ControlOutcome::Done(ControlResponse::ok(json!({"sent":true}))));
                    }
                    if let Some(ticket) = &pending.attachment {
                        ticket.received();
                    }
                    delivered_queued = pending.queued;
                    session.pending = None;
                    session.send_now = None;
                }
                if !session.chief {
                    session.last_prompt = event.prompt.clone();
                    if let Some(prompt) = &event.prompt {
                        session.first_prompt(prompt);
                    }
                }
            }
            "Stop" if main => {
                session.stop_hook_seen = true;
                // Cursor's `stop` carries no reply; its last one came with `afterAgentResponse`.
                if !session.chief
                    && (event.last_assistant_message.is_some()
                        || event.provider != atomics_core::hook::HookProvider::Cursor)
                {
                    session.last_message = event.last_assistant_message.clone();
                }
            }
            "AfterAgentResponse" if main && !session.chief && event.last_assistant_message.is_some() => {
                session.last_message = event.last_assistant_message.clone();
            }
            _ => {}
        }
        session.activity.observe(session.status);
        session.work.observe(&event);
        let root = session.root();
        let id = session.id.clone();
        let title = self.session_title(&self.sessions[index]);
        if delivered_queued {
            self.delivery_event(&id);
        }
        if main {
            self.confirm_attachments(&id, &message.delivered);
        }
        self.capture_chief_trace(index, &event, trace_ack);
        if main && self.sessions[index].chief && matches!(event.name.as_str(), "UserPromptSubmit" | "Stop") {
            self.tickets.remote.chief_turn = Some(Instant::now());
        }
        if matches!(event.name.as_str(), "PostToolUse" | "Stop" | "UserPromptSubmit" | "CwdChanged")
            && let Some(state) = self.diffs.get_mut(&root)
        {
            state.mark_dirty();
        }
        if !message.delivered.is_empty() && !self.sessions[index].chief {
            self.toast(format!("Delivered {} queued message(s) to {title}", message.delivered.len()));
        }
        if matches!(event.name.as_str(), "SessionStart" | "UserPromptSubmit" | "Stop") {
            self.remember(&id);
        }
        if matches!(
            event.name.as_str(),
            "PreToolUse" | "PostToolUse" | "Stop" | "SessionEnd" | "Interrupt" | "UserPromptSubmit"
        ) {
            let session = &mut self.sessions[index];
            if session.approvals.is_empty()
                && (previously_pending
                    || main && matches!(event.name.as_str(), "Stop" | "SessionEnd" | "Interrupt" | "UserPromptSubmit"))
                && let Some(terminal) = &session.terminal
            {
                terminal.permission_answered();
            }
            if session.approvals.is_empty() && session.approval_hold {
                let menu = session
                    .terminal
                    .as_ref()
                    .is_some_and(|terminal| terminal.menu_on_screen(&terminal.screen_text(usize::MAX)));
                session.approval_hold = menu;
                session.menu_absent_since = None;
            }
            self.release_held(index);
        }
        if event.heavy_check_warning().is_some() {
            for (index, _) in self.plans.iter().enumerate().filter(|(_, plan)| plan.contains_session(&id)) {
                self.save_plan(index);
            }
        }
        if event.name == "SessionStart" && self.sessions[index].chief {
            self.load_chief_trace(&id, None);
        }
        if event.name == "PermissionRequest" {
            self.last_status.insert(id.clone(), AgentStatus::NeedsInput);
            let at = atomics_core::store::now();
            let approval = self.sessions[index].approvals.last().map(|p| self.approval_json(index, p, at, false));
            self.event_seq += 1;
            self.events.push(StatusEvent {
                seq: self.event_seq,
                plan: self.plans.iter().find(|p| p.contains_session(&id)).map(|p| p.id.clone()),
                task: self
                    .plans
                    .iter()
                    .flat_map(|p| &p.tasks)
                    .find(|t| t.session.as_deref() == Some(&id))
                    .map(|t| t.id.clone()),
                session: id,
                title,
                status: AgentStatus::NeedsInput,
                at,
                report: None,
                approval,
                findings: None,
                config: None,
                ticket: None,
                change: None,
            });
            self.serve_waiters();
        }
    }

    /// Watches the worktree of every agent and the one on screen, so their diffs follow
    /// file changes without polling.
    fn watch(&mut self, target: Option<&Path>) {
        let mut wanted: Vec<PathBuf> = self
            .sessions
            .iter()
            .filter(|s| s.worktree.is_some() || s.scratch.is_some())
            .map(Session::root)
            .chain(target.map(Path::to_path_buf))
            .collect();
        for (index, plan) in self.plans.iter().enumerate().filter(|(_, p)| p.is_open()) {
            wanted.extend(plan.project.clone());
            wanted.extend(
                plan.tasks
                    .iter()
                    .filter(|task| task.integrated.is_some())
                    .filter_map(|task| self.task_repo(index, task)),
            );
        }
        wanted.sort();
        wanted.dedup();
        // The watcher walks new worktrees on its own thread: this one holds the lock the window waits on. A pass
        // during a walk leaves it be; one after it compares again.
        if self.watcher.as_mut().is_some_and(|watcher| !watcher.settled())
            || self.watcher.as_ref().map_or(&[][..], Watcher::roots) == wanted
        {
            return;
        }
        if self.watcher.is_none() {
            let (tx, integration_dirty, wake) =
                (self.watch_tx.clone(), self.integration_dirty.clone(), self.wake.clone());
            let cleanup_files = self.agent_cleanup.files.clone();
            let on_change = move |change| match change {
                Change::Files(root) => {
                    *cleanup_files.lock().unwrap().entry(root.clone()).or_default() += 1;
                    drop(tx.send(root));
                }
                Change::Refs => {
                    integration_dirty.store(true, Ordering::Relaxed);
                    wake.notify();
                }
            };
            match Watcher::new(on_change) {
                Ok(watcher) => self.watcher = Some(watcher),
                Err(err) => eprintln!("ATOMICS: file watcher failed: {err}"),
            }
        }
        if let Some(watcher) = &mut self.watcher {
            watcher.request_roots(wanted);
        }
    }
}

/// Reads `user.name` and `user.email` in one git invocation instead of two.
fn git_user_identity(repo: &Path) -> atomics_core::identity::Identity {
    let mut name = None;
    let mut email = None;
    if let Ok(out) = git::git(repo, &["config", "--get-regexp", r"^user\.(name|email)$"]) {
        for line in out.lines() {
            let (key, value) = line.split_once(' ').unwrap_or((line, ""));
            match key {
                "user.name" => name = Some(value.trim().to_string()),
                "user.email" => email = Some(value.trim().to_string()),
                _ => {}
            }
        }
    }
    atomics_core::identity::Identity { name, email, forbidden_words: None, github: None }
}

fn short_project_names(repos: &[PathBuf]) -> String {
    let names: Vec<String> =
        repos.iter().filter_map(|r| r.file_name()).map(|n| n.to_string_lossy().into_owned()).collect();
    if names.len() <= 4 { names.join(", ") } else { format!("{}, +{} more", names[..3].join(", "), names.len() - 3) }
}

fn window_title(workspace: Option<&str>, working_folder: Option<&Path>, repos: &[PathBuf]) -> String {
    match (workspace, working_folder) {
        (Some(ws), _) => format!("ATOMICS · {ws} · {}", short_project_names(repos)),
        (None, Some(folder)) if repos.len() > 1 => {
            let name =
                folder.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| paths::display(folder));
            format!("ATOMICS · {name} ({} projects)", repos.len())
        }
        _ if repos.is_empty() => "ATOMICS".to_string(),
        _ => format!("ATOMICS · {}", short_project_names(repos)),
    }
}

/// Keep the full sample for protocol clients, but only wake the desktop for visible changes.
fn resources_need_repaint(
    before: atomics_core::projection::ResourceInfo,
    after: &atomics_core::projection::ResourceInfo,
) -> bool {
    use atomics_core::projection::ResourceInfo;
    // Match resources::load's one-decimal text and its load-per-core color thresholds.
    let gauge = |resources: &ResourceInfo| {
        resources.load.map(|load| {
            let per_core = load / resources.cores.max(1) as f64;
            (format!("{load:.1}"), per_core >= 0.7, per_core >= 1.0)
        })
    };
    let load_changed = gauge(&before) != gauge(after);
    // Fresh timestamps still reach usage age/reset labels through host projections.
    let before = ResourceInfo { sampled_at: after.sampled_at, load: after.load, ..before };
    load_changed || before != *after
}

/// Gives a request nobody here can answer no decision at once: the agent then asks in its own
/// terminal, which it draws only once the hook has returned.
fn leave_to_agent(reply: Option<Arc<ipc::ApprovalReply>>) {
    if let Some(reply) = reply {
        reply.answer(HookReply::default());
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{answer_pending, repository, request, session, with_app};
    use super::*;
    use atomics_core::projection::{HostInfo, Projections, ResourceInfo};

    #[test]
    fn a_busy_queue_yields_and_resumes_in_order() {
        let (tx, rx) = std::sync::mpsc::channel();
        let wake = crate::host::Wake::default();
        for n in 0..300 {
            tx.send(n).unwrap();
        }
        let mut received = Vec::new();
        while received.len() < 300 {
            let before = received.len();
            let mut batch = Batch::new();
            while let Some(n) = batch.next(&rx, &wake) {
                received.push(n);
            }
            assert!((1..=128).contains(&(received.len() - before)));
        }
        assert_eq!(received, (0..300).collect::<Vec<_>>());
    }

    #[test]
    fn resource_samples_publish_fresh_data_without_repainting_an_unchanged_view() {
        let before = ResourceInfo { sampled_at: 100, load: Some(4.21), cores: 8, ..Default::default() };
        let after = ResourceInfo { sampled_at: 102, load: Some(4.24), ..before.clone() };
        assert!(!resources_need_repaint(before.clone(), &after));
        assert!(!resources_need_repaint(after.clone(), &before));

        let projections = Projections::default();
        assert!(projections.publish_host(HostInfo { resources: Some(before), ..Default::default() }));
        let revision = projections.host.load().revision;
        assert!(projections.publish_host(HostInfo { resources: Some(after.clone()), ..Default::default() }));
        let published = projections.host.load();
        assert_eq!(published.revision, revision + 1);
        assert_eq!(published.data.resources.as_ref(), Some(&after), "publish the timestamp and unrounded load");
    }

    #[test]
    fn resource_samples_repaint_for_load_text_or_color_changes_in_either_direction() {
        for (old, new, repaint) in [
            (None, None, false),
            (None, Some(0.0), true),
            (Some(4.21), Some(4.24), false),
            (Some(4.24), Some(4.26), true),
            // Same text (5.6 / 8.0), different warning / error color on eight cores.
            (Some(5.59), Some(5.6), true),
            (Some(7.99), Some(8.0), true),
        ] {
            let before = ResourceInfo { sampled_at: 100, load: old, cores: 8, ..Default::default() };
            let after = ResourceInfo { sampled_at: 102, load: new, ..before.clone() };
            assert_eq!(resources_need_repaint(before.clone(), &after), repaint, "{old:?} -> {new:?}");
            assert_eq!(resources_need_repaint(after, &before), repaint, "{new:?} -> {old:?}");
        }
    }

    #[test]
    fn resource_samples_repaint_for_slot_and_account_changes_in_either_direction() {
        let before = ResourceInfo { cores: 8, ..Default::default() };
        let changes: [fn(&mut ResourceInfo); 10] = [
            |r| r.test.slots += 1,
            |r| r.test.running += 1,
            |r| r.test.waiting += 1,
            |r| r.qa.slots += 1,
            |r| r.qa.running += 1,
            |r| r.qa.waiting += 1,
            |r| r.cores += 1,
            |r| r.compiler_jobs = Some(6),
            |r| r.claude.observed_at = 100,
            |r| r.codex.observed_at = 100,
        ];
        for change in changes {
            let mut after = before.clone();
            change(&mut after);
            assert!(resources_need_repaint(before.clone(), &after), "{before:?} -> {after:?}");
            assert!(resources_need_repaint(after.clone(), &before), "{after:?} -> {before:?}");
            assert!(!resources_need_repaint(after.clone(), &after));
        }
    }

    #[test]
    fn needs_input_without_a_pending_menu_uses_slow_screen_checks() {
        with_app("app::background::tests::needs_input_without_a_pending_menu_uses_slow_screen_checks", |app, _ctx| {
            let terminal = Terminal::spawn(
                app.runtime.wake.clone(),
                app.runtime.theme.terminal_colors(),
                "/bin/sh".into(),
                vec!["-c".into(), "printf 'Working (esc to interrupt)'; exec sleep 30".into()],
                &app.runtime.launch_dir,
                HashMap::new(),
                100,
            )
            .unwrap();
            let deadline = Instant::now() + crate::test_support::scaled_timeout(Duration::from_secs(10));
            while !terminal.screen_text(60).contains("esc to interrupt") {
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(10));
            }
            app.runtime.config.agents.push(atomics_core::config::AgentConfig {
                name: "test".into(),
                command: vec![],
                kind: AgentKind::Generic,
                busy_text: Some("esc to interrupt".into()),
                isolation: None,
            });
            app.runtime.sessions =
                vec![session("waiting", AgentKind::Generic, AgentStatus::NeedsInput, &app.runtime.launch_dir)];
            app.runtime.sessions[0].terminal = Some(terminal);
            let now = Instant::now();
            app.runtime.approvals_checked = now - APPROVAL_CHECK_INTERVAL;
            app.runtime.needs_input_checked = now;
            assert_eq!(app.runtime.approval_poll_interval(), Some(NEEDS_INPUT_CHECK_INTERVAL));
            app.runtime.expire_approvals(now);
            assert!(
                app.runtime.sessions[0].menu_absent_since.is_none(),
                "a frame must not read an idle needs-input screen"
            );
            app.runtime.expire_approvals(now + NEEDS_INPUT_CHECK_INTERVAL);
            assert!(
                app.runtime.sessions[0].menu_absent_since.is_some(),
                "the slow check still recovers missed lifecycle events"
            );
            app.runtime.sessions[0].approval_hold = true;
            assert_eq!(app.runtime.approval_poll_interval(), Some(Duration::from_millis(400)));
            app.runtime.expire_approvals(now + NEEDS_INPUT_CHECK_INTERVAL + APPROVAL_MENU_GRACE);
            assert!(!app.runtime.sessions[0].approval_hold);
            assert_eq!(app.runtime.sessions[0].status, AgentStatus::Working);
            assert_eq!(app.runtime.approval_poll_interval(), None);
            app.runtime.sessions.clear();
        });
    }

    #[test]
    fn pre_tool_use_retires_only_the_matching_approval() {
        with_app("app::background::tests::pre_tool_use_retires_only_the_matching_approval", |app, _| {
            app.runtime.sessions =
                vec![session("worker", AgentKind::Generic, AgentStatus::Working, &app.runtime.launch_dir)];
            let hook = |name: &str, command: &str, tool: &str, cwd: &Path, reply| HookMessage {
                pane: Some("worker".into()),
                ancestors: vec![],
                delivered: Vec::new(),
                approval_reply: reply,
                event: atomics_core::hook::HookEvent::from_payload(&json!({
                    "hook_event_name":name, "session_id":"worker", "cwd":cwd,
                    "tool_name":tool, "tool_input":{"command":command}
                }))
                .unwrap(),
            };
            let root = app.runtime.launch_dir.clone();
            let matching = Arc::new(ipc::ApprovalReply::default());
            let other = Arc::new(ipc::ApprovalReply::default());
            for (command, reply) in [("touch first", matching.clone()), ("touch second", other.clone())] {
                app.runtime.on_hook(hook("PermissionRequest", command, "Bash", &root, Some(reply)));
            }
            for (command, tool, cwd) in [
                ("touch third", "Bash", root.clone()),
                ("touch first", "Edit", root.clone()),
                ("touch first", "Bash", root.join("elsewhere")),
            ] {
                app.runtime.on_hook(hook("PreToolUse", command, tool, &cwd, None));
                assert_eq!(app.runtime.sessions[0].approvals.len(), 2);
                assert!(!matching.expired() && !other.expired());
                assert_eq!(app.runtime.sessions[0].status, AgentStatus::NeedsInput);
            }
            app.runtime.on_hook(hook("PreToolUse", "touch first", "Bash", &root, None));
            assert_eq!(app.runtime.sessions[0].approvals.len(), 1);
            assert_eq!(app.runtime.sessions[0].approvals[0].request.command.as_deref(), Some("touch second"));
            assert!(!matching.answer(HookReply { stdout: Some("must already be answered".into()) }));
            assert!(matching.wait(Duration::ZERO).stdout.is_none());
            assert!(!other.expired(), "the other hook must still be waiting for its own decision");
            assert_eq!(app.runtime.sessions[0].status, AgentStatus::NeedsInput);
            app.runtime
                .approve_displayed(
                    0,
                    &app.runtime.sessions[0].approvals.first().map(|pending| pending.id.clone()).unwrap_or_default(),
                    Decision::Deny,
                    None,
                )
                .unwrap();
            let output = other.wait(Duration::ZERO).stdout.unwrap();
            assert!(output.contains("deny"));
        });
    }

    #[test]
    fn heavy_command_hooks_warn_and_count_on_the_owning_board() {
        with_app("app::background::tests::heavy_command_hooks_warn_and_count_on_the_owning_board", |app, _| {
            let root = app.runtime.launch_dir.clone();
            app.runtime.sessions = vec![session("worker", AgentKind::Generic, AgentStatus::Working, &root)];
            app.runtime.plans = vec![Plan {
                id: "queue-warnings".into(),
                tasks: vec![Task { id: "check".into(), session: Some("worker".into()), ..Default::default() }],
                ..Default::default()
            }];
            for (tool, input) in
                [("Bash", json!({"command":"npx tsc --noEmit"})), ("exec_command", json!({"cmd":"cargo test -p core"}))]
            {
                let event = atomics_core::hook::HookEvent::from_payload(&json!({"hook_event_name":"PreToolUse", "session_id":"worker", "tool_name":tool, "tool_input":input})).unwrap();
                let reply = ipc::Hub::default().reply(&event, None).0.stdout.unwrap();
                assert!(reply.contains("atomics queue --class test"));
                app.runtime.on_hook(HookMessage {
                    pane: Some("worker".into()),
                    ancestors: vec![],
                    event,
                    delivered: Vec::new(),
                    approval_reply: None,
                });
            }
            let count = app.runtime.plans[0].tasks[0].heavy_check_warnings;
            assert_eq!(count, 2);
            let loaded = Plan::load(&paths::atomics_home().join("plans/queue-warnings.json")).unwrap();
            assert_eq!(loaded.tasks[0].heavy_check_warnings, count);
            let event = atomics_core::hook::HookEvent::from_payload(&json!({"hook_event_name":"PreToolUse", "session_id":"worker", "tool_name":"Bash", "tool_input":{"command":"atomics queue -- cargo test"}})).unwrap();
            assert!(ipc::Hub::default().reply(&event, None).0.stdout.is_none());
            app.runtime.on_hook(HookMessage {
                pane: Some("worker".into()),
                ancestors: vec![],
                event,
                delivered: Vec::new(),
                approval_reply: None,
            });
            assert_eq!(app.runtime.plans[0].tasks[0].heavy_check_warnings, 2);
        });
    }

    /// One thread's hook as Codex 0.166 sends it. Every thread of an agent inherits its pane; a
    /// thread Codex keeps no rollout of, its memory agent among them, has a null `transcript_path`.
    fn thread_hook(
        name: &str,
        thread: &str,
        cwd: &Path,
        transcript: Option<&str>,
        reply: Option<Arc<ipc::ApprovalReply>>,
    ) -> HookMessage {
        HookMessage {
            pane: Some("worker".into()),
            ancestors: vec![],
            delivered: Vec::new(),
            approval_reply: reply,
            event: atomics_core::hook::HookEvent::from_payload(&json!({
                "hook_event_name":name, "session_id":thread, "cwd":cwd, "transcript_path":transcript,
                "source":"startup", "reason":"other", "prompt":"a thread's own prompt",
                "tool_name":"Bash", "tool_input":{"command":"touch approval-file"},
                "last_assistant_message":"a thread's own answer",
            }))
            .unwrap(),
        }
    }

    const MAIN: Option<&str> = Some("/sessions/rollout-main-thread.jsonl");

    /// A worker in its own repository, following its main thread, and a folder elsewhere.
    fn main_thread_worker(app: &mut Desktop<'_>, repo: &Path) {
        let mut worker = session("worker", AgentKind::Generic, AgentStatus::Working, repo);
        worker.claude_id = Some("main-thread".into());
        worker.worktree = git::worktree_of(repo);
        worker.follow_folder();
        app.runtime.sessions = vec![worker];
    }

    /// A repository on a branch of its own, so a session moved there reads differently.
    fn other_repository() -> (crate::test_support::TempDir, PathBuf) {
        let (dir, repo) = repository();
        git::git(&repo, &["checkout", "-qb", "elsewhere"]).unwrap();
        (dir, repo)
    }

    /// Everything a session takes from the thread it follows.
    fn followed(session: &Session) -> impl PartialEq + std::fmt::Debug + use<> {
        (
            session.claude_id.clone(),
            session.cwd.clone(),
            session.root(),
            session.branch().map(str::to_string),
            session.title.clone(),
            session.status,
            session.last_prompt.clone(),
            session.last_message.clone(),
        )
    }

    /// A background thread's whole life, from its own folder: Codex's memory agent sent its start,
    /// prompt and end in a real run; the tool events and Stop are what a longer run could add.
    fn background_thread_runs(app: &mut Desktop<'_>, elsewhere: &Path) {
        let before = followed(&app.runtime.sessions[0]);
        let approvals = app.runtime.sessions[0].approvals.len();
        for name in ["SessionStart", "UserPromptSubmit", "PreToolUse", "PostToolUse", "Stop", "SessionEnd"] {
            app.runtime.on_hook(thread_hook(name, "background-thread", elsewhere, None, None));
            assert_eq!(followed(&app.runtime.sessions[0]), before, "after its {name}");
            assert_eq!(app.runtime.sessions[0].approvals.len(), approvals, "after its {name}");
            assert_eq!(app.runtime.sessions.len(), 1, "after its {name}");
        }
    }

    #[test]
    fn a_background_thread_leaves_its_session_on_the_main_thread() {
        with_app("app::background::tests::a_background_thread_leaves_its_session_on_the_main_thread", |app, _| {
            let ((_repo_dir, repo), (_other_dir, elsewhere)) = (repository(), other_repository());
            main_thread_worker(app, &repo);
            background_thread_runs(app, &elsewhere);
            let worker = &app.runtime.sessions[0];
            assert_eq!(worker.claude_id.as_deref(), Some("main-thread"));
            assert_eq!(worker.cwd, repo);
            assert_eq!(worker.root(), std::fs::canonicalize(&repo).unwrap());
            assert_eq!(worker.status, AgentStatus::Working);
            app.runtime.sessions.clear();
        });
    }

    #[test]
    fn after_a_background_thread_the_main_thread_is_approved_and_ends_its_turn() {
        with_app(
            "app::background::tests::after_a_background_thread_the_main_thread_is_approved_and_ends_its_turn",
            |app, _| {
                let ((_repo_dir, repo), (_other_dir, elsewhere)) = (repository(), other_repository());
                main_thread_worker(app, &repo);
                background_thread_runs(app, &elsewhere);
                let reply = Arc::new(ipc::ApprovalReply::default());
                app.runtime.on_hook(thread_hook("PermissionRequest", "main-thread", &repo, MAIN, Some(reply.clone())));
                assert_eq!(app.runtime.sessions[0].approvals.len(), 1);
                assert_eq!(app.runtime.sessions[0].status, AgentStatus::NeedsInput);
                // A real run: the memory agent ended while the main thread's hook waited for its answer.
                background_thread_runs(app, &elsewhere);
                let answered = answer_pending(app, json!({"cmd":"approve", "session":"worker", "decision":"allow"}));
                assert!(answered.ok, "{answered:?}");
                assert!(reply.wait(Duration::ZERO).stdout.unwrap().contains("allow"));
                assert!(app.runtime.sessions[0].approvals.is_empty());
                app.runtime.on_hook(thread_hook("PostToolUse", "main-thread", &repo, MAIN, None));
                assert_eq!(app.runtime.sessions[0].status, AgentStatus::Working);
                app.runtime.on_hook(thread_hook("Stop", "main-thread", &repo, MAIN, None));
                assert_eq!(app.runtime.sessions[0].status, AgentStatus::Done);
                assert_eq!(app.runtime.sessions[0].last_message.as_deref(), Some("a thread's own answer"));
                app.runtime.sessions.clear();
            },
        );
    }

    #[test]
    fn a_background_thread_neither_binds_a_new_session_nor_starts_one() {
        with_app("app::background::tests::a_background_thread_neither_binds_a_new_session_nor_starts_one", |app, _| {
            let ((_repo_dir, repo), (_other_dir, elsewhere)) = (repository(), other_repository());
            main_thread_worker(app, &repo);
            // An interactive Codex starts its main thread with the first prompt, so this can come first.
            app.runtime.sessions[0].claude_id = None;
            app.runtime.on_hook(thread_hook("SessionStart", "background-thread", &elsewhere, None, None));
            assert_eq!(app.runtime.sessions[0].claude_id, None);
            assert!(!app.runtime.sessions[0].hooks_active);
            assert_eq!(app.runtime.sessions[0].cwd, repo);
            let outside = HookMessage {
                pane: None,
                ..thread_hook("SessionStart", "outside-background-thread", &elsewhere, None, None)
            };
            app.runtime.on_hook(outside);
            assert_eq!(app.runtime.sessions.len(), 1, "no session of its own either");
            app.runtime.on_hook(thread_hook("SessionStart", "main-thread", &repo, MAIN, None));
            assert_eq!(app.runtime.sessions[0].claude_id.as_deref(), Some("main-thread"));
            assert!(app.runtime.sessions[0].hooks_active);
            app.runtime.sessions.clear();
        });
    }

    #[test]
    fn a_spawned_thread_can_be_approved_but_the_session_stays_on_the_main_thread() {
        with_app(
            "app::background::tests::a_spawned_thread_can_be_approved_but_the_session_stays_on_the_main_thread",
            |app, _| {
                let ((_repo_dir, repo), (_other_dir, elsewhere)) = (repository(), other_repository());
                main_thread_worker(app, &repo);
                // Codex and Claude send a spawned thread's events under the main thread's session id.
                let spawned = |name: &str, reply: Option<Arc<ipc::ApprovalReply>>| {
                    let mut hook =
                        thread_hook(name, "main-thread", &elsewhere, Some("/sessions/rollout-spawned.jsonl"), reply);
                    hook.event = atomics_core::hook::HookEvent::from_payload(&json!({
                        "hook_event_name":name, "session_id":"main-thread", "cwd":&elsewhere,
                        "transcript_path":"/sessions/rollout-spawned.jsonl",
                        "agent_id":"spawned-thread", "agent_type":"default",
                        "prompt":"a spawned thread's prompt", "last_assistant_message":"a spawned thread's answer",
                        "tool_name":"Bash", "tool_input":{"command":"touch spawned-file"},
                    }))
                    .unwrap();
                    hook
                };
                let main_reply = Arc::new(ipc::ApprovalReply::default());
                app.runtime.on_hook(thread_hook(
                    "PermissionRequest",
                    "main-thread",
                    &repo,
                    MAIN,
                    Some(main_reply.clone()),
                ));
                let waiting = followed(&app.runtime.sessions[0]);
                app.runtime.on_hook(spawned("UserPromptSubmit", None));
                assert_eq!(followed(&app.runtime.sessions[0]), waiting);
                assert_eq!(app.runtime.sessions[0].approvals.len(), 1, "its start must not retire the main request");
                assert!(answer_pending(app, json!({"cmd":"approve", "session":"worker", "decision":"allow"})).ok);
                assert!(main_reply.wait(Duration::ZERO).stdout.unwrap().contains("allow"));
                app.runtime.on_hook(thread_hook("PostToolUse", "main-thread", &repo, MAIN, None));
                let before = followed(&app.runtime.sessions[0]);
                app.runtime.on_hook(spawned("PostToolUse", None));
                assert_eq!(followed(&app.runtime.sessions[0]), before);

                let reply = Arc::new(ipc::ApprovalReply::default());
                app.runtime.on_hook(spawned("PermissionRequest", Some(reply.clone())));
                assert_eq!(app.runtime.sessions[0].status, AgentStatus::NeedsInput);
                assert_eq!(app.runtime.sessions[0].cwd, repo);
                assert!(answer_pending(app, json!({"cmd":"approve", "session":"worker", "decision":"allow"})).ok);
                assert!(reply.wait(Duration::ZERO).stdout.unwrap().contains("allow"));
                app.runtime.on_hook(spawned("PostToolUse", None));
                assert_eq!(followed(&app.runtime.sessions[0]), before, "back to where its request found the session");
                app.runtime.sessions.clear();
            },
        );
    }

    #[test]
    fn the_main_thread_still_changes_its_id_and_follows_its_folder() {
        with_app("app::background::tests::the_main_thread_still_changes_its_id_and_follows_its_folder", |app, _| {
            let ((_repo_dir, repo), (_other_dir, elsewhere)) = (repository(), other_repository());
            main_thread_worker(app, &repo);
            let hook = |payload: serde_json::Value| HookMessage {
                pane: Some("worker".into()),
                ancestors: vec![],
                delivered: Vec::new(),
                approval_reply: None,
                event: atomics_core::hook::HookEvent::from_payload(&payload).unwrap(),
            };
            // `/clear`, `/resume`, compaction and `/fork` start a thread with a transcript and a new id.
            let mut previous = "main-thread".to_string();
            for source in ["clear", "resume", "compact", "fork"] {
                app.runtime.on_hook(hook(json!({
                    "hook_event_name":"SessionStart", "session_id":source, "cwd":&repo, "source":source,
                    "transcript_path":format!("/sessions/{source}.jsonl"),
                })));
                assert_eq!(app.runtime.sessions[0].claude_id.as_deref(), Some(source));
                // The thread it left has no say any more.
                app.runtime.on_hook(hook(json!({
                    "hook_event_name":"UserPromptSubmit", "session_id":previous, "cwd":&elsewhere, "prompt":"stale",
                    "transcript_path":format!("/sessions/{previous}.jsonl"),
                })));
                assert_eq!(app.runtime.sessions[0].cwd, repo, "{source}");
                assert_eq!(app.runtime.sessions[0].last_prompt, None, "{source}");
                previous = source.to_string();
            }
            // Resuming a Codex thread keeps its id.
            app.runtime.on_hook(hook(json!({
                "hook_event_name":"SessionStart", "session_id":"fork", "cwd":&repo, "source":"resume",
                "transcript_path":"/sessions/fork.jsonl",
            })));
            assert_eq!(app.runtime.sessions[0].claude_id.as_deref(), Some("fork"));
            // A `cd` moves the session, reported either way the agents report it.
            let elsewhere_title = title_for(Some("elsewhere"), &elsewhere);
            let follows = [
                json!({"hook_event_name":"CwdChanged", "session_id":"fork", "cwd":&repo, "new_cwd":&elsewhere,
                       "transcript_path":"/sessions/fork.jsonl"}),
                json!({"hook_event_name":"PostToolUse", "session_id":"fork", "cwd":&elsewhere,
                       "transcript_path":"/sessions/fork.jsonl"}),
            ];
            for payload in follows {
                app.runtime.on_hook(hook(json!({"hook_event_name":"PostToolUse", "session_id":"fork", "cwd":&repo})));
                assert_eq!(app.runtime.sessions[0].cwd, repo);
                app.runtime.on_hook(hook(payload));
                assert_eq!(app.runtime.sessions[0].cwd, elsewhere);
                // Git finds the new folder's worktree off the lock; a later pass takes it in.
                let deadline = Instant::now() + crate::test_support::scaled_timeout(Duration::from_secs(10));
                while app.runtime.sessions[0].branch() != Some("elsewhere") {
                    assert!(Instant::now() < deadline, "the session never followed its folder");
                    std::thread::sleep(Duration::from_millis(5));
                    app.runtime.runtime_tick();
                }
                let worker = &app.runtime.sessions[0];
                assert_eq!(worker.cwd, elsewhere);
                assert_eq!(worker.title, elsewhere_title);
            }
            app.runtime.sessions.clear();
        });
    }

    #[test]
    fn the_chief_stays_in_its_own_folder_when_its_shell_looks_into_an_agents_worktree() {
        with_app(
            "app::background::tests::the_chief_stays_in_its_own_folder_when_its_shell_looks_into_an_agents_worktree",
            |app, _| {
                let ((_repo_dir, repo), (_other_dir, worktree)) = (repository(), other_repository());
                main_thread_worker(app, &repo);
                let chief = &mut app.runtime.sessions[0];
                chief.chief = true;
                chief.rename("chief");
                let root = chief.root();
                let hook = |payload: serde_json::Value| HookMessage {
                    pane: Some("worker".into()),
                    ancestors: vec![],
                    delivered: Vec::new(),
                    approval_reply: None,
                    event: atomics_core::hook::HookEvent::from_payload(&payload).unwrap(),
                };
                // `cd` into a plan agent's worktree to review it, reported either way Claude reports it.
                for payload in [
                    json!({"hook_event_name":"CwdChanged", "session_id":"main-thread", "cwd":&repo,
                           "new_cwd":&worktree, "transcript_path":MAIN}),
                    json!({"hook_event_name":"PostToolUse", "session_id":"main-thread", "cwd":&worktree,
                           "transcript_path":MAIN}),
                ] {
                    app.runtime.on_hook(hook(payload));
                    let chief = &app.runtime.sessions[0];
                    assert_eq!((&chief.cwd, chief.root(), chief.branch()), (&repo, root.clone(), Some("main")));
                    assert_eq!(chief.title, "chief");
                }
                // atomics_list shows it where it is, not on the agent's worktree and branch.
                let listed = request(app, json!({"cmd":"list"})).result["sessions"][0].clone();
                assert_eq!(listed["chief"], json!(true));
                assert_eq!(listed["folder"], json!(repo));
                assert_eq!(listed["worktree"], json!(root));
                assert_eq!(listed["branch"], json!("main"));
                app.runtime.sessions.clear();
            },
        );
    }

    #[test]
    fn a_claude_turn_interrupted_while_a_tool_runs_is_no_longer_working() {
        with_app(
            "app::background::tests::a_claude_turn_interrupted_while_a_tool_runs_is_no_longer_working",
            |app, _| {
                let (_repo_dir, repo) = repository();
                main_thread_worker(app, &repo);
                app.runtime.sessions[0].kind = AgentKind::Claude;
                let hook = |payload: serde_json::Value| HookMessage {
                    pane: Some("worker".into()),
                    ancestors: vec![],
                    delivered: Vec::new(),
                    approval_reply: None,
                    event: atomics_core::hook::HookEvent::from_payload(&payload).unwrap(),
                };
                let failure = |interrupt: bool| {
                    json!({"hook_event_name":"PostToolUseFailure", "session_id":"main-thread", "cwd":&repo,
                       "transcript_path":MAIN, "tool_name":"Bash", "tool_input":{"command":"sleep 600"},
                       "error":"failed", "is_interrupt":interrupt})
                };
                app.runtime.on_hook(hook(json!({"hook_event_name":"UserPromptSubmit", "session_id":"main-thread",
                                            "cwd":&repo, "transcript_path":MAIN, "prompt":"run it"})));
                assert_eq!(app.runtime.sessions[0].status, AgentStatus::Working);
                // A command that fails leaves the turn going.
                app.runtime.on_hook(hook(failure(false)));
                assert_eq!(app.runtime.sessions[0].status, AgentStatus::Working);
                // Esc while it runs: Claude sends no Stop, only the tool's interrupted failure.
                app.runtime.on_hook(hook(failure(true)));
                assert_eq!(app.runtime.sessions[0].status, AgentStatus::Idle);
                app.runtime.sessions.clear();
            },
        );
    }

    /// A turn that ends without a reply leaves no stale reply behind, as before Copilot and Cursor came: Claude's
    /// and Codex's `Stop` sets the last message, empty or not. Cursor reports each assistant message on its own
    /// hook, between tool calls too, and its `stop` carries none: those messages neither end the turn nor clear
    /// its pending approvals, and its last reply stays.
    #[test]
    fn a_stop_sets_the_last_reply_and_cursor_replies_do_not_end_the_turn() {
        with_app(
            "app::background::tests::a_stop_sets_the_last_reply_and_cursor_replies_do_not_end_the_turn",
            |app, _| {
                let (_repo_dir, repo) = repository();
                let hook = |payload: serde_json::Value| HookMessage {
                    pane: Some("worker".into()),
                    ancestors: vec![],
                    delivered: Vec::new(),
                    approval_reply: None,
                    event: atomics_core::hook::HookEvent::from_payload(&payload).unwrap(),
                };
                for kind in [AgentKind::Claude, AgentKind::Generic] {
                    main_thread_worker(app, &repo);
                    app.runtime.sessions[0].kind = kind;
                    app.runtime.sessions[0].last_message = Some("an earlier reply".into());
                    app.runtime.on_hook(hook(json!({"hook_event_name":"Stop", "session_id":"main-thread",
                                                "cwd":&repo, "transcript_path":MAIN})));
                    assert_eq!(app.runtime.sessions[0].last_message, None, "{kind:?}");
                    assert_eq!(app.runtime.sessions[0].status, AgentStatus::Done);
                }

                main_thread_worker(app, &repo);
                app.runtime.sessions[0].claude_id = Some("conversation".into());
                app.runtime.sessions[0].status = AgentStatus::Working;
                app.runtime.sessions[0].approval_hold = true;
                let cursor = |name: &str, text: Option<&str>| {
                    let mut payload = json!({"hook_event_name":name, "conversation_id":"conversation",
                        "cursor_version":"2026.11.22-e9042b2", "workspace_roots":[&repo]});
                    if let Some(text) = text {
                        payload["text"] = text.into();
                    }
                    hook(payload)
                };
                app.runtime.on_hook(cursor("afterAgentResponse", Some("Reading the parser first.")));
                let worker = &app.runtime.sessions[0];
                assert_eq!(worker.status, AgentStatus::Working, "a reply mid-turn is not the end of the turn");
                assert!(!worker.stop_hook_seen, "the screen still tracks Cursor's turns");
                assert!(worker.approval_hold);
                assert_eq!(worker.last_message.as_deref(), Some("Reading the parser first."));
                app.runtime.on_hook(cursor("stop", None));
                assert_eq!(app.runtime.sessions[0].status, AgentStatus::Done);
                assert_eq!(app.runtime.sessions[0].last_message.as_deref(), Some("Reading the parser first."));
                app.runtime.sessions.clear();
            },
        );
    }

    #[test]
    fn a_request_from_a_thread_the_session_does_not_follow_is_left_to_the_agent_at_once() {
        with_app(
            "app::background::tests::a_request_from_a_thread_the_session_does_not_follow_is_left_to_the_agent_at_once",
            |app, _| {
                let ((_repo_dir, repo), (_other_dir, elsewhere)) = (repository(), other_repository());
                main_thread_worker(app, &repo);
                let before = followed(&app.runtime.sessions[0]);
                for (thread, transcript) in
                    [("background-thread", None), ("earlier-thread", Some("/sessions/rollout-earlier.jsonl"))]
                {
                    let reply = Arc::new(ipc::ApprovalReply::default());
                    app.runtime.on_hook(thread_hook(
                        "PermissionRequest",
                        thread,
                        &elsewhere,
                        transcript,
                        Some(reply.clone()),
                    ));
                    // Nothing could ever answer it: the hook must not wait out its whole window.
                    assert!(!reply.answer(HookReply { stdout: Some("too late".into()) }), "{thread}");
                    assert!(reply.wait(Duration::ZERO).stdout.is_none(), "{thread}");
                    assert!(app.runtime.sessions[0].approvals.is_empty(), "{thread}");
                    assert_eq!(followed(&app.runtime.sessions[0]), before, "{thread}");
                }
                app.runtime.sessions.clear();
            },
        );
    }

    #[test]
    fn watcher_retries_missing_roots_and_receives_events_under_symlinked_parents() {
        with_app(
            "app::background::tests::watcher_retries_missing_roots_and_receives_events_under_symlinked_parents",
            |app, _ctx| {
                let dir = crate::test_support::tempdir().unwrap();
                let real = dir.path().join("real");
                std::fs::create_dir(&real).unwrap();
                let alias = dir.path().join("alias");
                std::os::unix::fs::symlink(&real, &alias).unwrap();
                let root = alias.join("worktree");
                app.runtime.sessions.clear();
                app.runtime.plans.clear();
                watch_settled(app, Some(&root));
                let watched = |app: &Desktop<'_>| app.runtime.watcher.as_ref().unwrap().roots().to_vec();
                assert!(watched(app).is_empty(), "a failed watch must remain pending");
                std::fs::create_dir(&root).unwrap();
                watch_settled(app, Some(&root));
                assert_eq!(watched(app), std::slice::from_ref(&root));
                let deadline = Instant::now() + crate::test_support::scaled_timeout(Duration::from_secs(10));
                loop {
                    std::fs::write(root.join("changed.txt"), "changed").unwrap();
                    if let Ok(changed) = app
                        .runtime
                        .watch_rx
                        .recv_timeout(crate::test_support::scaled_timeout(Duration::from_millis(100)))
                    {
                        assert_eq!(changed, root, "events must retain the application's worktree path");
                        break;
                    }
                    assert!(Instant::now() < deadline, "no event for symlinked worktree");
                }
                watch_settled(app, None);
                assert!(watched(app).is_empty());
            },
        );
    }

    /// [`State::watch`], once the watcher's own thread has walked what it was asked for.
    fn watch_settled(app: &mut Desktop<'_>, target: Option<&Path>) {
        app.runtime.watch(target);
        let deadline = Instant::now() + crate::test_support::scaled_timeout(Duration::from_secs(10));
        while app.runtime.watcher.as_mut().is_some_and(|watcher| !watcher.settled()) {
            assert!(Instant::now() < deadline, "the watcher did not finish walking");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn watching_a_new_worktree_never_waits_for_the_walk() {
        with_app("app::background::tests::watching_a_new_worktree_never_waits_for_the_walk", |app, _ctx| {
            let ((_first_dir, first), (_dir, repo)) = (repository(), repository());
            app.runtime.sessions.clear();
            app.runtime.plans.clear();
            watch_settled(app, Some(&first));
            let watched = |app: &Desktop<'_>| app.runtime.watcher.as_ref().unwrap().roots().to_vec();
            assert_eq!(watched(app), std::slice::from_ref(&first));
            // A walk that cannot finish yet, as on a worktree with many folders: each pass returns at once.
            // The walk is let go after a while regardless, so a pass that waits for it fails rather than hangs.
            let walking = app.runtime.watcher.as_ref().unwrap().hold_walks();
            let (done, finished) = std::sync::mpsc::channel::<()>();
            let release = std::thread::spawn(move || {
                let _ = finished.recv_timeout(Duration::from_secs(2));
                drop(walking);
            });
            let started = Instant::now();
            app.runtime.watch(Some(&repo));
            app.runtime.watch(Some(&repo));
            assert!(started.elapsed() < Duration::from_secs(1), "the runtime waited for the walk");
            assert_eq!(watched(app), std::slice::from_ref(&first));
            drop(done);
            release.join().unwrap();
            watch_settled(app, Some(&repo));
            assert_eq!(watched(app), std::slice::from_ref(&repo));
        });
    }

    #[test]
    fn ref_updates_mark_integrations_dirty() {
        with_app("app::background::tests::ref_updates_mark_integrations_dirty", |app, _ctx| {
            let (_dir, repo) = repository();
            app.runtime.sessions.clear();
            app.runtime.plans.clear();
            watch_settled(app, Some(&repo));
            // The last one moves a branch inside a refs folder created after watching began.
            for args in [
                &["branch", "feature/one"][..],
                &["commit", "--allow-empty", "-qm", "second"],
                &["update-ref", "refs/heads/feature/one", "HEAD"],
            ] {
                // Earlier commands settle first, so only this one can mark integrations dirty.
                std::thread::sleep(crate::test_support::scaled_timeout(Duration::from_millis(750)));
                app.runtime.integration_dirty.store(false, Ordering::Relaxed);
                git::git(&repo, args).unwrap();
                let deadline = Instant::now() + crate::test_support::scaled_timeout(Duration::from_secs(10));
                while !app.runtime.integration_dirty.load(Ordering::Relaxed) {
                    assert!(Instant::now() < deadline, "git {} must mark integrations dirty", args.join(" "));
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
            app.runtime.watch(None);
        });
    }

    #[test]
    fn startup_toast_lists_unreadable_plan_files_without_hiding_valid_plans() {
        with_app(
            "app::background::tests::startup_toast_lists_unreadable_plan_files_without_hiding_valid_plans",
            |app, ctx| {
                request(app, json!({"cmd":"plan_set", "goal":"Valid", "tasks":[]}));
                let folder = paths::atomics_home().join("plans");
                std::fs::write(folder.join("broken.json"), "{").unwrap();
                std::fs::create_dir(folder.join("unreadable.json")).unwrap();
                let cc = eframe::CreationContext::_new_kittest(ctx.clone());
                let reopened = State::new(&cc, Options::default(), &crate::load_icon());
                let toast = &reopened.toast.as_ref().unwrap().0;
                assert!(toast.contains("broken.json") && toast.contains("unreadable.json"), "{toast}");
                assert_eq!(reopened.plans.iter().filter(|p| p.is_open()).count(), 1);
            },
        );
    }

    #[test]
    fn usage_projection_atomics_list_and_chief_quotas_track_only_active_providers() {
        with_app(
            "app::background::tests::usage_projection_atomics_list_and_chief_quotas_track_only_active_providers",
            |app, _| {
                use atomics_core::config::{AgentConfig, AgentKind, ChiefAgent};
                use atomics_core::usage::{Account, Budget, BudgetUnit, Usage};

                let now = crate::usage::now();
                app.runtime.config.chief.agent = ChiefAgent::Cursor;
                app.runtime.config.agents = vec![
                    AgentConfig {
                        name: "copilot".into(),
                        kind: AgentKind::Generic,
                        command: vec!["copilot".into()],
                        busy_text: None,
                        isolation: None,
                    },
                    AgentConfig {
                        name: "shell".into(),
                        kind: AgentKind::Shell,
                        command: vec!["sh".into()],
                        busy_text: None,
                        isolation: None,
                    },
                ];
                app.runtime.usage.cursor = Usage {
                    observed_at: now,
                    plan: Some("enterprise".into()),
                    account: Some(Account { user: Some("alex@acme.example".into()), org: Some("Acme Bank".into()) }),
                    budget: Some(Budget {
                        label: "Plan".into(),
                        left_percent: 93.5,
                        used: Some(19.43),
                        limit: Some(300.0),
                        unit: BudgetUnit::Usd,
                        resets_at: now + 86_400,
                    }),
                    ..Default::default()
                };
                app.runtime.usage.copilot = Usage {
                    observed_at: now,
                    plan: Some("business".into()),
                    account: Some(Account { user: Some("octocat_acme".into()), org: Some("acme-org".into()) }),
                    budget: Some(Budget {
                        label: "Plan".into(),
                        left_percent: 47.0,
                        used: Some(15884.0),
                        limit: Some(30000.0),
                        unit: BudgetUnit::AiCredits,
                        resets_at: now + 86_400,
                    }),
                    ..Default::default()
                };
                app.runtime.poll_resources();
                // USAGE shows Claude and Codex, and what else runs: the chief's provider. The configured Copilot
                // agent is not running yet, but its reading is kept for the chief and atomics_list.
                assert_eq!(app.runtime.resources.visible_provider_ids(), vec!["claude", "codex", "cursor"]);
                assert_eq!(app.runtime.resources.active_providers.as_deref().unwrap(), ["cursor", "copilot"]);
                assert!(app.runtime.resources.provider_usage("cursor").unwrap().budget.is_some());
                assert!(app.runtime.resources.provider_usage("copilot").unwrap().budget.is_some());

                // atomics_list usage exposes the active providers with quota-left semantics.
                let listed = request(app, json!({"cmd": "list"}));
                assert!(listed.ok);
                let usage = listed.result["usage"].as_object().unwrap();
                assert!(usage.contains_key("cursor") && usage.contains_key("copilot"));
                assert!(!usage.contains_key("claude") && !usage.contains_key("codex"));
                assert_eq!(usage["cursor"]["budget"]["left_percent"], 93.5);
                assert_eq!(usage["copilot"]["budget"]["left_percent"], 47.0);

                // Chief panel provider quotas include Cursor and Copilot budgets instead of unknown.
                let chiefs = app.runtime.available_chiefs();
                let cursor_row = chiefs.providers.iter().find(|row| row.agent == ChiefAgent::Cursor).unwrap();
                assert_eq!(cursor_row.quota.budget.as_ref().unwrap().left_percent, 93.5);
                let copilot_row = chiefs.providers.iter().find(|row| row.agent == ChiefAgent::Copilot).unwrap();
                assert_eq!(copilot_row.quota.budget.as_ref().unwrap().left_percent, 47.0);

                // Claude stays whether or not a Claude session lives.
                let mut live = session("live-claude", AgentKind::Claude, AgentStatus::Working, Path::new("/w"));
                live.agent = "claude".into();
                app.runtime.sessions.push(live);
                app.runtime.poll_resources();
                assert_eq!(app.runtime.resources.visible_provider_ids(), vec!["claude", "codex", "cursor"]);
                app.runtime.sessions.last_mut().unwrap().status = AgentStatus::Exited;
                app.runtime.poll_resources();
                assert_eq!(app.runtime.resources.visible_provider_ids(), vec!["claude", "codex", "cursor"]);
                // A running Copilot agent shows Copilot while it lives; a shell adds nothing.
                let mut copilot = session("live-copilot", AgentKind::Generic, AgentStatus::Idle, Path::new("/w"));
                copilot.agent = "copilot".into();
                app.runtime.sessions.push(copilot);
                let mut shell = session("shell", AgentKind::Shell, AgentStatus::Idle, Path::new("/w"));
                shell.agent = "shell".into();
                app.runtime.sessions.push(shell);
                app.runtime.poll_resources();
                assert_eq!(app.runtime.resources.visible_provider_ids(), vec!["claude", "codex", "cursor", "copilot"]);
                app.runtime.sessions.retain(|session| session.id != "live-copilot");
                app.runtime.poll_resources();
                assert_eq!(app.runtime.resources.visible_provider_ids(), vec!["claude", "codex", "cursor"]);
                let usage = request(app, json!({"cmd": "list"})).result["usage"].clone();
                assert!(usage.get("copilot").is_some(), "atomics_list keeps every configured provider: {usage}");
            },
        );
    }
}
