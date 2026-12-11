//! The views drawn headless over a live fake host: the desktop's frame in a wide window, every pane on a
//! phone, and what the user asks for reaches the right place.

use atomics_core::approvals::Decision;
use atomics_core::ops::HostAction;
use atomics_core::preview::PreviewSource;
use atomics_core::projection::{DiffFileSummary, HostInfo, SignInState};
use atomics_core::theme::ThemeMode;
use atomics_core::wire::{ErrorCode, Message, WireError};
use serde_json::json;

use super::*;
use crate::fake_host::{self, WORKTREE};
use crate::layout::Viewport;
use crate::term_pane;
use crate::world::{PARENT, World};

/// One frame at a phone's size.
fn frame(ctx: &egui::Context, world: &mut World, client: &mut Client, view: &mut View) {
    sized(ctx, world, client, view, (390.0, 844.0), Vec::new());
}

/// One frame `size` points large, with `events`; the text it drew.
fn sized(
    ctx: &egui::Context,
    world: &mut World,
    client: &mut Client,
    view: &mut View,
    size: (f32, f32),
    events: Vec<egui::Event>,
) -> Vec<String> {
    drawn(ctx, world, client, view, size, events).into_iter().map(|(text, _)| text).collect()
}

/// One frame `size` points large, with `events`; the text it drew and where.
fn drawn(
    ctx: &egui::Context,
    world: &mut World,
    client: &mut Client,
    view: &mut View,
    (width, height): (f32, f32),
    events: Vec<egui::Event>,
) -> Vec<(String, Rect)> {
    view.now_ms += 16.0;
    let input = egui::RawInput {
        screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(width, height))),
        time: Some(view.now_ms / 1000.0),
        events,
        ..egui::RawInput::default()
    };
    let mut output = ctx.run_ui(input, |ui| draw(ui, &mut world.driver, client, view));
    output.textures_delta.clear();
    world.pump();
    let visible_text: Vec<String> = output
        .shapes
        .iter()
        .filter_map(|shape| match &shape.shape {
            egui::Shape::Text(text) if shape.clip_rect.contains_rect(text.visual_bounding_rect()) => {
                Some(text.galley.text().to_string())
            }
            _ => None,
        })
        .collect();
    ctx.data_mut(|data| data.insert_temp(egui::Id::NULL.with("visible-view-text"), visible_text));
    output
        .shapes
        .iter()
        .filter_map(|shape| match &shape.shape {
            egui::Shape::Text(text) => Some((text.galley.text().to_string(), text.visual_bounding_rect())),
            _ => None,
        })
        .collect()
}

/// The wide window the browser test and the desktop's QA screenshots use.
const WIDE: (f32, f32) = (1600.0, 1000.0);
/// A window with room for the sidebar beside the docked chief, and for every column of the board.
const BOARD: (f32, f32) = (2800.0, 1000.0);
/// The phone the browser test is, in the points this headless frame is given.
const PHONE: (f32, f32) = (390.0, 844.0);
/// A wide window tall enough for simple mode's needs and an open row together.
const TALL: (f32, f32) = (1600.0, 1800.0);

/// The middle of the first text starting `label`.
fn on(shown: &[(String, Rect)], label: &str) -> egui::Pos2 {
    let found = shown.iter().find(|(text, _)| text.starts_with(label));
    found.unwrap_or_else(|| panic!("{label} is not drawn: {shown:?}")).1.center()
}

/// The middle of the top bar's `label`, such as the Boards dropdown's word or the name of the board on screen.
fn on_bar(shown: &[(String, Rect)], label: &str) -> egui::Pos2 {
    let found = shown.iter().find(|(text, rect)| text == label && rect.bottom() <= 34.0);
    found.unwrap_or_else(|| panic!("{label} is not in the top bar: {shown:?}")).1.center()
}

/// A few frames at `size`, for the first frame's measuring to settle; the text of the last.
fn settled(
    ctx: &egui::Context,
    world: &mut World,
    client: &mut Client,
    view: &mut View,
    size: (f32, f32),
) -> Vec<(String, Rect)> {
    for _ in 0..3 {
        drawn(ctx, world, client, view, size, Vec::new());
    }
    drawn(ctx, world, client, view, size, Vec::new())
}

fn live_with(host: fake_host::FakeHost) -> (egui::Context, World, Client, View) {
    let mut world = World::paired(host);
    world.boot(None);
    assert_eq!(world.driver.status(), &Status::Live);
    (egui::Context::default(), world, Client::default(), View::default())
}

#[test]
fn explorer_opens_worktree_folders_changed_files_and_whole_files_in_both_layouts() {
    for size in [BOARD, PHONE] {
        let (ctx, mut world, mut client, mut view) = live_with(fake_host::explorer());
        view.tab = Tab::Agents;
        // The wide frame's EXPLORER opens folded; this window opened it.
        client.folds.explorer = true;
        let shown = settled(&ctx, &mut world, &mut client, &mut view, size);
        for label in ["EXPLORER", "All ·", "Repos", "Steer", "Send", "New"] {
            assert!(has(&shown, label), "{label} missing at {size:?}: {shown:?}");
        }
        assert!(has(&shown, "README.md"));
        let shown = click_on(&ctx, &mut world, &mut client, &mut view, size, "README.md");
        assert!(has(&shown, "A project readme"), "unchanged files open whole: {shown:?}");
        assert_eq!(view.desk.diff_target(&world.driver.remote), Some(PathBuf::from(WORKTREE)));
        if view.compact {
            assert_eq!(view.tab, Tab::Diffs);
            view.tab = Tab::Agents;
        }
        let shown = click_on(&ctx, &mut world, &mut client, &mut view, size, "▸ src/");
        assert!(has(&shown, "a.rs") && has(&shown, "unchanged.rs"), "{shown:?}");
        click_on(&ctx, &mut world, &mut client, &mut view, size, "a.rs");
        let diff = client.diff_views.get(Path::new(WORKTREE)).unwrap();
        assert!(diff.viewing.is_none(), "changed files open at their hunks");
        assert_eq!(view.desk.panel, PanelMode::Diff);
        assert!(world.sent().iter().any(
            |m| matches!(m, Message::DiffGet { worktree, path, .. } if worktree == WORKTREE && path == "src/a.rs")
        ));
        if view.compact {
            view.tab = Tab::Agents;
        }
        let shown = click_on(&ctx, &mut world, &mut client, &mut view, size, "↑ Parent folder");
        assert!(has(&shown, "README.md"), "parent folder: {shown:?}");
        click_on(&ctx, &mut world, &mut client, &mut view, size, "▸ worktrees");
        click_on(&ctx, &mut world, &mut client, &mut view, size, "main checkout");
        assert_eq!(view.desk.diff_target(&world.driver.remote), Some(PathBuf::from("/w/repo")));
        if view.compact {
            assert_eq!(view.tab, Tab::Agents, "picking a worktree keeps its files in reach");
        }
        let shown = settled(&ctx, &mut world, &mut client, &mut view, size);
        assert!(has(&shown, "README.md"));
    }
}

#[test]
fn attachment_compact_board_selects_its_plan_for_send() {
    let (ctx, mut world, mut client, mut view) = live_with(fake_host::explorer());
    view.tab = Tab::Board;
    frame(&ctx, &mut world, &mut client, &mut view);
    let hints = world.driver.remote.view_hints();
    assert!(hints.plan_view);
    assert_eq!(hints.selected_plan, view.desk.hints(&world.driver.remote).selected_plan);
}

#[test]
fn phone_filters_steering_start_and_completion_work() {
    let (ctx, mut world, mut client, mut view) = live_with(fake_host::explorer());
    view.tab = Tab::Agents;
    click_on(&ctx, &mut world, &mut client, &mut view, PHONE, "All ·");
    assert!(!view.desk.plan_view && view.desk.project.is_none());
    let menu = click_on(&ctx, &mut world, &mut client, &mut view, PHONE, "Repos");
    let other = menu.iter().find(|(text, _)| text.starts_with("other · 0 sessions")).unwrap().1.center();
    drawn(&ctx, &mut world, &mut client, &mut view, PHONE, click(other));
    settled(&ctx, &mut world, &mut client, &mut view, PHONE);
    assert_eq!(view.desk.project, Some(PathBuf::from("/w/other")));
    assert!(world.driver.remote.visible_sessions().is_empty());
    click_on(&ctx, &mut world, &mut client, &mut view, PHONE, "All ·");
    assert_eq!(world.driver.remote.visible_sessions().len(), 1);
    client.steer_text = "Continue the review".into();
    click_on(&ctx, &mut world, &mut client, &mut view, PHONE, "Send");
    assert_eq!(world.host.steered.last(), Some(&("s1".into(), "Continue the review".into())));
    click_on(&ctx, &mut world, &mut client, &mut view, PHONE, "New");
    let shown = settled(&ctx, &mut world, &mut client, &mut view, PHONE);
    assert!(has(&shown, "New session"), "{shown:?}");
    click_on(&ctx, &mut world, &mut client, &mut view, PHONE, "Start");
    assert_eq!(world.host.board.sessions.len(), 3);
    view.tab = Tab::Board;
    client.send(Command::ShowPlan(0));
    click_on(&ctx, &mut world, &mut client, &mut view, PHONE, "Complete plan");
    click_on(&ctx, &mut world, &mut client, &mut view, PHONE, "Complete anyway");
    assert_eq!(world.host.board.plans[0].status, PlanStatus::Completed);
}

fn has(shown: &[(String, Rect)], label: &str) -> bool {
    shown.iter().any(|(text, _)| text.starts_with(label))
}

/// The fake host's approval on the chief instead of its agent.
fn chief_waits(host: &mut fake_host::FakeHost) {
    use atomics_core::session::AgentStatus;
    host.board.approvals[0].session = "chief".into();
    for session in &mut host.board.sessions {
        session.status = if session.chief { AgentStatus::NeedsInput } else { AgentStatus::Idle };
        session.pending_approvals = u32::from(session.chief);
    }
}

fn click(at: egui::Pos2) -> Vec<egui::Event> {
    let button = |pressed| egui::Event::PointerButton {
        pos: at,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    vec![egui::Event::PointerMoved(at), button(true), button(false)]
}

/// Opens the chief's terminal from its "•••" menu in simple mode.
fn open_chief_terminal(
    ctx: &egui::Context,
    world: &mut World,
    client: &mut Client,
    view: &mut View,
    size: (f32, f32),
    shown: &[(String, Rect)],
) {
    drawn(ctx, world, client, view, size, click(at(shown, "•••")));
    let shown = drawn(ctx, world, client, view, size, Vec::new());
    drawn(ctx, world, client, view, size, click(at(&shown, "Open terminal")));
}

fn live() -> (egui::Context, World, Client, View) {
    live_with(fake_host::host())
}

#[test]
fn task_names_and_actionable_statuses_reach_every_shared_view() {
    use atomics_core::{plan::TaskStatus, session::AgentStatus};
    let mut host = fake_host::host();
    let worker = host.board.sessions.iter_mut().find(|s| !s.chief).unwrap();
    worker.title = "t1 · Fix the parser".into();
    worker.branch = Some("atomics/a-long-plan-name/t1-fix-the-parser".into());
    worker.status = AgentStatus::Done;
    worker.pending_approvals = 0;
    host.board.approvals.clear();
    host.board.plans[0].tasks[0].title = "Fix the parser".into();
    host.board.plans[0].tasks[0].status = TaskStatus::Done;
    let chief = host.board.sessions.iter_mut().find(|s| s.chief).unwrap();
    chief.status = AgentStatus::NeedsInput;
    chief.status_hint = Some("waiting for you: approve the next plan".into());
    let (ctx, mut world, mut client, mut view) = live_with(host);
    let shown = settled(&ctx, &mut world, &mut client, &mut view, BOARD);
    assert!(has(&shown, "To: t1 · Fix the parser"), "{shown:?}");
    assert!(has(&shown, "t1 · Fix the parser · turn done"), "location: {shown:?}");
    assert!(shown.iter().filter(|(text, _)| text == "t1 · Fix the parser").count() >= 2, "tile and sidebar: {shown:?}");
    assert!(has(&shown, "● 1 needs you"), "only the chief needs input: {shown:?}");
    assert!(has(&shown, "waiting for you"), "the chief pill: {shown:?}");
    assert!(has(&shown, "waiting for you: approve the next plan"), "the chief's reason: {shown:?}");
    let row = world.driver.remote.session_list().into_iter().find(|s| !s.chief).unwrap();
    assert!(!row.needs_user());
    assert!(row.hover().contains("atomics/a-long-plan-name/t1-fix-the-parser"));

    for hint in ["needs sign-in", "first-run setup"] {
        let mut host = fake_host::working();
        let worker = host.board.sessions.iter_mut().find(|s| !s.chief).unwrap();
        worker.status = AgentStatus::NeedsInput;
        worker.status_hint = Some(hint.into());
        let (ctx, mut world, mut client, mut view) = live_with(host);
        let shown = settled(&ctx, &mut world, &mut client, &mut view, BOARD);
        assert!(shown.iter().any(|(text, _)| text.contains(hint)), "{hint} on the tile: {shown:?}");
    }
}

#[test]
fn every_tab_draws_over_a_live_host() {
    let (ctx, mut world, mut client, mut view) = live();
    for tab in [Tab::Agents, Tab::Board, Tab::Approvals, Tab::Diffs, Tab::Terminal, Tab::Chief] {
        view.tab = tab;
        frame(&ctx, &mut world, &mut client, &mut view);
        frame(&ctx, &mut world, &mut client, &mut view);
        assert!(client.commands.is_empty(), "commands are carried out after each frame");
    }
}

#[test]
fn the_chiefs_pill_keeps_the_middle_of_the_phones_top_bar_and_opens_the_chiefs_pane() {
    let (ctx, mut world, mut client, mut view) = live();
    view.tab = Tab::Diffs;
    for size in [PHONE, (360.0, 780.0), (430.0, 932.0)] {
        let shown = settled(&ctx, &mut world, &mut client, &mut view, size);
        let width = ctx.content_rect().width();
        let name = shown.iter().find(|(text, _)| text == "CHIEF").expect("the pill is named on a phone").1;
        // The name follows the pill's mark, in the middle of the bar.
        assert!(name.left() > width * 0.4 && name.right() < width * 0.6, "{size:?}: {name:?} in {width}");
        assert!(name.bottom() <= layout::TOP_BAR + 1.0, "{size:?}: in the top bar");
        assert!(!has(&shown, "Chief"), "{size:?}: the pane bar has no Chief of its own");
    }
    let pill = on(&settled(&ctx, &mut world, &mut client, &mut view, PHONE), "CHIEF");
    drawn(&ctx, &mut world, &mut client, &mut view, PHONE, click(pill));
    assert_eq!(view.tab, Tab::Chief, "a tap opens the chief's pane");
    settled(&ctx, &mut world, &mut client, &mut view, PHONE);
    drawn(&ctx, &mut world, &mut client, &mut view, PHONE, click(pill));
    assert_eq!(view.tab, Tab::Diffs, "another goes back to the pane it left");
}

#[test]
fn the_location_line_says_where_the_window_is_and_back_and_forward_walk_the_places() {
    use atomics_ui::nav;
    let (ctx, mut world, mut client, mut view) = live();
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    // Plan › task › session, under the top bar.
    let parts: Vec<_> = ["Parse faster", "Task t1", "Fix the parser · needs you"]
        .map(|part| {
            let found = shown.iter().find(|(text, rect)| text == part && rect.top() > 34.0);
            found.unwrap_or_else(|| panic!("{part}: {shown:?}")).1
        })
        .into();
    assert!(parts.windows(2).all(|w| w[0].right() < w[1].left()), "in order: {parts:?}");
    assert!(parts.iter().all(|r| r.top() > 34.0 && r.bottom() < 34.0 + nav::HEIGHT + 2.0), "{parts:?}");
    assert!(!client.history.can_go(-1) && !client.history.can_go(1));

    // Another tab is a step; back returns to the plan's, forward goes to it again.
    // A place is a step once it has shown a while.
    view.now_ms += 1000.0;
    client.send(Command::ShowUngrouped);
    settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    view.now_ms += 1000.0;
    settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(view.desk.ungrouped && client.history.can_go(-1));
    nav::back(&world.driver.remote, &mut client);
    settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(view.desk.plan_view && !view.desk.ungrouped, "back on the plan's tab");
    assert_eq!(view.desk.active.as_deref(), Some("s1"));
    assert!(client.history.can_go(1) && !client.history.can_go(-1), "nothing before it, the Ungrouped tab after");
    nav::forward(&world.driver.remote, &mut client);
    settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(view.desk.ungrouped, "forward again");

    // Its back arrow does the same as the key.
    let arrow = back_arrow(&ctx, &mut world, &mut client, &mut view).expect("the location line");
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(arrow));
    settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(view.desk.plan_view, "the ‹ arrow goes back");
}

/// Where the location line's back arrow is: left of the forward arrow, left of its first part.
fn back_arrow(ctx: &egui::Context, world: &mut World, client: &mut Client, view: &mut View) -> Option<egui::Pos2> {
    let shown = settled(ctx, world, client, view, WIDE);
    let first = shown.iter().find(|(text, _)| text == "Ungrouped" || text == "Parse faster")?.1;
    Some(egui::pos2(first.left() - 8.0 - 24.0 - 11.0, first.center().y))
}

#[test]
fn a_task_cards_click_shows_its_session_and_diff_and_marks_the_card() {
    let (ctx, mut world, mut client, mut view) = live();
    view.desk.active = None;
    view.desk.diff_root = Some("/w/other".into());
    let shown = settled(&ctx, &mut world, &mut client, &mut view, BOARD);
    // The card's agent line, which is no button: the card takes the click.
    let at = on(&shown, "t1 · claude");
    drawn(&ctx, &mut world, &mut client, &mut view, BOARD, click(at));
    settled(&ctx, &mut world, &mut client, &mut view, BOARD);
    let hints = view.desk.hints(&world.driver.remote);
    assert_eq!(hints.active.as_deref(), Some("s1"), "{hints:?}");
    assert!(hints.diff_open && hints.panel == PanelMode::Diff, "{hints:?}");
    // A planned task has no session: its card's click does nothing.
    let shown = settled(&ctx, &mut world, &mut client, &mut view, BOARD);
    client.send(Command::ToggleView(PanelMode::Plan));
    let shown =
        if has(&shown, "t2 · claude") { shown } else { settled(&ctx, &mut world, &mut client, &mut view, BOARD) };
    drawn(&ctx, &mut world, &mut client, &mut view, BOARD, click(on(&shown, "t2 · claude")));
    settled(&ctx, &mut world, &mut client, &mut view, BOARD);
    assert_eq!(view.desk.hints(&world.driver.remote).panel, PanelMode::Plan);
}

#[test]
fn the_diff_with_nothing_to_show_says_how_to_pick_something() {
    let (ctx, mut world, mut client, mut view) = live();
    settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    (view.desk.active, view.desk.diff_root) = (None, None);
    (view.desk.panel, view.desk.diff_open) = (PanelMode::Diff, true);
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(has(&shown, "No diff to show") && has(&shown, "Pick an agent in the sidebar"), "{shown:?}");
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(on(&shown, "Show the board")));
    settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert_eq!(view.desk.panel, PanelMode::Plan, "its button shows the board");
}

#[test]
fn opening_a_diff_fetches_it_and_shows_it_in_the_panel() {
    let (ctx, mut world, mut client, mut view) = live();
    world.host.received.clear();
    client.send(Command::ShowRoot(WORKTREE.into()));
    frame(&ctx, &mut world, &mut client, &mut view);
    assert_eq!((view.tab, view.diff.as_deref()), (Tab::Diffs, Some(Path::new(WORKTREE))));
    assert!(world.sent().iter().any(|m| matches!(m, Message::DiffGet { .. })));
    frame(&ctx, &mut world, &mut client, &mut view);
    let state = client.diff_views.get(Path::new(WORKTREE)).expect("the diff view's state");
    let prepared = state.prepared.as_ref().expect("the diff");
    assert!(!state.loading && prepared.diff.files.iter().all(|f| !f.hunks.is_empty()));

    client.send(Command::CloseDiff);
    frame(&ctx, &mut world, &mut client, &mut view);
    assert_eq!(view.diff, None);

    // A task card's session opens its worktree's diff too.
    client.send(Command::OpenTaskSession("s1".into()));
    frame(&ctx, &mut world, &mut client, &mut view);
    assert_eq!(view.diff.as_deref(), Some(Path::new(WORKTREE)));
}

#[test]
fn a_decision_recorded_in_a_frame_reaches_the_host() {
    let (ctx, mut world, mut client, mut view) = live();
    view.tab = Tab::Approvals;
    frame(&ctx, &mut world, &mut client, &mut view);
    // What the banner's Allow button records.
    client.approval_decisions.insert(("s1".into(), "a1".into()));
    client.send(Command::Decide {
        session: 1,
        approval: "a1".into(),
        digest: "displayed".into(),
        decision: Decision::Allow,
    });
    frame(&ctx, &mut world, &mut client, &mut view);
    assert!(world.sent().iter().any(|m| matches!(m, Message::ApprovalDecide(d) if d.approval == "a1")));
    frame(&ctx, &mut world, &mut client, &mut view);
    assert!(client.approval_decisions.is_empty(), "the host answered it, so the banner is gone");
}

#[test]
fn the_theme_follows_the_hosting_page() {
    let mut world = World::paired(fake_host::host());
    let mut data = world.boot_data(None);
    data["scheme"] = json!("light");
    data["theme"] = json!("light");
    world.driver.message(PARENT, true, &data).unwrap();
    world.pump();
    let (ctx, mut client, mut view) = (egui::Context::default(), Client::default(), View::default());
    apply_theme(&mut view, world.driver.boot().unwrap());
    assert_eq!(view.looks.desktop.mode, ThemeMode::Light);
    // A phone's frame draws in the phone's look of the theme: proportional UI text, zoomed, sized for touch.
    frame(&ctx, &mut world, &mut client, &mut view);
    assert_eq!((client.palette.mode, client.palette.mono_ui), (ThemeMode::Light, false));
    assert_eq!(ctx.zoom_factor(), layout::ZOOM);
    assert_eq!(client.touch.map(|t| t.target), Some(layout::TOUCH));
    assert_eq!(ctx.global_style().spacing.interact_size.y, layout::TOUCH);
    // A desktop's in the desktop's.
    sized(&ctx, &mut world, &mut client, &mut view, WIDE, Vec::new());
    assert!(std::sync::Arc::ptr_eq(&client.palette, &view.looks.desktop) && client.touch.is_none());
    assert_eq!(ctx.zoom_factor(), 1.0);
    assert_eq!(Tab::named("approvals"), Tab::Approvals);
    assert_eq!(Tab::named("TICKET-1"), Tab::Board, "a view this client cannot name opens the board");
}

#[test]
fn the_pairing_screen_and_a_stop_draw() {
    let mut host = fake_host::host();
    host.hold = true;
    let pairing = host.open_pairing();
    let mut world = World::new(host);
    world.boot(Some(&pairing));
    let (ctx, mut client, mut view) = (egui::Context::default(), Client::default(), View::default());
    frame(&ctx, &mut world, &mut client, &mut view);
    let mut world = World::new(fake_host::host());
    world.boot(None);
    assert!(matches!(world.driver.status(), Status::Stopped(_)));
    frame(&ctx, &mut world, &mut client, &mut view);
}

#[test]
fn a_boots_view_and_ticket_key_open_their_pane_or_plan() {
    for (view, tab) in
        [("chief", Tab::Chief), ("terminal", Tab::Terminal), ("diffs", Tab::Diffs), ("ENG-1234", Tab::Board)]
    {
        assert_eq!(Tab::named(view), tab, "{view}");
    }
    // A second plan, which a task's ticket names; the first plan follows its own ticket.
    let mut host = fake_host::host();
    let mut second = host.board.plans[0].clone();
    second.id = "p2".into();
    second.goal = "Ship the parser".into();
    second.ticket = None;
    second.tasks[1].ticket = Some("ENG-77".into());
    host.board.plans.push(second);
    for (key, plan) in [(Some("eng-77"), 1), (Some("ENG-40"), 0), (Some("ENG-41"), 0), (Some("ENG-999"), 0)] {
        let mut world = World::paired(fake_host::host());
        world.host.board = host.board.clone();
        let (ctx, mut client) = (egui::Context::default(), Client::default());
        let mut view = View { tab: Tab::Chief, ticket_key: key.map(str::to_string), ..View::default() };
        view.desk.plan = Some("gone".into());
        frame(&ctx, &mut world, &mut client, &mut view);
        assert_eq!(view.ticket_key.as_deref(), key, "kept until the board is in");
        world.boot(None);
        frame(&ctx, &mut world, &mut client, &mut view);
        assert_eq!((view.tab, view.ticket_key.as_deref()), (Tab::Board, None), "{key:?}: the board");
        assert_eq!(view.desk.hints(&world.driver.remote).selected_plan, plan, "{key:?}: its plan, else the first");
    }
}

#[test]
fn a_boards_ticket_keys_show_in_either_layout_and_offer_nothing() {
    for size in [BOARD, PHONE] {
        let (ctx, mut world, mut client, mut view) = live();
        let shown = settled(&ctx, &mut world, &mut client, &mut view, size);
        let shows = |label: &str| shown.iter().any(|(text, _)| text == label);
        assert!(shows("ticket") && shows("ENG-40") && shows("ENG-41"), "{size:?}: {shown:?}");
        assert!(!world.driver.remote.available(&Command::OpenTicket(Default::default())), "{size:?}");

        // A click on a key is a click on nothing: the view stays, and the host hears nothing of it.
        world.host.received.clear();
        for key in ["ENG-40", "ENG-41"] {
            let before = view.desk.hints(&world.driver.remote);
            drawn(&ctx, &mut world, &mut client, &mut view, size, click(exactly(&shown, key)));
            settled(&ctx, &mut world, &mut client, &mut view, size);
            assert_eq!(view.desk.hints(&world.driver.remote), before, "{size:?}: {key}");
            assert_eq!(world.driver.remote.notice(), None, "{size:?}: {key}");
        }
        assert!(world.sent().is_empty(), "{size:?}: {:?}", world.sent());
    }
}

#[test]
fn a_wide_window_draws_the_desktops_frame_without_the_hosts_own_items() {
    let mut host = fake_host::management();
    host.trace = fake_host::trace_data();
    let (ctx, mut world, mut client, mut view) = live_with(host);
    let mut text = Vec::new();
    for _ in 0..3 {
        text = sized(&ctx, &mut world, &mut client, &mut view, WIDE, Vec::new());
    }
    assert!(!view.compact && client.touch.is_none());
    assert!(
        Arc::ptr_eq(&client.palette, &view.looks.desktop) && !client.palette.mono_ui,
        "the default proportional desktop UI"
    );
    let has = |label: &str| text.iter().any(|t| t.starts_with(label));
    // The top bar, the chief docked with its terminal, the agent's tile with its approval, the plan's board.
    for shown in [
        "ATOMICS",
        "Parse faster",
        "CHIEF",
        "Diff",
        "Board 0/2",
        "Connected",
        "◆ CHIEF AGENT",
        "TRACE",
        "Float",
        "Minimize",
        "Fix the parser",
        "Permission requested",
        "Allow",
        "PLAN",
        "Approve plan",
        "Click the terminal to type",
        "New",
        "Steer · Enter sends",
        "Send",
        "×",
        "Complete plan",
        "Archive",
        // Settings is its gear.
        atomics_ui::icons::SETTINGS,
        "Remote",
        "Project",
    ] {
        assert!(has(shown), "{shown} is missing: {text:?}");
    }
    // At this width the sidebar yields to the chief and diff; the wider parity test covers USAGE.
    assert!(has("load 4.2"), "{text:?}");
    assert!(!has("Workspace") && !has("No workspace"), "the host has no workspace to pick: {text:?}");
    assert!(!text.iter().any(|t| t.contains("focuses")), "a page has no chord to focus it: {text:?}");
    // Both terminals are followed, the agent's (the active session) with the page's input over it.
    assert!(world.host.terminals["s1"].followed && world.host.terminals["chief"].followed);
    assert_eq!(view.term.session(), Some("s1"));
    let overlay = view.term.overlay.rect.expect("the input over the agent's terminal");
    assert!(overlay.left() > 500.0 && overlay.right() < 1100.0, "in the middle, between the dock and the board");
    assert!(world.sent().iter().all(|m| !matches!(m, Message::TerminalResize { .. })), "nothing resized");
}

#[test]
fn a_click_into_the_chiefs_terminal_types_there() {
    let (ctx, mut world, mut client, mut view) = live();
    for _ in 0..3 {
        sized(&ctx, &mut world, &mut client, &mut view, WIDE, Vec::new());
    }
    // The dock is on the left, under its header.
    sized(&ctx, &mut world, &mut client, &mut view, WIDE, click(egui::pos2(200.0, 400.0)));
    assert_eq!(view.desk.typing_in.as_deref(), Some("chief"));
    sized(&ctx, &mut world, &mut client, &mut view, WIDE, Vec::new());
    assert_eq!(view.term.session(), Some("chief"));
    let overlay = view.term.overlay.clone();
    assert!(overlay.rect.is_some_and(|r| r.right() < 600.0) && overlay.focus, "the input moves to it, focused");
    // Hiding the chief gives the input back to the agent.
    client.send(Command::HideChief);
    sized(&ctx, &mut world, &mut client, &mut view, WIDE, Vec::new());
    sized(&ctx, &mut world, &mut client, &mut view, WIDE, Vec::new());
    assert_eq!(view.term.session(), Some("s1"));
    assert!(!world.host.terminals["chief"].followed, "a hidden chief's terminal is not followed");
}

#[test]
fn a_native_window_fits_the_docked_chief_and_every_tile_where_the_host_has_no_desktop() {
    let mut host = fake_host::host();
    host.headless = true;
    let (ctx, mut world, mut client, mut view) = live_with(host);
    view.fit_terminals = true;
    let size = |world: &World, session: &str| {
        let screen = &world.host.terminals[session].screen;
        (screen.cols, screen.rows)
    };
    let fits = |world: &World, session: &str| {
        world.sent().iter().filter(|m| matches!(m, Message::TerminalFit { session: s, .. } if s == session)).count()
    };
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    // The docked chief and the agent's tile have their panes' sizes, and nobody pressed anything or took a lease.
    let (chief, agent) = (size(&world, "chief"), size(&world, "s1"));
    assert!(chief != (80, 12) && agent != (80, 12), "{chief:?} {agent:?}");
    assert!(world.host.terminals.values().all(|t| t.lease.is_none()));
    assert!(!has(&shown, "Fit to this screen"), "{shown:?}");

    // Picking the chief's terminal moves the input there; the room for the strip saying who types was kept for it.
    let sent = fits(&world, "chief");
    sized(&ctx, &mut world, &mut client, &mut view, WIDE, click(egui::pos2(200.0, 400.0)));
    settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert_eq!(view.term.session(), Some("chief"));
    assert_eq!((size(&world, "chief"), fits(&world, "chief")), (chief, sent), "picking it never resizes it");

    // The window gets shorter: the dock and the tile follow it.
    settled(&ctx, &mut world, &mut client, &mut view, (WIDE.0, WIDE.1 - 300.0));
    assert!(size(&world, "chief").1 < chief.1 && size(&world, "s1").1 < agent.1);

    // Where the host has a desktop, its panes size the terminals: the window shows them as they are.
    let (ctx, mut world, mut client, mut view) = live();
    view.fit_terminals = true;
    settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(!world.driver.remote.fits());
    assert_eq!((size(&world, "chief"), size(&world, "s1")), ((80, 12), (80, 12)));
    assert!(world.sent().iter().all(|m| !matches!(m, Message::TerminalFit { .. })));
}

#[test]
fn a_wide_window_over_a_host_without_plans_shows_every_agent_and_no_plan_button() {
    let mut host = fake_host::host();
    host.board.plans.clear();
    let mut world = World::paired(host);
    world.boot(None);
    let (ctx, mut client, mut view) = (egui::Context::default(), Client::default(), View::default());
    let mut text = Vec::new();
    for _ in 0..3 {
        text = sized(&ctx, &mut world, &mut client, &mut view, WIDE, Vec::new());
    }
    assert!(text.iter().any(|t| t == "Fix the parser"), "{text:?}");
    assert!(!text.iter().any(|t| t.starts_with("Board ")), "no board's segment without a plan: {text:?}");
    assert!(
        text.iter().any(|t| t == "Boards"),
        "the dropdown stays, in its place, and says how a board comes: {text:?}"
    );
    assert_eq!(view.term.session(), Some("s1"));
}

#[test]
fn a_wide_window_shows_a_diff_and_fetches_only_it() {
    let (ctx, mut world, mut client, mut view) = live();
    for _ in 0..2 {
        sized(&ctx, &mut world, &mut client, &mut view, WIDE, Vec::new());
    }
    assert!(!world.sent().iter().any(|m| matches!(m, Message::DiffGet { .. })), "the board shows, no diff");
    client.send(Command::ToggleView(PanelMode::Diff));
    sized(&ctx, &mut world, &mut client, &mut view, WIDE, Vec::new());
    assert!(world.sent().iter().any(|m| matches!(m, Message::DiffGet { .. })), "the active session's diff");
    let text = sized(&ctx, &mut world, &mut client, &mut view, WIDE, Vec::new());
    assert!(text.iter().any(|t| t.contains("src/a.rs")), "{text:?}");
}

#[test]
fn the_shell_follows_the_screen() {
    let (ctx, mut world, mut client, mut view) = live();
    frame(&ctx, &mut world, &mut client, &mut view);
    assert!(view.compact, "a phone's width");
    sized(&ctx, &mut world, &mut client, &mut view, WIDE, Vec::new());
    assert!(!view.compact, "a computer's");
    // A finger on a phone held sideways, and on a tablet upright.
    view.viewport = Viewport { coarse: true, screen_short: 402.0, ..Viewport::default() };
    sized(&ctx, &mut world, &mut client, &mut view, (874.0, 402.0), Vec::new());
    assert!(view.compact);
    view.viewport.screen_short = 820.0;
    sized(&ctx, &mut world, &mut client, &mut view, (820.0, 1180.0), Vec::new());
    assert!(!view.compact);
}

#[test]
fn pro_board_can_approve_and_start_in_one_click() {
    for size in [PHONE, WIDE] {
        let (ctx, mut world, mut client, mut view) = live_with(fake_host::many_plans());
        let shown = settled(&ctx, &mut world, &mut client, &mut view, size);
        let start = on(&shown, "Approve and start");
        assert!(has(&shown, "Approve plan"));
        drawn(&ctx, &mut world, &mut client, &mut view, size, click(start));
        let sent = world.sent();
        let mut approvals = sent.iter().filter_map(|m| match m {
            Message::PlanCommand(c) if c.plan.as_deref() == Some("p1") => Some(&c.action),
            _ => None,
        });
        assert!(matches!(approvals.next(), Some(atomics_core::ops::PlanAction::ApproveAndStart)));
        assert!(approvals.next().is_none());
    }
}

#[test]
fn a_page_of_many_plans_opens_on_the_open_plan_with_its_board() {
    let (ctx, mut world, mut client, mut view) = live_with(fake_host::many_plans());
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    let hints = view.desk.hints(&world.driver.remote);
    assert_eq!(view.desk.plan.as_deref(), Some("p1"));
    assert!(hints.plan_view && hints.panel == PanelMode::Plan && hints.selected_plan == 23, "{hints:?}");
    for wanted in ["Parse faster", "Approve plan", "Fix the parser", "Board 0/2"] {
        assert!(has(&shown, wanted), "{wanted} is missing: {shown:?}");
    }
    assert!(!has(&shown, "Archived"), "no archived plan shows unless it is picked: {shown:?}");
    assert_eq!(view.term.session(), Some("s1"), "the open plan's agent takes the input");

    // Only History, in the Boards dropdown, reaches an archived plan, and the button names it while it shows.
    let menu = drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(on_bar(&shown, "Parse faster")));
    let menu = if has(&menu, "History") { menu } else { settled(&ctx, &mut world, &mut client, &mut view, WIDE) };
    let opened = drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(on(&menu, "History")));
    let opened = if has(&opened, "View") { opened } else { settled(&ctx, &mut world, &mut client, &mut view, WIDE) };
    assert_eq!(view.term.overlay.covered, [view.term.overlay.rect.unwrap()], "an open menu takes the pointer");
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(on(&opened, "View")));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert_eq!(view.desk.plan.as_deref(), Some("a-00"));
    assert!(has(&shown, "Archived · in History") && !has(&shown, "Approve plan"), "{shown:?}");
}

#[test]
fn a_page_keeps_its_plan_when_another_sorts_in_before_it() {
    let (ctx, mut world, mut client, mut view) = live_with(fake_host::many_plans());
    settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert_eq!(view.desk.hints(&world.driver.remote).selected_plan, 23);
    let plan = fake_host::closed_plan("b-new", atomics_core::plan::PlanStatus::Open, "Another plan");
    let frames = world.host.event(|cursor| Message::PlanUpsert { cursor, plan });
    world.deliver(frames);
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert_eq!(view.desk.plan.as_deref(), Some("p1"));
    assert_eq!(view.desk.hints(&world.driver.remote).selected_plan, 24, "the same plan, a place later");
    assert!(has(&shown, "Approve plan"), "{shown:?}");
}

#[test]
fn a_host_with_no_open_plan_shows_its_agents_and_no_finished_plans_board() {
    let mut host = fake_host::many_plans();
    host.board.plans.retain(|plan| plan.id != "p1");
    let (ctx, mut world, mut client, mut view) = live_with(host);
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert_eq!(view.desk.plan, None);
    assert!(has(&shown, "Fix the parser") && has(&shown, "Boards"), "{shown:?}");
    for absent in ["PLAN", "Plan", "Archived"] {
        assert!(!has(&shown, absent), "{absent} shows: {shown:?}");
    }
    // A phone says so over the same picker.
    let shown = settled(&ctx, &mut world, &mut client, &mut view, PHONE);
    assert!(has(&shown, "No plan is open") && has(&shown, "History"), "{shown:?}");
}

#[test]
fn a_phone_shows_the_open_plans_board_with_the_others_behind_a_picker() {
    let (ctx, mut world, mut client, mut view) = live_with(fake_host::many_plans());
    let shown = settled(&ctx, &mut world, &mut client, &mut view, PHONE);
    assert!(view.compact);
    assert_eq!(view.desk.plan.as_deref(), Some("p1"));
    for wanted in ["◆ Parse faster", "History", "PLAN", "Approve plan", "Task t1"] {
        assert!(has(&shown, wanted), "{wanted} is missing: {shown:?}");
    }
    assert!(!has(&shown, "✓ Archived"), "the archived plans are behind History: {shown:?}");

    // History scrolls, and picks a finished plan; the strip then has both, and the open plan is one tap away.
    let opened = drawn(&ctx, &mut world, &mut client, &mut view, PHONE, click(on(&shown, "History")));
    let opened =
        if has(&opened, "✓ Archived") { opened } else { settled(&ctx, &mut world, &mut client, &mut view, PHONE) };
    assert!(has(&opened, "✓ Archived plan number 0"), "{opened:?}");
    let lowest = opened.iter().map(|(_, rect)| rect.bottom()).fold(0.0, f32::max);
    assert!(lowest <= PHONE.1, "the menu stays on the screen and scrolls: {lowest}");
    drawn(&ctx, &mut world, &mut client, &mut view, PHONE, click(on(&opened, "✓ Archived plan number 0")));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, PHONE);
    assert_eq!(view.desk.plan.as_deref(), Some("a-00"));
    assert!(has(&shown, "Archived · in History") && !has(&shown, "Approve plan"), "{shown:?}");
    drawn(&ctx, &mut world, &mut client, &mut view, PHONE, click(on(&shown, "◆ Parse faster")));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, PHONE);
    assert_eq!(view.desk.plan.as_deref(), Some("p1"));

    // The button is on the screen, and a tap approves that plan.
    let approve = on(&shown, "Approve plan");
    assert!(approve.y < PHONE.1 / 2.0, "right under the picker: {approve:?}");
    drawn(&ctx, &mut world, &mut client, &mut view, PHONE, click(approve));
    assert!(
        world.sent().iter().any(|m| matches!(m, Message::PlanCommand(c)
            if c.plan.as_deref() == Some("p1") && c.action == atomics_core::ops::PlanAction::Approve)),
        "the open plan is approved"
    );
}

#[test]
fn a_floating_window_takes_its_part_of_the_input_and_a_click_on_it_goes_to_its_terminal() {
    let (ctx, mut world, mut client, mut view) = live();
    settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(view.term.overlay.covered.is_empty(), "nothing lies over the terminal: {:?}", view.term.overlay);
    client.send(Command::SetChiefDock(atomics_core::config::ChiefDock::Floating));
    settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    let overlay = view.term.overlay.clone();
    assert_eq!(view.term.session(), Some("s1"));
    let rect = overlay.rect.expect("the input over the agent's terminal");
    let [window] = overlay.covered[..] else { panic!("the chief's window: {overlay:?}") };
    let (inside, outside) = (egui::pos2(600.0, 500.0), egui::pos2(300.0, 500.0));
    assert!(rect.contains(inside) && rect.contains(outside));
    assert!(window.contains(inside) && !window.contains(outside), "{window:?}");
    assert!(term_pane::clip_path(rect, &overlay.covered, 1.0).starts_with("path("));

    // What the overlay leaves to egui, egui gives the chief's terminal, whose input it then is.
    sized(&ctx, &mut world, &mut client, &mut view, WIDE, click(inside));
    assert_eq!(view.desk.typing_in.as_deref(), Some("chief"));
    sized(&ctx, &mut world, &mut client, &mut view, WIDE, Vec::new());
    assert_eq!(view.term.session(), Some("chief"));
    assert!(view.term.overlay.covered.is_empty(), "nothing lies over a window on top");
    // Back on the agent's tile, beside the window: the chief's window stays, and takes its part again.
    sized(&ctx, &mut world, &mut client, &mut view, WIDE, click(outside));
    sized(&ctx, &mut world, &mut client, &mut view, WIDE, Vec::new());
    assert_eq!(view.term.session(), Some("s1"));
    assert_eq!(view.term.overlay.covered.len(), 1);
}

#[test]
fn a_menu_over_a_terminal_acts_and_a_click_away_closes_it_taking_no_lease() {
    let (ctx, mut world, mut client, mut view) = live();
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    let boards = on_bar(&shown, "Parse faster");
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(boards));
    let opened = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert_eq!(view.term.overlay.covered, [view.term.overlay.rect.unwrap()]);
    assert_eq!(term_pane::clip_path(view.term.overlay.rect.unwrap(), &view.term.overlay.covered, 1.0), "inset(50%)");
    // A click on the terminal closes the menu, and the overlay is whole again.
    sized(&ctx, &mut world, &mut client, &mut view, WIDE, click(egui::pos2(800.0, 500.0)));
    settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(view.term.overlay.covered.is_empty(), "the menu closed: {:?}", view.term.overlay);
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(boards));
    settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    let row = opened.iter().find(|(text, rect)| text == "Parse faster" && rect.top() > 34.0).expect("the board's row");
    sized(&ctx, &mut world, &mut client, &mut view, WIDE, click(row.1.center()));
    settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(view.term.overlay.covered.is_empty(), "the menu acted, and closed: {:?}", view.term.overlay);
    assert!(!world.sent().iter().any(|m| matches!(m, Message::LeaseAcquire { .. })), "no lease was taken");
}

#[test]
fn a_click_into_another_terminal_lets_go_of_the_lease_on_the_last() {
    let (ctx, mut world, mut client, mut view) = live();
    settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    view.term.inputs.push(term_pane::TermInput::Focus(true));
    sized(&ctx, &mut world, &mut client, &mut view, WIDE, Vec::new());
    assert!(world.host.terminals["s1"].lease.as_ref().is_some_and(|lease| lease.browser), "it typed in the agent");
    sized(&ctx, &mut world, &mut client, &mut view, WIDE, click(egui::pos2(200.0, 400.0)));
    settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert_eq!(view.term.session(), Some("chief"));
    let released = |world: &World, session: &str| {
        world.sent().iter().any(|m| matches!(m, Message::LeaseRelease { session: s, .. } if s == session))
    };
    assert!(released(&world, "s1"), "the host hears it let go");
    assert!(world.host.terminals["s1"].lease.is_none() && world.host.terminals["s1"].followed);

    // Picking the agent again, by a click on it: the chief's lease goes the same way, and the input is focused.
    view.term.inputs.push(term_pane::TermInput::Focus(true));
    sized(&ctx, &mut world, &mut client, &mut view, WIDE, Vec::new());
    assert!(world.host.terminals["chief"].lease.as_ref().is_some_and(|lease| lease.browser));
    client.send(Command::Activate { session: "s1".into(), open_diff: false });
    sized(&ctx, &mut world, &mut client, &mut view, WIDE, Vec::new());
    assert_eq!(view.term.session(), Some("s1"));
    assert!(view.term.overlay.focus, "picking an agent types there, as on the desktop");
    settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(released(&world, "chief"));
    assert!(world.host.terminals["chief"].lease.is_none());
}

#[test]
fn leaving_every_terminal_lets_go_of_the_lease_too() {
    let (ctx, mut world, mut client, mut view) = live();
    settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    view.term.inputs.push(term_pane::TermInput::Focus(true));
    sized(&ctx, &mut world, &mut client, &mut view, WIDE, Vec::new());
    // A worktree picked on its own: no session is active, so the input is on no terminal.
    client.send(Command::ShowRoot("/w/other".into()));
    settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert_eq!(view.term.overlay.rect, None);
    assert!(world.host.terminals["s1"].followed && world.host.terminals["s1"].lease.is_none());
}

#[test]
fn a_chiefs_permission_request_is_answered_in_its_window() {
    let mut host = fake_host::host();
    chief_waits(&mut host);
    let (ctx, mut world, mut client, mut view) = live_with(host);
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    let allow = on(&shown, "Allow");
    assert!(has(&shown, "Permission requested") && allow.x < 500.0, "over the docked chief's terminal: {shown:?}");
    // The terminal keeps what the banner leaves it, and the input stays off the banner.
    sized(&ctx, &mut world, &mut client, &mut view, WIDE, click(egui::pos2(200.0, 600.0)));
    sized(&ctx, &mut world, &mut client, &mut view, WIDE, Vec::new());
    assert_eq!(view.term.session(), Some("chief"));
    assert!(view.term.overlay.rect.is_some_and(|rect| rect.top() > allow.y), "{:?}", view.term.overlay);
    sized(&ctx, &mut world, &mut client, &mut view, WIDE, click(allow));
    assert!(world.sent().iter().any(|m| matches!(m, Message::ApprovalDecide(d) if d.approval == "a1")));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(!has(&shown, "Permission requested"), "answered: {shown:?}");
}

#[test]
fn a_phones_chief_opens_on_its_terminal_with_no_header_and_the_traces_calls_folded() {
    let mut host = fake_host::host();
    host.trace = fake_host::trace_data();
    let (ctx, mut world, mut client, mut view) = live_with(host);
    let pill = on(&settled(&ctx, &mut world, &mut client, &mut view, PHONE), "CHIEF");
    drawn(&ctx, &mut world, &mut client, &mut view, PHONE, click(pill));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, PHONE);
    assert_eq!(view.tab, Tab::Chief);
    for absent in ["◆ CHIEF AGENT", "Minimize", "Float"] {
        assert!(!has(&shown, absent), "{absent}: the chief's button said whose pane this is: {shown:?}");
    }
    assert!(client.lane.collapsed && has(&shown, "TRACE") && has(&shown, "Show"), "folded, with Show: {shown:?}");
    // The terminal right under the top bar and the strip over it.
    let cells = view.term.overlay.rect.expect("the chief's terminal");
    assert!(cells.top() <= layout::TOP_BAR + layout::TOUCH + 8.0 + 1.0, "{cells:?}");
    // Shown, the trace stays so when the user comes back to the chief.
    let shown = click_on(&ctx, &mut world, &mut client, &mut view, PHONE, "Show");
    assert!(!client.lane.collapsed && has(&shown, "Hide"), "{shown:?}");
    drawn(&ctx, &mut world, &mut client, &mut view, PHONE, click(pill));
    settled(&ctx, &mut world, &mut client, &mut view, PHONE);
    assert_ne!(view.tab, Tab::Chief);
    drawn(&ctx, &mut world, &mut client, &mut view, PHONE, click(pill));
    settled(&ctx, &mut world, &mut client, &mut view, PHONE);
    assert!(view.tab == Tab::Chief && !client.lane.collapsed);
}

#[test]
fn a_phones_board_scrolls_as_one_surface_its_header_with_its_cards() {
    // More tasks than an iPhone SE's screen holds.
    let mut host = fake_host::working();
    let more: Vec<_> = (7..=12)
        .map(|n| {
            let mut task = host.board.plans[0].tasks[2].clone();
            (task.id, task.title) = (format!("t{n}"), format!("Task t{n}"));
            task
        })
        .collect();
    host.board.plans[0].tasks.extend(more);
    let (ctx, mut world, mut client, mut view) = live_with(host);
    view.tab = Tab::Board;
    // An iPhone SE's screen, in the points this headless frame is given.
    const SE: (f32, f32) = (375.0, 667.0);
    let shown = settled(&ctx, &mut world, &mut client, &mut view, SE);
    let plan = on(&shown, "PLAN");
    let cards = shown.iter().filter(|(text, _)| text.starts_with("Task ")).count();
    assert!(cards < 12, "more cards than the screen holds: {cards} of 12 drawn");
    let wheel = |at: egui::Pos2| {
        vec![
            egui::Event::PointerMoved(at),
            egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Wheel,
                delta: vec2(0.0, -200.0),
                modifiers: egui::Modifiers::default(),
            },
        ]
    };
    // Scrolled from over the plan's header, the whole board goes up: the header and the cards together.
    drawn(&ctx, &mut world, &mut client, &mut view, SE, wheel(plan));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, SE);
    let moved = plan.y - shown.iter().find(|(text, _)| text == "PLAN").map_or(f32::NEG_INFINITY, |(_, r)| r.center().y);
    let task = |shown: &[(String, Rect)]| shown.iter().find(|(text, _)| text == "Task t3").map(|(_, r)| r.center().y);
    assert!(moved > 100.0, "the header scrolled up by {moved}: {shown:?}");
    let before = task(&settled(&ctx, &mut world, &mut client, &mut view, SE)).expect("a card");
    drawn(&ctx, &mut world, &mut client, &mut view, SE, wheel(pos2(SE.0 / 2.0, before)));
    let after = task(&settled(&ctx, &mut world, &mut client, &mut view, SE));
    assert!(after.is_none_or(|after| after < before - 100.0), "from over a card too: {before} to {after:?}");

    // A finger's drag, as the page hands it over: pressed on a card, moved up, lifted. Back to the top first.
    for _ in 0..6 {
        let shown = settled(&ctx, &mut world, &mut client, &mut view, SE);
        if has(&shown, "PLAN") {
            break;
        }
        let mut up = wheel(pos2(SE.0 / 2.0, SE.1 / 2.0));
        if let egui::Event::MouseWheel { delta, .. } = &mut up[1] {
            *delta = vec2(0.0, 400.0);
        }
        drawn(&ctx, &mut world, &mut client, &mut view, SE, up);
    }
    let start = task(&settled(&ctx, &mut world, &mut client, &mut view, SE)).expect("a card at the top again");
    // eframe hands a finger over as the pointer and as a touch, which is what lets a scroll area be dragged.
    let finger = |pos, phase| {
        let pointer = match phase {
            egui::TouchPhase::Start => egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            },
            egui::TouchPhase::End => egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            },
            _ => egui::Event::PointerMoved(pos),
        };
        let touch =
            egui::Event::Touch { device_id: egui::TouchDeviceId(1), id: egui::TouchId(1), phase, pos, force: None };
        vec![egui::Event::PointerMoved(pos), pointer, touch]
    };
    // egui lets a finger drag a list once it has seen a touch: the page's first touch only taps, as on the Board pane.
    let board = egui::pos2(SE.0 * 3.0 / 8.0, SE.1 - layout::BOTTOM_BAR / 2.0);
    drawn(&ctx, &mut world, &mut client, &mut view, SE, finger(board, egui::TouchPhase::Start));
    drawn(&ctx, &mut world, &mut client, &mut view, SE, finger(board, egui::TouchPhase::End));
    settled(&ctx, &mut world, &mut client, &mut view, SE);
    assert_eq!(view.tab, Tab::Board);
    let from = pos2(SE.0 / 2.0, start);
    let to = from - vec2(0.0, 120.0);
    drawn(&ctx, &mut world, &mut client, &mut view, SE, finger(from, egui::TouchPhase::Start));
    for step in 1..=6 {
        let at = from + (to - from) * (step as f32 / 6.0);
        drawn(&ctx, &mut world, &mut client, &mut view, SE, finger(at, egui::TouchPhase::Move));
    }
    drawn(&ctx, &mut world, &mut client, &mut view, SE, finger(to, egui::TouchPhase::End));
    let dragged = task(&settled(&ctx, &mut world, &mut client, &mut view, SE));
    assert!(dragged.is_none_or(|y| y < start - 80.0), "a drag scrolls the board: {start} to {dragged:?}");
}

#[test]
fn a_phones_chief_pane_answers_its_permission_request_and_the_bar_says_it_waits() {
    let mut host = fake_host::host();
    chief_waits(&mut host);
    let (ctx, mut world, mut client, mut view) = live_with(host);
    view.tab = Tab::Chief;
    let shown = settled(&ctx, &mut world, &mut client, &mut view, PHONE);
    assert!(has(&shown, "Permission requested"), "{shown:?}");
    assert_eq!(view.term.session(), Some("chief"));
    drawn(&ctx, &mut world, &mut client, &mut view, PHONE, click(on(&shown, "Allow")));
    assert!(world.sent().iter().any(|m| matches!(m, Message::ApprovalDecide(d) if d.approval == "a1")));
}

#[test]
fn a_view_only_browser_sees_a_chiefs_request_and_cannot_answer_it() {
    let mut host = fake_host::host();
    chief_waits(&mut host);
    let mut world = World::paired(host);
    world.host.allowed[0].1 = atomics_core::noise::Access::View;
    world.boot(None);
    let (ctx, mut client, mut view) = (egui::Context::default(), Client::default(), View::default());
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(has(&shown, "Permission requested") && !has(&shown, "Allow"), "{shown:?}");
}

#[test]
fn the_notice_opens_a_chief_that_needs_the_user() {
    let mut host = fake_host::host();
    chief_waits(&mut host);
    let (ctx, mut world, mut client, mut view) = live_with(host);
    client.send(Command::HideChief);
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(!has(&shown, "Permission requested"), "the chief's window is minimized: {shown:?}");
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(on(&shown, "● 1 needs you")));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(view.desk.chief.open && has(&shown, "Permission requested"), "{shown:?}");
    assert_eq!(view.term.session(), Some("chief"), "the input goes there");
    assert_eq!(view.desk.active.as_deref(), Some("s1"), "and the tab keeps its agent");
}

#[test]
fn a_wide_window_says_when_the_board_may_be_out_of_date_and_why_it_stopped() {
    use atomics_core::tunnel::close;

    use crate::driver::Stop;

    let (ctx, mut world, mut client, mut view) = live();
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(!has(&shown, "Reconnecting"), "{shown:?}");
    world.drop_socket(close::ABNORMAL);
    assert!(matches!(world.driver.status(), Status::Reconnecting { .. }));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(has(&shown, "Reconnecting. The board may be out of date"), "without hovering: {shown:?}");
    assert!(has(&shown, "Task t1"), "the board stays on view: {shown:?}");

    let (ctx, mut world, mut client, mut view) = live();
    settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    world.drop_socket(close::REVOKED);
    assert_eq!(world.driver.status(), &Status::Stopped(Stop::Revoked));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(has(&shown, Stop::Revoked.message()) && has(&shown, "Stopped"), "{shown:?}");
}

/// A native client's word on why its dial failed shows while it waits for the host: on the status screen
/// before there is a board, under the reconnecting note over one, and never once the host is back.
#[test]
fn why_a_native_client_cannot_reach_its_host_shows_while_it_waits() {
    use atomics_core::tunnel::close;

    let why = "cannot connect to 127.0.0.1:47800: Connection refused (os error 61)";
    let mut world = World::new(fake_host::host());
    world.driver = crate::driver::Driver::direct("op");
    world.pump();
    assert!(matches!(world.driver.status(), Status::Reconnecting { .. }));
    let (ctx, mut client, mut view) = (egui::Context::default(), Client::default(), View::default());
    view.unreachable = Some(why.into());
    for size in [WIDE, PHONE] {
        let shown = settled(&ctx, &mut world, &mut client, &mut view, size);
        assert!(has(&shown, "Connecting to your computer") && has(&shown, why), "{size:?}: {shown:?}");
    }

    let (ctx, mut world, mut client, mut view) = live();
    view.unreachable = Some(why.into());
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(!has(&shown, why), "connected: {shown:?}");
    world.drop_socket(close::ABNORMAL);
    for size in [WIDE, PHONE] {
        let shown = settled(&ctx, &mut world, &mut client, &mut view, size);
        assert!(has(&shown, "Reconnecting. The board may be out of date") && has(&shown, why), "{size:?}: {shown:?}");
    }

    let (ctx, mut world, mut client, mut view) = live();
    view.unreachable = Some(why.into());
    settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    world.drop_socket(close::REVOKED);
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(!has(&shown, why), "stopped, which says why itself: {shown:?}");
}

/// A secondary click at `at`.
fn right_click(at: egui::Pos2) -> Vec<egui::Event> {
    let button = |pressed| egui::Event::PointerButton {
        pos: at,
        button: egui::PointerButton::Secondary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    vec![egui::Event::PointerMoved(at), button(true), button(false)]
}

/// `live_with`, with the page's device view-only.
fn viewing(host: fake_host::FakeHost) -> (egui::Context, World, Client, View) {
    let mut world = World::new(host);
    let device = atomics_core::noise::Secret::generate().unwrap();
    world.host.allowed.push((device.public(), atomics_core::noise::Access::View));
    let host_key = world.host.public();
    let id = fake_host::HOST_ID.to_string();
    world.store.insert(id.clone(), crate::device::Device { host_id: id, host_key, secret: device });
    world.boot(None);
    assert_eq!(world.driver.status(), &Status::Live);
    (egui::Context::default(), world, Client::default(), View::default())
}

/// The middle of the text that is `label`, for a button whose dialog's title starts with it too.
fn exactly(shown: &[(String, Rect)], label: &str) -> egui::Pos2 {
    let found = shown.iter().find(|(text, _)| text == label);
    found.unwrap_or_else(|| panic!("{label} is not drawn: {shown:?}")).1.center()
}

/// A click on the first text starting `label`, and the frames it takes to show.
fn click_on(
    ctx: &egui::Context,
    world: &mut World,
    client: &mut Client,
    view: &mut View,
    size: (f32, f32),
    label: &str,
) -> Vec<(String, Rect)> {
    let shown = settled(ctx, world, client, view, size);
    drawn(ctx, world, client, view, size, click(on(&shown, label)));
    settled(ctx, world, client, view, size)
}

/// Opens the phone's ⋯ menu, at the top bar's end, whose dots are painted; the text the menu shows.
fn open_more(ctx: &egui::Context, world: &mut World, client: &mut Client, view: &mut View) -> Vec<(String, Rect)> {
    settled(ctx, world, client, view, PHONE);
    let at = egui::pos2(ctx.content_rect().right() - layout::GUTTER - layout::TOUCH / 2.0, layout::TOP_BAR / 2.0);
    drawn(ctx, world, client, view, PHONE, click(at));
    settled(ctx, world, client, view, PHONE)
}

#[test]
fn a_viewer_and_a_page_offline_have_nothing_to_press_and_nothing_to_type_in() {
    let actions = [
        "Approve plan",
        "Dispatch ready",
        "Complete plan",
        "Archive",
        "+ New",
        "Send",
        "Steer",
        "Start",
        "Accept",
        "Send back",
        "Unblock",
        "Integrate",
        "Integrate",
        "×",
    ];
    let (ctx, mut world, mut client, mut view) = viewing(fake_host::working());
    let shown = settled(&ctx, &mut world, &mut client, &mut view, BOARD);
    assert!(has(&shown, "PLAN") && has(&shown, "AGENTS"), "the board shows: {shown:?}");
    for action in actions {
        assert!(!has(&shown, action), "{action} is not a viewer's: {shown:?}");
    }
    // No row menu either, and no way to a close dialog.
    let row = on(&shown, "Fix the parser");
    drawn(&ctx, &mut world, &mut client, &mut view, BOARD, right_click(row));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, BOARD);
    assert!(!has(&shown, "Include in") && !has(&shown, "Close"), "{shown:?}");
    client.confirm_close = Some("s1".into());
    client.confirm_plan_close = Some(("p1".into(), atomics_core::plan::PlanStatus::Completed));
    view.picker = Some(Default::default());
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(
        !has(&shown, "Close session") && !has(&shown, "Archive anyway") && !has(&shown, "New session"),
        "{shown:?}"
    );
    assert!(client.confirm_close.is_none() && client.confirm_plan_close.is_none() && view.picker.is_none());

    let mut host = fake_host::working();
    host.board.diffs[0].comments.clear();
    let (ctx, mut world, mut client, mut view) = live_with(host);
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(has(&shown, "Dispatch ready") && has(&shown, "Send"), "{shown:?}");
    world.drop_socket(atomics_core::tunnel::close::ABNORMAL);
    client.confirm_close = Some("s1".into());
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(has(&shown, "Reconnecting") && has(&shown, "PLAN"), "{shown:?}");
    for action in actions {
        assert!(!has(&shown, action), "{action} cannot be sent now: {shown:?}");
    }
    assert!(client.confirm_close.is_none(), "the dialog goes with what it asks about");
}

#[test]
fn a_steer_from_the_bar_reaches_the_host_and_one_refused_comes_back() {
    let (ctx, mut world, mut client, mut view) = live_with(fake_host::working());
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(has(&shown, "To: Fix the parser"), "to the active session: {shown:?}");
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(on(&shown, "Steer · Enter sends")));
    sized(&ctx, &mut world, &mut client, &mut view, WIDE, Vec::new());
    sized(&ctx, &mut world, &mut client, &mut view, WIDE, vec![egui::Event::Text("go on".into())]);
    assert_eq!(client.steer_text, "go on");
    let enter = egui::Event::Key {
        key: egui::Key::Enter,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    };
    sized(&ctx, &mut world, &mut client, &mut view, WIDE, vec![enter.clone()]);
    assert_eq!(world.host.steered, [("s1".to_string(), "go on".to_string())]);
    assert_eq!(client.steer_text, "", "sent");
    assert!(world.host.terminals["s1"].typed.is_empty() && world.host.terminals["s1"].lease.is_none());

    // Refused: the notice says why, and the text is back in the bar.
    world.host.refuse_next = Some(atomics_core::wire::WireError::new(
        atomics_core::wire::ErrorCode::Rejected,
        "message not delivered: session exited",
    ));
    sized(&ctx, &mut world, &mut client, &mut view, WIDE, vec![egui::Event::Text("again".into())]);
    sized(&ctx, &mut world, &mut client, &mut view, WIDE, vec![enter]);
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert_eq!(client.steer_text, "again");
    assert!(has(&shown, "The host refused: message not delivered: session exited"), "whole: {shown:?}");

    // The note lies over the frame, moves nothing, and goes after a while.
    let bar = on(&shown, "To: Fix the parser");
    assert_eq!(on(&settled(&ctx, &mut world, &mut client, &mut view, WIDE), "To: Fix the parser"), bar);
    view.now_ms += NOTICE_MS + 1.0;
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(!has(&shown, "The host refused"), "{shown:?}");
    assert_eq!(on(&shown, "To: Fix the parser"), bar);
}

#[test]
fn a_row_can_be_picked_to_steer_together_and_closed() {
    let (ctx, mut world, mut client, mut view) = live_with(fake_host::working());
    let shown = settled(&ctx, &mut world, &mut client, &mut view, BOARD);
    drawn(&ctx, &mut world, &mut client, &mut view, BOARD, right_click(on(&shown, "Fix the parser")));
    let menu = settled(&ctx, &mut world, &mut client, &mut view, BOARD);
    assert!(has(&menu, "Include in “selected”") && has(&menu, "Close"), "{menu:?}");
    assert!(!has(&menu, "Rename"), "atomics.v1 has no rename");
    drawn(&ctx, &mut world, &mut client, &mut view, BOARD, click(on(&menu, "Include in “selected”")));
    assert!(client.selected.contains("s1"));

    client.steer_target = atomics_ui::chief::SteerTarget::Selected;
    client.steer_text = "both of you".into();
    atomics_ui::chief::send_steer(&world.driver.remote, &mut client, false);
    sized(&ctx, &mut world, &mut client, &mut view, WIDE, Vec::new());
    assert_eq!(world.host.steered, [("s1".to_string(), "both of you".to_string())]);

    // A session that is gone leaves the selection.
    world.send(Command::CloseSession("s1".into()));
    settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(client.selected.is_empty());
}

#[test]
fn closing_an_agent_asks_where_the_desktop_asks() {
    use atomics_core::session::AgentStatus;

    // A running agent's tile asks, and Cancel leaves it running.
    let (ctx, mut world, mut client, mut view) = live_with(fake_host::working());
    let shown = click_on(&ctx, &mut world, &mut client, &mut view, WIDE, "×");
    assert_eq!(client.confirm_close.as_deref(), Some("s1"));
    assert!(has(&shown, "Closing “Fix the parser” stops its process"), "{shown:?}");
    assert!(!world.sent().iter().any(|m| matches!(m, Message::SessionCommand(_))), "not yet");
    let shown = click_on(&ctx, &mut world, &mut client, &mut view, WIDE, "Cancel");
    assert!(!has(&shown, "Close session") && client.confirm_close.is_none(), "{shown:?}");
    assert!(world.host.board.sessions.iter().any(|s| s.id == "s1"));

    // The dialog's Close session closes it, and the page moves on.
    let shown = click_on(&ctx, &mut world, &mut client, &mut view, WIDE, "×");
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(exactly(&shown, "Close session")));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(!world.host.board.sessions.iter().any(|s| s.id == "s1"));
    assert!(client.confirm_close.is_none() && !has(&shown, "Close session?"), "{shown:?}");
    assert_eq!(world.driver.remote.notice(), None, "and no refusal of the lease of a terminal now gone");

    // The sidebar's Close asks too, where the window has room for the sidebar.
    let (ctx, mut world, mut client, mut view) = live_with(fake_host::working());
    let shown = settled(&ctx, &mut world, &mut client, &mut view, BOARD);
    drawn(&ctx, &mut world, &mut client, &mut view, BOARD, right_click(on(&shown, "Fix the parser")));
    let menu = settled(&ctx, &mut world, &mut client, &mut view, BOARD);
    drawn(&ctx, &mut world, &mut client, &mut view, BOARD, click(exactly(&menu, "Close")));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, BOARD);
    assert!(has(&shown, "Close session"), "{shown:?}");

    // An exited agent in a worktree closes at once, as on the desktop.
    let mut host = fake_host::working();
    host.board.sessions[1].status = AgentStatus::Exited;
    let (ctx, mut world, mut client, mut view) = live_with(host);
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(has(&shown, "Process exited"), "{shown:?}");
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(on(&shown, "×")));
    settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(!world.host.board.sessions.iter().any(|s| s.id == "s1"), "no dialog");
    assert!(client.confirm_close.is_none());

    // Exited outside a worktree it may be a scratch folder, deleted with it, which the mirror does not say: it asks.
    let mut host = fake_host::working();
    let session = &mut host.board.sessions[1];
    (session.status, session.worktree, session.task) = (AgentStatus::Exited, None, None);
    let (ctx, mut world, mut client, mut view) = live_with(host);
    client.send(Command::ShowUngrouped);
    let shown = click_on(&ctx, &mut world, &mut client, &mut view, WIDE, "×");
    assert!(world.host.board.sessions.iter().any(|s| s.id == "s1"), "not yet");
    assert!(has(&shown, "Closing “Fix the parser” stops its process, and if it runs in a scratch folder"), "{shown:?}");
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(exactly(&shown, "Close session")));
    settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(!world.host.board.sessions.iter().any(|s| s.id == "s1"), "the dialog's answer does not ask again");
}

#[test]
fn closing_a_plan_offers_what_atomics_v1_has_and_the_page_moves_on() {
    use atomics_core::plan::PlanStatus;

    let (ctx, mut world, mut client, mut view) = live_with(fake_host::working());
    // An unfinished plan asks first, naming what is not accepted.
    let shown = click_on(&ctx, &mut world, &mut client, &mut view, WIDE, "Archive");
    assert!(has(&shown, "Archive “Parse faster”?") && has(&shown, "Not accepted:"), "{shown:?}");
    let shown = click_on(&ctx, &mut world, &mut client, &mut view, WIDE, "Cancel");
    assert!(!has(&shown, "Archive anyway"), "{shown:?}");
    assert_eq!(world.host.board.plans[0].status, PlanStatus::Open);
    let shown = click_on(&ctx, &mut world, &mut client, &mut view, WIDE, "Complete plan");
    assert!(has(&shown, "Complete “Parse faster”?") && has(&shown, "Complete anyway"), "{shown:?}");
    click_on(&ctx, &mut world, &mut client, &mut view, WIDE, "Cancel");

    // Its tab's close asks the same.
    client.send(Command::ClosePlanTab(0));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(has(&shown, "Complete anyway"), "{shown:?}");
    click_on(&ctx, &mut world, &mut client, &mut view, WIDE, "Cancel");
    click_on(&ctx, &mut world, &mut client, &mut view, WIDE, "Archive");
    click_on(&ctx, &mut world, &mut client, &mut view, WIDE, "Archive anyway");
    assert_eq!(world.host.board.plans[0].status, PlanStatus::Archived);
    assert_eq!(view.desk.plan, None, "no open plan is left: every agent shows");
    let notice = world.driver.remote.notice();
    assert!(notice.as_ref().is_some_and(|n| n.contains("Archived into History")), "it says where it went: {notice:?}");

    // Refused, it says why, and the plan stays where it was.
    let (ctx, mut world, mut client, mut view) = live_with(fake_host::working());
    click_on(&ctx, &mut world, &mut client, &mut view, WIDE, "Archive");
    world.host.refuse_next = Some(atomics_core::wire::WireError::new(
        atomics_core::wire::ErrorCode::Rejected,
        "Closing plan failed: disk full",
    ));
    let shown = click_on(&ctx, &mut world, &mut client, &mut view, WIDE, "Archive anyway");
    assert_eq!(view.desk.plan.as_deref(), Some("p1"));
    assert!(has(&shown, "The host refused: Closing plan failed") && has(&shown, "PLAN"), "{shown:?}");
}

#[test]
fn a_closed_plans_history_stays_read_only() {
    use atomics_core::plan::PlanStatus;

    let mut host = fake_host::working();
    host.board.plans[0].status = PlanStatus::Completed;
    let (ctx, mut world, mut client, mut view) = live_with(host);
    client.send(Command::ViewPlanHistory(0));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(has(&shown, "Done") && shown.iter().any(|(text, _)| text.ends_with("read-only")), "{shown:?}");
    assert!(has(&shown, "Archive"), "a finished plan's own Archive: {shown:?}");
    for action in
        ["Dispatch ready", "Complete plan", "Accept", "Send back", "Unblock", "Integrate", "Integrate", "Reopen"]
    {
        assert!(!has(&shown, action), "{action} on a read-only board: {shown:?}");
    }
    // Nothing starts a task here; Start new work goes back to the start screen.
    assert!(!shown.iter().any(|(text, _)| text == "Start"), "{shown:?}");
    click_on(&ctx, &mut world, &mut client, &mut view, WIDE, "Archive");
    assert_eq!(world.host.board.plans[0].status, PlanStatus::Archived);

    let mut host = fake_host::working();
    host.board.plans[0].status = PlanStatus::Archived;
    let (ctx, mut world, mut client, mut view) = live_with(host);
    client.send(Command::ViewPlanHistory(0));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(has(&shown, "Archived · in History") && !has(&shown, "Archive anyway"), "{shown:?}");
    assert!(!has(&shown, "Reopen plan") && !has(&shown, "Clean up plan"), "{shown:?}");
}

#[test]
fn a_boards_buttons_change_the_plan_and_a_merge_shows_while_it_runs() {
    use atomics_core::plan::TaskStatus;

    let task = |world: &World, id: &str| world.host.board.plans[0].tasks.iter().find(|t| t.id == id).cloned().unwrap();
    let (ctx, mut world, mut client, mut view) = live_with(fake_host::working());
    // The right panel dragged wide enough for every column.
    client.split = Some(1800.0);
    let shown = settled(&ctx, &mut world, &mut client, &mut view, BOARD);
    for button in ["Dispatch ready (1)", "Start", "Accept", "Send back", "Unblock", "Integrate", "Integrate"] {
        assert!(has(&shown, button), "{button} is missing: {:?}", shown.iter().map(|s| &s.0).collect::<Vec<_>>());
    }
    assert!(has(&shown, "1 accepted task not integrated yet"), "{shown:?}");

    click_on(&ctx, &mut world, &mut client, &mut view, BOARD, "Start");
    assert_eq!(task(&world, "t3").status, TaskStatus::Running);
    let shown = settled(&ctx, &mut world, &mut client, &mut view, BOARD);
    drawn(&ctx, &mut world, &mut client, &mut view, BOARD, click(exactly(&shown, "Integrate")));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, BOARD);
    let integrated = |world: &World, id: &str| task(world, id).integrated.is_some();
    assert!(integrated(&world, "t4") ^ integrated(&world, "t5"), "the first card's: {shown:?}");
    click_on(&ctx, &mut world, &mut client, &mut view, BOARD, "Accept");
    assert_eq!(task(&world, "t4").status, TaskStatus::Done);
    click_on(&ctx, &mut world, &mut client, &mut view, BOARD, "Unblock");
    assert_eq!(task(&world, "t6").status, TaskStatus::Running);
    let shown = click_on(&ctx, &mut world, &mut client, &mut view, BOARD, "Integrate");
    assert!(task(&world, "t4").integrated.is_some() && task(&world, "t5").integrated.is_some());
    assert!(!has(&shown, "accepted tasks not integrated"), "nothing stale is left: {shown:?}");
    assert_eq!(world.driver.remote.notice(), None);

    // Refused: the notice says why, and nothing moved.
    let (ctx, mut world, mut client, mut view) = live_with(fake_host::working());
    world.host.refuse_next =
        Some(atomics_core::wire::WireError::new(atomics_core::wire::ErrorCode::Rejected, "no task is ready"));
    let shown = click_on(&ctx, &mut world, &mut client, &mut view, BOARD, "Dispatch ready");
    assert_eq!(task(&world, "t3").status, TaskStatus::Planned);
    assert!(has(&shown, "The host refused: no task is ready") && has(&shown, "Dispatch ready (1)"), "{shown:?}");

    // Dispatch itself.
    let (ctx, mut world, mut client, mut view) = live_with(fake_host::working());
    let shown = click_on(&ctx, &mut world, &mut client, &mut view, BOARD, "Dispatch ready");
    assert_eq!(task(&world, "t3").status, TaskStatus::Running);
    assert!(!has(&shown, "Dispatch ready (1)"), "{shown:?}");

    // A merge in flight: its card says so until the outcome.
    world.host.hold_results = true;
    client.split = Some(1800.0);
    client.send(Command::IntegrateTask { plan: 0, task: "t4".into() });
    let shown = settled(&ctx, &mut world, &mut client, &mut view, BOARD);
    assert!(has(&shown, "Integrating…"), "{shown:?}");
    assert_eq!(world.driver.remote.notice(), None);
}

/// The fake host's working board with its diff in the right panel.
fn on_the_diff(size: (f32, f32)) -> (egui::Context, World, Client, View, Vec<(String, Rect)>) {
    diff_of(live_with(fake_host::working()), size)
}

/// That page, on the diff.
fn diff_of(
    (ctx, mut world, mut client, mut view): (egui::Context, World, Client, View),
    size: (f32, f32),
) -> (egui::Context, World, Client, View, Vec<(String, Rect)>) {
    settled(&ctx, &mut world, &mut client, &mut view, size);
    client.send(Command::SetPanel(PanelMode::Diff));
    let mut shown = settled(&ctx, &mut world, &mut client, &mut view, size);
    for _ in 0..4 {
        shown = settled(&ctx, &mut world, &mut client, &mut view, size);
    }
    (ctx, world, client, view, shown)
}

#[test]
fn a_comment_and_a_review_reach_the_host_from_the_diff() {
    let (ctx, mut world, mut client, mut view, shown) = on_the_diff(WIDE);
    assert!(has(&shown, "Send review (0)"), "{shown:?}");
    // A click on a line opens the comment box, which takes the keyboard.
    let line = shown.iter().find(|(text, _)| text.contains("step(1)")).expect("the diff's lines").1.center();
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(line));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(has(&shown, "Comment for the agent"), "{shown:?}");
    sized(&ctx, &mut world, &mut client, &mut view, WIDE, vec![egui::Event::Text("Why this step?".into())]);
    let enter = egui::Event::Key {
        key: egui::Key::Enter,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    };
    sized(&ctx, &mut world, &mut client, &mut view, WIDE, vec![enter]);
    assert_eq!(world.host.board.diffs[0].comments.len(), 1, "the host has it");
    assert_eq!(world.host.board.diffs[0].comments[0].body, "Why this step?");
    assert_eq!(world.host.board.diffs[0].comments[0].path, "src/a.rs");
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(has(&shown, "Send review (1)"), "the page shows the host's: {shown:?}");
    assert!(world.host.terminals["s1"].typed.is_empty(), "the terminal got none of it");

    let shown = click_on(&ctx, &mut world, &mut client, &mut view, WIDE, "Send review (1)");
    assert_eq!(world.host.reviews.len(), 1);
    assert_eq!(world.host.reviews[0].1[0].body, "Why this step?");
    assert!(has(&shown, "Send review (0)"), "{shown:?}");
    assert_eq!(world.driver.remote.notice(), None);

    // Discarded comments leave the host too.
    client.send(Command::EditComments {
        root: WORKTREE.into(),
        before: Vec::new(),
        after: vec![atomics_core::steer::ReviewComment {
            path: "src/a.rs".into(),
            line: Some(2),
            removed: false,
            excerpt: String::new(),
            body: "second".into(),
        }],
    });
    let shown = click_on(&ctx, &mut world, &mut client, &mut view, WIDE, "Discard");
    assert!(world.host.board.diffs[0].comments.is_empty(), "{shown:?}");
}

#[test]
fn a_refused_comment_says_why_and_comes_back_in_its_box() {
    let (ctx, mut world, mut client, mut view, shown) = on_the_diff(WIDE);
    let line = shown.iter().find(|(text, _)| text.contains("step(1)")).expect("the diff's lines").1.center();
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(line));
    settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    sized(&ctx, &mut world, &mut client, &mut view, WIDE, vec![egui::Event::Text("Why?".into())]);
    world.host.refuse_next = Some(atomics_core::wire::WireError::new(
        atomics_core::wire::ErrorCode::StaleRevision,
        "the diff is at revision 5; anchor the comment again",
    ));
    let enter = egui::Event::Key {
        key: egui::Key::Enter,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    };
    sized(&ctx, &mut world, &mut client, &mut view, WIDE, vec![enter.clone()]);
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(has(&shown, "The host refused: the diff is at revision 5"), "{shown:?}");
    assert!(has(&shown, "Send review (0)") && has(&shown, "Why?"), "not added, and not lost: {shown:?}");
    assert!(world.host.board.diffs[0].comments.is_empty());

    // Nothing else had the keyboard, so the box has it, and Enter tries again.
    sized(&ctx, &mut world, &mut client, &mut view, WIDE, vec![enter]);
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert_eq!(world.host.board.diffs[0].comments[0].body, "Why?");
    assert_eq!(world.host.board.diffs[0].comments[0].path, "src/a.rs");
    assert!(has(&shown, "Send review (1)") && !has(&shown, "Comment for the agent"), "{shown:?}");
}

#[test]
fn a_refused_comment_takes_the_keyboard_from_nobody_and_stays_in_the_note_without_a_box() {
    use atomics_core::ops::{CommandResult, Outcome};
    use atomics_core::wire::{Envelope, ErrorCode, WireError};

    let comment = |body: &str, line| atomics_core::steer::ReviewComment {
        path: "src/a.rs".into(),
        line: Some(line),
        removed: false,
        excerpt: String::new(),
        body: body.into(),
    };
    let refused = |world: &World, op: &str| {
        let error = WireError::new(ErrorCode::Rejected, "not now");
        let result = CommandResult { op: op.into(), outcome: Outcome::refused(error) };
        world.driver.remote.receive(Envelope::host("epoch-1", Message::CommandResult(result)));
    };
    let op = |world: &World| {
        let found = world.host.received.iter().rev().find_map(|m| match m {
            Message::ReviewCommand(command) => Some(command.op.clone()),
            _ => None,
        });
        found.expect("a comment sent")
    };

    // The user went on to a terminal while it was on its way.
    let (ctx, mut world, mut client, mut view, _) = on_the_diff(WIDE);
    world.host.hold_results = true;
    client.send(Command::EditComments { root: WORKTREE.into(), before: Vec::new(), after: vec![comment("Why?", 2)] });
    sized(&ctx, &mut world, &mut client, &mut view, WIDE, Vec::new());
    view.term.inputs.push(term_pane::TermInput::Focus(true));
    sized(&ctx, &mut world, &mut client, &mut view, WIDE, Vec::new());
    refused(&world, &op(&world));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(has(&shown, "Why?"), "in its box: {shown:?}");
    assert!(ctx.memory(|m| m.focused().is_none()) && view.term.typing(), "the terminal keeps the keyboard");

    // A line no longer in the diff has no box: the note has the text.
    client.send(Command::EditComments {
        root: WORKTREE.into(),
        before: Vec::new(),
        after: vec![comment("Gone?", 999)],
    });
    sized(&ctx, &mut world, &mut client, &mut view, WIDE, Vec::new());
    refused(&world, &op(&world));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(has(&shown, "The host refused: not now Your comment was: Gone?"), "{shown:?}");
}

/// The fake host's working board, with a comment on the host.
fn with_a_comment() -> fake_host::FakeHost {
    let mut host = fake_host::working();
    host.board.diffs[0].comments.push(atomics_core::steer::ReviewComment {
        path: "src/a.rs".into(),
        line: Some(2),
        removed: false,
        excerpt: "step(1)".into(),
        body: "On the host".into(),
    });
    host
}

/// A comment's ×: a × left of `row`, on its line.
fn comment_cross(shown: &[(String, Rect)], row: egui::Pos2) -> bool {
    shown.iter().any(|(text, rect)| text == "×" && (rect.center().y - row.y).abs() < 8.0 && rect.center().x < row.x)
}

#[test]
fn a_viewer_has_no_comment_actions_and_never_a_box() {
    // A controller has them.
    let (ctx, mut world, mut client, mut view, shown) = diff_of(live_with(with_a_comment()), WIDE);
    let row = on(&shown, "» On the host");
    sized(&ctx, &mut world, &mut client, &mut view, WIDE, vec![egui::Event::PointerMoved(row)]);
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(comment_cross(&shown, row), "{shown:?}");

    let (ctx, mut world, mut client, mut view, shown) = diff_of(viewing(with_a_comment()), WIDE);
    let row = on(&shown, "» On the host");
    sized(&ctx, &mut world, &mut client, &mut view, WIDE, vec![egui::Event::PointerMoved(row)]);
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(!comment_cross(&shown, row), "{shown:?}");
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(row));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(has(&shown, "» On the host"), "{shown:?}");
    assert_eq!(world.driver.remote.notice(), None, "it did not try");

    let line = shown.iter().find(|(text, _)| text.contains("step(1)")).expect("the diff's lines").1.center();
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(line));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(!has(&shown, "Comment for the agent"), "{shown:?}");
    assert!(!world.sent().iter().any(|m| matches!(m, Message::ReviewCommand(_))));
}

#[test]
fn a_box_open_when_the_connection_drops_keeps_its_draft_until_it_can_go() {
    use atomics_core::tunnel::close;

    let (ctx, mut world, mut client, mut view, shown) = diff_of(live_with(with_a_comment()), WIDE);
    let line = shown.iter().find(|(text, _)| text.contains("step(1)")).expect("the diff's lines").1.center();
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(line));
    settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    sized(&ctx, &mut world, &mut client, &mut view, WIDE, vec![egui::Event::Text("draft".into())]);

    world.drop_socket(close::ABNORMAL);
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(has(&shown, "Reconnecting") && has(&shown, "draft"), "{shown:?}");

    // Enter neither closes it nor loses it, and the keyboard stays there.
    let enter = egui::Event::Key {
        key: egui::Key::Enter,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    };
    sized(&ctx, &mut world, &mut client, &mut view, WIDE, vec![enter.clone()]);
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(has(&shown, "draft"), "{shown:?}");
    assert!(ctx.memory(|m| m.focused().is_some()), "the box keeps the keyboard");
    assert_eq!(world.driver.remote.notice(), None, "nothing was tried");
    sized(&ctx, &mut world, &mut client, &mut view, WIDE, vec![egui::Event::Text(" more".into())]);

    // The comments already there have no × meanwhile, and a line starts no other box.
    let row = on(&shown, "» On the host");
    sized(&ctx, &mut world, &mut client, &mut view, WIDE, vec![egui::Event::PointerMoved(row)]);
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(!comment_cross(&shown, row) && has(&shown, "draft more"), "{shown:?}");

    // Back: Enter sends it.
    world.advance(world.driver.wake_in().expect("a retry is due"));
    world.ticket("ticket-2");
    assert_eq!(world.driver.status(), &Status::Live);
    settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    sized(&ctx, &mut world, &mut client, &mut view, WIDE, vec![enter]);
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(world.host.board.diffs[0].comments.iter().any(|c| c.body == "draft more"));
    assert!(!has(&shown, "Comment for the agent"), "the box closed: {shown:?}");
}

#[test]
fn a_draft_outlasts_the_host_sending_the_whole_board_again() {
    use atomics_core::wire::{Envelope, Limits, ResetReason, Resume, Revisions, Role, Seq, VERSION};

    let (ctx, mut world, mut client, mut view, shown) = on_the_diff(WIDE);
    let line = shown.iter().find(|(text, _)| text.contains("step(1)")).expect("the diff's lines").1.center();
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(line));
    settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    sized(&ctx, &mut world, &mut client, &mut view, WIDE, vec![egui::Event::Text("draft".into())]);

    // The channel comes back on a new board: nothing shows of it until its snapshot lands, a frame or more on.
    world.driver.remote.disconnected();
    settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    let capabilities: Vec<String> = crate::remote::CAPABILITIES.iter().map(|c| c.to_string()).collect();
    let may = Role::Controller.may(&capabilities, true);
    let resume = Resume::Reset { cursor: Seq(9), reason: ResetReason::CursorTooOld };
    let welcome = Message::Welcome {
        version: VERSION,
        capabilities,
        limits: Limits::default(),
        role: Role::Controller,
        resume,
        may,
    };
    world.driver.remote.receive(Envelope::host("epoch-1", welcome));
    let gap = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(!has(&gap, "draft"), "{gap:?}");

    let board = world.host.board.clone();
    let snapshot = Message::StateSnapshot {
        cursor: Seq(9),
        revisions: Revisions { sessions: Seq(1), plans: Seq(1), approvals: Seq(1), diffs: Seq(1), host: Seq(0) },
        sessions: board.sessions,
        plans: board.plans,
        approvals: board.approvals,
        diffs: board.diffs,
        host: board.host,
        part: None,
    };
    world.driver.remote.receive(Envelope::host("epoch-1", snapshot));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(has(&shown, "draft"), "the box is back with its text: {shown:?}");

    // It went for those frames, so the keyboard takes a click; then Enter sends it.
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(on(&shown, "draft")));
    settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    let enter = egui::Event::Key {
        key: egui::Key::Enter,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    };
    sized(&ctx, &mut world, &mut client, &mut view, WIDE, vec![enter]);
    settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(world.host.board.diffs[0].comments.iter().any(|c| c.body == "draft"));
}

#[test]
fn the_steer_bar_names_no_all_agents_and_shift_enter_makes_a_new_line() {
    let (ctx, mut world, mut client, mut view) = live_with(fake_host::working());
    let list = click_on(&ctx, &mut world, &mut client, &mut view, WIDE, "To: Fix the parser");
    assert!(has(&list, "Active: Fix the parser") && has(&list, "Selected (0)"), "{list:?}");
    assert!(!has(&list, "All agents"), "a shell can run under any name: {list:?}");
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(on(&list, "Active: Fix the parser")));

    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(on(&shown, "Steer · Enter sends")));
    sized(&ctx, &mut world, &mut client, &mut view, WIDE, Vec::new());
    sized(&ctx, &mut world, &mut client, &mut view, WIDE, vec![egui::Event::Text("one".into())]);
    let enter = |modifiers| egui::Event::Key {
        key: egui::Key::Enter,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers,
    };
    let shift = egui::Modifiers::SHIFT;
    let chord =
        vec![egui::Event::ModifiersChanged(shift), enter(shift), egui::Event::ModifiersChanged(egui::Modifiers::NONE)];
    sized(&ctx, &mut world, &mut client, &mut view, WIDE, chord);
    assert_eq!(client.steer_text, "one\n");
    assert!(world.host.steered.is_empty(), "as its hint says");
    sized(&ctx, &mut world, &mut client, &mut view, WIDE, vec![egui::Event::Text("two".into())]);
    sized(&ctx, &mut world, &mut client, &mut view, WIDE, vec![enter(egui::Modifiers::NONE)]);
    assert_eq!(world.host.steered, [("s1".to_string(), "one\ntwo".to_string())]);
    assert_eq!(client.steer_text, "");
}

#[test]
fn a_steer_one_target_missed_names_it_and_stays_out_of_the_bar() {
    let mut host = fake_host::working();
    let mut other = host.board.sessions.iter().find(|s| s.id == "s1").expect("the agent").clone();
    (other.id, other.title, other.task, other.worktree) = ("c2".into(), "Second agent".into(), None, None);
    host.board.sessions.push(other);
    host.terminals.insert("c2".into(), fake_host::FakeTerminal::new(80, 12, "$ "));
    let (ctx, mut world, mut client, mut view) = live_with(host);
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    client.selected.extend(["c2".to_string(), "s1".to_string()]);
    client.steer_target = atomics_ui::chief::SteerTarget::Selected;
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(on(&shown, "Steer · Enter sends")));
    sized(&ctx, &mut world, &mut client, &mut view, WIDE, Vec::new());
    sized(&ctx, &mut world, &mut client, &mut view, WIDE, vec![egui::Event::Text("go on".into())]);
    let enter = egui::Event::Key {
        key: egui::Key::Enter,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    };
    world.host.refuse_next = Some(atomics_core::wire::WireError::new(
        atomics_core::wire::ErrorCode::Rejected,
        "message not delivered: session exited",
    ));
    sized(&ctx, &mut world, &mut client, &mut view, WIDE, vec![enter.clone()]);
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert_eq!(world.host.steered, [("s1".to_string(), "go on".to_string())]);
    assert_eq!(client.steer_text, "", "Enter would reach the agent that has it again");
    assert!(has(&shown, "Missed by Second agent. The host refused: message not delivered"), "{shown:?}");
    sized(&ctx, &mut world, &mut client, &mut view, WIDE, vec![enter]);
    settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert_eq!(world.host.steered.len(), 1);
}

#[test]
fn a_note_takes_the_pointer_and_a_click_on_it_dismisses_it() {
    let (ctx, mut world, mut client, mut view) = live_with(fake_host::working());
    settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    world.driver.remote.say("A note that goes on. ".repeat(70));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    let note = shown.iter().find(|(text, _)| text.starts_with("A note")).expect("the note").1;

    // As for any window, the input over a terminal gives way to it.
    let covered = &view.term.overlay.covered;
    assert!(covered.iter().any(|part| part.intersects(note)), "{covered:?} under {note:?}");

    // A click on what lies under it reaches only the note.
    let close = shown.iter().find(|(text, rect)| text == "×" && note.contains(rect.center()));
    let close = close.expect("a tile's close under the note").1.center();
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(close));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(client.confirm_close.is_none(), "{shown:?}");
    assert!(!has(&shown, "A note"), "{shown:?}");
    assert_eq!(world.driver.remote.notice(), None);
    assert!(view.term.overlay.covered.is_empty(), "{:?}", view.term.overlay);

    // With the note gone it does.
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(close));
    settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert_eq!(client.confirm_close.as_deref(), Some("s1"));
}

#[test]
fn the_keyboard_in_a_text_box_lets_go_of_the_lease_and_a_click_back_asks_again() {
    let (ctx, mut world, mut client, mut view) = live_with(fake_host::working());
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    let bar = on(&shown, "Steer · Enter sends");
    view.term.inputs.push(term_pane::TermInput::Focus(true));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(has(&shown, "You are typing") && world.host.terminals["s1"].lease.is_some(), "{shown:?}");

    // The keyboard left for the window behind, say: nothing else has it, so the lease stays until it runs out.
    view.term.inputs.push(term_pane::TermInput::Focus(false));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(has(&shown, "You are typing") && world.host.terminals["s1"].lease.is_some(), "{shown:?}");

    view.term.inputs.push(term_pane::TermInput::Focus(true));
    settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    view.term.inputs.push(term_pane::TermInput::Focus(false));
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(bar));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(world.host.terminals["s1"].lease.is_none(), "another browser sees it free");
    assert!(world.host.terminals["s1"].followed);
    assert!(has(&shown, "Click the terminal to type"), "{shown:?}");
    let released = world.sent().iter().filter(|m| matches!(m, Message::LeaseRelease { .. })).count();
    assert_eq!(released, 1);

    // Typing on in the bar lets nothing go twice, and a click back asks again.
    sized(&ctx, &mut world, &mut client, &mut view, WIDE, vec![egui::Event::Text("x".into())]);
    settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert_eq!(world.sent().iter().filter(|m| matches!(m, Message::LeaseRelease { .. })).count(), 1);
    view.term.inputs.push(term_pane::TermInput::Focus(true));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(has(&shown, "You are typing") && world.host.terminals["s1"].lease.is_some(), "{shown:?}");
    view.term.inputs.push(term_pane::TermInput::Text("ls".into()));
    settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert_eq!(world.host.terminals["s1"].typed, "ls");
}

#[test]
fn a_cards_open_types_in_its_agent_in_a_wide_window() {
    let (ctx, mut world, mut client, mut view) = live_with(fake_host::working());
    settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    client.send(Command::OpenTaskSession("s1".into()));
    sized(&ctx, &mut world, &mut client, &mut view, WIDE, Vec::new());
    assert!(view.term.overlay.focus, "as picking it from the sidebar does");

    // A finger taps the terminal itself, which opens the keyboard.
    let (ctx, mut world, mut client, mut view) = live_with(fake_host::working());
    settled(&ctx, &mut world, &mut client, &mut view, PHONE);
    client.send(Command::OpenTaskSession("s1".into()));
    sized(&ctx, &mut world, &mut client, &mut view, PHONE, Vec::new());
    assert!(!view.term.focus_next && !view.term.overlay.focus);
    assert_eq!(view.tab, Tab::Diffs);
}

#[test]
fn a_finished_plan_picked_from_history_shows_in_the_phones_strip() {
    use atomics_core::plan::PlanStatus;

    let mut host = fake_host::many_plans();
    for plan in host.board.plans.iter_mut().filter(|plan| ("a-01".."a-08").contains(&plan.id.as_str())) {
        plan.status = PlanStatus::Open;
    }
    let (ctx, mut world, mut client, mut view) = live_with(host);
    let shown = settled(&ctx, &mut world, &mut client, &mut view, PHONE);
    let opened = drawn(&ctx, &mut world, &mut client, &mut view, PHONE, click(on(&shown, "History")));
    let opened =
        if has(&opened, "✓ Archived") { opened } else { settled(&ctx, &mut world, &mut client, &mut view, PHONE) };
    drawn(&ctx, &mut world, &mut client, &mut view, PHONE, click(on(&opened, "✓ Archived plan number 0")));
    let mut shown = settled(&ctx, &mut world, &mut client, &mut view, PHONE);
    for _ in 0..60 {
        shown = drawn(&ctx, &mut world, &mut client, &mut view, PHONE, Vec::new());
    }
    assert_eq!(view.desk.plan.as_deref(), Some("a-00"));
    let name = shown.iter().find(|(text, _)| text.starts_with("✓ Archived plan number 0")).expect("its name").1;
    let history = on(&shown, "History");
    assert!(name.left() >= layout::TOUCH && name.left() < history.x, "{name:?} left of {history:?}");

    // The plan before it is still a tap away, at the strip's left end.
    let before = egui::pos2(layout::GUTTER + 10.0, name.center().y);
    drawn(&ctx, &mut world, &mut client, &mut view, PHONE, click(before));
    settled(&ctx, &mut world, &mut client, &mut view, PHONE);
    assert_ne!(view.desk.plan.as_deref(), Some("a-00"), "it picked the plan before");
    let open = world.driver.remote.plan_list().into_iter().find(|row| Some(&row.id) == view.desk.plan.as_ref());
    assert_eq!(open.map(|row| row.status), Some(atomics_core::plan::PlanStatus::Open));
}

#[test]
fn the_changed_files_column_scrolls_the_diff_to_its_file() {
    // Room for the column: the chief hidden, so the panel is 760 points wide or more.
    let size = (2400.0, 1000.0);
    let (ctx, mut world, mut client, mut view, shown) = on_the_diff(size);
    assert!(has(&shown, "CHANGED"), "{shown:?}");
    let file = shown.iter().find(|(text, _)| text == "b.rs").expect("the column names it").1.center();
    drawn(&ctx, &mut world, &mut client, &mut view, size, click(file));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, size);
    let state = &client.diff_views[std::path::Path::new(WORKTREE)];
    assert_eq!(state.focused.as_deref(), Some("src/b.rs"));
    assert_eq!(state.viewing, None, "its hunks, not a file the mirror does not have");
    assert!(has(&shown, "CHANGED"), "{shown:?}");
    assert!(!world.sent().iter().any(|m| matches!(m, Message::SessionCommand(_) | Message::PlanCommand(_))));
}

#[test]
fn the_picker_starts_an_agent_on_the_ungrouped_tab() {
    let (ctx, mut world, mut client, mut view) = live_with(fake_host::working());
    let shown = click_on(&ctx, &mut world, &mut client, &mut view, WIDE, "New");
    for field in ["New session", "Agent", "claude", "Where", "Scratch folder", "Start", "Cancel"] {
        assert!(has(&shown, field), "{field} is missing: {shown:?}");
    }
    let shown = click_on(&ctx, &mut world, &mut client, &mut view, WIDE, "Cancel");
    assert!(!has(&shown, "New session"), "{shown:?}");
    assert_eq!(world.host.board.sessions.len(), 2);

    let picker = click_on(&ctx, &mut world, &mut client, &mut view, WIDE, "New");
    // The picker's Start, drawn over the board's cards and their own.
    let start = picker.iter().rfind(|(text, _)| text == "Start").expect("the picker's Start").1.center();
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(start));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    let started = world.host.board.sessions.iter().find(|s| s.id.starts_with("new-")).expect("a new session");
    assert_eq!((started.agent.as_str(), started.cwd.as_str()), ("claude", "/scratch/new"), "a scratch folder");
    assert!(view.desk.ungrouped && !view.desk.plan_view, "it lands on the Ungrouped tab");
    assert!(has(&shown, "new session"), "{shown:?}");
    assert_eq!(view.desk.active.as_deref(), Some(started.id.as_str()));

    // The host no longer has that agent: it says so, and nothing started.
    let (ctx, mut world, mut client, mut view) = live_with(fake_host::working());
    click_on(&ctx, &mut world, &mut client, &mut view, WIDE, "New");
    world.host.refuse_next = Some(atomics_core::wire::WireError::new(
        atomics_core::wire::ErrorCode::NotFound,
        "no agent claude is configured",
    ));
    let shown = click_on(&ctx, &mut world, &mut client, &mut view, WIDE, "Start");
    assert!(has(&shown, "The host refused: no agent claude is configured"), "{shown:?}");
    assert_eq!(world.host.board.sessions.len(), 2);
    assert!(view.desk.plan_view && !view.desk.ungrouped, "the page stays where it was");
}

#[test]
fn a_hosts_empty_frame_offers_what_the_browser_does() {
    // The host can start its chief without a mirrored agent. The welcome offers no other agent
    // until the mirror names one.
    let mut host = fake_host::host();
    host.board.sessions.clear();
    host.board.approvals.clear();
    host.board.plans.clear();
    let (ctx, mut world, mut client, mut view) = live_with(host);
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(has(&shown, "CHIEF") && has(&shown, "start"), "the pill says it can start: {shown:?}");
    assert!(has(&shown, "Start work with the chief"), "the start screen's way in: {shown:?}");
    assert!(!has(&shown, "+ New") && !has(&shown, "Start an agent"), "the mirror names no agent: {shown:?}");
    assert!(has(&shown, "AGENTS") && !has(&shown, "EXPLORER"), "no projects, no way to open one: {shown:?}");
    let text: String = shown.iter().map(|(text, _)| text.as_str()).collect();
    assert!(!text.contains("scratch folder"), "nothing to start, nowhere to say it starts: {text}");
    assert!(text.contains("No boards yet.") && !text.contains("+ New"), "{text}");

    client.send(Command::ToggleChief);
    settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(world.driver.remote.session_list().iter().any(|s| s.chief));
    assert!(
        world.sent().iter().any(|m| matches!(m, Message::HostCommand(c) if matches!(c.action, HostAction::StartChief)))
    );

    // A plan's agent is one the mirror can name; the empty tab offers to start it, in a scratch folder.
    let mut host = fake_host::host();
    host.board.sessions.clear();
    host.board.approvals.clear();
    let (ctx, mut world, mut client, mut view) = live_with(host);
    client.send(Command::ShowUngrouped);
    // With the board put away, the start screen shows.
    client.send(Command::CloseDiff);
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(on(&shown, "Start an agent")));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(has(&shown, "claude"), "{shown:?}");
    let text: String = shown.iter().map(|(text, _)| text.as_str()).collect();
    assert!(text.contains("scratch folder of its own"), "{text}");
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(on(&shown, "claude")));
    assert!(world.host.board.sessions.iter().any(|s| s.id.starts_with("new-")));
}

/// The boxes the last frame's shapes draw: the buttons and cards, with what lies behind them.
fn boxes(
    ctx: &egui::Context,
    world: &mut World,
    client: &mut Client,
    view: &mut View,
    (width, height): (f32, f32),
) -> Vec<Rect> {
    view.now_ms += 16.0;
    let input = egui::RawInput {
        screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(width, height))),
        time: Some(view.now_ms / 1000.0),
        ..egui::RawInput::default()
    };
    let mut output = ctx.run_ui(input, |ui| draw(ui, &mut world.driver, client, view));
    output.textures_delta.clear();
    world.pump();
    output
        .shapes
        .iter()
        .filter_map(|shape| match &shape.shape {
            egui::Shape::Rect(rect) => Some(rect.rect),
            _ => None,
        })
        .collect()
}

#[test]
fn a_phones_board_keeps_its_buttons_and_cards_on_the_narrowest_screen() {
    // 360 and 390 CSS pixels, in the points the phone's zoom draws them in.
    for css in [360.0, 390.0] {
        let size = (layout::px(css), layout::px(740.0));
        let (ctx, mut world, mut client, mut view) = live_with(fake_host::working());
        let shown = settled(&ctx, &mut world, &mut client, &mut view, size);
        assert!(view.compact);
        let inside = size.0 - layout::GUTTER;
        for (text, rect) in shown.iter().filter(|(text, _)| !text.trim().is_empty()) {
            assert!(rect.right() <= size.0 + 0.5, "{text} runs off {css} CSS pixels: {rect:?}");
        }
        for button in ["Dispatch ready (1)", "Archive", "Integrate"] {
            let at = on(&shown, button);
            assert!(at.x > layout::GUTTER && at.x < inside, "{button} at {at:?}");
        }
        assert!(
            !has(&shown, "Steer") && !shown.iter().any(|(text, _)| text == "New"),
            "a phone has neither: {shown:?}"
        );
        // Between the bars, every box keeps to the gutter: a row that overflows widens what follows it.
        let (top, bottom) = (layout::TOP_BAR, size.1 - layout::BOTTOM_BAR);
        let drawn = boxes(&ctx, &mut world, &mut client, &mut view, size);
        let controls: Vec<&Rect> =
            drawn.iter().filter(|r| r.left() >= layout::GUTTER - 1.0 && r.top() > top && r.top() < bottom).collect();
        assert!(controls.len() >= 6, "the board's buttons and cards: {controls:?}");
        for control in controls {
            assert!(control.right() <= inside + 1.0, "off the gutter at {css} CSS pixels: {control:?}");
        }
    }
}

#[test]
fn a_phones_board_acts_and_its_dialogs_ask() {
    use atomics_core::plan::{PlanStatus, TaskStatus};

    let (ctx, mut world, mut client, mut view) = live_with(fake_host::working());
    let shown = settled(&ctx, &mut world, &mut client, &mut view, PHONE);
    assert!(has(&shown, "Dispatch ready (1)"), "{shown:?}");
    click_on(&ctx, &mut world, &mut client, &mut view, PHONE, "Dispatch ready");
    assert_eq!(world.host.board.plans[0].tasks[2].status, TaskStatus::Running);

    let shown = click_on(&ctx, &mut world, &mut client, &mut view, PHONE, "Archive");
    assert!(has(&shown, "Archive anyway") && has(&shown, "Cancel"), "{shown:?}");
    let shown = click_on(&ctx, &mut world, &mut client, &mut view, PHONE, "Archive anyway");
    assert_eq!(world.host.board.plans[0].status, PlanStatus::Archived);

    // It was the only plan: History, which the empty board names, reaches it, read-only.
    assert!(has(&shown, "No plan is open") && has(&shown, "History"), "{shown:?}");
    let opened = click_on(&ctx, &mut world, &mut client, &mut view, PHONE, "History");
    let shown = click_on(&ctx, &mut world, &mut client, &mut view, PHONE, &opened[opened.len() - 1].0.clone());
    assert_eq!(view.desk.plan.as_deref(), Some("p1"));
    assert!(has(&shown, "Archived · in History") && !has(&shown, "Dispatch ready"), "{shown:?}");

    // A tile's close, on the phone's Terminal pane, asks over the terminal.
    let (ctx, mut world, mut client, mut view) = live_with(fake_host::working());
    view.tab = Tab::Terminal;
    let shown = click_on(&ctx, &mut world, &mut client, &mut view, PHONE, "×");
    assert!(has(&shown, "Close session"), "{shown:?}");
    assert!(!view.term.overlay.covered.is_empty(), "the dialog takes its part of the input");
    drawn(&ctx, &mut world, &mut client, &mut view, PHONE, click(exactly(&shown, "Close session")));
    settled(&ctx, &mut world, &mut client, &mut view, PHONE);
    assert!(!world.host.board.sessions.iter().any(|s| s.id == "s1"));
    assert!(view.picker.is_none());

    // Its AGENTS list offers selecting sessions for the steer bar.
    let (ctx, mut world, mut client, mut view) = live_with(fake_host::working());
    view.tab = Tab::Agents;
    let shown = settled(&ctx, &mut world, &mut client, &mut view, PHONE);
    drawn(&ctx, &mut world, &mut client, &mut view, PHONE, right_click(on(&shown, "Fix the parser")));
    let menu = settled(&ctx, &mut world, &mut client, &mut view, PHONE);
    assert!(has(&menu, "Close") && has(&menu, "Include in"), "{menu:?}");
}

#[test]
fn a_terminal_taking_the_keyboard_takes_it_from_a_text_box() {
    let (ctx, mut world, mut client, mut view) = live_with(fake_host::working());
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(on(&shown, "Steer · Enter sends")));
    sized(&ctx, &mut world, &mut client, &mut view, WIDE, Vec::new());
    assert!(ctx.memory(|m| m.focused().is_some()), "the bar has the keyboard");
    view.term.inputs.push(term_pane::TermInput::Focus(true));
    sized(&ctx, &mut world, &mut client, &mut view, WIDE, Vec::new());
    assert!(ctx.memory(|m| m.focused().is_none()), "and gave it up");
    // What the page forwards goes to the terminal; the bar sees none of it.
    view.term.inputs.push(term_pane::TermInput::Text("ls".into()));
    sized(&ctx, &mut world, &mut client, &mut view, WIDE, Vec::new());
    assert_eq!(world.host.terminals["s1"].typed, "ls");
    assert_eq!(client.steer_text, "");
}

/// What the views draw, as PNGs for a person to look at beside the desktop's QA screenshots: the wide window
/// and the phone at the browser test's sizes and narrower, over the fake host, through the desktop's CPU
/// rasterizer. Ignored by default; `ATOMICS_WEB_HEADLESS_SHOTS=<folder>` says where they go.
#[test]
#[ignore]
fn headless_shots() {
    let Some(dir) = std::env::var_os("ATOMICS_WEB_HEADLESS_SHOTS").map(PathBuf::from) else { return };
    std::fs::create_dir_all(&dir).unwrap();
    // The last ones over a host whose ticket system needs the user to sign in again.
    let shots: [(&str, (f32, f32), Tab, bool); 16] = [
        ("phone-402-board", (402.0, 874.0), Tab::Board, false),
        ("phone-402-agents", (402.0, 874.0), Tab::Agents, false),
        ("phone-874-sideways", (874.0, 402.0), Tab::Board, false),
        ("wide-2800-explorer", BOARD, Tab::Agents, false),
        ("phone-390-explorer", PHONE, Tab::Agents, false),
        ("phone-360-explorer", (360.0, 780.0), Tab::Agents, false),
        ("wide-1600", WIDE, Tab::Board, false),
        ("wide-1100", (1100.0, 800.0), Tab::Board, false),
        ("wide-700", (700.0, 800.0), Tab::Board, false),
        ("phone-390-board", PHONE, Tab::Board, false),
        ("phone-390-diffs", PHONE, Tab::Diffs, false),
        ("phone-390-chief", PHONE, Tab::Chief, false),
        ("phone-360-agents", (360.0, 780.0), Tab::Agents, false),
        ("wide-1600-reconnect", WIDE, Tab::Board, true),
        ("wide-1100-reconnect", (1100.0, 800.0), Tab::Board, true),
        ("phone-390-reconnect", PHONE, Tab::Board, true),
    ];
    for (name, (width, height), tab, reconnect) in shots {
        let (ctx, mut world, mut client, mut view) = if name.contains("explorer") {
            live_with(fake_host::explorer())
        } else if reconnect {
            live_with(fake_host::tickets(SignInState::Expired))
        } else {
            live()
        };
        view.tab = tab;
        let mut raster = crate::test_raster::Raster::default();
        let mut last = None;
        for _ in 0..6 {
            view.now_ms += 16.0;
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(width, height))),
                time: Some(view.now_ms / 1000.0),
                ..egui::RawInput::default()
            };
            let mut output = ctx.run_ui(input, |ui| draw(ui, &mut world.driver, &mut client, &mut view));
            raster.feed(&output);
            output.textures_delta.clear();
            world.pump();
            last = Some(output);
        }
        let output = last.unwrap();
        let ppp = output.pixels_per_point;
        let size = [(width * ppp).round() as usize, (height * ppp).round() as usize];
        let image = raster.paint(&ctx, output, size, client.palette.background);
        let path = dir.join(format!("{name}.png"));
        crate::test_raster::save_png(&path, &image).unwrap();
        println!("saved {}", path.display());
    }
}

/// A finger on a phone's page: where a tap takes the keyboard, and whether the page's word for it is right.
#[test]
fn a_fingers_tap_takes_the_keyboard_on_a_text_box_and_on_a_line_that_opens_one() {
    let (ctx, mut world, mut client, mut view) = live();
    view.viewport.coarse = true;
    view.tab = Tab::Agents;
    settled(&ctx, &mut world, &mut client, &mut view, PHONE);
    let steer = *view.text_boxes.first().expect("the steer bar");
    assert!(ctx.memory(|m| m.focused()).is_none());
    sized(&ctx, &mut world, &mut client, &mut view, PHONE, click(steer.center()));
    assert!(
        ctx.memory(|m| m.focused()).is_some_and(|id| egui::TextEdit::load_state(&ctx, id).is_some()),
        "the app focuses what the page took the keyboard for"
    );

    // Nothing to type in, and nothing marked.
    view.tab = Tab::Board;
    settled(&ctx, &mut world, &mut client, &mut view, PHONE);
    assert_eq!(view.text_boxes, []);

    // What lies over a text box takes its taps.
    view.tab = Tab::Agents;
    settled(&ctx, &mut world, &mut client, &mut view, PHONE);
    let steer = *view.text_boxes.first().expect("the steer bar");
    for _ in 0..3 {
        view.now_ms += 16.0;
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(PHONE.0, PHONE.1));
        let input = egui::RawInput { screen_rect: Some(screen), ..egui::RawInput::default() };
        let mut output = ctx.run_ui(input, |ui| {
            let over = egui::Area::new(egui::Id::NULL.with("over the steer bar")).order(egui::Order::Foreground);
            over.fixed_pos(steer.min).show(ui.ctx(), |ui| ui.allocate_space(steer.size()));
            draw(ui, &mut world.driver, &mut client, &mut view);
        });
        output.textures_delta.clear();
        world.pump();
    }
    assert_eq!(view.text_boxes, [], "with something over it");

    // A mouse needs none of it.
    let (ctx, mut world, mut client, mut view) = live();
    view.tab = Tab::Agents;
    settled(&ctx, &mut world, &mut client, &mut view, PHONE);
    assert_eq!(view.text_boxes, []);

    // A line of a diff opens a comment box under the finger, in the same tap; a viewer's opens nothing.
    let show_diff = |view: &mut View| {
        view.viewport.coarse = true;
        view.tab = Tab::Diffs;
        view.diff = Some(PathBuf::from(WORKTREE));
    };
    let (ctx, mut world, mut client, mut view) = live_with(fake_host::working());
    show_diff(&mut view);
    for _ in 0..4 {
        settled(&ctx, &mut world, &mut client, &mut view, PHONE);
    }
    assert!(view.text_boxes.len() > 2, "its lines: {:?}", view.text_boxes);
    // The box asks for the keyboard in the frame of the tap: a frame with none would take it from the page's input.
    let line = view.text_boxes[2];
    view.now_ms += 16.0;
    let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(PHONE.0, PHONE.1));
    let input = egui::RawInput { screen_rect: Some(screen), events: click(line.center()), ..egui::RawInput::default() };
    let mut output = ctx.run_ui(input, |ui| draw(ui, &mut world.driver, &mut client, &mut view));
    output.textures_delta.clear();
    assert!(output.platform_output.ime.is_some(), "the comment box, at once");
    let (ctx, mut world, mut client, mut view) = viewing(fake_host::working());
    show_diff(&mut view);
    for _ in 0..4 {
        settled(&ctx, &mut world, &mut client, &mut view, PHONE);
    }
    assert_eq!(view.text_boxes, []);
}

/// A finger on a tablet's screen, as the page says it: all of it visible, nothing in the way yet.
fn tablet(view: &mut View, (width, height): (f32, f32)) {
    let visible = Rect::from_min_size(egui::Pos2::ZERO, vec2(width, height));
    view.viewport =
        Viewport { visible: Some(visible), coarse: true, screen_short: width.min(height), ..Viewport::default() };
}

const IPAD: (f32, f32) = (820.0, 1180.0);
const IPAD_SIDEWAYS: (f32, f32) = (1180.0, 820.0);

#[test]
fn a_tablet_draws_the_real_frame_with_a_fingers_sizes_either_way_up() {
    for size in [IPAD, IPAD_SIDEWAYS] {
        let (ctx, mut world, mut client, mut view) = live_with(fake_host::working());
        tablet(&mut view, size);
        let shown = settled(&ctx, &mut world, &mut client, &mut view, size);
        assert!(!view.compact, "{size:?}");
        assert_eq!(client.touch.map(|t| (t.target, t.stack)), Some((layout::TABLET_TOUCH, false)), "{size:?}");
        assert_eq!(ctx.zoom_factor(), 1.0, "{size:?}");
        assert_eq!(ctx.global_style().spacing.interact_size.y, layout::TABLET_TOUCH, "{size:?}");
        assert!(Arc::ptr_eq(&client.palette, &view.looks.desktop), "the desktop's look of the theme");
        assert!(in_bar_of(&shown, "ATOMICS", 54.0), "the frame's top bar: {shown:?}");
        assert!(!shown.iter().any(|(text, _)| text == "Terminal"), "not the phone's panes: {shown:?}");
        assert!(view.term.touch.is_some(), "the terminal is a finger's too");
    }

    // A mouse at the same size draws as it always has, with no drawer to open.
    let (ctx, mut world, mut client, mut view) = live_with(fake_host::working());
    settled(&ctx, &mut world, &mut client, &mut view, IPAD);
    assert!(!view.compact && client.touch.is_none());
    assert_eq!(ctx.global_style().spacing.interact_size.y, atomics_ui::theme::CONTROL_HEIGHT);
}

/// Whether `label` shows in the top `height` of the window.
fn in_bar_of(shown: &[(String, Rect)], label: &str, height: f32) -> bool {
    shown.iter().any(|(text, rect)| text == label && rect.bottom() <= height)
}

#[test]
fn a_tablets_frame_and_its_windows_keep_to_what_the_user_sees() {
    let (ctx, mut world, mut client, mut view) = live_with(fake_host::working());
    tablet(&mut view, IPAD);
    view.viewport.inset_top = 24.0;
    view.viewport.inset_bottom = 20.0;
    let shown = settled(&ctx, &mut world, &mut client, &mut view, IPAD);
    assert!(!in_bar_of(&shown, "ATOMICS", 24.0), "under the status bar: {shown:?}");
    assert!(in_bar_of(&shown, "ATOMICS", 24.0 + 54.0), "{shown:?}");
    let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(IPAD.0, IPAD.1));
    let safe = safe_area(&view, screen, 1.0);
    assert_eq!((safe.0.top, safe.0.bottom), (24.0, 20.0));

    // The keyboard comes up with the key bar on it: the terminal and everything else stay above them.
    view.viewport.visible = Some(screen.with_max_y(800.0));
    view.viewport.keybar = 92.0;
    view.term.inputs.push(term_pane::TermInput::Focus(true));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, IPAD);
    assert!(view.term.typing(), "the terminal stays, or the keyboard would go with it: {:?}", view.term.overlay);
    let bottom = 800.0 - 92.0;
    assert!(view.term.overlay.rect.is_some_and(|r| r.bottom() <= bottom), "{:?}", view.term.overlay);
    let under: Vec<_> = shown.iter().filter(|(_, rect)| rect.top() > bottom).collect();
    assert!(under.is_empty(), "nothing under the key bar: {under:?}");
    assert_eq!(safe_area(&view, screen, 1.0).0.bottom, 1180.0 - bottom, "nor any window");

    // A mouse's screen has none of it.
    let (_, _, _, view) = live();
    assert_eq!(safe_area(&view, screen, 1.0), egui::SafeAreaInsets::default());
}

#[test]
fn a_tablets_chief_starts_closed_and_opens_over_the_area_to_type_in_at_once() {
    for size in [IPAD, IPAD_SIDEWAYS] {
        let (ctx, mut world, mut client, mut view) = live_with(fake_host::working());
        tablet(&mut view, size);
        let shown = settled(&ctx, &mut world, &mut client, &mut view, size);
        assert!(!view.desk.chief.open, "{size:?}: a first look is at the fleet and the board");
        assert!(!has(&shown, "◆ CHIEF AGENT"), "{size:?}: {shown:?}");
        let cells = view.term.overlay.rect.expect("the agent's terminal");

        let shown = click_on(&ctx, &mut world, &mut client, &mut view, size, "CHIEF");
        let shown = if has(&shown, "◆ CHIEF AGENT") {
            shown
        } else {
            settled(&ctx, &mut world, &mut client, &mut view, size)
        };
        assert!(view.desk.chief.open && has(&shown, "◆ CHIEF AGENT"), "{size:?}: {shown:?}");
        assert!(!has(&shown, "Float"), "{size:?}: a finger has no window to float: {shown:?}");
        // The input is over the chief's terminal, so one tap types there.
        let over = view.term.overlay.rect.expect("the chief's terminal");
        assert_ne!(over, cells, "{size:?}");
        assert_eq!(view.term.session(), Some("chief"), "{size:?}");
        assert!(view.term.overlay.covered.is_empty(), "{size:?}: {:?}", view.term.overlay);
        assert!(over.width() > size.0 * 0.9, "{size:?}: it takes the room: {over:?}");

        // Its button closes it, and the input goes back to the agent.
        click_on(&ctx, &mut world, &mut client, &mut view, size, "Minimize");
        settled(&ctx, &mut world, &mut client, &mut view, size);
        assert!(!view.desk.chief.open, "{size:?}");
        assert_eq!(view.term.session(), Some("s1"), "{size:?}");
    }

    // A boot that asked for the chief has it.
    let (ctx, mut world, mut client, mut view) = live_with(fake_host::working());
    tablet(&mut view, IPAD);
    view.open(Tab::Chief);
    settled(&ctx, &mut world, &mut client, &mut view, IPAD);
    assert!(view.desk.chief.open);
}

#[test]
fn p5_review_drawer_dot_excludes_finished_sessions() {
    use atomics_core::session::AgentStatus;
    for status in [AgentStatus::Done, AgentStatus::NeedsInput] {
        let mut host = fake_host::working();
        let worker = host.board.sessions.iter_mut().find(|s| !s.chief).unwrap();
        worker.status = status;
        worker.pending_approvals = 0;
        host.board.approvals.clear();
        let (ctx, mut world, mut client, mut view) = live_with(host);
        tablet(&mut view, IPAD);
        let mut dot = false;
        for _ in 0..4 {
            view.now_ms += 16.0;
            let output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(IPAD.0, IPAD.1))),
                    time: Some(view.now_ms / 1000.0),
                    ..Default::default()
                },
                |ui| draw(ui, &mut world.driver, &mut client, &mut view),
            );
            dot = output.shapes.iter().any(|shape| match &shape.shape {
                egui::Shape::Circle(circle) => {
                    Rect::from_center_size(DRAWER_BUTTON, vec2(layout::TABLET_TOUCH, layout::TABLET_TOUCH))
                        .contains(circle.center)
                        && circle.radius == 3.5
                }
                _ => false,
            });
            output.drop_without_applying_deltas();
            world.pump();
        }
        assert!(client.sidebar_hidden);
        assert_eq!(dot, status == AgentStatus::NeedsInput, "{status:?}");
    }
}

#[test]
fn where_the_sidebar_does_not_fit_a_finger_opens_it_as_a_drawer() {
    // The middle of the button that opens it: first in the top bar, a finger's size.
    let button = egui::pos2(10.0 + layout::TABLET_TOUCH / 2.0, 26.0);
    let (ctx, mut world, mut client, mut view) = live_with(fake_host::working());
    tablet(&mut view, IPAD);
    let shown = settled(&ctx, &mut world, &mut client, &mut view, IPAD);
    assert!(client.sidebar_hidden, "no room for it upright");
    assert!(!has(&shown, "AGENTS"), "{shown:?}");

    sized(&ctx, &mut world, &mut client, &mut view, IPAD, click(button));
    let shown = slid(&ctx, &mut world, &mut client, &mut view, IPAD);
    assert!(client.drawer && has(&shown, "AGENTS"), "{shown:?}");
    assert_eq!(view.term.overlay.covered, [view.term.overlay.rect.unwrap()], "it takes the terminal's pointer");

    // A tap beside it closes it, and reaches nothing under it.
    let before = world.sent().len();
    sized(&ctx, &mut world, &mut client, &mut view, IPAD, click(egui::pos2(700.0, 600.0)));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, IPAD);
    assert!(!client.drawer && !has(&shown, "AGENTS"), "{shown:?}");
    assert!(!world.sent()[before..].iter().any(|m| matches!(m, Message::LeaseAcquire { .. })));
    assert!(view.term.overlay.covered.is_empty(), "{:?}", view.term.overlay);

    // Picking an agent in it closes it too.
    sized(&ctx, &mut world, &mut client, &mut view, IPAD, click(button));
    let shown = slid(&ctx, &mut world, &mut client, &mut view, IPAD);
    // The last drawn of that name: the tile's lies under the drawer.
    let row = shown.iter().rfind(|(text, _)| text == "Fix the parser").expect("the agent's row");
    sized(&ctx, &mut world, &mut client, &mut view, IPAD, click(row.1.center()));
    settled(&ctx, &mut world, &mut client, &mut view, IPAD);
    assert!(!client.drawer, "it closed, though that agent was the active one already");
    assert_eq!(view.desk.active.as_deref(), Some("s1"));

    // A mouse at this size has no such button: a click there is on the brand.
    let (ctx, mut world, mut client, mut view) = live_with(fake_host::working());
    settled(&ctx, &mut world, &mut client, &mut view, IPAD);
    sized(&ctx, &mut world, &mut client, &mut view, IPAD, click(button));
    settled(&ctx, &mut world, &mut client, &mut view, IPAD);
    assert!(!client.drawer && client.touch.is_none());
}

/// The drawer's button: first in the top bar, a finger's size.
const DRAWER_BUTTON: egui::Pos2 = egui::pos2(10.0 + layout::TABLET_TOUCH / 2.0, 26.0);

/// A tap on the drawer's button at `size`, and frames until it is all the way in: whether it slid in from the side, its
/// left edge well left of where it ends in its first frames.
fn opens_sliding(
    ctx: &egui::Context,
    world: &mut World,
    client: &mut Client,
    view: &mut View,
    size: (f32, f32),
) -> bool {
    let left = || ctx.memory(|m| m.area_rect(egui::Id::NULL.with("drawer"))).map(|rect| rect.left());
    drawn(ctx, world, client, view, size, click(DRAWER_BUTTON));
    let mut first = left();
    for _ in 0..2 {
        drawn(ctx, world, client, view, size, Vec::new());
        first = first.into_iter().chain(left()).reduce(f32::min);
    }
    let shown = slid(ctx, world, client, view, size);
    assert!(client.drawer && has(&shown, "AGENTS"), "{shown:?}");
    first.zip(left()).is_some_and(|(first, last)| first < last - 100.0)
}

/// Frames for the drawer to slide all the way in or out; the text of the last.
fn slid(
    ctx: &egui::Context,
    world: &mut World,
    client: &mut Client,
    view: &mut View,
    size: (f32, f32),
) -> Vec<(String, Rect)> {
    for _ in 0..15 {
        drawn(ctx, world, client, view, size, Vec::new());
    }
    drawn(ctx, world, client, view, size, Vec::new())
}

fn key(key: egui::Key) -> Vec<egui::Event> {
    vec![egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE }]
}

#[test]
fn the_drawer_holds_the_keyboard_closes_on_escape_and_back_and_slides_in_however_it_closed() {
    let (ctx, mut world, mut client, mut view) = live_with(fake_host::working());
    tablet(&mut view, IPAD);
    settled(&ctx, &mut world, &mut client, &mut view, IPAD);
    // The terminal has the keyboard as the drawer opens: it lets go of it.
    view.term.inputs.push(term_pane::TermInput::Focus(true));
    settled(&ctx, &mut world, &mut client, &mut view, IPAD);
    assert!(view.term.typing());
    assert!(opens_sliding(&ctx, &mut world, &mut client, &mut view, IPAD), "the first time");
    assert!(!view.term.typing(), "the terminal let go of the keyboard: {:?}", view.term.overlay);

    // Tab and Shift+Tab walk what is in the drawer and nothing behind it.
    let drawer = egui::Id::NULL.with("drawer");
    let mut walked = Vec::new();
    for shift in [false, false, false, false, true, true] {
        let mut events = key(egui::Key::Tab);
        if let egui::Event::Key { modifiers, .. } = &mut events[0] {
            modifiers.shift = shift;
        }
        drawn(&ctx, &mut world, &mut client, &mut view, IPAD, events);
        drawn(&ctx, &mut world, &mut client, &mut view, IPAD, Vec::new());
        let focused = ctx.memory(|m| m.focused()).and_then(|id| ctx.read_response(id));
        walked.push(focused.map(|r| r.layer_id.id));
    }
    assert!(walked.iter().all(|layer| *layer == Some(drawer)), "the focus stays in the drawer: {walked:?}");

    // Escape closes it.
    drawn(&ctx, &mut world, &mut client, &mut view, IPAD, key(egui::Key::Escape));
    settled(&ctx, &mut world, &mut client, &mut view, IPAD);
    assert!(!client.drawer, "Escape closes it");
    assert!(opens_sliding(&ctx, &mut world, &mut client, &mut view, IPAD), "after Escape");

    // The browser's Back closes it.
    view.back = true;
    settled(&ctx, &mut world, &mut client, &mut view, IPAD);
    assert!(!client.drawer, "Back closes it");
    assert!(opens_sliding(&ctx, &mut world, &mut client, &mut view, IPAD), "after Back");

    // A tap on its button's place closes it, as anywhere beside it does.
    drawn(&ctx, &mut world, &mut client, &mut view, IPAD, click(DRAWER_BUTTON));
    settled(&ctx, &mut world, &mut client, &mut view, IPAD);
    assert!(!client.drawer, "its button closes it");
    assert!(opens_sliding(&ctx, &mut world, &mut client, &mut view, IPAD), "after its button");

    // Turned to where the sidebar fits (a 12.9-inch iPad's width sideways), the drawer goes; back to where it does not,
    // it opens from the side as before.
    let wider = (1366.0, 1024.0);
    tablet(&mut view, wider);
    settled(&ctx, &mut world, &mut client, &mut view, wider);
    assert!(!client.drawer && !client.sidebar_hidden, "the sidebar shows, and the drawer goes");
    tablet(&mut view, IPAD);
    settled(&ctx, &mut world, &mut client, &mut view, IPAD);
    assert!(opens_sliding(&ctx, &mut world, &mut client, &mut view, IPAD), "after a rotation");
}

#[test]
fn reduced_motion_takes_the_time_out_of_eguis_own_animations_in_every_look() {
    let (ctx, mut world, mut client, mut view) = live_with(fake_host::working());
    let default = egui::Style::default();
    let calm = |ctx: &egui::Context| {
        let style = ctx.global_style();
        (style.animation_time, style.scroll_animation)
    };
    tablet(&mut view, IPAD);
    settled(&ctx, &mut world, &mut client, &mut view, IPAD);
    assert_eq!(calm(&ctx), (atomics_ui::theme::MOTION, default.scroll_animation));
    view.viewport.reduce_motion = true;
    let none = (0.0, egui::style::ScrollAnimation::none());
    settled(&ctx, &mut world, &mut client, &mut view, IPAD);
    assert_eq!(calm(&ctx), none, "a tablet");
    // A phone's look, put on anew, keeps it.
    tablet(&mut view, PHONE);
    view.viewport.reduce_motion = true;
    settled(&ctx, &mut world, &mut client, &mut view, PHONE);
    assert!(view.compact);
    assert_eq!(calm(&ctx), none, "a phone");
    view.viewport.reduce_motion = false;
    settled(&ctx, &mut world, &mut client, &mut view, PHONE);
    assert_eq!(calm(&ctx), (atomics_ui::theme::MOTION, default.scroll_animation), "and back");
}

/// What a finger can tap on this frame that is smaller than `target` either way, named by the text in it.
fn too_small(ctx: &egui::Context, shown: &[(String, Rect)], target: f32) -> Vec<(String, Rect)> {
    let screen = ctx.viewport_rect();
    let tappable: Vec<Rect> = ctx.viewport(|viewport| {
        let widgets = viewport.prev_pass.widgets.layers().flat_map(|(_, widgets)| widgets.iter());
        // Clipped away, or scrolled out of the pane.
        // What only takes a click so the card under it does not act on it offers a finger nothing.
        let seen = widgets
            .filter(|w| w.enabled && w.sense.senses_click() && w.sense.is_focusable() && w.interact_rect.is_positive());
        seen.map(|w| w.rect).collect()
    });
    let big = |rect: &Rect| rect.width().min(rect.height()) >= target - 0.5;
    // A finger's target laid around it, no bigger than it has to be ([`touch::reach`]).
    let reached = |small: &Rect| {
        tappable.iter().any(|around| big(around) && around.contains_rect(*small) && around.height() <= target + 0.5)
    };
    // A diff's rows are lines of text to read, and a scroll bar or a divider is dragged along its length.
    let meant = |rect: &Rect| !(rect.width().min(rect.height()) < 26.0 && rect.width().max(rect.height()) > 300.0);
    let small = tappable.iter().filter(|rect| screen.intersects(**rect) && !big(rect) && !reached(rect) && meant(rect));
    small
        .map(|rect| {
            let named =
                shown.iter().find(|(_, text)| rect.intersects(*text)).map_or("(no text)", |(name, _)| name.as_str());
            (named.to_string(), *rect)
        })
        .collect()
}

/// Every pane of the phone, and the tablet's frame, for a finger: a control is 44 CSS pixels each way.
#[test]
fn every_control_a_finger_taps_is_a_fingers_size() {
    let mut small = Vec::new();
    for host in [fake_host::host, fake_host::working] {
        for tab in [Tab::Agents, Tab::Board, Tab::Approvals, Tab::Diffs, Tab::Terminal, Tab::Chief] {
            let (ctx, mut world, mut client, mut view) = live_with(host());
            view.viewport = Viewport { coarse: true, screen_short: PHONE.0, ..Viewport::default() };
            view.open(tab);
            let shown = settled(&ctx, &mut world, &mut client, &mut view, PHONE);
            small.extend(too_small(&ctx, &shown, layout::TOUCH).into_iter().map(|s| (format!("{tab:?}"), s)));
            if tab == Tab::Diffs {
                view.diff = Some(PathBuf::from(WORKTREE));
                for _ in 0..4 {
                    settled(&ctx, &mut world, &mut client, &mut view, PHONE);
                }
                let shown = settled(&ctx, &mut world, &mut client, &mut view, PHONE);
                small.extend(too_small(&ctx, &shown, layout::TOUCH).into_iter().map(|s| ("diff".to_string(), s)));
            }
        }
        for size in [IPAD, IPAD_SIDEWAYS] {
            let (ctx, mut world, mut client, mut view) = live_with(host());
            tablet(&mut view, size);
            let shown = settled(&ctx, &mut world, &mut client, &mut view, size);
            small.extend(too_small(&ctx, &shown, layout::TABLET_TOUCH).into_iter().map(|s| (format!("{size:?}"), s)));
        }
    }
    small.sort_by(|a, b| a.1.0.cmp(&b.1.0));
    small.dedup_by(|a, b| a.1.0 == b.1.0);
    let list: Vec<String> = small
        .iter()
        .map(|(where_, (name, rect))| format!("{where_}: {name} {:.0}x{:.0}", rect.width(), rect.height()))
        .collect();
    assert!(list.is_empty(), "too small for a finger:\n{}", list.join("\n"));
}

/// A comment box under the fold, and then under a keyboard: it comes into sight both times.
#[test]
fn a_fingers_comment_box_stays_in_sight_as_it_opens_and_as_the_keyboard_comes_up() {
    let (ctx, mut world, mut client, mut view) = live_with(fake_host::working());
    view.viewport = Viewport { coarse: true, screen_short: PHONE.0, ..Viewport::default() };
    view.tab = Tab::Diffs;
    view.diff = Some(PathBuf::from(WORKTREE));
    for _ in 0..4 {
        settled(&ctx, &mut world, &mut client, &mut view, PHONE);
    }
    let last = *view.text_boxes.last().expect("the diff's lines");
    sized(&ctx, &mut world, &mut client, &mut view, PHONE, click(last.center()));
    let hint = "Comment for the agent";
    let shown = settled(&ctx, &mut world, &mut client, &mut view, PHONE);
    assert!(has(&shown, hint), "the box opened in sight: {:?}", shown.len());
    // The soft keyboard comes up, and takes the lower half.
    let height = PHONE.1 * layout::ZOOM;
    let visible = Rect::from_min_size(egui::Pos2::ZERO, vec2(PHONE.0 * layout::ZOOM, height / 2.0));
    view.viewport.visible = Some(visible);
    let shown = settled(&ctx, &mut world, &mut client, &mut view, PHONE);
    let at = shown.iter().find(|(text, _)| text.starts_with(hint)).expect("the box, still drawn");
    assert!(at.1.bottom() <= height / 2.0 / layout::ZOOM, "above the keyboard: {:?}", at.1);
}

#[test]
fn a_phone_with_no_board_yet_offers_only_what_it_has_to_say() {
    let mut host = fake_host::host();
    host.hold = true;
    let pairing = host.open_pairing();
    let mut world = World::new(host);
    world.boot(Some(&pairing));
    let (ctx, mut client, mut view) = (egui::Context::default(), Client::default(), View::default());
    let shown = settled(&ctx, &mut world, &mut client, &mut view, PHONE);
    assert!(has(&shown, "Pairing this browser") && has(&shown, "Pairing"), "{shown:?}");
    for absent in ["Agents", "Board", "Diffs", "Terminal", "CHIEF", "⋯"] {
        assert!(!shown.iter().any(|(text, _)| text == absent), "{absent}: {shown:?}");
    }
}

/// An iPhone held sideways with the keyboard up: the terminal has what is left, with nothing around it.
#[test]
fn a_keyboard_over_a_phone_held_sideways_leaves_the_terminal_the_room() {
    const SIDEWAYS: (f32, f32) = (874.0 / layout::ZOOM, 402.0 / layout::ZOOM);
    let (ctx, mut world, mut client, mut view) = live_with(fake_host::working());
    let visible = Rect::from_min_size(egui::Pos2::ZERO, vec2(874.0, 200.0));
    view.viewport =
        Viewport { visible: Some(visible), coarse: true, screen_short: 402.0, keybar: 48.0, ..Viewport::default() };
    view.tab = Tab::Terminal;
    settled(&ctx, &mut world, &mut client, &mut view, SIDEWAYS);
    view.term.inputs.push(term_pane::TermInput::Focus(true));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, SIDEWAYS);
    assert!(view.compact && view.term.typing() && view.term.cramped);
    let cells = view.term.overlay.rect.expect("the terminal");
    assert!(cells.height() * layout::ZOOM >= 150.0, "{cells:?}");
    assert_eq!(cells.top(), 0.0, "{cells:?}");
    assert!(!shown.iter().any(|(text, _)| text == "CHIEF" || text == "You are typing"), "{shown:?}");
    // Typed text still goes there.
    view.term.inputs.push(term_pane::TermInput::Text("ls".into()));
    settled(&ctx, &mut world, &mut client, &mut view, SIDEWAYS);
    assert_eq!(world.host.terminals["s1"].typed, "ls");
    // The keyboard goes, and so does all of that.
    view.viewport.visible = Some(visible.with_max_y(402.0));
    view.term.inputs.push(term_pane::TermInput::Focus(false));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, SIDEWAYS);
    assert!(!view.term.cramped && has(&shown, "CHIEF"), "{shown:?}");
}

#[test]
fn the_page_learns_the_text_boxes_in_css_pixels() {
    let boxes = [Rect::from_min_size(egui::pos2(8.0, 16.0), vec2(80.0, 40.0))];
    assert_eq!(text_boxes_json(&boxes, 1.25), "[[10.0,20.0,100.0,50.0]]");
}

/// 11 CSS pixels of wobble is 8.8 points at the phone's zoom: too far for a mouse's click, not for a finger's tap.
#[test]
fn a_finger_that_wobbles_still_presses_a_button_and_a_mouse_clicks_as_it_did() {
    for (coarse, pressed) in [(true, true), (false, false)] {
        let (ctx, mut world, mut client, mut view) = live();
        view.viewport.coarse = coarse;
        let shown = settled(&ctx, &mut world, &mut client, &mut view, PHONE);
        assert_eq!(view.tab, Tab::Board);
        let at = on(&shown, "Agents");
        let button = |pressed, pos| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        let moved = at + vec2(8.8, 0.0);
        let events = [
            vec![egui::Event::PointerMoved(at), button(true, at)],
            vec![egui::Event::PointerMoved(moved)],
            vec![button(false, moved)],
        ];
        for events in events {
            sized(&ctx, &mut world, &mut client, &mut view, PHONE, events);
        }
        settled(&ctx, &mut world, &mut client, &mut view, PHONE);
        assert_eq!(view.tab == Tab::Agents, pressed, "coarse: {coarse}");
    }
}

/// A first run's host: the setup screen opens by itself, in every layout, and skipping it tells the host; a client that
/// may not change the host never sees it; the question a refused start asks goes the same way.
#[test]
fn a_first_run_opens_the_setup_screen_once_and_skipping_it_tells_the_host() {
    use atomics_core::ops::SettingsTool;
    let first_run = || {
        let mut host = fake_host::management();
        host.board.host.management.as_mut().unwrap().setup.first_run = true;
        host
    };
    for size in [WIDE, PHONE] {
        let (ctx, mut world, mut client, mut view) = live_with(first_run());
        let shown = settled(&ctx, &mut world, &mut client, &mut view, size);
        // Start and the way out stay in view at any size; the rest scrolls.
        for label in ["Your agents", "Where agents run", "Start Claude Code", "Skip for now"] {
            assert!(has(&shown, label), "{label} on {size:?}: {shown:?}");
        }
        if size == WIDE {
            assert!(has(&shown, "A first project") && has(&shown, "Connections"), "{shown:?}");
        }
        assert!(!has(&shown, "Start Codex"), "not found on the host: {shown:?}");
        assert_eq!(tools_sent(&world), [SettingsTool::CheckPrograms], "it looks as it opens, once");
        let shown = click_on(&ctx, &mut world, &mut client, &mut view, size, "Skip for now");
        assert!(!has(&shown, "Your agents"), "{size:?}: {shown:?}");
        assert_eq!(tools_sent(&world).last(), Some(&SettingsTool::FinishSetup), "{size:?}");
        // The host's answer has not come back yet, and it does not open again meanwhile.
        let shown = settled(&ctx, &mut world, &mut client, &mut view, size);
        assert!(!has(&shown, "Your agents"), "{size:?}: {shown:?}");
    }
    // With nothing running it has the window to itself, and a short window still shows the way on.
    for size in [WIDE, (1100.0, 560.0)] {
        let mut host = first_run();
        host.board.sessions.clear();
        let (ctx, mut world, mut client, mut view) = live_with(host);
        let shown = settled(&ctx, &mut world, &mut client, &mut view, size);
        assert!(has(&shown, "Your agents") && has(&shown, "Start Claude Code"), "{size:?}: {shown:?}");
        assert!(!has(&shown, "Set up ATOMICS") && !has(&shown, "Settings"), "no window, no top bar: {shown:?}");
        click_on(&ctx, &mut world, &mut client, &mut view, size, "Skip for now");
        let shown = settled(&ctx, &mut world, &mut client, &mut view, size);
        // Settings may have folded into a menu at this width; the chief's pill is there either way.
        assert!(has(&shown, "CHIEF") && !has(&shown, "Your agents"), "the usual window: {shown:?}");
    }

    let (ctx, mut world, mut client, mut view) = viewing(first_run());
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(!has(&shown, "Your agents"), "a viewer has nothing to set up: {shown:?}");
    assert!(tools_sent(&world).is_empty());

    for size in [WIDE, PHONE] {
        let mut host = fake_host::management();
        host.board.host.management.as_mut().unwrap().setup.start_choice = Some(atomics_core::projection::StartChoice {
            agent: "claude".into(),
            why: "Docker Sandboxes (sbx) is not installed.".into(),
            sandbox_required: false,
        });
        let (ctx, mut world, mut client, mut view) = live_with(host);
        let shown = settled(&ctx, &mut world, &mut client, &mut view, size);
        assert!(has(&shown, "Set up sandboxes"), "{size:?}: {shown:?}");
        click_on(&ctx, &mut world, &mut client, &mut view, size, "Run on this machine");
        assert_eq!(tools_sent(&world).last(), Some(&SettingsTool::AnswerStart { run_here: true }), "{size:?}");
    }
}

/// Settings on any client: what sandboxes need, with a click, a pasted value, a question or an exact command for each,
/// and what the step under way or the last failure says.
#[test]
fn settings_lists_what_sandboxes_need_and_each_step_goes_to_the_host() {
    use atomics_core::ops::SettingsTool;
    use atomics_core::projection::{SetupAction, SetupClick, SetupFailure, SetupJob, SetupStep};
    let steps = || {
        vec![
            SetupStep {
                name: "Docker account".into(),
                clicks: vec![SetupClick::new(SetupAction::DockerLogin, "Sign in")],
                ..SetupStep::default()
            },
            SetupStep {
                name: "Claude in sandboxes".into(),
                clicks: vec![SetupClick {
                    paste: Some("Anthropic API key or token".into()),
                    ..SetupClick::new(SetupAction::ClaudeCredential, "Save")
                }],
                ..SetupStep::default()
            },
            SetupStep {
                name: "A github secret in sbx".into(),
                clicks: vec![SetupClick {
                    confirm: Some("Remove sbx's github secret?".into()),
                    ..SetupClick::new(SetupAction::RemoveGithubSecret, "Remove")
                }],
                ..SetupStep::default()
            },
            SetupStep {
                name: "The kvm group".into(),
                command: Some("sudo usermod -aG kvm \"$USER\"".into()),
                ..SetupStep::default()
            },
        ]
    };
    let host = |setup: &dyn Fn(&mut atomics_core::projection::SetupInfo)| {
        let mut host = fake_host::management();
        let info = &mut host.board.host.management.as_mut().unwrap().setup;
        info.sandbox_steps = steps();
        setup(info);
        host
    };
    let (ctx, mut world, mut client, mut view) = live_with(host(&|_| {}));
    client.management.settings = true;
    section(&ctx, &mut world, &mut client, &mut view, WIDE, "Theme");
    let shown = section(&ctx, &mut world, &mut client, &mut view, WIDE, "Agents");
    for label in ["What they need", "Docker Sandboxes", "Docker account", "Copy: sudo usermod", "Every check"] {
        assert!(has(&shown, label), "{label}: {shown:?}");
    }
    assert!(!has(&shown, "KVM is not available"), "the detail stays behind its row: {shown:?}");

    let shown = click_on(&ctx, &mut world, &mut client, &mut view, WIDE, "Sign in");
    assert_eq!(
        tools_sent(&world).last(),
        Some(&SettingsTool::RunSetup { action: SetupAction::DockerLogin, value: None }),
        "{shown:?}"
    );
    // What cannot be undone asks first, and Keep leaves it alone.
    let shown = click_on(&ctx, &mut world, &mut client, &mut view, WIDE, "Remove");
    assert!(has(&shown, "Remove sbx's github secret?"), "{shown:?}");
    let before = tools_sent(&world).len();
    let shown = click_on(&ctx, &mut world, &mut client, &mut view, WIDE, "Keep");
    assert!(!has(&shown, "Remove sbx's github secret?"), "{shown:?}");
    assert_eq!(tools_sent(&world).len(), before);
    click_on(&ctx, &mut world, &mut client, &mut view, WIDE, "Remove");
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    let yes = shown.iter().rfind(|(text, _)| text == "Remove").unwrap().1.center();
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(yes));
    settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert_eq!(
        tools_sent(&world).last(),
        Some(&SettingsTool::RunSetup { action: SetupAction::RemoveGithubSecret, value: None })
    );

    // While a step runs it says so, and offers a way out; nothing else can start.
    let (ctx, mut world, mut client, mut view) = live_with(host(&|info| {
        info.job = Some(SetupJob { action: SetupAction::DockerLogin, progress: "Finish in your browser…".into() });
    }));
    client.management.settings = true;
    section(&ctx, &mut world, &mut client, &mut view, WIDE, "Theme");
    let shown = section(&ctx, &mut world, &mut client, &mut view, WIDE, "Agents");
    assert!(has(&shown, "Finish in your browser") && has(&shown, "Cancel"), "{shown:?}");
    click_on(&ctx, &mut world, &mut client, &mut view, WIDE, "Cancel");
    assert_eq!(tools_sent(&world).last(), Some(&SettingsTool::CancelSetup));

    // A failure says why, beside its step.
    let (ctx, mut world, mut client, mut view) = live_with(host(&|info| {
        info.failure = Some(SetupFailure { action: SetupAction::DockerLogin, why: "the sign-in timed out".into() });
    }));
    client.management.settings = true;
    section(&ctx, &mut world, &mut client, &mut view, WIDE, "Theme");
    let shown = section(&ctx, &mut world, &mut client, &mut view, WIDE, "Agents");
    assert!(has(&shown, "the sign-in timed out"), "{shown:?}");

    // A client that may not change the host reads it all and starts nothing.
    let (ctx, mut world, mut client, mut view) = viewing(host(&|_| {}));
    client.management.settings = true;
    section(&ctx, &mut world, &mut client, &mut view, WIDE, "Theme");
    section(&ctx, &mut world, &mut client, &mut view, WIDE, "Agents");
    click_on(&ctx, &mut world, &mut client, &mut view, WIDE, "Sign in");
    assert!(!tools_sent(&world).iter().any(|tool| matches!(tool, SettingsTool::RunSetup { .. })));
}

/// The setup screen as a first run sees it. Ignored by default; `ATOMICS_WEB_HEADLESS_SHOTS=<folder>` says where it goes.
#[test]
#[ignore]
fn headless_setup_shots() {
    let Some(dir) = std::env::var_os("ATOMICS_WEB_HEADLESS_SHOTS").map(PathBuf::from) else { return };
    std::fs::create_dir_all(&dir).unwrap();
    let shots = [
        ("page-1600", WIDE, true),
        ("page-1100", (1100.0, 800.0), true),
        ("page-short", (1100.0, 560.0), true),
        ("window-1600", WIDE, false),
        ("phone-390", PHONE, false),
    ];
    for (name, (width, height), empty) in shots {
        let mut host = fake_host::management();
        host.board.host.management.as_mut().unwrap().setup.first_run = true;
        if empty {
            host.board.sessions.clear();
        }
        let (ctx, mut world, mut client, mut view) = live_with(host);
        let mut raster = crate::test_raster::Raster::default();
        let mut last = None;
        // Long enough for a window's fade-in to finish.
        for _ in 0..40 {
            view.now_ms += 16.0;
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(width, height))),
                time: Some(view.now_ms / 1000.0),
                ..egui::RawInput::default()
            };
            let mut output = ctx.run_ui(input, |ui| draw(ui, &mut world.driver, &mut client, &mut view));
            raster.feed(&output);
            output.textures_delta.clear();
            world.pump();
            last = Some(output);
        }
        let output = last.unwrap();
        let ppp = output.pixels_per_point;
        let size = [(width * ppp).round() as usize, (height * ppp).round() as usize];
        let image = raster.paint(&ctx, output, size, client.palette.background);
        crate::test_raster::save_png(&dir.join(format!("setup-{name}.png")), &image).unwrap();
    }
}

/// Settings and the ticket reader, each section open, at the wide window's size and on a phone's, through the same
/// rasterizer. Ignored by default; `ATOMICS_WEB_HEADLESS_SHOTS=<folder>` says where they go.
#[test]
#[ignore]
fn headless_settings_shots() {
    let Some(dir) = std::env::var_os("ATOMICS_WEB_HEADLESS_SHOTS").map(PathBuf::from) else { return };
    std::fs::create_dir_all(&dir).unwrap();

    /// A client over a fake host with a rasterizer that has seen every frame, and so the fonts.
    struct Shots {
        ctx: egui::Context,
        world: World,
        client: Client,
        view: View,
        raster: crate::test_raster::Raster,
        size: (f32, f32),
    }
    impl Shots {
        fn new((ctx, world, client, view): (egui::Context, World, Client, View), size: (f32, f32)) -> Self {
            Self { ctx, world, client, view, raster: Default::default(), size }
        }
        fn frame(&mut self, events: Vec<egui::Event>) -> egui::FullOutput {
            self.view.now_ms += 16.0;
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(self.size.0, self.size.1))),
                time: Some(self.view.now_ms / 1000.0),
                events,
                ..egui::RawInput::default()
            };
            let Self { ctx, world, client, view, raster, .. } = self;
            let mut output = ctx.run_ui(input, |ui| draw(ui, &mut world.driver, client, view));
            raster.feed(&output);
            output.textures_delta.clear();
            world.pump();
            output
        }
        fn settle(&mut self) -> egui::FullOutput {
            for _ in 0..12 {
                self.frame(Vec::new());
            }
            self.frame(Vec::new())
        }
        /// Selects a section, returning to the list on a phone first.
        fn toggle(&mut self, label: &str) {
            let texts = |output: egui::FullOutput| -> Vec<(String, Rect)> {
                output
                    .shapes
                    .iter()
                    .filter_map(|shape| match &shape.shape {
                        egui::Shape::Text(text) => Some((text.galley.text().to_string(), text.visual_bounding_rect())),
                        _ => None,
                    })
                    .collect()
            };
            let mut shown = texts(self.settle());
            if has(&shown, "‹ Back to sections") {
                self.frame(click(on(&shown, "‹ Back to sections")));
                shown = texts(self.settle());
            }
            self.frame(click(row(&shown, label).center()));
        }
        fn save(&mut self, file: PathBuf) {
            let output = self.settle();
            let ppp = output.pixels_per_point;
            let size = [(self.size.0 * ppp).round() as usize, (self.size.1 * ppp).round() as usize];
            let image = self.raster.paint(&self.ctx, output, size, self.client.palette.background);
            crate::test_raster::save_png(&file, &image).unwrap();
            println!("saved {}", file.display());
        }
    }

    for (name, size) in [("wide-1600", WIDE), ("phone-390", PHONE), ("phone-320", (320.0, 640.0))] {
        let out = |part: &str| dir.join(format!("settings-{name}-{part}.png"));
        let mut shots = Shots::new(live_with(fake_host::management()), size);
        shots.client.management.settings = true;
        shots.save(out("opened"));
        shots.toggle("Theme");
        for (part, label) in [
            ("chief", "Chief"),
            ("shortcuts", "Shortcuts"),
            ("agents", "Agents"),
            ("connections", "Connections"),
            ("remote", "Remote devices"),
            ("credentials", "Credentials"),
            ("advanced", "Advanced"),
        ] {
            shots.toggle(label);
            shots.save(out(part));
            shots.toggle(label);
        }

        let mut shots = Shots::new(viewing(fake_host::management()), size);
        shots.client.management.settings = true;
        shots.save(out("view-only"));

        let mut shots = Shots::new(live_with(fake_host::ticket_reader()), size);
        shots.settle();
        shots.client.send(Command::OpenTicket(fake_host::ticket_card("ENG-123").link));
        shots.save(dir.join(format!("reader-{name}.png")));
    }
}

/// The address a browser ends on after signing in, with a code nothing but the frame to the host may hold.
const ENDED_ON: &str = "http://127.0.0.1:53682/callback?code=c0de&state=s1";

#[test]
fn a_board_offers_the_ticket_sign_in_and_reconnect_in_both_layouts() {
    for (state, button, headline) in [
        (SignInState::SignedOut, "Sign in to tracker", "tracker is not signed in"),
        (SignInState::Expired, "Reconnect", "tracker needs you to sign in again"),
    ] {
        for size in [WIDE, PHONE] {
            let (ctx, mut world, mut client, mut view) = live_with(fake_host::tickets(state));
            let shown = settled(&ctx, &mut world, &mut client, &mut view, size);
            assert!(has(&shown, headline) && has(&shown, "Gives you a link to open"), "{size:?}: {shown:?}");
            drawn(&ctx, &mut world, &mut client, &mut view, size, click(exactly(&shown, button)));
            let shown = settled(&ctx, &mut world, &mut client, &mut view, size);
            assert_eq!(world.host.host_commands, [HostAction::SignIn], "{size:?}");
            // The host's sign-in waits on its link, which opens in a tab here; where the tab ends is pasted back.
            for wanted in
                ["Waiting for the sign-in", "https://auth.example.com/", "Open link", "Copy link", "Use it", "Cancel"]
            {
                assert!(has(&shown, wanted), "{size:?}: {wanted} is missing: {shown:?}");
            }
        }
    }
}

#[test]
fn a_sign_in_under_way_takes_the_address_the_browser_ended_on_or_is_cancelled() {
    for size in [WIDE, PHONE] {
        let (ctx, mut world, mut client, mut view) = live_with(fake_host::tickets(SignInState::SigningIn));
        let shown = settled(&ctx, &mut world, &mut client, &mut view, size);
        assert!(has(&shown, "Open this link on any machine") && has(&shown, "Then paste the address"), "{shown:?}");
        // A click into the box, the address, and Use it.
        drawn(&ctx, &mut world, &mut client, &mut view, size, click(on(&shown, "http://127.0.0.1:…")));
        sized(&ctx, &mut world, &mut client, &mut view, size, Vec::new());
        sized(&ctx, &mut world, &mut client, &mut view, size, vec![egui::Event::Text(ENDED_ON.into())]);
        assert_eq!(client.sign_in_paste, ENDED_ON, "{size:?}");
        assert!(world.host.terminals["s1"].typed.is_empty(), "the terminal got none of it");
        let shown = click_on(&ctx, &mut world, &mut client, &mut view, size, "Use it");
        assert_eq!(world.host.host_commands, [HostAction::SignInPaste { text: ENDED_ON.into() }], "{size:?}");
        assert!(client.sign_in_paste.is_empty(), "the box keeps none of it");
        assert!(!has(&shown, "Waiting for the sign-in") && !has(&shown, "Sign in to"), "signed in: {shown:?}");
        assert_eq!(world.driver.remote.notice(), None);
    }

    // Cancel ends it, and the host says it is signed out again.
    let (ctx, mut world, mut client, mut view) = live_with(fake_host::tickets(SignInState::SigningIn));
    let shown = click_on(&ctx, &mut world, &mut client, &mut view, WIDE, "Cancel");
    assert_eq!(world.host.host_commands, [HostAction::SignInCancel]);
    assert!(has(&shown, "tracker is not signed in") && has(&shown, "Sign in to tracker"), "{shown:?}");

    // A paste the host refuses says why on the note, and never what was pasted.
    let (ctx, mut world, mut client, mut view) = live_with(fake_host::tickets(SignInState::SigningIn));
    world.host.refuse_next = Some(WireError::new(ErrorCode::Rejected, "that address is from another sign-in"));
    client.sign_in_paste = ENDED_ON.into();
    let shown = click_on(&ctx, &mut world, &mut client, &mut view, PHONE, "Use it");
    assert_eq!(world.host.host_commands.len(), 1);
    assert!(has(&shown, "The host refused: that address is from another sign-in"), "{shown:?}");
    assert!(has(&shown, "Waiting for the sign-in"), "it still waits: {shown:?}");
    assert!(!shown.iter().any(|(text, _)| text.contains("c0de")), "{shown:?}");
}

#[test]
fn a_viewer_sees_where_the_sign_in_stands_and_nothing_to_press() {
    let cannot = "This screen cannot start the sign-in now (offline, or view-only); sign in to tracker from ATOMICS";
    for (state, headline, button) in [
        (SignInState::SignedOut, "tracker is not signed in", "Sign in to tracker"),
        (SignInState::Expired, "tracker needs you to sign in again", "Reconnect"),
    ] {
        for size in [WIDE, PHONE] {
            let (ctx, mut world, mut client, mut view) = viewing(fake_host::tickets(state));
            let shown = settled(&ctx, &mut world, &mut client, &mut view, size);
            assert!(has(&shown, headline) && has(&shown, cannot), "{size:?}: {shown:?}");
            // Neither the banner's button nor the top bar's.
            assert!(!shown.iter().any(|(text, _)| text == button), "{size:?}: no {button}: {shown:?}");
            assert!(!has(&shown, "Workspace") && !has(&shown, "No workspace"), "nor a workspace to open: {shown:?}");
        }
    }
    // The phone's menu has no workspace for it either.
    let (ctx, mut world, mut client, mut view) = viewing(fake_host::tickets(SignInState::SignedIn));
    let menu = open_more(&ctx, &mut world, &mut client, &mut view);
    assert!(!has(&menu, "Workspace") && !has(&menu, "No workspace"), "{menu:?}");

    let (ctx, mut world, mut client, mut view) = viewing(fake_host::tickets(SignInState::SigningIn));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(has(&shown, "Waiting for the sign-in") && has(&shown, "https://auth.example.com/"), "{shown:?}");
    for action in ["Cancel", "Use it", "Then paste", "Signing in"] {
        assert!(!has(&shown, action), "{action} is not a viewer's: {shown:?}");
    }
}

/// The middle of the text that is `label` under the top bar: the page's button, not the bar's.
fn in_page(shown: &[(String, Rect)], label: &str) -> egui::Pos2 {
    let found = shown.iter().find(|(text, rect)| text == label && rect.top() > NOTE_TOP);
    found.unwrap_or_else(|| panic!("{label} is not drawn under the top bar: {shown:?}")).1.center()
}

/// Whether the top bar has a text that is `label`.
fn in_bar(shown: &[(String, Rect)], label: &str) -> bool {
    shown.iter().any(|(text, rect)| text == label && rect.bottom() < NOTE_TOP)
}

#[test]
fn the_top_bars_reconnect_signs_in_and_opens_the_board_where_the_steps_show() {
    let (ctx, mut world, mut client, mut view) = live_with(fake_host::tickets(SignInState::Expired));
    // With the right panel closed, only the top bar says so.
    client.send(Command::CloseDiff);
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(!view.desk.diff_open && !has(&shown, "PLAN") && in_bar(&shown, "Reconnect"), "{shown:?}");
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(exactly(&shown, "Reconnect")));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert_eq!(world.host.host_commands, [HostAction::SignIn]);
    assert!(view.desk.diff_open && view.desk.panel == PanelMode::Plan, "the board opens");
    assert!(has(&shown, "Waiting for the sign-in") && has(&shown, "Then paste the address"), "{shown:?}");
    // While it waits, the item only shows the way back to the steps.
    assert!(in_bar(&shown, "Signing in…") && !in_bar(&shown, "Reconnect"), "{shown:?}");
    client.send(Command::CloseDiff);
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(exactly(&shown, "Signing in…")));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert_eq!(world.host.host_commands, [HostAction::SignIn], "nothing more is sent");
    assert!(view.desk.diff_open && has(&shown, "Waiting for the sign-in"), "{shown:?}");
}

#[test]
fn with_no_open_plan_the_sign_in_shows_by_the_agents_and_on_the_phones_board() {
    let no_plan = || {
        let mut host = fake_host::tickets(SignInState::SignedOut);
        host.board.plans.clear();
        host
    };
    // A wide window: above AGENTS in the sidebar, which has room beside the docked chief, and in the top bar.
    let (ctx, mut world, mut client, mut view) = live_with(no_plan());
    let shown = settled(&ctx, &mut world, &mut client, &mut view, BOARD);
    let (banner, agents) = (on(&shown, "tracker is not signed in"), on(&shown, "AGENTS"));
    assert!(banner.y < agents.y && (banner.x - agents.x).abs() < 200.0, "above the agents: {shown:?}");
    assert!(in_bar(&shown, "Sign in to tracker") && !has(&shown, "PLAN"), "{shown:?}");
    drawn(&ctx, &mut world, &mut client, &mut view, BOARD, click(in_page(&shown, "Sign in to tracker")));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, BOARD);
    assert_eq!(world.host.host_commands, [HostAction::SignIn]);
    let steps = on(&shown, "Waiting for the sign-in");
    assert!(steps.y < on(&shown, "AGENTS").y && has(&shown, "Then paste the address"), "{shown:?}");

    // A phone: in its Agents pane and on its Board pane.
    for (tab, under) in [(Tab::Agents, "AGENTS"), (Tab::Board, "No plans on this computer yet.")] {
        let (ctx, mut world, mut client, mut view) = live_with(no_plan());
        view.tab = tab;
        let shown = settled(&ctx, &mut world, &mut client, &mut view, PHONE);
        assert!(on(&shown, "tracker is not signed in").y < on(&shown, under).y, "{tab:?}: {shown:?}");
        drawn(&ctx, &mut world, &mut client, &mut view, PHONE, click(exactly(&shown, "Sign in to tracker")));
        let shown = settled(&ctx, &mut world, &mut client, &mut view, PHONE);
        assert_eq!(world.host.host_commands, [HostAction::SignIn], "{tab:?}");
        assert!(has(&shown, "Waiting for the sign-in") && has(&shown, "Use it"), "{tab:?}: {shown:?}");
    }
}

/// A wide window with the chief docked and no open plan, so no sidebar and no board, signed out of `tracker`.
fn no_board_nor_sidebar() -> (egui::Context, World, Client, View) {
    let mut host = fake_host::tickets(SignInState::SignedOut);
    host.board.plans.clear();
    live_with(host)
}

/// A desktop-sized bar too narrow for its items, which fold into Actions.
const NARROW: (f32, f32) = (720.0, 900.0);

/// A click on the top bar's sign-in item, wide or folded into Actions: the frames after it.
fn sign_in_from_the_bar(
    ctx: &egui::Context,
    world: &mut World,
    client: &mut Client,
    view: &mut View,
    size: (f32, f32),
) -> Vec<(String, Rect)> {
    let shown = settled(ctx, world, client, view, size);
    let docked = view.desk.chief.open && view.desk.chief.dock == atomics_core::config::ChiefDock::Docked;
    assert!(docked && !has(&shown, "AGENTS") && !has(&shown, "PLAN"), "no sidebar, no board: {shown:?}");
    assert!(!has(&shown, "tracker is not signed in"), "{shown:?}");
    if size == NARROW {
        assert!(in_bar(&shown, "Actions") && !in_bar(&shown, "Sign in to tracker"), "{shown:?}");
        click_on(ctx, world, client, view, size, "Actions");
        click_on(ctx, world, client, view, size, "Sign in to tracker")
    } else {
        drawn(ctx, world, client, view, size, click(exactly(&shown, "Sign in to tracker")));
        settled(ctx, world, client, view, size)
    }
}

#[test]
fn the_top_bars_sign_in_shows_its_steps_with_no_board_or_sidebar_on_screen() {
    for size in [WIDE, NARROW] {
        let (ctx, mut world, mut client, mut view) = no_board_nor_sidebar();
        let shown = sign_in_from_the_bar(&ctx, &mut world, &mut client, &mut view, size);
        assert_eq!(world.host.host_commands, [HostAction::SignIn], "{size:?}");
        // The host says it waits on its link: the item's popup, or its submenu in Actions, holds the steps.
        assert!(has(&shown, "Signing in…"), "{size:?}: {shown:?}");
        for wanted in [
            "Waiting for the sign-in",
            "https://auth.example.com/",
            "Open link",
            "Copy link",
            "Then paste the address",
            "http://127.0.0.1:…",
            "Use it",
            "Cancel",
        ] {
            assert!(has(&shown, wanted), "{size:?}: {wanted} is missing: {shown:?}");
        }
    }
}

#[test]
fn the_top_bars_sign_in_takes_the_address_in_its_popup() {
    for size in [WIDE, NARROW] {
        let (ctx, mut world, mut client, mut view) = no_board_nor_sidebar();
        let shown = sign_in_from_the_bar(&ctx, &mut world, &mut client, &mut view, size);
        drawn(&ctx, &mut world, &mut client, &mut view, size, click(on(&shown, "http://127.0.0.1:…")));
        let shown = drawn(&ctx, &mut world, &mut client, &mut view, size, Vec::new());
        assert!(has(&shown, "Use it"), "{size:?}: a click into the box keeps the popup open: {shown:?}");
        sized(&ctx, &mut world, &mut client, &mut view, size, vec![egui::Event::Text(ENDED_ON.into())]);
        assert_eq!(client.sign_in_paste, ENDED_ON, "{size:?}");
        let shown = click_on(&ctx, &mut world, &mut client, &mut view, size, "Use it");
        let sent = [HostAction::SignIn, HostAction::SignInPaste { text: ENDED_ON.into() }];
        assert_eq!(world.host.host_commands, sent, "{size:?}");
        assert!(!has(&shown, "Signing in") && !has(&shown, "Waiting for the sign-in"), "signed in: {shown:?}");
        assert!(world.host.terminals["s1"].typed.is_empty() && client.sign_in_paste.is_empty());
    }
}

#[test]
fn the_workspace_item_names_the_hosts_workspace_and_opens_another() {
    let (ctx, mut world, mut client, mut view) = live_with(fake_host::tickets(SignInState::SignedIn));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(in_bar(&shown, "Workspace: team") && !has(&shown, "Project"), "{shown:?}");
    assert!(!has(&shown, "Sign in to") && !has(&shown, "Signing in") && !has(&shown, "tracker"), "{shown:?}");
    let opened = click_on(&ctx, &mut world, &mut client, &mut view, WIDE, "Workspace: team");
    for wanted in ["team is open", "Open workspace", "daily"] {
        assert!(has(&opened, wanted), "{wanted} is missing: {opened:?}");
    }
    for absent in ["Open project", "Recent projects", "Save workspace"] {
        assert!(!has(&opened, absent), "the host's folders stay its own: {opened:?}");
    }
    let shown = click_on(&ctx, &mut world, &mut client, &mut view, WIDE, "daily");
    assert_eq!(world.host.host_commands, [HostAction::OpenWorkspace { name: "daily".into() }]);
    assert!(in_bar(&shown, "Workspace: daily"), "the host opened it: {shown:?}");

    // In a narrow window the bar's items fold into Actions, the workspace among them as a submenu.
    let narrow = (720.0, 900.0);
    let shown = settled(&ctx, &mut world, &mut client, &mut view, narrow);
    assert!(!view.compact && in_bar(&shown, "Actions") && !has(&shown, "Workspace: daily"), "{shown:?}");
    let menu = click_on(&ctx, &mut world, &mut client, &mut view, narrow, "Actions");
    let submenu = click_on(&ctx, &mut world, &mut client, &mut view, narrow, "Workspace: daily");
    assert!(has(&menu, "Workspace: daily") && has(&submenu, "daily is open"), "{submenu:?}");
    click_on(&ctx, &mut world, &mut client, &mut view, narrow, "team");
    assert_eq!(world.host.host_commands.last(), Some(&HostAction::OpenWorkspace { name: "team".into() }));
    let menu = click_on(&ctx, &mut world, &mut client, &mut view, narrow, "Actions");
    assert!(has(&menu, "Workspace: team"), "{menu:?}");
}

#[test]
fn a_phones_menu_has_the_hosts_workspace() {
    let (ctx, mut world, mut client, mut view) = live();
    let menu = open_more(&ctx, &mut world, &mut client, &mut view);
    assert!(has(&menu, "Machine") && !has(&menu, "Workspace") && !has(&menu, "No workspace"), "none saved: {menu:?}");

    let (ctx, mut world, mut client, mut view) = live_with(fake_host::tickets(SignInState::SignedIn));
    let menu = open_more(&ctx, &mut world, &mut client, &mut view);
    assert!(view.compact && has(&menu, "Machine") && has(&menu, "Workspace: team"), "{menu:?}");
    let submenu = click_on(&ctx, &mut world, &mut client, &mut view, PHONE, "Workspace: team");
    assert!(has(&submenu, "team is open") && has(&submenu, "daily"), "{submenu:?}");
    let shown = click_on(&ctx, &mut world, &mut client, &mut view, PHONE, "daily");
    assert_eq!(world.host.host_commands, [HostAction::OpenWorkspace { name: "daily".into() }]);
    assert!(!has(&shown, "Machine"), "the menu closes: {shown:?}");
    let menu = open_more(&ctx, &mut world, &mut client, &mut view);
    assert!(has(&menu, "Workspace: daily"), "{menu:?}");
}

#[test]
fn a_host_that_does_not_offer_its_own_state_leaves_the_page_as_it_was() {
    let mut host = fake_host::tickets(SignInState::SignedOut);
    host.offers_host = false;
    let (ctx, mut world, mut client, mut view) = live_with(host);
    let Message::Hello { capabilities, .. } = &world.sent()[0] else { panic!("hello first") };
    assert!(capabilities.iter().any(|c| c == "host"), "the browser asks for it: {capabilities:?}");
    let welcome = world.driver.remote.welcome().expect("welcomed");
    assert!(!welcome.capabilities.iter().any(|c| c == "host") && !welcome.may.contains(&Grant::Host), "{welcome:?}");
    // The host's own state changes, and the browser is sent `skipped` in its place.
    let mut moved = world.host.board.host.clone();
    moved.workspace = Some("daily".into());
    let frames = world.host.publish_host(moved);
    world.deliver(frames);
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    let mirror = world.driver.remote.with_mirror(|m| (m.host.clone(), m.cursor));
    assert_eq!(mirror, (HostInfo::default(), world.host.head()), "the cursor moves on, and nothing else");
    assert!(!world.sent().iter().any(|m| matches!(m, Message::Resync { .. })), "no gap");
    for absent in ["tracker", "Sign in", "Reconnect", "Project", "Workspace", "No workspace", "USAGE", "load "] {
        assert!(!has(&shown, absent), "{absent} shows: {shown:?}");
    }
    assert!(has(&shown, "PLAN") && has(&shown, "Approve plan"), "the rest as before: {shown:?}");
}

#[test]
fn identity_settings_edit_only_selected_scope_keys_and_clear_words_explicitly() {
    use atomics_core::identity::Identity;
    for size in [WIDE, PHONE] {
        let mut host = fake_host::management();
        let root = "/host/app";
        host.board.host.workspace = Some("team".into());
        let info = host.board.host.management.as_mut().unwrap();
        info.config["identity_scopes"] = json!([
            {"target":"main", "path":["identity"], "identity":{"name":"Main Example", "email":"main@example.com", "forbidden_words":["contoso"]}},
            {"target":"workspace", "path":["identity"], "identity":{"email":"workspace@example.com"}},
            {"target":root, "path":["identity","projects","~/app"], "identity":{"name":"Project Example"}}
        ]);
        info.tools["identities"] = json!([{"project":root, "display":"~/app", "label":"Project Example <workspace@example.com>", "identity":{"name":"Project Example", "email":"workspace@example.com", "forbidden_words":["contoso"]}, "override":{"name":"Project Example"}}]);
        let (ctx, mut world, mut client, mut view) = live_with(host);
        client
            .management
            .show_identity(root.into(), Identity { name: Some("Project Example".into()), ..Default::default() });
        let shown = settled(&ctx, &mut world, &mut client, &mut view, size);
        assert!(has(&shown, "Commit email (blank inherits)"), "the inherited email is not prefilled: {shown:?}");
        drawn(&ctx, &mut world, &mut client, &mut view, size, click(on(&shown, "Commit email (blank inherits)")));
        drawn(&ctx, &mut world, &mut client, &mut view, size, vec![egui::Event::Text("edited@example.com".into())]);
        let shown = settled(&ctx, &mut world, &mut client, &mut view, size);
        let shown = settings_scroll_to(&ctx, &mut world, &mut client, &mut view, size, shown, "Review identity change");
        drawn(&ctx, &mut world, &mut client, &mut view, size, click(on(&shown, "Review identity change")));
        settled(&ctx, &mut world, &mut client, &mut view, size);
        let action = world
            .host
            .host_commands
            .iter()
            .rev()
            .find(|action| matches!(action, HostAction::ConfigPropose { .. }))
            .unwrap();
        let HostAction::ConfigPropose { scope, toml, remove, .. } = action else { unreachable!() };
        assert_eq!(*scope, atomics_core::selfconfig::Scope::Main);
        assert!(toml.contains("email = \"edited@example.com\""), "{toml}");
        assert!(toml.contains("identity.projects.\"~/app\""), "the original config key is kept: {toml}");
        assert!(!toml.contains("name =") && !toml.contains("forbidden_words"));
        assert!(remove.is_empty());

        client
            .management
            .show_identity(root.into(), Identity { name: Some("Project Example".into()), ..Default::default() });
        let shown = settled(&ctx, &mut world, &mut client, &mut view, size);
        let shown = settings_scroll_to(&ctx, &mut world, &mut client, &mut view, size, shown, "Clear inherited words");
        drawn(&ctx, &mut world, &mut client, &mut view, size, click(on(&shown, "Clear inherited words")));
        let shown = settled(&ctx, &mut world, &mut client, &mut view, size);
        drawn(&ctx, &mut world, &mut client, &mut view, size, click(on(&shown, "Review identity change")));
        settled(&ctx, &mut world, &mut client, &mut view, size);
        let action = world
            .host
            .host_commands
            .iter()
            .rev()
            .find(|action| matches!(action, HostAction::ConfigPropose { .. }))
            .unwrap();
        let HostAction::ConfigPropose { toml, .. } = action else { unreachable!() };
        assert!(toml.contains("forbidden_words = []"), "{toml}");
        assert!(!toml.contains("name =") && !toml.contains("email ="));

        let shown = settled(&ctx, &mut world, &mut client, &mut view, size);
        drawn(&ctx, &mut world, &mut client, &mut view, size, click(on(&shown, "Project: /host/app")));
        let shown = settled(&ctx, &mut world, &mut client, &mut view, size);
        let option = shown.iter().rev().find(|(text, _)| text == "Workspace: team").unwrap().1.center();
        drawn(&ctx, &mut world, &mut client, &mut view, size, click(option));
        let shown = settled(&ctx, &mut world, &mut client, &mut view, size);
        assert!(has(&shown, "workspace@example.com"), "the selected scope is prefilled: {shown:?}");
        assert!(
            has(&shown, "Commit name (blank inherits)"),
            "the project name is not carried to the workspace: {shown:?}"
        );
    }
}

#[test]
fn shared_settings_remote_and_host_folder_picker_work_in_both_layouts() {
    for size in [WIDE, PHONE] {
        let (ctx, mut world, mut client, mut view) = live_with(fake_host::management());
        client.management.settings = true;
        settled(&ctx, &mut world, &mut client, &mut view, size);
        section(&ctx, &mut world, &mut client, &mut view, size, "Theme");
        let shown = settings_content(&ctx, &mut world, &mut client, &mut view, size, "Advanced", "chief.prefer");
        assert!(has(&shown, "Effective configuration") && has(&shown, "chief.prefer"), "{size:?}: {shown:?}");
        drawn(&ctx, &mut world, &mut client, &mut view, size, click(on(&shown, "Find a setting")));
        drawn(&ctx, &mut world, &mut client, &mut view, size, text("layout.min_tile_width"));
        let shown = settled(&ctx, &mut world, &mut client, &mut view, size);
        assert!(has(&shown, "layout.min_tile_width"), "{size:?}: {shown:?}");
        section(&ctx, &mut world, &mut client, &mut view, size, "Advanced");
        section(&ctx, &mut world, &mut client, &mut view, size, "Theme");
        client.management.settings = false;
        client.management.remote = true;
        let shown = settled(&ctx, &mut world, &mut client, &mut view, size);
        drawn(&ctx, &mut world, &mut client, &mut view, size, click(on(&shown, "Pair a device")));
        let shown = settled(&ctx, &mut world, &mut client, &mut view, size);
        assert!(has(&shown, "https://example.com/pair#single-use"), "{size:?}: {shown:?}");
        assert!(
            world.sent().iter().any(|m| matches!(m, Message::HostCommand(c) if c.action == HostAction::PairDevice))
        );
        drawn(&ctx, &mut world, &mut client, &mut view, size, click(on(&shown, "Cancel pairing")));
        client.management.remote = false;
        client.send(Command::PickProject);
        let shown = settled(&ctx, &mut world, &mut client, &mut view, size);
        assert!(has(&shown, "Choose a folder on the host."), "{size:?}: {shown:?}");
        drawn(&ctx, &mut world, &mut client, &mut view, size, click(on(&shown, "▸ repo")));
        view.desk.active = Some("s1".into());
        view.desk.diff_root = Some(PathBuf::from(WORKTREE));
        view.desk.diff_open = false;
        let shown = settled(&ctx, &mut world, &mut client, &mut view, size);
        drawn(&ctx, &mut world, &mut client, &mut view, size, click(on(&shown, "Open this project or worktree")));
        settled(&ctx, &mut world, &mut client, &mut view, size);
        assert!(!client.management.project);
        assert!(world.sent().iter().any(|m| matches!(m, Message::HostCommand(c) if c.action == (HostAction::OpenProject { path: "/home/user/repo".into() }))));
        assert!(world.driver.remote.repos().contains(&PathBuf::from("/home/user/repo")));
        assert!(view.desk.active.is_none(), "opening a project navigates in this browser");
        assert_eq!(view.desk.diff_root.as_deref(), Some(Path::new("/home/user/repo")));
        assert!(view.desk.diff_open);
        if view.compact {
            assert_eq!(view.diff.as_deref(), Some(Path::new("/home/user/repo")));
        }
    }
}

#[test]
fn a_client_shows_the_hosts_version_and_a_new_one_and_cannot_start_an_update() {
    use atomics_core::projection::UpdateInfo;
    let update = |latest: Option<&str>| UpdateInfo {
        current: "0.1.6".into(),
        latest: latest.map(str::to_string),
        notes: latest.map(|_| "https://example.com/notes".into()),
        ..UpdateInfo::default()
    };
    for size in [WIDE, PHONE] {
        // With nothing new it still says which version the host runs, and the bar says nothing.
        let mut host = fake_host::management();
        host.board.host.update = Some(update(None));
        let (ctx, mut world, mut client, mut view) = live_with(host);
        assert!(!world.driver.remote.available(&Command::Update), "atomics.v1 has no operation for it");
        assert!(!world.driver.remote.available(&Command::CancelUpdate));
        let button = |shown: &[(String, Rect)]| shown.iter().any(|(text, _)| text == "Update");
        let shown = settled(&ctx, &mut world, &mut client, &mut view, size);
        assert!(!button(&shown), "{size:?}: {shown:?}");
        client.management.settings = true;
        let shown = settled(&ctx, &mut world, &mut client, &mut view, size);
        assert!(!has(&shown, "The host runs:"), "Updates waits for selection: {shown:?}");
        let shown = section(&ctx, &mut world, &mut client, &mut view, size, "Updates");
        assert!(has(&shown, "The host runs: 0.1.6"), "{size:?}: {shown:?}");
        client.management.settings = false;

        // A new version: a hint, no button, here or in Settings.
        let mut host = fake_host::management();
        host.board.host.update = Some(update(Some("9.0.0")));
        let (ctx, mut world, mut client, mut view) = live_with(host);
        assert!(!atomics_ui::update::offered(&world.driver.remote), "a hint has no dot on Actions");
        if size == WIDE {
            let shown = settled(&ctx, &mut world, &mut client, &mut view, size);
            assert!(has(&shown, "9.0.0 available"), "{shown:?}");
            assert!(!button(&shown), "{shown:?}");
        }
        client.management.settings = true;
        let shown = section(&ctx, &mut world, &mut client, &mut view, size, "Updates");
        for line in ["The host runs: 0.1.6", "New version: 9.0.0", "Release notes"] {
            assert!(has(&shown, line), "{size:?}: {line}: {shown:?}");
        }
        assert!(!button(&shown), "{size:?}: {shown:?}");

        // The countdown says what is about to happen to the connection, and has nothing to press.
        let mut host = fake_host::management();
        host.board.host.update = Some(UpdateInfo {
            phase: atomics_core::projection::UpdatePhase::RestartsIn { seconds: 7 },
            ..update(Some("9.0.0"))
        });
        let (ctx, mut world, mut client, mut view) = live_with(host);
        let shown = settled(&ctx, &mut world, &mut client, &mut view, size);
        assert!(has(&shown, "The host restarts in 7 s to update"), "{size:?}: {shown:?}");
        assert!(!has(&shown, "Cancel"), "{size:?}: {shown:?}");
    }
}

#[test]
fn view_only_clients_read_settings_and_devices_but_cannot_change_them() {
    for size in [WIDE, PHONE] {
        let (ctx, mut world, mut client, mut view) = viewing(fake_host::management());
        client.management.settings = true;
        let shown = section(&ctx, &mut world, &mut client, &mut view, size, "Theme");
        drawn(&ctx, &mut world, &mut client, &mut view, size, click(on(&shown, "midnight")));
        assert!(has(&shown, "View only: settings changes"), "{size:?}: {shown:?}");
        section(&ctx, &mut world, &mut client, &mut view, size, "Theme");
        let shown = section(&ctx, &mut world, &mut client, &mut view, size, "Advanced");
        assert!(has(&shown, "Effective configuration"), "{size:?}: {shown:?}");
        section(&ctx, &mut world, &mut client, &mut view, size, "Advanced");
        for opened in ["Agents", "Connections", "Credentials"] {
            let shown = section(&ctx, &mut world, &mut client, &mut view, size, opened);
            assert!(!shown.is_empty());
            section(&ctx, &mut world, &mut client, &mut view, size, opened);
        }
        assert!(
            world.sent().iter().all(|m| !matches!(m, Message::HostCommand(_))),
            "a viewer picks no theme and asks the host for nothing: {:?}",
            world.sent()
        );
        client.management.settings = false;
        client.management.remote = true;
        let shown = settled(&ctx, &mut world, &mut client, &mut view, size);
        assert!(has(&shown, "View only: pairing") && has(&shown, "Paired devices"), "{size:?}: {shown:?}");
        drawn(&ctx, &mut world, &mut client, &mut view, size, click(on(&shown, "Pair a device")));
        assert!(
            world.sent().iter().all(|m| !matches!(m, Message::HostCommand(_))),
            "a disabled action must send nothing"
        );
        assert!(!world.driver.remote.available(&Command::PickProject));
    }
}

/// The rectangle of the Settings section whose row starts with `label`. The rows come after the window's title: a
/// phone's Agents tab has the same name as its section, drawn behind it.
fn row(shown: &[(String, Rect)], label: &str) -> Rect {
    let title = shown.iter().rposition(|(text, _)| text == "Settings").expect("the window's title is drawn");
    let found = shown[title..].iter().find(|(text, _)| text.starts_with(label));
    found.unwrap_or_else(|| panic!("{label} is not drawn: {shown:?}")).1
}

/// Select a section, using the back row on narrow windows.
fn section(
    ctx: &egui::Context,
    world: &mut World,
    client: &mut Client,
    view: &mut View,
    size: (f32, f32),
    label: &str,
) -> Vec<(String, Rect)> {
    let mut shown = settled(ctx, world, client, view, size);
    if has(&shown, "‹ Back to sections") {
        drawn(ctx, world, client, view, size, click(on(&shown, "‹ Back to sections")));
        shown = settled(ctx, world, client, view, size);
    }
    shown = settings_scroll_to(ctx, world, client, view, size, shown, label);
    drawn(ctx, world, client, view, size, click(row(&shown, label).center()));
    for _ in 0..8 {
        drawn(ctx, world, client, view, size, Vec::new());
    }
    drawn(ctx, world, client, view, size, Vec::new())
}

/// The settings tools sent so far.
fn tools_sent(world: &World) -> Vec<atomics_core::ops::SettingsTool> {
    world
        .host
        .host_commands
        .iter()
        .filter_map(|action| match action {
            HostAction::SettingsTool { tool } => Some(tool.clone()),
            _ => None,
        })
        .collect()
}

/// Lower sections on a phone need scrolling after they open.
fn settings_content(
    ctx: &egui::Context,
    world: &mut World,
    client: &mut Client,
    view: &mut View,
    size: (f32, f32),
    label: &str,
    text: &str,
) -> Vec<(String, Rect)> {
    let shown = section(ctx, world, client, view, size, label);
    settings_scroll_to(ctx, world, client, view, size, shown, text)
}

fn settings_scroll_to(
    ctx: &egui::Context,
    world: &mut World,
    client: &mut Client,
    view: &mut View,
    size: (f32, f32),
    mut shown: Vec<(String, Rect)>,
    text: &str,
) -> Vec<(String, Rect)> {
    for _ in 0..24 {
        // A partly painted button label can still have its click target below the scroll area's edge.
        let visible = ctx
            .data(|data| data.get_temp::<Vec<String>>(egui::Id::NULL.with("visible-view-text")))
            .unwrap_or_default()
            .iter()
            .any(|shown| shown.starts_with(text));
        if has(&shown, text) && visible {
            break;
        }
        drawn(
            ctx,
            world,
            client,
            view,
            size,
            vec![
                egui::Event::PointerMoved(pos2(size.0 / 2.0, size.1 / 2.0)),
                egui::Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    delta: vec2(0.0, -100.0),
                    source: egui::MouseWheelSource::Wheel,
                    phase: egui::TouchPhase::Move,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
        shown = settled(ctx, world, client, view, size);
    }
    shown
}

#[test]
fn settings_lead_with_what_people_change_and_each_section_shows_its_content_as_it_opens() {
    use atomics_core::ops::SettingsTool;
    for size in [WIDE, PHONE] {
        let (ctx, mut world, mut client, mut view) = live_with(fake_host::management());
        client.management.settings = true;
        let mut shown = settled(&ctx, &mut world, &mut client, &mut view, size);
        assert!(has(&shown, "Where agents run"), "Agents opens first: {shown:?}");
        assert_eq!(tools_sent(&world), [SettingsTool::CheckSandbox, SettingsTool::CheckPrograms]);
        if size == PHONE {
            drawn(&ctx, &mut world, &mut client, &mut view, size, click(on(&shown, "‹ Back to sections")));
            shown = settled(&ctx, &mut world, &mut client, &mut view, size);
        }
        let mut last = 0.0;
        for label in [
            "Agents",
            "Chief",
            "Connections",
            "Credentials",
            "Identity",
            "Theme",
            "Shortcuts",
            "Remote devices",
            "Updates",
            "Getting started",
            "Advanced",
        ] {
            let top = row(&shown, label).top();
            assert!(top > last, "{label} comes in order on {size:?}: {shown:?}");
            last = top;
        }
        assert!(!has(&shown, "Effective configuration"), "under Advanced: {shown:?}");

        for (label, expected, content) in [
            ("Identity", vec![], "Project overrides workspace"),
            ("Agents", vec![], "Docker Sandboxes"),
            ("Chief", vec![], "Chief's task agent preference"),
            ("Theme", vec![], "Only this host (config.d/host.toml)"),
            ("Connections", vec![SettingsTool::RefreshConnections], "linear"),
            ("Credentials", vec![SettingsTool::RefreshCredentials], "Claude subscription"),
            ("Remote devices", vec![], "Paired devices"),
            ("Advanced", vec![], "Effective configuration"),
        ] {
            let before = tools_sent(&world).len();
            let shown = settings_content(&ctx, &mut world, &mut client, &mut view, size, label, content);
            assert!(has(&shown, content), "{label} shows {content} on {size:?}: {shown:?}");
            settled(&ctx, &mut world, &mut client, &mut view, size);
            let sent = tools_sent(&world);
            assert_eq!(&sent[before..], expected.as_slice(), "{label} reads once, by itself, on {size:?}");
            section(&ctx, &mut world, &mut client, &mut view, size, label);
        }

        // Closing Settings forgets what it read; opening it reads again.
        drawn(&ctx, &mut world, &mut client, &mut view, size, press(egui::Key::Escape, egui::Modifiers::NONE));
        assert!(!client.management.settings, "Escape closes it");
        client.management.settings = true;
        section(&ctx, &mut world, &mut client, &mut view, size, "Credentials");
        let reads = tools_sent(&world).iter().filter(|tool| **tool == SettingsTool::RefreshCredentials).count();
        assert_eq!(reads, 2, "{size:?}");
    }
}

#[test]
fn the_shortcut_list_and_edit_config_say_what_a_remote_client_gets() {
    for size in [WIDE, PHONE] {
        let (ctx, mut world, mut client, mut view) = live_with(fake_host::management());
        client.management.settings = true;
        let shown = section(&ctx, &mut world, &mut client, &mut view, size, "Shortcuts");
        assert!(has(&shown, "The desktop app on the host also has these"), "{size:?}: {shown:?}");
        assert!(shown.iter().any(|(text, _)| text.ends_with("previous or next changed file")), "{size:?}: {shown:?}");
        assert!(shown.iter().any(|(text, _)| text.ends_with("open a file")), "{size:?}: {shown:?}");
        assert!(shown.iter().any(|(text, _)| text.ends_with("that agent, with its diff")), "{size:?}: {shown:?}");
        section(&ctx, &mut world, &mut client, &mut view, size, "Shortcuts");
        let shown = section(&ctx, &mut world, &mut client, &mut view, size, "Advanced");
        assert!(has(&shown, "Edit config opens the file in an editor on the host"), "{size:?}: {shown:?}");
        assert!(!shown.iter().any(|(text, _)| text == "Edit config"), "no button for what it cannot do: {shown:?}");
        assert!(has(&shown, "main: ~/.config/atomics/config.toml"), "{size:?}: {shown:?}");
    }
}

#[test]
fn picking_a_theme_applies_at_once_and_only_the_users_own_choice_goes_to_the_host() {
    for size in [WIDE, PHONE] {
        let (ctx, mut world, mut client, mut view) = live_with(fake_host::management());
        client.management.settings = true;
        let shown = section(&ctx, &mut world, &mut client, &mut view, size, "Theme");
        drawn(&ctx, &mut world, &mut client, &mut view, size, click(on(&shown, "midnight")));
        let shown = settled(&ctx, &mut world, &mut client, &mut view, size);
        drawn(&ctx, &mut world, &mut client, &mut view, size, click(on(&shown, "dusk")));
        let shown = settled(&ctx, &mut world, &mut client, &mut view, size);
        drawn(&ctx, &mut world, &mut client, &mut view, size, click(on(&shown, "dusk")));
        settled(&ctx, &mut world, &mut client, &mut view, size);
        let sent: Vec<_> = world
            .host
            .host_commands
            .iter()
            .filter(|action| !matches!(action, HostAction::SettingsTool { .. }))
            .collect();
        assert_eq!(
            sent,
            [
                &HostAction::SelectTheme { name: "midnight".into(), host: false },
                &HostAction::SelectTheme { name: "dusk".into(), host: false },
            ],
            "two picks, no proposal, and the theme in use is not picked again"
        );
        let shown = settled(&ctx, &mut world, &mut client, &mut view, size);
        drawn(&ctx, &mut world, &mut client, &mut view, size, click(on(&shown, "Only this host")));
        let shown = settled(&ctx, &mut world, &mut client, &mut view, size);
        drawn(&ctx, &mut world, &mut client, &mut view, size, click(on(&shown, "midnight")));
        settled(&ctx, &mut world, &mut client, &mut view, size);
        assert_eq!(
            world.host.host_commands.last(),
            Some(&HostAction::SelectTheme { name: "midnight".into(), host: true })
        );
    }
}

#[test]
fn a_host_whose_own_file_picks_a_theme_gets_the_pick_there_so_that_it_shows() {
    let mut host = fake_host::management();
    host.board.host.management.as_mut().unwrap().themes.host_picks = true;
    let (ctx, mut world, mut client, mut view) = live_with(host);
    client.management.settings = true;
    let shown = section(&ctx, &mut world, &mut client, &mut view, WIDE, "Theme");
    assert!(!has(&shown, "config.d/host.toml picks"), "nothing to warn of yet: {shown:?}");
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(on(&shown, "midnight")));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert_eq!(world.host.host_commands.last(), Some(&HostAction::SelectTheme { name: "midnight".into(), host: true }));
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(on(&shown, "Only this host")));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(has(&shown, "config.d/host.toml picks"), "unticked, it would not show: {shown:?}");
}

#[test]
fn a_proposal_from_the_chief_opens_above_settings_and_keeps_its_apply() {
    let proposal = atomics_core::projection::ConfigProposalInfo {
        id: "config-1".into(),
        file: "config.toml".into(),
        scope: "main".into(),
        from: "the chief".into(),
        reason: None,
        diff: "+[layout]".into(),
        risks: vec![],
        warnings: vec![],
        preview: None,
    };
    let (ctx, mut world, mut client, mut view) = live_with(fake_host::management());
    client.management.settings = true;
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    let mut host = world.host.board.host.clone();
    host.management.as_mut().unwrap().proposals = vec![proposal];
    let frames = world.host.publish_host(host);
    world.deliver(frames);
    // A click inside Settings raises it; the proposal stays above it all the same.
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(on(&shown, "Shortcuts")));
    view.now_ms += 1000.0;
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    let apply = exactly(&shown, "Apply");
    let layer = ctx.layer_id_at(apply).expect("a window is there");
    assert_eq!(layer.id, egui::Id::NULL.with("config-proposal"), "above Settings");
    assert!(
        !world.host.host_commands.iter().any(|action| matches!(action, HostAction::ConfigDecide { .. })),
        "a proposal asks before it writes"
    );
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(apply));
    settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(
        world
            .host
            .host_commands
            .iter()
            .any(|action| matches!(action, HostAction::ConfigDecide { id, apply: true, .. } if id == "config-1")),
        "{:?}",
        world.host.host_commands
    );
}

#[test]
fn only_what_cannot_be_undone_asks_first() {
    use atomics_core::ops::SettingsTool;
    // With every control of the section in view, without scrolling.
    for size in [WIDE, (390.0, 2400.0)] {
        let (ctx, mut world, mut client, mut view) = live_with(fake_host::management());
        client.management.settings = true;
        let shown = section(&ctx, &mut world, &mut client, &mut view, size, "Credentials");
        // The Azure switch can be undone, and goes at once, with no proposal.
        drawn(&ctx, &mut world, &mut client, &mut view, size, click(on(&shown, "Enable Azure CLI access")));
        settled(&ctx, &mut world, &mut client, &mut view, size);
        assert_eq!(tools_sent(&world).last(), Some(&SettingsTool::SetAzure { enabled: true }));

        let shown = settled(&ctx, &mut world, &mut client, &mut view, size);
        drawn(&ctx, &mut world, &mut client, &mut view, size, click(on(&shown, "Remove…")));
        let shown = settled(&ctx, &mut world, &mut client, &mut view, size);
        assert!(has(&shown, "Remove Claude subscription? The stored value is gone"), "{size:?}: {shown:?}");
        let removing =
            |world: &World| tools_sent(world).iter().any(|tool| matches!(tool, SettingsTool::RemoveCredential { .. }));
        assert!(!removing(&world), "it asks first");
        drawn(&ctx, &mut world, &mut client, &mut view, size, click(exactly(&shown, "Keep")));
        let shown = settled(&ctx, &mut world, &mut client, &mut view, size);
        assert!(!removing(&world), "Keep keeps it");
        drawn(&ctx, &mut world, &mut client, &mut view, size, click(on(&shown, "Remove…")));
        let shown = settled(&ctx, &mut world, &mut client, &mut view, size);
        drawn(&ctx, &mut world, &mut client, &mut view, size, click(exactly(&shown, "Remove")));
        settled(&ctx, &mut world, &mut client, &mut view, size);
        assert_eq!(
            tools_sent(&world).last(),
            Some(&SettingsTool::RemoveCredential { kind: "claude".into(), host: None }),
            "{size:?}"
        );

        let shown = settled(&ctx, &mut world, &mut client, &mut view, size);
        drawn(&ctx, &mut world, &mut client, &mut view, size, click(on(&shown, "Remove unknown entries…")));
        let shown = settled(&ctx, &mut world, &mut client, &mut view, size);
        assert!(tools_sent(&world).last() != Some(&SettingsTool::CleanCredentials), "it asks first");
        drawn(&ctx, &mut world, &mut client, &mut view, size, click(exactly(&shown, "Remove them")));
        settled(&ctx, &mut world, &mut client, &mut view, size);
        assert_eq!(tools_sent(&world).last(), Some(&SettingsTool::CleanCredentials));

        section(&ctx, &mut world, &mut client, &mut view, size, "Credentials");
        let shown = section(&ctx, &mut world, &mut client, &mut view, size, "Remote devices");
        assert!(has(&shown, "Paired 2026-11-05 00:00 UTC · Last seen 2026-11-05 12:00 UTC"), "device dates: {shown:?}");
        drawn(&ctx, &mut world, &mut client, &mut view, size, click(on(&shown, "Revoke…")));
        let shown = settled(&ctx, &mut world, &mut client, &mut view, size);
        assert!(has(&shown, "Revoke A phone?"), "{size:?}: {shown:?}");
        let revoking = |world: &World| {
            world.host.host_commands.iter().any(|action| matches!(action, HostAction::RevokeDevice { .. }))
        };
        assert!(!revoking(&world), "it asks first");
        drawn(&ctx, &mut world, &mut client, &mut view, size, click(exactly(&shown, "Revoke")));
        settled(&ctx, &mut world, &mut client, &mut view, size);
        assert!(revoking(&world));
    }
}

#[test]
fn secret_rows_label_exposure_refuse_remote_copy_and_ask_before_removal() {
    use atomics_core::ops::SettingsTool;
    let mut host = fake_host::management();
    let tools = &mut host.board.host.management.as_mut().unwrap().tools;
    tools["credentials"]["entries"] = json!([]);
    tools["credentials"]["secrets"] = json!([{
        "spec": {"name":"EXAMPLE_KEY", "host":null},
        "kind": atomics_core::secrets::EXPOSED, "scope":"Everywhere", "last_used":null
    }]);
    let (ctx, mut world, mut client, mut view) = live_with(host);
    client.management.settings = true;
    let shown = section(&ctx, &mut world, &mut client, &mut view, WIDE, "Credentials");
    assert!(shown.iter().any(|(text, _)| text.contains("agents can read and leak this value")), "{shown:?}");
    assert!(shown.iter().any(|(text, _)| text.contains("remote and protocol clients cannot copy")), "{shown:?}");
    // Opening Settings first visits Agents and queues its discovery checks. Copy must leave
    // that command history unchanged, regardless of which sections have already been visited.
    let before_copy = tools_sent(&world);
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(on(&shown, "Copy (OS authentication)")));
    assert_eq!(tools_sent(&world), before_copy, "remote Copy must not send a command");
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(on(&shown, "Remove…")));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(!tools_sent(&world).iter().any(|t| matches!(t, SettingsTool::RemoveSecret { .. })));
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(exactly(&shown, "Remove secret")));
    settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert_eq!(tools_sent(&world).last(), Some(&SettingsTool::RemoveSecret { name: "EXAMPLE_KEY".into() }));
}

#[test]
fn a_typed_credential_stays_masked_replacing_asks_and_closing_settings_forgets_it() {
    use atomics_core::ops::SettingsTool;
    const SECRET: &str = "sk-typed-secret";
    let (ctx, mut world, mut client, mut view) = live_with(fake_host::management());
    client.management.settings = true;
    let shown = section(&ctx, &mut world, &mut client, &mut view, WIDE, "Credentials");
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(on(&shown, "New value (hidden)")));
    settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, vec![egui::Event::Text(SECRET.into())]);
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert_eq!(client.management.credential_value, SECRET);
    assert!(!shown.iter().any(|(text, _)| text.contains(SECRET)), "masked: {shown:?}");

    // Claude's entry is set, so saving over it asks; the value stays masked in its field meanwhile.
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(on(&shown, "Save, replacing the old value…")));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(has(&shown, "Replace Claude subscription?"), "{shown:?}");
    assert!(!tools_sent(&world).iter().any(|tool| matches!(tool, SettingsTool::PutCredential { .. })));
    // The question's button comes last: the entry's own row has a Replace too.
    let answer = shown.iter().rev().find(|(text, _)| text == "Replace").unwrap().1.center();
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(answer));
    settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert_eq!(
        tools_sent(&world).last(),
        Some(&SettingsTool::PutCredential { kind: "claude".into(), value: SECRET.into(), host: None })
    );
    assert_eq!(client.management.credential_value, "", "it travelled once");

    // An unset entry saves at once, and closing Settings takes a value never saved with it.
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(exactly(&shown, "Add")));
    settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert_eq!(client.management.credential_kind, "openai");
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, vec![egui::Event::Text("typed-and-left".into())]);
    assert_eq!(client.management.credential_value, "typed-and-left", "Add gave the field the keyboard");
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, press(egui::Key::Escape, egui::Modifiers::NONE));
    assert!(!client.management.settings);
    assert_eq!(client.management.credential_value, "", "gone with the window");
}

#[test]
fn every_settings_section_fits_a_narrow_screen() {
    for size in [PHONE, (320.0, 640.0), (600.0, 500.0)] {
        let (ctx, mut world, mut client, mut view) = live_with(fake_host::management());
        client.management.settings = true;
        settled(&ctx, &mut world, &mut client, &mut view, size);
        for label in [
            "Agents",
            "Chief",
            "Identity",
            "Connections",
            "Credentials",
            "Remote devices",
            "Shortcuts",
            "Theme",
            "Updates",
            "Getting started",
            "Advanced",
        ] {
            let shown = section(&ctx, &mut world, &mut client, &mut view, size, label);
            let window = shown.iter().rposition(|(text, _)| text == "Settings").expect("its title");
            for (text, rect) in shown[window..].iter().filter(|(text, _)| !text.is_empty()) {
                assert!(
                    rect.left() >= 0.0 && rect.right() <= size.0,
                    "{label} on {size:?}: {text} runs off the screen at {rect:?}"
                );
                let font = egui::FontId::proportional(13.0);
                assert!(
                    ctx.fonts_mut(|fonts| fonts.has_glyphs(&font, &text.replace('\n', ""))),
                    "{label}: a browser has only egui's fonts, and they cannot draw {text}"
                );
            }
            section(&ctx, &mut world, &mut client, &mut view, size, label);
        }
    }
}

#[test]
fn settings_remembers_its_section_in_each_window_and_survives_a_phone_resize() {
    for size in [WIDE, PHONE] {
        let (ctx, mut world, mut client, mut view) = live_with(fake_host::management());
        client.management.settings = true;
        let shown = section(&ctx, &mut world, &mut client, &mut view, size, "Chief");
        assert!(has(&shown, "Custom (args)") && has(&shown, "Heartbeat interval"));
        drawn(&ctx, &mut world, &mut client, &mut view, size, press(egui::Key::Escape, egui::Modifiers::NONE));
        assert!(!client.management.settings);
        client.management.settings = true;
        let shown = settled(&ctx, &mut world, &mut client, &mut view, PHONE);
        assert!(has(&shown, "Custom (args)") && has(&shown, "‹ Back to sections"));
        assert!(!has(&shown, "Where agents run"));
        client.management = Default::default();
        client.management.settings = true;
        let shown = settled(&ctx, &mut world, &mut client, &mut view, size);
        assert!(has(&shown, "Where agents run"), "a different window starts at Agents");
    }
}

#[test]
fn chief_model_and_startup_changes_are_proposed_from_desktop_and_phone_layouts() {
    for size in [WIDE, PHONE] {
        let (ctx, mut world, mut client, mut view) = live_with(fake_host::management());
        client.management.settings = true;
        let shown = section(&ctx, &mut world, &mut client, &mut view, size, "Chief");
        assert!(has(&shown, "Custom (args)"));
        drawn(&ctx, &mut world, &mut client, &mut view, size, click(exactly(&shown, "Custom (args)")));
        let shown = settled(&ctx, &mut world, &mut client, &mut view, size);
        for model in atomics_core::config::CLAUDE_MODELS {
            assert!(has(&shown, model), "{shown:?}");
        }
        drawn(&ctx, &mut world, &mut client, &mut view, size, click(exactly(&shown, "claude-sonnet-5-5")));
        let shown = settled(&ctx, &mut world, &mut client, &mut view, size);
        drawn(&ctx, &mut world, &mut client, &mut view, size, click(on(&shown, "Start chief when ATOMICS starts")));
        let shown = settled(&ctx, &mut world, &mut client, &mut view, size);
        let shown = settings_scroll_to(&ctx, &mut world, &mut client, &mut view, size, shown, "Review chief changes");
        drawn(&ctx, &mut world, &mut client, &mut view, size, click(on(&shown, "Review chief changes")));
        settled(&ctx, &mut world, &mut client, &mut view, size);
        let change = world
            .host
            .host_commands
            .iter()
            .find_map(|action| match action {
                HostAction::ConfigPropose { scope, toml, remove, .. } => Some((scope, toml, remove)),
                _ => None,
            })
            .unwrap_or_else(|| {
                panic!("Review proposes a config change on {size:?}: {shown:?}; sent {:?}", world.host.host_commands)
            });
        assert_eq!(*change.0, atomics_core::selfconfig::Scope::Main);
        assert!(change.1.contains("chief.model = \"claude-sonnet-5-5\""));
        assert!(change.1.contains("chief.autostart = true"));
        assert!(!change.1.contains("chief.args"));
        assert!(change.2.is_empty());
        assert!(!world.host.host_commands.iter().any(|action| matches!(action, HostAction::ConfigDecide { .. })));
    }
}

#[test]
fn custom_chief_model_explains_empty_and_invalid_values_and_closing_discards_the_draft() {
    for size in [WIDE, PHONE] {
        let (ctx, mut world, mut client, mut view) = live_with(fake_host::management());
        client.management.settings = true;
        let shown = section(&ctx, &mut world, &mut client, &mut view, size, "Chief");
        drawn(&ctx, &mut world, &mut client, &mut view, size, click(exactly(&shown, "Custom (args)")));
        let shown = settled(&ctx, &mut world, &mut client, &mut view, size);
        drawn(&ctx, &mut world, &mut client, &mut view, size, click(on(&shown, "Custom model…")));
        let shown = settled(&ctx, &mut world, &mut client, &mut view, size);
        assert!(has(&shown, "Enter a model name."), "{size:?}: {shown:?}");
        drawn(
            &ctx,
            &mut world,
            &mut client,
            &mut view,
            size,
            click(on(&shown, "Full model name accepted by the command")),
        );
        drawn(&ctx, &mut world, &mut client, &mut view, size, text("-invalid"));
        let shown = settled(&ctx, &mut world, &mut client, &mut view, size);
        assert!(has(&shown, "A model name cannot start with '-' or contain whitespace."), "{shown:?}");
        drawn(&ctx, &mut world, &mut client, &mut view, size, press(egui::Key::Escape, egui::Modifiers::NONE));
        client.management.settings = true;
        let shown = settled(&ctx, &mut world, &mut client, &mut view, size);
        assert!(has(&shown, "Custom (args)"));
        assert!(!has(&shown, "-invalid") && !has(&shown, "Enter a model name."));
        assert!(!world.host.host_commands.iter().any(|action| matches!(action, HostAction::ConfigPropose { .. })));
    }
}

#[test]
fn shortcut_edits_report_conflicts_and_only_valid_edits_can_be_proposed() {
    for size in [WIDE, PHONE] {
        let (ctx, mut world, mut client, mut view) = live_with(fake_host::management());
        client.management.settings = true;
        let shown = section(&ctx, &mut world, &mut client, &mut view, size, "Shortcuts");
        drawn(&ctx, &mut world, &mut client, &mut view, size, click(exactly(&shown, "cmd+p")));
        let mut input = press(egui::Key::A, egui::Modifiers::CTRL | egui::Modifiers::COMMAND);
        input.push(egui::Event::Text("cmd+d".into()));
        drawn(&ctx, &mut world, &mut client, &mut view, size, input);
        let shown = settled(&ctx, &mut world, &mut client, &mut view, size);
        let shown =
            settings_scroll_to(&ctx, &mut world, &mut client, &mut view, size, shown, "Review shortcut changes");
        assert!(has(&shown, "Conflict:"), "{size:?}: {shown:?}");
        drawn(&ctx, &mut world, &mut client, &mut view, size, click(on(&shown, "Review shortcut changes")));
        settled(&ctx, &mut world, &mut client, &mut view, size);
        assert!(!world.host.host_commands.iter().any(|action| matches!(action, HostAction::ConfigPropose { .. })));
        // Re-select resets the scroll to its saved top before editing the same field.
        section(&ctx, &mut world, &mut client, &mut view, size, "Agents");
        section(&ctx, &mut world, &mut client, &mut view, size, "Shortcuts");
        // Scroll upwards to the first editable binding.
        for _ in 0..10 {
            drawn(
                &ctx,
                &mut world,
                &mut client,
                &mut view,
                size,
                vec![
                    egui::Event::PointerMoved(pos2(size.0 / 2.0, size.1 / 2.0)),
                    egui::Event::MouseWheel {
                        unit: egui::MouseWheelUnit::Point,
                        delta: vec2(0.0, 200.0),
                        source: egui::MouseWheelSource::Wheel,
                        phase: egui::TouchPhase::Move,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
            );
        }
        let shown = settled(&ctx, &mut world, &mut client, &mut view, size);
        let field = shown
            .iter()
            .filter(|(text, _)| text == "cmd+d")
            .min_by(|a, b| a.1.top().total_cmp(&b.1.top()))
            .unwrap()
            .1
            .center();
        drawn(&ctx, &mut world, &mut client, &mut view, size, click(field));
        let mut input = press(egui::Key::A, egui::Modifiers::CTRL | egui::Modifiers::COMMAND);
        input.push(egui::Event::Text("cmd+alt+p".into()));
        drawn(&ctx, &mut world, &mut client, &mut view, size, input);
        let shown = settled(&ctx, &mut world, &mut client, &mut view, size);
        let shown =
            settings_scroll_to(&ctx, &mut world, &mut client, &mut view, size, shown, "Review shortcut changes");
        assert!(!has(&shown, "Conflict:"), "{shown:?}");
        drawn(&ctx, &mut world, &mut client, &mut view, size, click(on(&shown, "Review shortcut changes")));
        settled(&ctx, &mut world, &mut client, &mut view, size);
        assert!(world.host.host_commands.iter().any(|action| matches!(action, HostAction::ConfigPropose { toml, .. } if toml == "keys.quick_open = \"cmd+alt+p\"\n")), "{:?}", world.host.host_commands);
    }
}

#[test]
fn settings_keeps_an_icon_beside_actions_at_laptop_width() {
    let (ctx, mut world, mut client, mut view) = live_with(fake_host::management());
    let size = (1100.0, 800.0);
    let shown = settled(&ctx, &mut world, &mut client, &mut view, size);
    assert!(has(&shown, "Actions"));
    let icon = exactly(&shown, atomics_ui::icons::SETTINGS);
    assert!(icon.x > on_bar(&shown, "Actions").x && icon.x < size.0);
    drawn(&ctx, &mut world, &mut client, &mut view, size, click(icon));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, size);
    assert!(client.management.settings && has(&shown, "Where agents run"));
}

#[test]
fn applied_host_themes_reach_both_client_layouts() {
    for size in [WIDE, PHONE] {
        let (ctx, mut world, mut client, mut view) = live_with(fake_host::management());
        settled(&ctx, &mut world, &mut client, &mut view, size);
        let mut host = world.host.board.host.clone();
        host.management.as_mut().unwrap().config["theme_tokens"] =
            serde_json::to_value(atomics_core::theme::builtin("paper").unwrap()).unwrap();
        let frames = world.host.publish_host(host);
        world.deliver(frames);
        settled(&ctx, &mut world, &mut client, &mut view, size);
        assert_eq!(client.palette.mode, ThemeMode::Light, "{size:?}");
    }
}

#[test]
fn trace_lane_draws_and_navigates_in_the_desktop_frame_and_phone_chief() {
    let mut host = fake_host::host();
    host.trace = fake_host::trace_data();
    let (ctx, mut world, mut client, mut view) = live_with(host);
    for size in [WIDE, PHONE] {
        if size == PHONE {
            // A phone's chief opens on its terminal, the calls folded under it until Show.
            view.tab = Tab::Chief;
            let shown = settled(&ctx, &mut world, &mut client, &mut view, size);
            assert!(client.lane.collapsed && has(&shown, "TRACE") && !has(&shown, "search"), "{shown:?}");
            click_on(&ctx, &mut world, &mut client, &mut view, size, "Show");
        }
        let shown = settled(&ctx, &mut world, &mut client, &mut view, size);
        let text = shown.iter().map(|(text, _)| text.as_str()).collect::<Vec<_>>().join("\n");
        assert!(
            text.contains("TRACE") && text.contains("2 calls") && text.contains("search") && text.contains("open ↗"),
            "{text}"
        );
        assert!(!text.contains("hidden-secret"));
        ctx.memory_mut(|m| m.request_focus(atomics_ui::trace_lane::focus_id()));
        let key =
            |key, modifiers| egui::Event::Key { key, physical_key: Some(key), pressed: true, repeat: false, modifiers };
        drawn(&ctx, &mut world, &mut client, &mut view, size, vec![key(egui::Key::ArrowDown, egui::Modifiers::SHIFT)]);
        assert_eq!(client.lane.selected, Some(1));
        drawn(&ctx, &mut world, &mut client, &mut view, size, vec![key(egui::Key::Enter, egui::Modifiers::NONE)]);
        assert!(client.lane.expanded.contains(&1));
        drawn(&ctx, &mut world, &mut client, &mut view, size, vec![key(egui::Key::Escape, egui::Modifiers::NONE)]);
        assert!(!ctx.memory(|m| m.has_focus(atomics_ui::trace_lane::focus_id())));
        client.lane.selected = None;
        client.lane.expanded.clear();
    }
    let shown = settled(&ctx, &mut world, &mut client, &mut view, PHONE);
    let open = on(&shown, "open ↗");
    drawn(&ctx, &mut world, &mut client, &mut view, PHONE, click(open));
    let preview = settled(&ctx, &mut world, &mut client, &mut view, PHONE);
    assert!(preview.iter().any(|(text, _)| text == "Example ticket"));
    let messages = world.host.publish_trace(Default::default());
    world.deliver(messages);
    assert!(world.driver.remote.trace().entries.is_empty());
    let text = sized(&ctx, &mut world, &mut client, &mut view, PHONE, Vec::new());
    assert!(!text.iter().any(|t| t.starts_with("TRACE")));
}

#[test]
fn usage_and_load_reach_the_wide_frame_and_the_phones_overflow_and_update_live() {
    for size in [BOARD, PHONE] {
        let (ctx, mut world, mut client, mut view) = live();
        let shown = settled(&ctx, &mut world, &mut client, &mut view, size);
        let shown = if size == PHONE {
            assert!(!has(&shown, "USAGE") && !has(&shown, "load "), "under overflow: {shown:?}");
            open_more(&ctx, &mut world, &mut client, &mut view);
            // The menu's scrolling part has its size from the next frame on.
            settled(&ctx, &mut world, &mut client, &mut view, size)
        } else {
            // The wide sidebar's meters: what is left of each provider's five-hour and weekly windows; a click
            // shows them all.
            for label in ["Usage", "Claude", "5h 76% · week 24%", "Codex", "5h 9% · week 100%", "load 4.2"] {
                assert!(has(&shown, label), "{size:?}: {label} missing: {shown:?}");
            }
            continue;
        };
        for label in [
            "USAGE",
            "Claude",
            "Codex",
            "Session  76%",
            "Session  9%",
            "Weekly  24%",
            "Weekly  100%",
            "2m ago",
            "load 4.2",
        ] {
            assert!(has(&shown, label), "{size:?}: {label} missing: {shown:?}");
        }
        if size == PHONE {
            for label in [
                "Load 4.2 on 8 cores",
                "Compilers of all agents share 6 jobs",
                "test slots: 1/2 in use, 3 waiting",
                "qa slots: 0/1 in use, 1 waiting",
            ] {
                assert!(shown.iter().any(|(text, _)| text.contains(label)), "{label} missing: {shown:?}");
            }
        }
        let mut host = world.host.board.host.clone();
        let resources = host.resources.as_mut().unwrap();
        resources.load = Some(7.3);
        resources.claude.session.as_mut().unwrap().left_percent = 53.0;
        resources.test.waiting = 0;
        resources.sampled_at += 120;
        let frames = world.host.publish_host(host);
        world.deliver(frames);
        let shown = settled(&ctx, &mut world, &mut client, &mut view, size);
        assert!(has(&shown, "Session  53%") && has(&shown, "4m ago") && has(&shown, "load 7.3"), "{size:?}: {shown:?}");
        assert!(world.host.host_commands.is_empty(), "read-only displays");
    }
}

#[test]
fn an_older_host_without_resources_draws_neither_usage_nor_load() {
    let mut host = fake_host::host();
    host.board.host.resources = None;
    let (ctx, mut world, mut client, mut view) = live_with(host);
    let shown = settled(&ctx, &mut world, &mut client, &mut view, BOARD);
    assert!(!has(&shown, "USAGE") && !has(&shown, "load "));
    let menu = open_more(&ctx, &mut world, &mut client, &mut view);
    assert!(!has(&menu, "USAGE") && !has(&menu, "load "));
}

#[test]
fn host_resources_explorer_and_trace_share_the_wide_frame() {
    let mut host = fake_host::explorer();
    host.trace = fake_host::trace_data();
    let (ctx, mut world, mut client, mut view) = live_with(host);
    client.folds.explorer = true;
    let shown = settled(&ctx, &mut world, &mut client, &mut view, BOARD);
    for label in
        ["Usage", "5h 76% · week 24%", "load 4.2", "TRACE", "2 calls", "EXPLORER", "README.md", "All ·", "Repos"]
    {
        assert!(has(&shown, label), "{label} missing from the shared frame: {shown:?}");
    }
}

#[test]
fn host_panels_draw_in_both_layouts_and_editor_input_uses_its_own_terminal() {
    for size in [BOARD, PHONE] {
        let (ctx, mut world, mut client, mut view) = live_with(fake_host::panels_host());
        settled(&ctx, &mut world, &mut client, &mut view, size);
        client.send(Command::Edit { root: WORKTREE.into(), path: Some("src/a.rs".into()), line: None });
        settled(&ctx, &mut world, &mut client, &mut view, size);
        let shown = settled(&ctx, &mut world, &mut client, &mut view, size);
        assert!(has(&shown, "EDITOR"), "{size:?}: {shown:?}");
        if !view.compact {
            for label in ["Usage", "5h 76% · week 24%", "load 4.2", "TRACE"] {
                assert!(has(&shown, label), "{label} must coexist with the editor: {shown:?}");
            }
        }
        let editor = atomics_core::projection::editor_terminal(WORKTREE);
        assert!(world.host.terminals[&editor].followed);
        assert_eq!(view.term.session(), Some(editor.as_str()));
        // Type only after a focus gesture and the lease, as the browser overlay does.
        view.term.inputs.push(term_pane::TermInput::Focus(true));
        settled(&ctx, &mut world, &mut client, &mut view, size);
        assert!(view.term.typing());
        view.term.inputs.push(term_pane::TermInput::Text("editor-only".into()));
        settled(&ctx, &mut world, &mut client, &mut view, size);
        assert!(world.host.terminals[&editor].typed.contains("editor-only"));
        assert!(!world.host.terminals["s1"].typed.contains("editor-only"));
        client.send(Command::SetPanel(PanelMode::Diff));
        settled(&ctx, &mut world, &mut client, &mut view, size);
        for key in ["pull:example/repo#7", "pull:dev.azure.com/org/project/repo#8"] {
            client.pr_target = None;
            client.pr_view = Some((key.into(), Default::default()));
            let shown = settled(&ctx, &mut world, &mut client, &mut view, size);
            assert!(
                has(&shown, "Review the parser") || shown.iter().any(|(s, _)| s.contains("Review the parser")),
                "{size:?}: {shown:?}"
            );
            assert!(client.pr_view.as_ref().unwrap().1.prepared.is_some());
            assert!(!has(&shown, "Send review") && !has(&shown, "Edit"), "a PR is read-only: {shown:?}");
        }
        client.pr_view = None;
        if view.compact {
            // A phone's chief opens with the calls folded, Show at hand.
            view.tab = Tab::Chief;
            let shown = settled(&ctx, &mut world, &mut client, &mut view, size);
            assert!(has(&shown, "TRACE") && !has(&shown, "example: lookup"), "{size:?}: {shown:?}");
            click_on(&ctx, &mut world, &mut client, &mut view, size, "Show");
        }
        let shown = settled(&ctx, &mut world, &mut client, &mut view, size);
        assert!(has(&shown, "TRACE") && has(&shown, "example: lookup"), "{size:?}: {shown:?}");
        if !view.compact {
            client.send(Command::SetChiefDock(atomics_core::config::ChiefDock::Floating));
            let shown = settled(&ctx, &mut world, &mut client, &mut view, size);
            assert!(has(&shown, "TRACE") && has(&shown, "Dock"), "the floating chief: {shown:?}");
        }
    }
}

#[test]
fn settings_tickets_resources_trace_explorer_and_panels_share_one_host() {
    let mut host = fake_host::panels_host();
    let explorer = fake_host::explorer();
    host.board.host.projects = explorer.board.host.projects;
    host.listings = explorer.listings;
    host.contents = explorer.contents;
    host.board.host.management = fake_host::management().board.host.management;
    host.board.host.tickets = fake_host::ticket_reader().board.host.tickets;
    host.board.plans[0].ticket_tree = Some(atomics_core::ticket_ui::TicketTree {
        plan: host.board.plans[0].id.clone(),
        ticket: Some(fake_host::ticket_card("ENG-40").link),
        tasks: vec![fake_host::ticket_card("ENG-41").link],
        unassigned: vec![fake_host::ticket_card("ENG-123").link],
    });
    host.trace = fake_host::trace_data();
    let (ctx, mut world, mut client, mut view) = live_with(host);
    client.folds.explorer = true;
    let shown = settled(&ctx, &mut world, &mut client, &mut view, BOARD);
    let gear = atomics_ui::icons::SETTINGS;
    for label in [gear, "Remote", "Project", "Usage", "load 4.2", "TRACE", "EXPLORER", "README.md", "Tickets"] {
        assert!(has(&shown, label), "{label} missing from the combined frame: {shown:?}");
    }
    client.management.settings = true;
    settled(&ctx, &mut world, &mut client, &mut view, BOARD);
    let shown = section(&ctx, &mut world, &mut client, &mut view, BOARD, "Advanced");
    assert!(has(&shown, "Effective configuration"));
    client.management.settings = false;
    client.send(Command::OpenTicket(fake_host::ticket_card("ENG-123").link));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, BOARD);
    for label in ["Open in browser", "Plan with chief", "Usage", "TRACE", "EXPLORER", "Tickets"] {
        assert!(has(&shown, label), "{label} remains available with the ticket reader: {shown:?}");
    }
    client.send(Command::Edit { root: WORKTREE.into(), path: Some("src/a.rs".into()), line: None });
    let shown = settled(&ctx, &mut world, &mut client, &mut view, BOARD);
    assert!(has(&shown, "EDITOR"), "the editor remains available: {shown:?}");
    client.send(Command::SetPanel(PanelMode::Diff));
    client.pr_view = Some(("pull:example/repo#7".into(), Default::default()));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, BOARD);
    assert!(
        shown.iter().any(|(text, _)| text.contains("Review the parser")),
        "the PR panel remains available: {shown:?}"
    );
}

#[test]
fn tickets_sidebar_and_panel_search_read_page_link_and_plan_on_wide_and_phone() {
    use atomics_core::ticket_ui::TicketAction;
    let button = |shown: &[(String, Rect)], label: &str| {
        shown
            .iter()
            .rev()
            .find(|(text, _)| text == label)
            .unwrap_or_else(|| panic!("missing {label}: {shown:?}"))
            .1
            .center()
    };
    for size in [BOARD, PHONE] {
        let (ctx, mut world, mut client, mut view) = live_with(fake_host::ticket_reader());
        view.desk.panel = PanelMode::Tickets;
        view.desk.diff_open = true;
        view.tab = Tab::Diffs;
        let shown = settled(&ctx, &mut world, &mut client, &mut view, size);
        assert!(has(&shown, "Tickets"), "{size:?}: {shown:?}");
        if size == BOARD {
            // The Tickets tab has them; the sidebar keeps to the boards.
            assert!(!has(&shown, "TICKETS"), "{shown:?}");
        }
        assert!(has(&shown, "ENG-123"), "the default view lists on {size:?}: {shown:?}");
        drawn(&ctx, &mut world, &mut client, &mut view, size, click(on(&shown, "More")));
        let shown = settled(&ctx, &mut world, &mut client, &mut view, size);
        assert!(has(&shown, "ENG-124"), "{shown:?}");
        client.tickets.query = "parser failure".into();
        drawn(&ctx, &mut world, &mut client, &mut view, size, click(button(&shown, "Search")));
        let shown = settled(&ctx, &mut world, &mut client, &mut view, size);
        assert!(world.host.host_commands.iter().any(|command| matches!(command,
            HostAction::Tickets { ticket, .. } if matches!(ticket.as_ref(), TicketAction::Search { query, .. } if query == "parser failure"))));
        drawn(&ctx, &mut world, &mut client, &mut view, size, click(on(&shown, "ENG-123")));
        let shown = settled(&ctx, &mut world, &mut client, &mut view, size);
        for label in
            ["Open in browser", "Plan with chief", "Link to plan", "Description", "Comments", "Children", "Related"]
        {
            assert!(has(&shown, label), "{size:?}: missing {label}: {shown:?}");
        }
        assert_eq!(client.tickets.read.as_ref().unwrap().link.label(), "ENG-123");
        drawn(&ctx, &mut world, &mut client, &mut view, size, click(on(&shown, "Link to plan")));
        let shown = settled(&ctx, &mut world, &mut client, &mut view, size);
        drawn(&ctx, &mut world, &mut client, &mut view, size, click(button(&shown, "Parse faster")));
        let shown = settled(&ctx, &mut world, &mut client, &mut view, size);
        assert!(world.host.host_commands.iter().any(|command| matches!(command,
            HostAction::Tickets { ticket, .. } if matches!(ticket.as_ref(), TicketAction::Link { plan, ticket, .. } if plan == "p1" && ticket.id == "ENG-123"))));
        drawn(&ctx, &mut world, &mut client, &mut view, size, click(on(&shown, "Plan with chief")));
        let shown = settled(&ctx, &mut world, &mut client, &mut view, size);
        client.tickets.extra = "Keep the public API stable".into();
        drawn(&ctx, &mut world, &mut client, &mut view, size, click(on(&shown, "Plan with chief ⏎")));
        settled(&ctx, &mut world, &mut client, &mut view, size);
        assert!(world.host.host_commands.iter().any(|command| matches!(command,
            HostAction::Tickets { ticket, .. } if matches!(ticket.as_ref(), TicketAction::Plan { extra, mode: atomics_core::tickets::TicketMode::Board, .. }
                if extra == "Keep the public API stable"))), "{:?}", world.host.host_commands);
        assert!(!client.tickets.dialog);
        if size == PHONE {
            let shown = settled(&ctx, &mut world, &mut client, &mut view, size);
            drawn(&ctx, &mut world, &mut client, &mut view, size, click(button(&shown, "×")));
            let shown = settled(&ctx, &mut world, &mut client, &mut view, size);
            assert!(!has(&shown, "Open in browser"), "the phone can close the reader: {shown:?}");
        }
    }
}

#[test]
fn a_second_ticket_client_keeps_its_query_read_and_history_and_older_hosts_keep_their_frame() {
    let (ctx, mut world, mut client, mut view) = live_with(fake_host::ticket_reader());
    view.desk.panel = PanelMode::Tickets;
    view.desk.diff_open = true;
    client.tickets.query = "my own query".into();
    client.send(Command::OpenTicket(fake_host::ticket_card("ENG-123").link));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(has(&shown, "Fix ticket ENG-123"));
    let mut second = Client::default();
    second.send(Command::OpenTicket(fake_host::ticket_card("ENG-124").link));
    let mut second_view = View::default();
    settled(&ctx, &mut world, &mut second, &mut second_view, WIDE);
    settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert_eq!(client.tickets.query, "my own query");
    assert_eq!(client.tickets.read.as_ref().unwrap().link.label(), "ENG-123");
    assert_eq!(second.tickets.read.as_ref().unwrap().link.label(), "ENG-124");
    assert!(client.tickets.crumbs.is_empty());
    let (ctx, mut world, mut client, mut view) = live();
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(!has(&shown, "TICKETS") && !has(&shown, "Tickets"));
}

#[test]
fn a_late_ticket_read_cannot_reopen_find_after_the_client_goes_back() {
    let (ctx, mut world, mut client, mut view) = live_with(fake_host::ticket_reader());
    client.send(Command::OpenTicket(fake_host::ticket_card("ENG-123").link));
    sized(&ctx, &mut world, &mut client, &mut view, WIDE, vec![]);
    assert!(client.tickets.read.is_some());
    // The host has answered, but the client has not consumed its replies yet.
    client.tickets.show_find(false);
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(client.tickets.read.is_none());
    assert!(has(&shown, "Search"));
}

fn press(key: egui::Key, modifiers: egui::Modifiers) -> Vec<egui::Event> {
    let event = |pressed| egui::Event::Key { key, physical_key: Some(key), pressed, repeat: false, modifiers };
    vec![event(true), event(false)]
}

fn text(text: &str) -> Vec<egui::Event> {
    vec![egui::Event::Text(text.into())]
}

fn query_focused(ctx: &egui::Context) -> bool {
    ctx.memory(|m| m.has_focus(egui::Id::NULL.with("tickets-query")))
}

#[test]
fn opening_tickets_with_a_keyboard_takes_it_to_the_search_field_and_its_arrows_stay_there() {
    use egui::{Key, Modifiers};
    let (ctx, mut world, mut client, mut view) = live_with(fake_host::ticket_reader());
    client.send(Command::ToggleView(PanelMode::Tickets));
    settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(query_focused(&ctx), "the panel opens with the keyboard in its search field");
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, text("ab"));
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, press(Key::ArrowLeft, Modifiers::NONE));
    assert!(query_focused(&ctx), "← stays in the field");
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, text("X"));
    assert_eq!(client.tickets.query, "aXb");

    // A phone's keyboard stays down until its field is tapped.
    let (ctx, mut world, mut client, mut view) = live_with(fake_host::ticket_reader());
    settled(&ctx, &mut world, &mut client, &mut view, PHONE);
    client.send(Command::ToggleView(PanelMode::Tickets));
    settled(&ctx, &mut world, &mut client, &mut view, PHONE);
    assert!(view.desk.panel == PanelMode::Tickets && view.desk.diff_open);
    assert!(!query_focused(&ctx));
}

#[test]
fn the_ticket_and_its_plan_dialog_take_their_own_keys() {
    use atomics_core::ticket_ui::TicketAction;
    use egui::{Key, Modifiers};
    let (ctx, mut world, mut client, mut view) = live_with(fake_host::ticket_reader());
    view.desk.panel = PanelMode::Tickets;
    view.desk.diff_open = true;
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(on(&shown, "ENG-123")));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert_eq!(client.tickets.read.as_ref().unwrap().link.label(), "ENG-123");
    assert!(ctx.memory(|m| m.has_focus(atomics_ui::panel_nav::focus_id())), "an open ticket has the keys");

    // Escape in the dialog is the dialog's: the ticket stays, and has the keys again.
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(on(&shown, "Plan with chief")));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    let label = on(&shown, "Extra instructions");
    assert!(
        (label.x - WIDE.0 / 2.0).abs() < 240.0 && (label.y - WIDE.1 / 2.0).abs() < 120.0,
        "the dialog is in the middle: {label:?}"
    );
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, text("draft"));
    assert_eq!(client.tickets.extra, "draft", "the field has the keyboard");
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, press(Key::Escape, Modifiers::NONE));
    assert!(!client.tickets.dialog && client.tickets.read.is_some());
    assert!(ctx.memory(|m| m.has_focus(atomics_ui::panel_nav::focus_id())));

    // Opened again it is a new draft, and one Return plans once.
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(on(&shown, "Plan with chief")));
    settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert_eq!(client.tickets.extra, "");
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, text("keep"));
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, press(Key::Enter, Modifiers::NONE));
    settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    let plans = world.host.host_commands.iter().filter(|command| {
        matches!(command, HostAction::Tickets { ticket, .. }
            if matches!(ticket.as_ref(), TicketAction::Plan { extra, .. } if extra == "keep"))
    });
    assert_eq!(plans.count(), 1, "{:?}", world.host.host_commands);
    assert!(!client.tickets.dialog);
    assert!(client.tickets.read.is_some());

    // Escape in the ticket: back to the list, with it selected.
    client.tickets.selected = None;
    ctx.memory_mut(|m| m.request_focus(atomics_ui::panel_nav::focus_id()));
    settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, press(Key::Escape, Modifiers::NONE));
    assert!(client.tickets.read.is_none());
    assert_eq!(client.tickets.selected, Some(0));
}

#[test]
fn escape_closes_the_window_on_top_and_a_menu_in_it_first() {
    use egui::{Key, Modifiers};
    let (ctx, mut world, mut client, mut view) = live_with(fake_host::management());
    client.management.settings = true;
    settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    client.send(Command::PickProject);
    settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(client.management.project && client.management.settings);
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, press(Key::Escape, Modifiers::NONE));
    assert!(!client.management.project, "the picker first");
    assert!(client.management.settings, "one window for each press");
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, press(Key::Escape, Modifiers::NONE));
    assert!(!client.management.settings);

    client.management.settings = true;
    settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    egui::Popup::open_id(&ctx, egui::Id::NULL.with("a menu"));
    assert!(egui::Popup::is_any_open(&ctx));
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, press(Key::Escape, Modifiers::NONE));
    assert!(client.management.settings, "a menu inside the window takes Escape first");
}

#[test]
fn the_ticket_reader_draws_headings_link_status_the_update_and_keeps_off_the_edge() {
    for size in [WIDE, PHONE] {
        let (ctx, mut world, mut client, mut view) = live_with(fake_host::ticket_reader());
        view.desk.panel = PanelMode::Tickets;
        view.desk.diff_open = true;
        settled(&ctx, &mut world, &mut client, &mut view, size);
        client.send(Command::OpenTicket(fake_host::ticket_card("ENG-123").link));
        let shown = settled(&ctx, &mut world, &mut client, &mut view, size);
        let at = |label: &str| shown.iter().find(|(text, _)| text.starts_with(label)).map(|(_, rect)| *rect);
        let at = |label: &str| at(label).unwrap_or_else(|| panic!("{label} is not drawn on {size:?}: {shown:?}"));
        assert!(
            at("Description").height() > at("Read this ticket").height() * 1.3,
            "a heading stands out from its text on {size:?}: {shown:?}"
        );
        assert!(has(&shown, "Fix the parser · Merged · Succeeded"), "the link's status on {size:?}: {shown:?}");
        assert!(shown.iter().any(|(text, _)| text.contains("updated ")), "the last update on {size:?}: {shown:?}");
        assert!(has(&shown, "[Todo]"), "the state on {size:?}: {shown:?}");
        assert!(at("Description").left() >= at("Fix ticket ENG-123").left() + 8.0, "sections are set in: {shown:?}");
        if size == PHONE {
            assert!(at("Fix ticket ENG-123").left() >= 10.0, "off the screen's edge: {shown:?}");
        }
    }
}

#[test]
fn the_ticket_search_asks_for_a_query_before_any_search() {
    for size in [WIDE, PHONE] {
        let mut host = fake_host::ticket_reader();
        host.board.host.tickets.as_mut().unwrap().views.clear();
        let (ctx, mut world, mut client, mut view) = live_with(host);
        client.send(Command::ToggleView(PanelMode::Tickets));
        let shown = settled(&ctx, &mut world, &mut client, &mut view, size);
        assert!(has(&shown, "Type to search."), "{size:?}: {shown:?}");
        assert!(!has(&shown, "0 tickets"), "{size:?}: {shown:?}");
    }
}

#[test]
fn focus_moved_on_a_frame_with_no_input_asks_for_the_frame_that_settles_it() {
    let (ctx, mut world, mut client, mut view) = live_with(fake_host::ticket_reader());
    view.desk.panel = PanelMode::Tickets;
    view.desk.diff_open = true;
    settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(!query_focused(&ctx));

    client.tickets.take_keyboard();
    view.now_ms += 16.0;
    let input = egui::RawInput {
        screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(WIDE.0, WIDE.1))),
        time: Some(view.now_ms / 1000.0),
        ..egui::RawInput::default()
    };
    let output = ctx.run_ui(input, |ui| draw(ui, &mut world.driver, &mut client, &mut view));
    assert!(query_focused(&ctx));
    let asked = output.viewport_output.get(&egui::ViewportId::ROOT).is_some_and(|v| v.repaint_delay.is_zero());
    output.drop_without_applying_deltas();
    assert!(asked, "the field's lock on its own keys takes hold on the next frame, which no input will draw");
}

// ── The keys every client takes the same way (`atomics_ui::window_keys`) ─────────────────────────────────────────

const CHORD: egui::Modifiers = if cfg!(target_os = "macos") {
    egui::Modifiers::MAC_CMD.plus(egui::Modifiers::COMMAND)
} else {
    egui::Modifiers::CTRL.plus(egui::Modifiers::COMMAND)
};

/// A host with three agents on the All tab: `s0` and `s2` outside plans, each with a worktree and a diff of its own,
/// and `s1` on its plan's task. So the sidebar lists `s1` first, under its plan, though Ctrl+1 is `s0`.
fn agents() -> fake_host::FakeHost {
    let mut host = fake_host::working();
    for (id, root, file) in [("s0", "/w/zero", "src/zero.rs"), ("s2", "/w/two", "src/two.rs")] {
        let base = host.board.sessions.iter().find(|s| s.id == "s1").expect("the agent").clone();
        host.board.sessions.push(atomics_core::projection::SessionInfo {
            status_hint: None,
            previews: Vec::new(),
            id: id.into(),
            title: format!("Agent {id}"),
            task: None,
            worktree: Some(root.into()),
            branch: Some(format!("atomics/{id}")),
            cwd: root.into(),
            ..base
        });
        host.terminals.insert(id.into(), fake_host::FakeTerminal::new(80, 12, "$ "));
        let mut diff = host.board.diffs[0].clone();
        diff.worktree = root.into();
        diff.files.truncate(1);
        diff.files[0].old_path = Some(file.into());
        diff.files[0].new_path = Some(file.into());
        host.board.diffs.push(diff);
        host.files.insert((root.into(), file.into()), fake_host::file_diff(file, 6));
    }
    host
}

/// [`agents`] on the All tab of a window `size` large, with the keyboard in the first agent's terminal.
fn at_a_terminal(host: fake_host::FakeHost, size: (f32, f32)) -> (egui::Context, World, Client, View) {
    let (ctx, mut world, mut client, mut view) = live_with(host);
    client.send(Command::SetView(None));
    settled(&ctx, &mut world, &mut client, &mut view, size);
    if !view.compact {
        view.term.inputs.push(term_pane::TermInput::Focus(true));
        settled(&ctx, &mut world, &mut client, &mut view, size);
        assert!(view.term.typing(), "the terminal has the keyboard");
    }
    (ctx, world, client, view)
}

fn typed_in(world: &World, session: &str) -> String {
    world.host.terminals[session].typed.clone()
}

fn no_bytes(world: &World) {
    for (id, terminal) in &world.host.terminals {
        assert_eq!(terminal.typed, "", "{id} got keys");
    }
}

/// What the overlay forwards for a key pressed while it has the keyboard, and a frame.
fn forwarded(
    ctx: &egui::Context,
    world: &mut World,
    client: &mut Client,
    view: &mut View,
    name: &str,
    mods: egui::Modifiers,
) {
    view.term.inputs.push(term_pane::TermInput::Key { name: name.into(), mods });
    let size = if view.compact { PHONE } else { WIDE };
    sized(ctx, world, client, view, size, Vec::new());
}

fn panel_has_the_keys(ctx: &egui::Context) -> bool {
    ctx.memory(|m| m.has_focus(atomics_ui::panel_nav::focus_id()))
}

fn focused_file(client: &Client, root: &str) -> Option<String> {
    client.diff_views.get(Path::new(root)).and_then(|state| state.focused.clone())
}

fn diff_asked(world: &World, root: &str) -> bool {
    world.sent().iter().any(|m| matches!(m, Message::DiffGet { worktree, .. } if worktree == root))
}

#[test]
fn ctrl_n_from_a_terminal_shows_the_nth_agents_diff_and_no_byte_reaches_a_terminal() {
    let (ctx, mut world, mut client, mut view) = at_a_terminal(agents(), WIDE);
    let (ctx, world, client, view) = (&ctx, &mut world, &mut client, &mut view);
    forwarded(ctx, world, client, view, "3", CHORD);
    assert_eq!(view.desk.active.as_deref(), Some("s2"), "the third of s0, s1 and s2");
    assert_eq!(view.desk.panel, PanelMode::Diff);
    assert!(view.desk.diff_open);
    assert_eq!(view.desk.diff_target(&world.driver.remote).as_deref(), Some(Path::new("/w/two")));
    assert!(panel_has_the_keys(ctx), "the diff holds the keyboard");
    assert!(!view.term.typing() && !view.term.focus_next, "and the input does not");
    sized(ctx, world, client, view, WIDE, Vec::new());
    assert!(diff_asked(world, "/w/two"), "its diff against main is fetched");
    no_bytes(world);

    // From the panel too, and through the canvas, as a page's keys arrive with the input elsewhere.
    sized(ctx, world, client, view, WIDE, press(egui::Key::Num1, CHORD));
    assert_eq!(view.desk.active.as_deref(), Some("s0"));
    assert!(panel_has_the_keys(ctx));

    // Past the last agent nothing changes.
    sized(ctx, world, client, view, WIDE, press(egui::Key::Num9, CHORD));
    assert_eq!(view.desk.active.as_deref(), Some("s0"));
    no_bytes(world);
}

#[test]
fn the_approval_banner_takes_what_it_holds_and_the_terminal_the_rest() {
    let top_of = |shown: &[(String, Rect)], label: &str| shown.iter().find(|(text, _)| text == label).map(|(_, r)| *r);
    let (ctx, mut world, mut client, mut view) = live();
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    let reason = top_of(&shown, "Run the tests").expect("the request's reason");
    let prompt = top_of(&shown, "$").expect("the terminal");
    assert!((reason.bottom()..reason.bottom() + 40.0).contains(&prompt.top()), "no dead space: {reason:?} {prompt:?}");

    // A long request keeps to the banner's limit, its buttons in reach, and scrolls.
    let mut host = fake_host::host();
    host.board.approvals[0].reason = Some(vec!["A very long reason"; 60].join("\n"));
    let (ctx, mut world, mut client, mut view) = live_with(host);
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    let asked = top_of(&shown, "Permission requested").expect("the banner");
    let prompt = top_of(&shown, "$").expect("the terminal");
    assert!(prompt.top() - asked.top() <= 230.0, "the terminal keeps its room: {asked:?} {prompt:?}");
    assert!(top_of(&shown, "Allow").is_some_and(|allow| allow.bottom() < prompt.top()), "{shown:?}");
}

#[test]
fn ctrl_n_works_with_the_boards_dropdown_open_and_after_using_it() {
    let (ctx, mut world, mut client, mut view) = at_a_terminal(agents(), WIDE);
    let (ctx, world, client, view) = (&ctx, &mut world, &mut client, &mut view);
    let shown = settled(ctx, world, client, view, WIDE);

    // Open, from a terminal: the chord picks the agent, the menu goes, and the diff has the keyboard.
    drawn(ctx, world, client, view, WIDE, click(on_bar(&shown, "Boards")));
    let menu = settled(ctx, world, client, view, WIDE);
    assert!(egui::Popup::is_any_open(ctx) && has(&menu, "NEEDS YOU · 1"), "{menu:?}");
    forwarded(ctx, world, client, view, "3", CHORD);
    assert_eq!(view.desk.active.as_deref(), Some("s2"));
    assert_eq!(view.desk.panel, PanelMode::Diff);
    assert!(panel_has_the_keys(ctx), "the diff holds the keyboard");
    assert!(!egui::Popup::is_any_open(ctx), "and no menu covers it");
    no_bytes(world);

    // Open again, through the canvas: past the last agent nothing moves, not even the menu.
    let shown = settled(ctx, world, client, view, WIDE);
    drawn(ctx, world, client, view, WIDE, click(on_bar(&shown, "Boards")));
    settled(ctx, world, client, view, WIDE);
    sized(ctx, world, client, view, WIDE, press(egui::Key::Num9, CHORD));
    assert_eq!(view.desk.active.as_deref(), Some("s2"));
    assert!(egui::Popup::is_any_open(ctx));

    // After using it: a board picked from the menu is a plan's tab, whose first agent is Ctrl+1.
    let menu = settled(ctx, world, client, view, WIDE);
    let row = menu.iter().rfind(|(text, _)| text == "Parse faster").expect("the board's row").1.center();
    drawn(ctx, world, client, view, WIDE, click(row));
    let shown = settled(ctx, world, client, view, WIDE);
    assert!(view.desk.plan_view && !egui::Popup::is_any_open(ctx));
    assert_eq!(view.desk.panel, PanelMode::Plan, "a row shows its board, though the panel was on the diff");
    assert!(view.desk.diff_open && has(&shown, "PLAN") && has(&shown, "Dispatch ready"), "{shown:?}");
    sized(ctx, world, client, view, WIDE, press(egui::Key::Num1, CHORD));
    assert_eq!(view.desk.active.as_deref(), Some("s1"), "the plan's only agent");
    assert_eq!(view.desk.panel, PanelMode::Diff);
    assert!(panel_has_the_keys(ctx));
    no_bytes(world);
}

#[test]
fn the_boards_dropdown_counts_what_waits_lists_it_first_and_keeps_every_boards_commands() {
    use atomics_core::plan::PlanStatus;

    let mut host = fake_host::working();
    for (id, goal, status) in [
        ("p2", "Another open plan", PlanStatus::Open),
        ("p3", "Not approved yet", PlanStatus::Open),
        ("p4", "A finished plan", PlanStatus::Completed),
    ] {
        let mut plan = fake_host::closed_plan(id, status, goal);
        plan.approved = id != "p3";
        plan.tasks = host.board.plans[0].tasks[..1].to_vec();
        plan.tasks[0].session = None;
        plan.digest = format!("digest-{id}");
        host.board.plans.push(plan);
    }
    let (ctx, mut world, mut client, mut view) = live_with(host);
    let (ctx, world, client, view) = (&ctx, &mut world, &mut client, &mut view);
    let shown = settled(ctx, world, client, view, WIDE);

    // The button names the board on screen and counts the two that wait; finished boards are out of the bar.
    assert_eq!(view.desk.plan.as_deref(), Some("p1"));
    let button = on_bar(&shown, "Parse faster");
    let beside =
        |text: &str, rect: &Rect| text == "2" && rect.bottom() <= 34.0 && (button.x - rect.right()).abs() < 60.0;
    assert!(shown.iter().any(|(text, rect)| beside(text, rect)), "the count comes before the name: {shown:?}");
    assert!(!shown.iter().any(|(text, rect)| text.contains("A finished plan") && rect.bottom() <= 34.0), "{shown:?}");

    // The ones that wait first, under a heading of their own, then the others, then the done ones.
    drawn(ctx, world, client, view, WIDE, click(button));
    let menu = settled(ctx, world, client, view, WIDE);
    let y = |label: &str| {
        menu.iter().rfind(|(text, _)| text == label).unwrap_or_else(|| panic!("{label}: {menu:?}")).1.top()
    };
    let order = [
        "NEEDS YOU · 2",
        "Parse faster",
        "Not approved yet",
        "ACTIVE · 1",
        "Another open plan",
        "DONE · 1",
        "A finished plan",
    ];
    assert!(order.windows(2).all(|pair| y(pair[0]) < y(pair[1])), "{order:?}: {menu:?}");
    assert!(!has(&menu, "History"), "nothing is archived: {menu:?}");
    for (name, state) in
        [("Parse faster", "needs you"), ("Not approved yet", "needs approval"), ("Another open plan", "idle")]
    {
        assert!((y(name) - y(state)).abs() < 3.0, "{name} says {state}: {menu:?}");
    }

    // A row shows its board, whose button approves it.
    let row = menu.iter().rfind(|(text, _)| text == "Not approved yet").unwrap().1.center();
    drawn(ctx, world, client, view, WIDE, click(row));
    let shown = settled(ctx, world, client, view, WIDE);
    assert_eq!(view.desk.plan.as_deref(), Some("p3"));
    assert!(!egui::Popup::is_any_open(ctx), "the menu closes");
    let approve = on(&shown, "Approve plan");
    drawn(ctx, world, client, view, WIDE, click(approve));
    let approved = |world: &World| world.host.board.plans.iter().find(|plan| plan.id == "p3").unwrap().approved;
    assert!(approved(world), "the host approved it");

    // A row under the pointer offers Complete and Archive in words; an unfinished plan's asks first.
    let shown = settled(ctx, world, client, view, WIDE);
    drawn(ctx, world, client, view, WIDE, click(on_bar(&shown, "Not approved yet")));
    let menu = settled(ctx, world, client, view, WIDE);
    let row = menu.iter().rfind(|(text, _)| text == "Another open plan").unwrap().1;
    drawn(ctx, world, client, view, WIDE, vec![egui::Event::PointerMoved(row.center())]);
    let menu = settled(ctx, world, client, view, WIDE);
    let archive = menu
        .iter()
        .rfind(|(text, rect)| text == "Archive" && (rect.center().y - row.center().y).abs() < 3.0)
        .unwrap()
        .1;
    drawn(ctx, world, client, view, WIDE, click(archive.center()));
    let shown = settled(ctx, world, client, view, WIDE);
    assert!(has(&shown, "Archive “Another open plan”?"), "{shown:?}");
    assert_eq!(world.host.board.plans.iter().find(|plan| plan.id == "p2").unwrap().status, PlanStatus::Open);
    click_on(ctx, world, client, view, WIDE, "Cancel");

    // A done board's row reads its board.
    let shown = settled(ctx, world, client, view, WIDE);
    drawn(ctx, world, client, view, WIDE, click(on_bar(&shown, "Not approved yet")));
    let menu = settled(ctx, world, client, view, WIDE);
    let row = menu.iter().rfind(|(text, _)| text == "A finished plan").unwrap().1;
    assert!(
        !menu.iter().any(|(text, rect)| text == "×" && (rect.center().y - row.center().y).abs() < 3.0),
        "atomics.v1 carries no Archive from here: {menu:?}"
    );
    drawn(ctx, world, client, view, WIDE, click(row.center()));
    let shown = settled(ctx, world, client, view, WIDE);
    assert_eq!(view.desk.plan.as_deref(), Some("p4"));
    assert!(has(&shown, "Done") && !has(&shown, "Approve plan"), "{shown:?}");
    assert!(in_bar(&shown, "A finished plan"), "the button names it while it shows: {shown:?}");
}

#[test]
fn agent_digit_chords_stay_out_of_a_terminal_and_plain_ctrl_with_a_letter_reaches_it() {
    let (ctx, mut world, mut client, mut view) = at_a_terminal(fake_host::working(), WIDE);
    assert_eq!(view.term.session(), Some("s1"));
    for digit in 1..=9 {
        // Ctrl+3 would be Escape, which interrupts an agent. A digit that picks an agent takes the keyboard away, so it
        // comes back for the next.
        view.term.inputs.push(term_pane::TermInput::Focus(true));
        view.term.inputs.push(term_pane::TermInput::Key { name: digit.to_string(), mods: CHORD });
        sized(&ctx, &mut world, &mut client, &mut view, WIDE, Vec::new());
    }
    no_bytes(&world);

    view.term.inputs.push(term_pane::TermInput::Focus(true));
    sized(&ctx, &mut world, &mut client, &mut view, WIDE, Vec::new());
    view.term.inputs.push(term_pane::TermInput::Key { name: "d".into(), mods: egui::Modifiers::CTRL });
    settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert_eq!(typed_in(&world, "s1"), "\x04", "Ctrl+D is the terminal's");
    assert!(!panel_has_the_keys(&ctx));
}

#[test]
fn shift_arrows_walk_the_files_from_a_terminal_and_page_keys_walk_the_hunks_in_the_diff() {
    let (ctx, mut world, mut client, mut view) = at_a_terminal(fake_host::working(), WIDE);
    let root = fake_host::WORKTREE;
    let shift = egui::Modifiers::SHIFT;
    // The page keys are the terminal's while it has the keyboard, for its programs' own scrolling.
    let (ctx, world, client, view) = (&ctx, &mut world, &mut client, &mut view);
    forwarded(ctx, world, client, view, "PageDown", egui::Modifiers::NONE);
    settled(ctx, world, client, view, WIDE);
    assert_eq!(typed_in(world, "s1"), "\x1b[6~");
    assert!(!panel_has_the_keys(ctx));

    // Shift+↓ takes it to the diff, which shows, at its first file.
    let typed_before = typed_in(world, "s1");
    forwarded(ctx, world, client, view, "ArrowDown", shift);
    settled(ctx, world, client, view, WIDE);
    assert_eq!(view.desk.panel, PanelMode::Diff);
    assert!(panel_has_the_keys(ctx), "the diff holds the keyboard");
    assert!(!view.term.typing());
    assert_eq!(view.desk.active.as_deref(), Some("s1"), "the agent stays");
    assert_eq!(focused_file(client, root).as_deref(), Some("src/a.rs"));
    sized(ctx, world, client, view, WIDE, press(egui::Key::ArrowDown, shift));
    assert_eq!(focused_file(client, root).as_deref(), Some("src/b.rs"));
    sized(ctx, world, client, view, WIDE, press(egui::Key::ArrowUp, shift));
    assert_eq!(focused_file(client, root).as_deref(), Some("src/a.rs"));

    // The page keys go on to the next file's hunk from here, and the arrows only scroll.
    sized(ctx, world, client, view, WIDE, press(egui::Key::PageDown, egui::Modifiers::NONE));
    sized(ctx, world, client, view, WIDE, press(egui::Key::PageDown, egui::Modifiers::NONE));
    assert_eq!(focused_file(client, root).as_deref(), Some("src/b.rs"));
    sized(ctx, world, client, view, WIDE, press(egui::Key::PageUp, egui::Modifiers::NONE));
    assert_eq!(focused_file(client, root).as_deref(), Some("src/a.rs"));
    sized(ctx, world, client, view, WIDE, press(egui::Key::ArrowDown, egui::Modifiers::NONE));
    assert_eq!(focused_file(client, root).as_deref(), Some("src/a.rs"));
    assert!(panel_has_the_keys(ctx));
    assert_eq!(typed_in(world, "s1"), typed_before, "no walking key reached the terminal");
}

#[test]
fn shift_arrows_stay_in_a_text_box_and_an_agent_chord_leaves_it_with_its_text() {
    let (ctx, mut world, mut client, mut view) = at_a_terminal(agents(), WIDE);
    client.focus_steer = true;
    client.steer_text = "half a thought".into();
    settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(ctx.text_edit_focused(), "the steer bar has the keyboard");
    let panel = view.desk.panel;
    sized(&ctx, &mut world, &mut client, &mut view, WIDE, press(egui::Key::ArrowDown, egui::Modifiers::SHIFT));
    assert_eq!(view.desk.panel, panel, "it stays with the text box");
    assert!(!panel_has_the_keys(&ctx));

    sized(&ctx, &mut world, &mut client, &mut view, WIDE, press(egui::Key::Num3, CHORD));
    assert_eq!(view.desk.active.as_deref(), Some("s2"));
    assert_eq!(view.desk.panel, PanelMode::Diff);
    assert_eq!(client.steer_text, "half a thought");
    assert!(panel_has_the_keys(&ctx));
    no_bytes(&world);
}

#[test]
fn typing_or_escape_in_the_diff_hands_the_keyboard_back_to_the_agents_terminal() {
    let (ctx, mut world, mut client, mut view) = at_a_terminal(agents(), WIDE);
    let (ctx, world, client, view) = (&ctx, &mut world, &mut client, &mut view);
    forwarded(ctx, world, client, view, "3", CHORD);
    settled(ctx, world, client, view, WIDE);
    assert!(panel_has_the_keys(ctx));
    no_bytes(world);

    // The first key goes to the terminal, and the input takes the keyboard for the next.
    sized(ctx, world, client, view, WIDE, vec![egui::Event::Text("y".into())]);
    assert!(!panel_has_the_keys(ctx), "the panel let go");
    assert!(view.term.overlay.focus, "the input takes the keyboard");
    settled(ctx, world, client, view, WIDE);
    assert_eq!(typed_in(world, "s2"), "y", "the key that moved the keyboard is not lost");
    assert_eq!(typed_in(world, "s1"), "");

    // Escape goes back the same way, and reaches no terminal: an agent would take it for an interrupt.
    view.term.inputs.push(term_pane::TermInput::Focus(false));
    sized(ctx, world, client, view, WIDE, press(egui::Key::Num2, CHORD));
    settled(ctx, world, client, view, WIDE);
    assert!(panel_has_the_keys(ctx));
    sized(ctx, world, client, view, WIDE, press(egui::Key::Escape, egui::Modifiers::NONE));
    assert!(view.term.overlay.focus);
    assert!(!panel_has_the_keys(ctx));
    settled(ctx, world, client, view, WIDE);
    assert_eq!(typed_in(world, "s1"), "");
}

#[test]
fn a_viewer_moves_around_with_the_keys_and_types_nothing() {
    let (ctx, mut world, mut client, mut view) = viewing(agents());
    client.send(Command::SetView(None));
    settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    sized(&ctx, &mut world, &mut client, &mut view, WIDE, press(egui::Key::Num3, CHORD));
    assert_eq!(view.desk.active.as_deref(), Some("s2"));
    settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    sized(&ctx, &mut world, &mut client, &mut view, WIDE, vec![egui::Event::Text("y".into())]);
    settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    no_bytes(&world);
    assert!(!view.term.overlay.focus);
}

#[test]
fn with_tickets_open_the_reader_follows_the_agent_and_no_diff_comes_up() {
    let mut host = fake_host::ticket_reader();
    host.board.plans[0].tasks[1].session = Some("s2".into());
    host.board.plans[0].tasks[1].ticket = Some("ENG-42".into());
    let base = host.board.sessions.iter().find(|s| s.id == "s1").expect("the agent").clone();
    host.board.sessions.push(atomics_core::projection::SessionInfo { id: "s2".into(), ..base });
    host.terminals.insert("s2".into(), fake_host::FakeTerminal::new(80, 12, "$ "));
    let (ctx, mut world, mut client, mut view) = live_with(host);
    client.send(Command::SetView(None));
    client.send(Command::ToggleView(PanelMode::Tickets));
    settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(client.tickets.active(), "the reader shows");
    let link = |key: &str| atomics_core::tickets::TicketLink {
        system: "tracker".into(),
        id: key.into(),
        key: Some(key.into()),
        ..Default::default()
    };
    // Find stays in Find.
    sized(&ctx, &mut world, &mut client, &mut view, WIDE, press(egui::Key::Num2, CHORD));
    assert_eq!(view.desk.active.as_deref(), Some("s2"));
    assert!(client.tickets.read.is_none());
    assert_eq!(view.desk.panel, PanelMode::Tickets, "open Tickets keeps its place");

    client.tickets.open(link("OTHER-1"), false, 0.0, &mut client.commands);
    settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    fn reads(client: &Client) -> Option<String> {
        client.tickets.read.as_ref().map(|read| read.link.label().to_string())
    }
    sized(&ctx, &mut world, &mut client, &mut view, WIDE, press(egui::Key::Num1, CHORD));
    assert_eq!(view.desk.active.as_deref(), Some("s1"));
    assert_eq!(reads(&client).as_deref(), Some("ENG-41"), "the reader follows the agent");
    sized(&ctx, &mut world, &mut client, &mut view, WIDE, press(egui::Key::Num2, CHORD));
    assert_eq!(reads(&client).as_deref(), Some("ENG-42"));
    assert_eq!(view.desk.panel, PanelMode::Tickets, "no diff comes up");
    assert!(panel_has_the_keys(&ctx), "the panel has the keys");
    no_bytes(&world);
}

#[test]
fn in_editor_mode_the_nth_agents_editor_takes_the_keyboard() {
    let mut host = fake_host::panels_host();
    let base = host.board.sessions.iter().find(|s| s.id == "s1").expect("the agent").clone();
    host.board.sessions.push(atomics_core::projection::SessionInfo {
        status_hint: None,
        previews: Vec::new(),
        id: "s2".into(),
        task: None,
        worktree: Some("/w/two".into()),
        cwd: "/w/two".into(),
        ..base
    });
    host.terminals.insert("s2".into(), fake_host::FakeTerminal::new(80, 12, "$ "));
    let (ctx, mut world, mut client, mut view) = at_a_terminal(host, WIDE);
    client.send(Command::Edit { root: fake_host::WORKTREE.into(), path: None, line: None });
    settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert_eq!(view.desk.panel, PanelMode::Editor);
    let asked = |world: &World, root: &str| {
        world.sent().iter().any(|m| {
            matches!(m, Message::HostCommand(c)
                if matches!(&c.action, HostAction::Edit { root: r, .. } if r == root))
        })
    };

    // The second agent's editor starts on demand, and the keyboard goes there, not to the panel.
    view.term.inputs.push(term_pane::TermInput::Key { name: "2".into(), mods: CHORD });
    sized(&ctx, &mut world, &mut client, &mut view, WIDE, Vec::new());
    assert_eq!(view.desk.active.as_deref(), Some("s2"));
    assert_eq!(view.desk.panel, PanelMode::Editor, "it stays in the editor");
    assert!(asked(&world, "/w/two"), "its editor starts");
    assert!(!panel_has_the_keys(&ctx));
    assert!(view.term.overlay.focus || view.term.focus_next, "typing goes to the editor");
    no_bytes(&world);

    // An editor that runs keeps Shift with the arrows, to select text.
    view.term.overlay.editor = true;
    view.term.inputs.push(term_pane::TermInput::Key { name: "ArrowDown".into(), mods: egui::Modifiers::SHIFT });
    assert!(view.term.window_keys(ctx.os()).is_empty(), "the editor keeps it");
    assert_eq!(view.term.inputs.len(), 1);
    view.term.inputs.clear();
    view.term.inputs.push(term_pane::TermInput::Key { name: "1".into(), mods: CHORD });
    assert_eq!(view.term.window_keys(ctx.os()).len(), 1, "an agent chord leaves it");
}

#[test]
fn a_phone_with_a_keyboard_takes_the_same_keys_where_it_has_the_agents() {
    let (ctx, mut world, mut client, mut view) = at_a_terminal(agents(), PHONE);
    view.tab = Tab::Agents;
    let shown = settled(&ctx, &mut world, &mut client, &mut view, PHONE);
    assert!(has(&shown, "Agent s0"), "{shown:?}");

    // Ctrl+3: the third of every agent, on the Diffs pane.
    sized(&ctx, &mut world, &mut client, &mut view, PHONE, press(egui::Key::Num3, CHORD));
    assert_eq!(view.tab, Tab::Diffs);
    assert_eq!(view.diff.as_deref(), Some(Path::new("/w/two")));
    assert_eq!(view.desk.active.as_deref(), Some("s2"));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, PHONE);
    assert!(has(&shown, "src/two.rs"), "{shown:?}");

    // Shift+↓ walks the diff on screen, and no key does anything else.
    sized(&ctx, &mut world, &mut client, &mut view, PHONE, press(egui::Key::ArrowDown, egui::Modifiers::SHIFT));
    assert_eq!(focused_file(&client, "/w/two").as_deref(), Some("src/two.rs"));
    assert_eq!(view.tab, Tab::Diffs);
    sized(&ctx, &mut world, &mut client, &mut view, PHONE, vec![egui::Event::Text("y".into())]);
    sized(&ctx, &mut world, &mut client, &mut view, PHONE, press(egui::Key::Escape, egui::Modifiers::NONE));
    assert_eq!(view.tab, Tab::Diffs, "a phone keeps its panes");
    no_bytes(&world);

    // From the terminal's pane, Shift+↓ goes to the worktree of the agent it shows.
    view.tab = Tab::Terminal;
    settled(&ctx, &mut world, &mut client, &mut view, PHONE);
    client.send(Command::Activate { session: "s0".into(), open_diff: false });
    settled(&ctx, &mut world, &mut client, &mut view, PHONE);
    view.tab = Tab::Terminal;
    settled(&ctx, &mut world, &mut client, &mut view, PHONE);
    sized(&ctx, &mut world, &mut client, &mut view, PHONE, press(egui::Key::ArrowDown, egui::Modifiers::SHIFT));
    assert_eq!(view.tab, Tab::Diffs);
    assert_eq!(view.diff.as_deref(), Some(Path::new("/w/zero")));
    settled(&ctx, &mut world, &mut client, &mut view, PHONE);
}

#[test]
fn a_window_with_no_room_for_the_diff_and_the_terminal_gives_the_terminal_back_by_closing_the_diff() {
    // Wide layout, small: the diff covers the terminals.
    const SMALL: (f32, f32) = (640.0, 300.0);
    let (ctx, mut world, mut client, mut view) = live_with(agents());
    client.send(Command::SetView(None));
    settled(&ctx, &mut world, &mut client, &mut view, SMALL);
    sized(&ctx, &mut world, &mut client, &mut view, SMALL, press(egui::Key::Num3, CHORD));
    settled(&ctx, &mut world, &mut client, &mut view, SMALL);
    assert_eq!(view.desk.active.as_deref(), Some("s2"));
    assert!(view.desk.diff_open);
    if view.desk.diff_fills {
        assert!(panel_has_the_keys(&ctx));
        sized(&ctx, &mut world, &mut client, &mut view, SMALL, press(egui::Key::Escape, egui::Modifiers::NONE));
        assert!(!view.desk.diff_open, "or the terminal would not show");
        assert!(!panel_has_the_keys(&ctx));
    }
    settled(&ctx, &mut world, &mut client, &mut view, SMALL);
    no_bytes(&world);
}

#[test]
fn a_rows_number_is_the_key_that_goes_to_it_though_the_groups_order_it_differently() {
    let (ctx, mut world, mut client, mut view) = live_with(agents());
    client.send(Command::SetView(None));
    // AGENTS, under BOARDS in the wide sidebar, opens folded; this window opened it.
    client.folds.agents = true;
    let shown = settled(&ctx, &mut world, &mut client, &mut view, BOARD);
    // The AGENTS rows, in the sidebar under BOARDS.
    let row_of = |title: &str| {
        let found = shown.iter().rfind(|(text, rect)| text.starts_with(title) && rect.left() < 260.0);
        found.unwrap_or_else(|| panic!("{title} is not drawn: {shown:?}")).1.center()
    };
    let number_by = |row: egui::Pos2| {
        shown
            .iter()
            .filter(|(text, rect)| {
                text.len() == 1
                    && text.chars().all(|c| c.is_ascii_digit())
                    && rect.left() < row.x
                    && (rect.center().y - row.y).abs() < 28.0
            })
            .map(|(text, rect)| (text.clone(), rect.center().x))
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(text, _)| text)
    };
    let (first, planned, last) = (row_of("Agent s0"), row_of("Fix the parser"), row_of("Agent s2"));
    assert!(planned.y < first.y, "the plan's group comes first: {shown:?}");
    assert_eq!(number_by(first).as_deref(), Some("1"), "{shown:?}");
    assert_eq!(number_by(planned).as_deref(), Some("2"));
    assert_eq!(number_by(last).as_deref(), Some("3"));

    sized(&ctx, &mut world, &mut client, &mut view, BOARD, press(egui::Key::Num1, CHORD));
    assert_eq!(view.desk.active.as_deref(), Some("s0"), "what you see is what you press");
}

#[test]
fn a_changed_files_click_scrolls_the_diff_in_place_and_keeps_the_agent() {
    let (ctx, mut world, mut client, mut view) = live_with(fake_host::working());
    settled(&ctx, &mut world, &mut client, &mut view, BOARD);
    assert_eq!(view.desk.active.as_deref(), Some("s1"));
    client.send(Command::ToggleView(PanelMode::Diff));
    settled(&ctx, &mut world, &mut client, &mut view, BOARD);
    let before = world.sent().len();
    let root = fake_host::WORKTREE;
    client.send(Command::OpenFile { root: root.into(), path: "src/b.rs".into() });
    settled(&ctx, &mut world, &mut client, &mut view, BOARD);
    assert_eq!(view.desk.active.as_deref(), Some("s1"), "the agent stays the active one");
    assert_eq!(focused_file(&client, root).as_deref(), Some("src/b.rs"));
    assert_eq!(world.sent().len(), before, "and nothing goes to the host: {:?}", &world.sent()[before..]);

    // A file of a worktree that is not on screen shows that worktree, which may be nobody's.
    client.send(Command::OpenFile { root: "/w/other".into(), path: "src/c.rs".into() });
    settled(&ctx, &mut world, &mut client, &mut view, BOARD);
    assert_eq!(view.desk.active, None);
    assert_eq!(view.desk.diff_target(&world.driver.remote).as_deref(), Some(Path::new("/w/other")));
}

#[test]
fn closing_settings_gives_the_keyboard_back_to_the_terminal() {
    let (ctx, mut world, mut client, mut view) = live_with(fake_host::management());
    settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    client.management.settings = true;
    settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    client.management.settings = false;
    sized(&ctx, &mut world, &mut client, &mut view, WIDE, Vec::new());
    assert!(client.focus_terminal.is_none());
    assert!(view.term.overlay.focus, "the input takes it back");
}

#[test]
fn agent_chords_with_a_management_window_open_keep_typed_and_pasted_text_out_of_terminals() {
    for window in ["settings", "remote", "project"] {
        let (ctx, mut world, mut client, mut view) = at_a_terminal(fake_host::management(), WIDE);
        match window {
            "settings" => client.management.settings = true,
            "remote" => client.management.remote = true,
            "project" => client.management.project = true,
            _ => unreachable!(),
        }
        settled(&ctx, &mut world, &mut client, &mut view, WIDE);
        sized(&ctx, &mut world, &mut client, &mut view, WIDE, press(egui::Key::Num1, CHORD));
        assert_eq!(view.desk.active.as_deref(), Some("s1"));
        sized(&ctx, &mut world, &mut client, &mut view, WIDE, vec![egui::Event::Text("private text".into())]);
        sized(&ctx, &mut world, &mut client, &mut view, WIDE, vec![egui::Event::Paste("private paste".into())]);
        // Even a panel that already has focus cannot hand the keyboard to a terminal behind a window.
        ctx.memory_mut(|m| m.request_focus(atomics_ui::panel_nav::focus_id()));
        sized(&ctx, &mut world, &mut client, &mut view, WIDE, vec![egui::Event::Paste("still private".into())]);
        settled(&ctx, &mut world, &mut client, &mut view, WIDE);
        no_bytes(&world);
        assert!(!view.term.typing(), "{window}");
        assert!(client.focus_terminal.is_none(), "{window}");
    }
}

#[test]
fn selecting_the_active_agent_with_a_chord_replaces_a_pull_request_with_its_diff_against_main() {
    let (ctx, mut world, mut client, mut view) = live_with(fake_host::panels_host());
    client.send(Command::SetView(None));
    client.send(Command::Activate { session: "s1".into(), open_diff: true });
    client.send(Command::SetPanel(PanelMode::Diff));
    settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    client.pr_view = Some(("pull:example/repo#7".into(), Default::default()));
    settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(client.pr_view.as_ref().unwrap().1.prepared.is_some());
    assert!(client.pr_target.is_some());
    sized(&ctx, &mut world, &mut client, &mut view, WIDE, press(egui::Key::Num1, CHORD));
    settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(client.pr_view.is_none());
    assert!(client.pr_target.is_none());
    assert_eq!(view.desk.active.as_deref(), Some("s1"));
    assert_eq!(view.desk.diff_target(&world.driver.remote).as_deref(), Some(Path::new(WORKTREE)));
    assert_eq!(view.desk.panel, PanelMode::Diff);
    assert!(diff_asked(&world, WORKTREE));
    assert!(panel_has_the_keys(&ctx));
    no_bytes(&world);
}

#[test]
fn preview_menu_lists_ports_and_records_open_and_stop_actions() {
    use atomics_core::preview::Preview;
    let mut host = fake_host::host();
    let session = host.board.sessions.iter_mut().find(|s| !s.chief).unwrap();
    session.previews = vec![
        Preview { port: 5173, path: "/demo".into(), label: "Web".into(), ..Default::default() },
        Preview { port: 8080, path: String::new(), label: "API".into(), ..Default::default() },
    ];
    let id = session.id.clone();
    let (ctx, mut world, mut client, mut view) = live_with(host);
    with_tunnels(&mut world);
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    let at = on(&shown, "Preview");
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(at));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(has(&shown, "Web · 5173"));
    assert!(has(&shown, "API · 8080"));
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(on(&shown, "Web · 5173")));
    assert!(
        matches!(world.driver.remote.take_preview_actions().as_slice(), [Command::OpenPreview { source: PreviewSource::Session(session), preview }] if session == &id && preview.port == 5173 && preview.path == "/demo")
    );
    open_session_previews(&world, &[(&id, 5173)]);
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    let inline = on(&shown, "Web · 5173");
    let menu = on(&shown, "Preview");
    assert!((inline.y - menu.y).abs() < 6.0 && inline.distance(menu) < 240.0, "{shown:?}");
    assert!(!has(&shown, "Preview ·"));
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(inline));
    assert!(
        matches!(world.driver.remote.take_preview_actions().as_slice(), [Command::OpenPreview { source: PreviewSource::Session(session), preview }] if session == &id && preview.port == 5173)
    );
    let stop = shown
        .iter()
        .find(|(text, rect)| {
            text == "Stop"
                && (rect.center().y - inline.y).abs() < 6.0
                && rect.center().x > inline.x
                && rect.center().x < menu.x
        })
        .unwrap()
        .1
        .center();
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(stop));
    assert_eq!(world.driver.remote.take_preview_actions(), vec![Command::StopPreview { port: 5173 }]);
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(on(&shown, "Preview")));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(on(&shown, "Stop port 5173")));
    assert_eq!(world.driver.remote.take_preview_actions(), vec![Command::StopPreview { port: 5173 }]);
}

#[test]
fn machine_panel_draws_resources_containers_and_only_machine_previews_at_narrow_width() {
    use atomics_core::machine::{Container, Disk, Machine, Memory, Port};
    use atomics_core::preview::Preview;
    for size in [WIDE, (320.0, 844.0)] {
        let mut host = fake_host::explorer();
        host.board.sessions[0].previews =
            vec![Preview { port: 5173, path: "/".into(), label: "Web".into(), ..Default::default() }];
        let (ctx, mut world, mut client, mut view) = live_with(host);
        client.machine_open = true;
        settled(&ctx, &mut world, &mut client, &mut view, size);
        let snapshot = Machine {
            sampled_at: 1,
            truncated: false,
            host_name: "test-host".into(),
            containers_timed_out: false,
            cores: 8,
            load: Some([1.5, 1.2, 0.9]),
            cpu_busy: Some(25.0),
            memory: Some(Memory { total: 8 << 30, available: 6 << 30 }),
            disks: vec![Disk { path: "/srv/work".into(), total: 64 << 30, free: 32 << 30, ..Disk::default() }],
            containers: Some(vec![Container {
                id: None,
                name: "web-1".into(),
                image: "app.example/web:1".into(),
                state: "running".into(),
                status: "Up 1 hour".into(),
                ports: "0.0.0.0:8080->80/tcp".into(),
                cpu_percent: Some(2.0),
                memory: Some("32MiB / 2GiB".into()),
            }]),
            ports: vec![
                Port {
                    address: "127.0.0.1".into(),
                    port: 8080,
                    pid: Some(123),
                    process: Some("web".into()),
                    previewable: true,
                    ..Default::default()
                },
                Port {
                    address: "127.0.0.1".into(),
                    port: 5173,
                    pid: Some(456),
                    session: Some(world.host.board.sessions[0].id.clone()),
                    previewable: true,
                    ..Default::default()
                },
            ],
        };
        world
            .driver
            .remote
            .receive(atomics_core::wire::Envelope::host(&world.host.epoch, Message::Machine { snapshot }));
        let mut shown = settled(&ctx, &mut world, &mut client, &mut view, size);
        for _ in 0..5 {
            let pointer = on(&shown, "Resources") + vec2(60.0, 100.0);
            shown.extend(drawn(
                &ctx,
                &mut world,
                &mut client,
                &mut view,
                size,
                vec![
                    egui::Event::PointerMoved(pointer),
                    egui::Event::MouseWheel {
                        unit: egui::MouseWheelUnit::Point,
                        phase: egui::TouchPhase::Move,
                        source: egui::MouseWheelSource::Wheel,
                        delta: vec2(0.0, -220.0),
                        modifiers: egui::Modifiers::default(),
                    },
                ],
            ));
            shown.extend(settled(&ctx, &mut world, &mut client, &mut view, size));
        }
        for label in ["Machine · test-host", "Resources", "Containers", "web-1", "Ports", "8080", "5173"] {
            assert!(has(&shown, label), "{label} missing at {size:?}: {shown:?}");
        }
        assert!(!has(&shown, "Agent previews"), "{shown:?}");
        assert!(!has(&shown, "Web · 5173"), "{shown:?}");
        // The window stays inside the screen, with horizontal table scrolling at narrow widths.
        let title = shown.iter().find(|(label, _)| label == "Resources").unwrap().1;
        assert!(title.left() >= 0.0 && title.right() <= size.0, "{title:?}");
        assert!(world.driver.remote.machine().is_some());
        client.machine_open = false;
        settled(&ctx, &mut world, &mut client, &mut view, size);
    }
}

#[test]
fn machine_opens_from_the_load_gauge_and_browser_preview_stays_disabled() {
    use atomics_core::machine::{Machine, Port};
    let (ctx, mut world, mut client, mut view) = live_with(fake_host::working());
    let shown = click_on(&ctx, &mut world, &mut client, &mut view, WIDE, "load 4.2");
    assert!(client.machine_open);
    assert!(has(&shown, "Waiting for machine data"));
    let snapshot = Machine {
        cores: 4,
        sampled_at: 1,
        ports: vec![Port {
            address: "127.0.0.1".into(),
            port: 8080,
            pid: Some(123),
            previewable: true,
            ..Default::default()
        }],
        ..Default::default()
    };
    world.driver.remote.receive(atomics_core::wire::Envelope::host(&world.host.epoch, Message::Machine { snapshot }));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(has(&shown, "Docker not available"));
    assert!(has(&shown, "Preview"));
    assert!(!world.driver.remote.can_preview());
    click_on(&ctx, &mut world, &mut client, &mut view, WIDE, "Preview");
    assert!(world.driver.remote.take_preview_actions().is_empty());
}

#[test]
fn an_unreadable_pairing_offers_try_again_instead_of_pairing() {
    use crate::driver::{DeviceReadError, Stop};
    for size in [WIDE, PHONE] {
        let mut world = World::paired(fake_host::host());
        let pairing = world.host.open_pairing();
        let data = world.boot_data(Some(&pairing));
        world.driver.message(PARENT, true, &data).unwrap();
        world.driver.take_outputs(); // Simulate the asynchronous storage read before the world answers it.
        world.driver.device_loaded(Err(DeviceReadError));
        let ctx = egui::Context::default();
        let (mut client, mut view) = (Client::default(), View::default());
        let shown = settled(&ctx, &mut world, &mut client, &mut view, size);
        assert!(has(&shown, Stop::DeviceReadFailed.message()), "{shown:?}");
        assert!(has(&shown, "Reason: could not read the stored key."), "{shown:?}");
        assert!(has(&shown, "Try again"), "{shown:?}");
        assert!(!has(&shown, "Pair again") && !has(&shown, "Pairing this browser"), "{shown:?}");
        assert!(world.dials.is_empty());
        drawn(&ctx, &mut world, &mut client, &mut view, size, click(on(&shown, "Try again")));
        assert_eq!(world.driver.status(), &Status::Live, "the retry reads the existing pairing");
    }
}

/// A host whose worktree changed eight files, of `lines` added lines each.
fn many_files(lines: u32) -> fake_host::FakeHost {
    let mut host = fake_host::working();
    let template = host.board.diffs[0].files[0].clone();
    let name = |i: usize| format!("src/f{i}.rs");
    host.board.diffs[0].files = (0..8)
        .map(|i| DiffFileSummary { old_path: Some(name(i)), new_path: Some(name(i)), ..template.clone() })
        .collect();
    for i in 0..8 {
        host.files.insert((WORKTREE.into(), name(i)), fake_host::file_diff(&name(i), lines));
    }
    host
}

/// The host's diff moves on a revision, with what `change` makes of its files.
fn diff_moves_on(world: &mut World, change: impl FnOnce(&mut Vec<DiffFileSummary>, &mut fake_host::FakeHost)) {
    let mut summary = world.host.board.diffs[0].clone();
    summary.revision += 1;
    change(&mut summary.files, &mut world.host);
    let frames = world.host.event(|cursor| Message::DiffSummary { cursor, summary });
    world.deliver(frames);
}

/// Where a click lands on the first text starting `label`.
fn on_line(shown: &[(String, Rect)], label: &str) -> egui::Pos2 {
    shown.iter().find(|(text, _)| text.starts_with(label)).unwrap_or_else(|| panic!("{label}: {shown:?}")).1.center()
}

/// That a row stands where it stood. egui rounds the top of what scrolls to a whole pixel, so a row whose index
/// changed can stand part of a pixel off.
#[track_caller]
fn stays(now: Option<f32>, then: f32, what: &str) {
    let now = now.unwrap_or_else(|| panic!("{what}: not on screen, at {then} before"));
    assert!((now - then).abs() < 1.0, "{what}: at {now}, at {then} before");
}

/// Where the first text starting `label` is drawn, from the top of the window.
fn top_of(shown: &[(String, Rect)], label: &str) -> Option<f32> {
    shown.iter().find(|(text, _)| text.starts_with(label)).map(|(_, rect)| rect.top())
}

#[test]
fn a_new_revision_keeps_the_place_at_the_nth_file_by_its_path() {
    let shift_down = || press(egui::Key::ArrowDown, egui::Modifiers::SHIFT);
    let (ctx, mut world, mut client, mut view, _) = diff_of(live_with(many_files(120)), WIDE);
    let (ctx, world, client, view) = (&ctx, &mut world, &mut client, &mut view);
    for _ in 0..5 {
        drawn(ctx, world, client, view, WIDE, shift_down());
        settled(ctx, world, client, view, WIDE);
    }
    assert_eq!(focused_file(client, WORKTREE).as_deref(), Some("src/f4.rs"));
    let shown = settled(ctx, world, client, view, WIDE);
    let header = top_of(&shown, "src/f4.rs").expect("the file at the top of the diff");
    let line = top_of(&shown, "    step(7);").expect("a line of it");

    // The file right above it grows, the body it shows comes back the same: nothing moves in any frame of the refresh.
    diff_moves_on(world, |_, host| {
        host.files.insert((WORKTREE.into(), "src/f3.rs".into()), fake_host::file_diff("src/f3.rs", 300));
    });
    for frame in 0..6 {
        let shown = drawn(ctx, world, client, view, WIDE, Vec::new());
        stays(top_of(&shown, "src/f4.rs"), header, &format!("its header, frame {frame}"));
        stays(top_of(&shown, "    step(7);"), line, &format!("its line, frame {frame}"));
    }
    assert_eq!(focused_file(client, WORKTREE).as_deref(), Some("src/f4.rs"));
    let state = &client.diff_views[Path::new(WORKTREE)];
    let lines = |path: &str| {
        let file = state.prepared.as_ref().unwrap().diff.files.iter().find(|f| f.path() == path).unwrap();
        file.hunks.iter().map(|hunk| hunk.lines.len()).sum::<usize>()
    };
    assert_eq!(lines("src/f3.rs"), 301, "the new body did arrive");

    // Shift+↓ goes on from there, and not from the first file.
    drawn(ctx, world, client, view, WIDE, shift_down());
    settled(ctx, world, client, view, WIDE);
    assert_eq!(focused_file(client, WORKTREE).as_deref(), Some("src/f5.rs"));
}

#[test]
fn a_new_revision_keeps_the_scroll_inside_an_unchanged_file() {
    use egui::{Key, Modifiers};
    let (ctx, mut world, mut client, mut view, _) = diff_of(live_with(many_files(120)), WIDE);
    let (ctx, world, client, view) = (&ctx, &mut world, &mut client, &mut view);
    for _ in 0..4 {
        drawn(ctx, world, client, view, WIDE, press(Key::ArrowDown, Modifiers::SHIFT));
        settled(ctx, world, client, view, WIDE);
    }
    for _ in 0..30 {
        drawn(ctx, world, client, view, WIDE, press(Key::ArrowDown, Modifiers::NONE));
    }
    let shown = settled(ctx, world, client, view, WIDE);
    assert_eq!(top_of(&shown, "src/f3.rs"), None, "scrolled past its header");
    let line = top_of(&shown, "    step(60);").expect("a line further down");

    diff_moves_on(world, |files, host| {
        // One file above goes, another grows.
        files.remove(0);
        host.files.insert((WORKTREE.into(), "src/f1.rs".into()), fake_host::file_diff("src/f1.rs", 30));
    });
    for frame in 0..6 {
        let shown = drawn(ctx, world, client, view, WIDE, Vec::new());
        stays(top_of(&shown, "    step(60);"), line, &format!("the line, frame {frame}"));
    }
    assert_eq!(focused_file(client, WORKTREE).as_deref(), Some("src/f3.rs"));

    // The file itself goes: the one that took its place shows, from its start.
    diff_moves_on(world, |files, _| files.retain(|f| f.new_path.as_deref() != Some("src/f3.rs")));
    let shown = settled(ctx, world, client, view, WIDE);
    let next = top_of(&shown, "src/f4.rs").expect("the next file");
    assert!(next < line, "at the top of the diff, under its header: {next}");
}

fn pointer(at: egui::Pos2, pressed: bool) -> Vec<egui::Event> {
    let button = egui::Event::PointerButton {
        pos: at,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    vec![egui::Event::PointerMoved(at), button]
}

/// The diff at its third file with the keyboard in the panel, and the frame it shows.
fn at_the_third_file() -> (egui::Context, World, Client, View, Vec<(String, Rect)>) {
    let (ctx, mut world, mut client, mut view, _) = diff_of(live_with(many_files(120)), WIDE);
    for _ in 0..3 {
        drawn(&ctx, &mut world, &mut client, &mut view, WIDE, press(egui::Key::ArrowDown, egui::Modifiers::SHIFT));
        settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    }
    assert_eq!(focused_file(&client, WORKTREE).as_deref(), Some("src/f2.rs"));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    (ctx, world, client, view, shown)
}

/// The text of a line of the fake diff, as far as it tells the lines apart.
fn step(n: u32) -> String {
    format!("    step({n});")
}

/// A person's click, its press and release some frames apart, with the frames it takes to show.
fn slow_click(
    ctx: &egui::Context,
    world: &mut World,
    client: &mut Client,
    view: &mut View,
    at: egui::Pos2,
) -> Vec<(String, Rect)> {
    drawn(ctx, world, client, view, WIDE, pointer(at, true));
    settled(ctx, world, client, view, WIDE);
    drawn(ctx, world, client, view, WIDE, pointer(at, false));
    settled(ctx, world, client, view, WIDE)
}

const COMMENT_BOX: &str = "Comment for the agent";

#[test]
fn a_click_on_a_line_leaves_it_and_what_is_above_it_where_they_are() {
    let (ctx, mut world, mut client, mut view, shown) = at_the_third_file();
    let (ctx, world, client, view) = (&ctx, &mut world, &mut client, &mut view);
    let header = top_of(&shown, "src/f2.rs").expect("the file's header");
    let line = top_of(&shown, &step(9)).expect("a line of it");
    let at = |shown: &[(String, Rect)], n: u32| on_line(shown, &step(n));

    let after = slow_click(ctx, world, client, view, at(&shown, 9));
    assert_eq!(top_of(&after, "src/f2.rs"), Some(header), "the scroll stays, to the pixel");
    assert_eq!(top_of(&after, &step(9)), Some(line), "the line stays, to the pixel");
    let row = top_of(&shown, &step(10)).unwrap() - line;
    assert_eq!(top_of(&after, COMMENT_BOX).map(|y| ((y - line) / row).round()), Some(1.0), "the box is under it");
    assert_eq!(focused_file(client, WORKTREE).as_deref(), Some("src/f2.rs"));

    // Empty, it gives way to a click further down: the line that was clicked gets the box and stays put, however
    // long the press takes.
    let target = top_of(&after, &step(20)).unwrap();
    let press = at(&after, 20);
    drawn(ctx, world, client, view, WIDE, pointer(press, true));
    for frame in 0..4 {
        let held = drawn(ctx, world, client, view, WIDE, Vec::new());
        assert_eq!(top_of(&held, &step(20)), Some(target), "nothing moves during the press: frame {frame}");
    }
    drawn(ctx, world, client, view, WIDE, pointer(press, false));
    let after = settled(ctx, world, client, view, WIDE);
    stays(top_of(&after, &step(20)), target, "the clicked line");
    assert_eq!(top_of(&after, COMMENT_BOX).map(|y| ((y - target) / row).round()), Some(1.0), "the box is under it");
    assert_eq!(after.iter().filter(|(text, _)| text.starts_with(COMMENT_BOX)).count(), 1);

    // And to a click further up: nothing above the new box moves.
    let target = top_of(&after, &step(5)).unwrap();
    let header = top_of(&after, "src/f2.rs");
    let after = slow_click(ctx, world, client, view, at(&after, 5));
    assert_eq!(top_of(&after, &step(5)), Some(target));
    assert_eq!(top_of(&after, "src/f2.rs"), header);
    assert_eq!(top_of(&after, COMMENT_BOX).map(|y| ((y - target) / row).round()), Some(1.0), "the box is under it");
}

#[test]
fn an_empty_comment_box_closes_when_the_press_elsewhere_is_over() {
    let (ctx, mut world, mut client, mut view, shown) = at_the_third_file();
    let (ctx, world, client, view) = (&ctx, &mut world, &mut client, &mut view);
    let after = slow_click(ctx, world, client, view, on_line(&shown, &step(9)));
    assert!(top_of(&after, COMMENT_BOX).is_some());
    // The file's header: what a click does there is its own.
    let empty = on_line(&after, "@@ -1,1 +1,9 @@");
    let after = slow_click(ctx, world, client, view, empty);
    assert_eq!(top_of(&after, COMMENT_BOX), None);
}

#[test]
fn ctrl_n_reaches_the_nth_agents_diff_from_a_comment_box_opened_by_a_click() {
    let (ctx, mut world, mut client, mut view) = at_a_terminal(agents(), WIDE);
    let (ctx, world, client, view) = (&ctx, &mut world, &mut client, &mut view);
    forwarded(ctx, world, client, view, "2", CHORD);
    assert_eq!(view.desk.active.as_deref(), Some("s1"));
    let shown = settled(ctx, world, client, view, WIDE);
    let after = slow_click(ctx, world, client, view, on_line(&shown, &step(2)));
    assert!(top_of(&after, COMMENT_BOX).is_some());
    assert!(!panel_has_the_keys(ctx), "the box has them");

    sized(ctx, world, client, view, WIDE, press(egui::Key::Num3, CHORD));
    assert_eq!(view.desk.active.as_deref(), Some("s2"), "the third of s0, s1 and s2");
    assert_eq!(view.desk.diff_target(&world.driver.remote).as_deref(), Some(Path::new("/w/two")));
    assert_eq!(view.desk.panel, PanelMode::Diff);
    assert!(panel_has_the_keys(ctx), "the diff holds the keyboard");
    no_bytes(world);
}

#[test]
fn a_new_title_keeps_the_place() {
    // The scroll area goes by the title, which an agent's session changes as it works.
    let (ctx, mut world, mut client, mut view, shown) = at_the_third_file();
    let (ctx, world, client, view) = (&ctx, &mut world, &mut client, &mut view);
    let line = top_of(&shown, &step(9)).expect("a line of the file");
    let header = top_of(&shown, "src/f2.rs").expect("the file's header");
    let mut session = world.host.board.sessions.iter().find(|s| s.id == "s1").expect("the agent").clone();
    session.title = "Another title".into();
    let frames = world.host.event(|cursor| Message::SessionUpsert { cursor, session });
    world.deliver(frames);
    for frame in 0..4 {
        let shown = drawn(ctx, world, client, view, WIDE, Vec::new());
        stays(top_of(&shown, "src/f2.rs"), header, &format!("its header, frame {frame}"));
        stays(top_of(&shown, &step(9)), line, &format!("its line, frame {frame}"));
    }
    assert_eq!(focused_file(client, WORKTREE).as_deref(), Some("src/f2.rs"));
}

#[test]
fn typing_a_comment_leaves_the_code_scrolled_sideways() {
    let mut host = many_files(120);
    for file in host.files.values_mut() {
        for line in &mut file.hunks[0].lines {
            line.text.push_str(&"y".repeat(300));
        }
    }
    let (ctx, mut world, mut client, mut view, _) = diff_of(live_with(host), WIDE);
    let (ctx, world, client, view) = (&ctx, &mut world, &mut client, &mut view);
    drawn(ctx, world, client, view, WIDE, press(egui::Key::ArrowDown, egui::Modifiers::SHIFT));
    let shown = settled(ctx, world, client, view, WIDE);
    let left = |shown: &[(String, Rect)]| shown.iter().find(|(text, _)| text.starts_with(&step(9))).unwrap().1.left();
    let start = left(&shown);
    // The line runs on past the window, so not the middle of its text.
    let at = egui::pos2(start + 40.0, on_line(&shown, &step(9)).y);

    let wheel = egui::Event::MouseWheel {
        unit: egui::MouseWheelUnit::Point,
        delta: vec2(-400.0, 0.0),
        phase: egui::TouchPhase::Move,
        source: egui::MouseWheelSource::Unknown,
        modifiers: egui::Modifiers::NONE,
    };
    drawn(ctx, world, client, view, WIDE, vec![egui::Event::PointerMoved(at)]);
    drawn(ctx, world, client, view, WIDE, vec![wheel]);
    for _ in 0..40 {
        drawn(ctx, world, client, view, WIDE, Vec::new());
    }
    let shown = settled(ctx, world, client, view, WIDE);
    let scrolled = left(&shown);
    assert!(scrolled < start - 100.0, "scrolled sideways: {start} to {scrolled}");

    let shown = slow_click(ctx, world, client, view, at);
    assert_eq!(left(&shown), scrolled, "the click leaves it");
    let hint = top_of(&shown, COMMENT_BOX);
    assert!(hint.is_some(), "the box is on screen: {shown:?}");
    drawn(ctx, world, client, view, WIDE, text("n"));
    for _ in 0..40 {
        drawn(ctx, world, client, view, WIDE, Vec::new());
    }
    let shown = settled(ctx, world, client, view, WIDE);
    assert!(shown.iter().any(|(drawn, _)| drawn == "n"), "the box took the text: {shown:?}");
    assert_eq!(left(&shown), scrolled, "typing leaves it");
}

#[test]
fn an_editor_that_could_not_start_says_why_in_the_clients_panel() {
    let mut host = fake_host::panels_host();
    for editor in host.board.host.editors.iter_mut().filter(|e| e.root == WORKTREE) {
        editor.running = false;
        editor.error = Some("hx is not installed on this host ([editor] command)".into());
    }
    let (ctx, mut world, mut client, mut view) = live_with(host);
    client.send(Command::SetView(None));
    client.send(Command::Activate { session: "s1".into(), open_diff: true });
    client.send(Command::SetPanel(PanelMode::Editor));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(has(&shown, "The editor could not start."), "{shown:?}");
    assert!(has(&shown, "hx is not installed on this host ([editor] command)"), "{shown:?}");
    assert!(!has(&shown, "The editor is not running."), "{shown:?}");
}

#[test]
fn client_pull_requests_open_from_terminal_chord_group_rows_and_load_with_arrows_and_enter() {
    use atomics_core::github::Group;
    use egui::{Key, Modifiers};
    for size in [WIDE, PHONE] {
        let mut host = fake_host::panels_host();
        host.board.host.pull_requests[0].group = Some(Group::Mine);
        host.board.host.pull_requests[1].group = Some(Group::Assigned);
        host.board.host.pull_requests[1].draft = Some(true);
        let (ctx, mut world, mut client, mut view) = at_a_terminal(host, size);
        settled(&ctx, &mut world, &mut client, &mut view, size);
        // A wide window routes the overlay's key; a phone on its board routes the hardware key.
        if view.compact {
            sized(&ctx, &mut world, &mut client, &mut view, size, press(Key::G, CHORD));
        } else {
            view.term.inputs.push(term_pane::TermInput::Key { name: "g".into(), mods: CHORD });
        }
        let shown = settled(&ctx, &mut world, &mut client, &mut view, size);
        assert!(client.pull_requests.open, "{size:?}: overlay {:?}", view.term.overlay);
        sized(&ctx, &mut world, &mut client, &mut view, size, text("list-only-input"));
        assert!(!world.host.terminals["s1"].typed.contains("list-only-input"));
        for label in ["Assigned to me", "My pull requests", "Other", "View diff", "Open"] {
            assert!(has(&shown, label), "{size:?}: {label}: {shown:?}");
        }
        assert!(shown.iter().any(|(s, _)| s.contains("contoso") && s.contains("feature → main")));
        assert!(shown.iter().any(|(s, _)| s.contains("Review the parser · Draft")));
        sized(&ctx, &mut world, &mut client, &mut view, size, press(Key::ArrowDown, Modifiers::NONE));
        sized(&ctx, &mut world, &mut client, &mut view, size, press(Key::ArrowUp, Modifiers::NONE));
        sized(&ctx, &mut world, &mut client, &mut view, size, press(Key::Enter, Modifiers::NONE));
        assert!(!client.pull_requests.open);
        assert_eq!(client.pr_view.as_ref().map(|p| p.0.as_str()), Some("pull:dev.azure.com/org/project/repo#8"));
        assert!(!world.host.terminals["s1"].typed.contains('g'));
    }
}

#[test]
fn client_pull_request_title_and_view_diff_button_both_request_the_host_diff() {
    for label in ["Review the parser", "View diff"] {
        let (ctx, mut world, mut client, mut view) = live_with(fake_host::panels_host());
        settled(&ctx, &mut world, &mut client, &mut view, WIDE);
        client.pull_requests.open = true;
        settled(&ctx, &mut world, &mut client, &mut view, WIDE);
        click_on(&ctx, &mut world, &mut client, &mut view, WIDE, label);
        assert!(client.pr_view.is_some());
        assert!(!client.pull_requests.open);
        assert!(
            world
                .host
                .host_commands
                .iter()
                .any(|a| matches!(a, HostAction::PullRequestDiff { key } if key == "pull:example/repo#7"))
        );
    }
}

#[test]
fn client_pull_request_shortcut_uses_host_configuration_and_escape_closes() {
    use egui::{Key, Modifiers};
    let mut host = fake_host::panels_host();
    host.board.host.management = fake_host::management().board.host.management;
    host.board.host.management.as_mut().unwrap().config["values"]["keys.github"] =
        json!({"value": "alt+p", "source": "main"});
    let (ctx, mut world, mut client, mut view) = live_with(host);
    settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    sized(&ctx, &mut world, &mut client, &mut view, WIDE, press(Key::G, Modifiers::CTRL));
    assert!(!client.pull_requests.open);
    sized(&ctx, &mut world, &mut client, &mut view, WIDE, press(Key::P, Modifiers::ALT));
    assert!(client.pull_requests.open);
    sized(&ctx, &mut world, &mut client, &mut view, WIDE, press(Key::Escape, Modifiers::NONE));
    assert!(!client.pull_requests.open);
}

#[test]
fn f2_partial_diffs_offer_a_file_and_host_placeholders_stay_visible() {
    let mut host = many_files(120);
    host.board.diffs[0].partial = true;
    host.board.host.notice = Some("Host info is too large to show. The board is still available.".into());
    host.board.plans[0].goal = "Release — this plan is too large to show (release)".into();
    host.board.plans[0].tasks.clear();
    let (ctx, mut world, mut client, mut view, _) = diff_of(live_with(host), WIDE);
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(has(&shown, "Partial diff preview. Some files or lines are too large to show."), "{shown:?}");
    assert!(has(&shown, "Open file"), "{shown:?}");
    assert!(has(&shown, "Host info is too large to show. The board is still available."), "{shown:?}");
    assert!(world.driver.remote.plan_list()[0].goal.contains("this plan is too large"));
}

/// The simple fixture with its plan proposed and not yet approved: three planned tasks and the final review.
fn proposed_host() -> fake_host::FakeHost {
    use atomics_core::plan::TaskStatus;
    let mut host = fake_host::simple();
    let plan = host.board.plans.iter_mut().find(|p| p.id == "p1").unwrap();
    plan.approved = false;
    plan.notebook.clear();
    plan.tasks.truncate(3);
    for task in &mut plan.tasks {
        task.status = TaskStatus::Planned;
        task.session = None;
        task.report = None;
    }
    let mut review = plan.tasks[0].clone();
    review.id = atomics_core::plan::REVIEW_TASK.into();
    review.title = "Final review of everything in this plan".into();
    review.depends_on = plan.tasks.iter().map(|t| t.id.clone()).collect();
    plan.tasks.push(review);
    host.board.sessions.retain(|s| s.chief);
    host
}

/// The few states a design pass on simple mode looks at, as PNGs: a plan beside its chat, a new chat before its first
/// message, and the chat expanded over its plan. Ignored by default; `ATOMICS_WEB_HEADLESS_SHOTS=<folder>` says where
/// they go.
#[test]
#[ignore]
fn headless_design_shots() {
    let Some(dir) = std::env::var_os("ATOMICS_WEB_HEADLESS_SHOTS").map(PathBuf::from) else { return };
    std::fs::create_dir_all(&dir).unwrap();
    let size = (1360.0, 900.0);
    for name in ["plan", "new-chat", "expanded", "hover", "proposal"] {
        let (ctx, mut world, mut client, mut view) =
            live_with(if name == "proposal" { proposed_host() } else { fake_host::simple() });
        client.mode = Some(atomics_core::config::UiMode::Simple);
        // The raster sees every frame from the first, the font atlas among them.
        let mut raster = crate::test_raster::Raster::default();
        let mut frame = |client: &mut Client, events: Vec<egui::Event>| {
            view.now_ms += 16.0;
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(size.0, size.1))),
                time: Some(view.now_ms / 1000.0),
                events,
                ..egui::RawInput::default()
            };
            let mut output = ctx.run_ui(input, |ui| draw(ui, &mut world.driver, client, &mut view));
            raster.feed(&output);
            output.textures_delta.clear();
            world.pump();
            output
        };
        let mut output = frame(&mut client, Vec::new());
        for _ in 0..4 {
            output = frame(&mut client, Vec::new());
        }
        let shown: Vec<(String, Rect)> = output
            .shapes
            .iter()
            .filter_map(|s| match &s.shape {
                egui::Shape::Text(t) => Some((t.galley.text().to_string(), t.visual_bounding_rect())),
                _ => None,
            })
            .collect();
        match name {
            "new-chat" => {
                frame(&mut client, click(at(&shown, "New chat")));
            }
            "expanded" => client.simple.chat_focus = true,
            "hover" => {
                client.simple.chat_focus = true;
                frame(&mut client, Vec::new());
                frame(&mut client, vec![egui::Event::PointerMoved(on(&shown, "Docs sweep is merged."))]);
            }
            _ => {}
        }
        for _ in 0..12 {
            output = frame(&mut client, Vec::new());
        }
        let ppp = output.pixels_per_point;
        let px = [(size.0 * ppp).round() as usize, (size.1 * ppp).round() as usize];
        let image = raster.paint(&ctx, output, px, client.palette.background);
        let path = dir.join(format!("design-{name}.png"));
        crate::test_raster::save_png(&path, &image).unwrap();
        println!("saved {}", path.display());
    }
}

/// Simple mode over a live host, as PNGs for a person to look at: the wide window and a phone's panes, in the default
/// dark theme and the light one, and a short sequence of the flow's traffic in flight. Ignored by default;
/// `ATOMICS_WEB_HEADLESS_SHOTS=<folder>` says where they go.
#[test]
#[ignore]
fn headless_simple_shots() {
    use atomics_core::config::UiMode;
    use atomics_ui::simple::{Pane, Work};
    let Some(dir) = std::env::var_os("ATOMICS_WEB_HEADLESS_SHOTS").map(PathBuf::from) else { return };
    std::fs::create_dir_all(&dir).unwrap();
    struct Shot {
        ctx: egui::Context,
        world: World,
        client: Client,
        view: View,
        raster: crate::test_raster::Raster,
        size: (f32, f32),
    }
    impl Shot {
        fn new(theme: &str, size: (f32, f32)) -> Self {
            let (ctx, world, mut client, mut view) = live_with(fake_host::simple());
            client.mode = Some(UiMode::Simple);
            view.looks = Looks::new(&atomics_core::theme::builtin(theme).unwrap());
            Shot { ctx, world, client, view, raster: Default::default(), size }
        }
        fn frame(&mut self, events: Vec<egui::Event>) -> egui::FullOutput {
            self.view.now_ms += 16.0;
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(self.size.0, self.size.1))),
                time: Some(self.view.now_ms / 1000.0),
                events,
                ..egui::RawInput::default()
            };
            let Self { ctx, world, client, view, raster, .. } = self;
            let mut output = ctx.run_ui(input, |ui| draw(ui, &mut world.driver, client, view));
            raster.feed(&output);
            output.textures_delta.clear();
            world.pump();
            output
        }
        fn save(&mut self, path: PathBuf) {
            let output = self.frame(Vec::new());
            let ppp = output.pixels_per_point;
            let size = [(self.size.0 * ppp).round() as usize, (self.size.1 * ppp).round() as usize];
            let image = self.raster.paint(&self.ctx, output, size, self.client.palette.background);
            crate::test_raster::save_png(&path, &image).unwrap();
            println!("saved {}", path.display());
        }
    }
    for theme in ["claude", "paper"] {
        for (name, size, pane, open) in [
            ("wide", WIDE, Pane::Chief, true),
            ("wide-1200", (1200.0, 800.0), Pane::Chief, false),
            ("phone-work", PHONE, Pane::Work, false),
            ("phone-work-open", PHONE, Pane::Work, true),
            ("phone-chief", PHONE, Pane::Chief, false),
            ("phone-plans", PHONE, Pane::Plans, false),
        ] {
            let mut shot = Shot::new(theme, size);
            shot.client.simple.pane = pane;
            if open {
                shot.client.simple.flow.expanded.insert("t1".into());
            }
            for _ in 0..8 {
                shot.frame(Vec::new());
            }
            shot.save(dir.join(format!("simple-{theme}-{name}.png")));
        }
    }
    // A task open to read: the planned rename in a plan that waits for approval, and a running task's report.
    for (name, size, task) in [("wide", WIDE, "t7"), ("phone", PHONE, "t7"), ("running", WIDE, "t1")] {
        let mut shot = Shot::new("claude", size);
        let mut plan = shot.world.host.board.plans[0].clone();
        plan.approved = task != "t7";
        let frames = shot.world.host.event(|cursor| Message::PlanUpsert { cursor, plan });
        shot.world.deliver(frames);
        atomics_ui::simple::open_task(&mut shot.client, task);
        for _ in 0..40 {
            shot.frame(Vec::new());
        }
        shot.save(dir.join(format!("simple-task-{name}.png")));
    }
    // The setup page, wide and on a phone.
    for (name, size) in [("wide", WIDE), ("phone", PHONE)] {
        let mut shot = Shot::new("claude", size);
        let mut host = shot.world.host.board.host.clone();
        host.management = fake_host::management().board.host.management;
        let frames = shot.world.host.publish_host(host);
        shot.world.deliver(frames);
        atomics_ui::simple::open_setup(&mut shot.client);
        for _ in 0..40 {
            shot.frame(Vec::new());
        }
        shot.save(dir.join(format!("simple-setup-{name}.png")));
    }
    // Traffic: a report comes back, the chief sends to an agent and two agents talk, each a pulse on its way.
    let mut shot = Shot::new("claude", (1300.0, 860.0));
    shot.client.simple.work = Work::Flow;
    for _ in 0..8 {
        shot.frame(Vec::new());
    }
    let mut plan = shot.world.host.board.plans[0].clone();
    let report = plan.tasks[1].report.as_mut().unwrap();
    report.at = 1000;
    report.summary = "Holds over 1000 runs.".into();
    report.checks.push(atomics_core::plan::Check {
        check: "1000 runs".into(),
        command: "cargo test".into(),
        exit: Some(0),
        output_tail: String::new(),
    });
    let mut note = plan.notebook[0].clone();
    (note.id, note.kind, note.task, note.to, note.at) =
        (3, atomics_core::notebook::Kind::Message, "t5".into(), Some("t3".into()), 1000);
    note.text = "The changelog lists your bumps now.".into();
    plan.notebook.push(note);
    let frames = shot.world.host.event(|cursor| Message::PlanUpsert { cursor, plan });
    shot.world.deliver(frames);
    let mut trace = shot.world.host.trace.clone();
    let mut send = trace.entries.iter().find(|e| e.turn.is_none()).unwrap().clone();
    send.seq = 99;
    send.tool = "atomics_send".into();
    send.op = atomics_core::trace::TraceOp::Other;
    send.plan = None;
    send.at = 1_000_000;
    send.summary =
        serde_json::json!({"session": "s8", "text": "Keep Tab in the terminal; Ctrl+Tab leaves it."}).to_string();
    trace.entries.push(send);
    let frames = shot.world.host.publish_trace(trace);
    shot.world.deliver(frames);
    for step in 0..6 {
        for _ in 0..12 {
            shot.frame(Vec::new());
        }
        shot.save(dir.join(format!("simple-traffic-{step}.png")));
    }
}

// ── Simple mode ─────────────────────────────────────────────────────────────────────────────────────────────────

/// The simple fixture's host, its windows opening in `mode` as its `[ui]` says; the browser keeps no choice.
fn simple_host(mode: Option<&str>) -> (egui::Context, World, Client, View) {
    let mut host = fake_host::simple();
    let mut management = fake_host::management().board.host.management.unwrap();
    if let Some(mode) = mode {
        management.config["values"]["ui.mode"] = json!({"value": mode, "source": "main"});
    }
    host.board.host.management = Some(management);
    live_with(host)
}

fn simple_live() -> (egui::Context, World, Client, View) {
    let (ctx, world, mut client, view) = live_with(fake_host::simple());
    client.mode = Some(atomics_core::config::UiMode::Simple);
    (ctx, world, client, view)
}

/// Where `label` is drawn, exactly.
fn at(shown: &[(String, Rect)], label: &str) -> egui::Pos2 {
    exactly(shown, label)
}

/// Where `label` is drawn last: the flow's row, after the conversation's list of the same tasks.
fn last_at(shown: &[(String, Rect)], label: &str) -> egui::Pos2 {
    let found = shown.iter().rev().find(|(text, _)| text == label);
    found.unwrap_or_else(|| panic!("{label} is not drawn: {shown:?}")).1.center()
}

/// The simple fixture's open plan as the host holds it now.
fn week(world: &World) -> atomics_core::projection::PlanInfo {
    world.host.board.plans.iter().find(|p| p.id == "p1").unwrap().clone()
}

#[test]
fn the_full_window_stays_the_default_and_keeps_the_chiefs_turns_out_of_its_trace() {
    let (ctx, mut world, mut client, mut view) = simple_host(None);
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert_eq!(client.mode, None);
    assert!(!atomics_ui::simple::on(&world.driver.remote, &client));
    assert!(has(&shown, "CHIEF") && has(&shown, "Actions") || has(&shown, "Project"), "the full top bar: {shown:?}");
    assert!(!has(&shown, "Needs you (4)") && !has(&shown, "Message the chief"), "nothing of the simple view");
    // The chief's prompts and answers are in its trace, but the full window's lane shows only its calls.
    let data = world.driver.remote.trace();
    assert!(data.entries.iter().any(|e| e.turn.is_some()));
    assert!(client.lane.entries(&data).iter().all(|e| e.turn.is_none()));
    assert!(!has(&shown, "Docs first if you have to choose."));
}

/// The shortcut that switches modes: Command+Shift+L on a Mac, Ctrl+Shift+L elsewhere.
fn mode_key() -> Vec<egui::Event> {
    let modifiers = egui::Modifiers { ctrl: true, command: true, shift: true, ..egui::Modifiers::NONE };
    let key = |pressed| egui::Event::Key { key: egui::Key::L, physical_key: None, pressed, repeat: false, modifiers };
    vec![key(true), key(false)]
}

#[test]
fn the_hosts_layout_reaches_a_browser_which_switches_for_itself_without_touching_the_host() {
    use atomics_core::config::UiMode;
    let (ctx, mut world, mut client, mut view) = simple_host(Some("simple"));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(
        has(&shown, "Needs you (4)") && has(&shown, "Message the chief"),
        "the host's windows open simple: {shown:?}"
    );
    assert!(!has(&shown, "Full") && !has(&shown, "Simple"), "no switch in the top bar: {shown:?}");
    world.host.received.clear();
    // This browser goes full with the shortcut: its own choice, kept on its side.
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, mode_key());
    assert_eq!(client.mode, Some(UiMode::Full));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(!has(&shown, "Needs you (4)"), "this browser shows the full window");
    assert!(!has(&shown, "Simple view"), "and no menu entry for it");
    // Another browser of the same host still opens simple.
    let (other_ctx, mut other, mut other_view) = (egui::Context::default(), Client::default(), View::default());
    let shown_there = settled(&other_ctx, &mut world, &mut other, &mut other_view, WIDE);
    assert!(has(&shown_there, "Needs you (4)"), "{shown_there:?}");
    assert_eq!(other.mode, None);
    // Nothing reached the host: no config proposal, no host command.
    assert!(world.host.host_commands.is_empty());
    assert!(world.sent().iter().all(|m| !matches!(m, Message::HostCommand(_))));
    // Back through Settings' Simple mode: the host's own mode again, so no choice is kept.
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(on_bar(&shown, atomics_ui::icons::SETTINGS)));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(on(&shown, "Simple mode")));
    assert_eq!(client.mode, None, "the same as the host's: nothing of its own to keep");
}

#[test]
fn switching_keeps_the_plan_the_task_and_its_open_diff_both_ways() {
    use atomics_core::config::UiMode;
    let (ctx, mut world, mut client, mut view) = simple_live();
    let shown = settled(&ctx, &mut world, &mut client, &mut view, TALL);
    drawn(&ctx, &mut world, &mut client, &mut view, TALL, click(last_at(&shown, "Parser speed-up")));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, TALL);
    drawn(&ctx, &mut world, &mut client, &mut view, TALL, click(at(&shown, "Open diff")));
    settled(&ctx, &mut world, &mut client, &mut view, TALL);
    drawn(&ctx, &mut world, &mut client, &mut view, TALL, mode_key());
    assert!(!atomics_ui::simple::on(&world.driver.remote, &client), "full: the host's own mode, so nothing kept");
    assert_eq!(client.mode, None);
    settled(&ctx, &mut world, &mut client, &mut view, TALL);
    let hints = view.desk.hints(&world.driver.remote);
    assert!(hints.diff_open && hints.panel == PanelMode::Diff, "the full window shows the same diff");
    assert_eq!(hints.diff_target.as_deref(), Some(Path::new(WORKTREE)));
    assert!(client.expanded_tasks.contains(&("p1".to_string(), "t1".to_string())), "with the task open on its board");
    drawn(&ctx, &mut world, &mut client, &mut view, TALL, mode_key());
    assert_eq!(client.mode, Some(UiMode::Simple));
    assert_eq!(client.simple.work, atomics_ui::simple::Work::Diff, "and back on the diff");
    assert_eq!(client.simple.diff_task.as_deref(), Some("t1"));
}

#[test]
fn a_task_cards_diff_opens_in_the_existing_diff_view() {
    let (ctx, mut world, mut client, mut view) = simple_live();
    let shown = settled(&ctx, &mut world, &mut client, &mut view, TALL);
    drawn(&ctx, &mut world, &mut client, &mut view, TALL, click(last_at(&shown, "Parser speed-up")));
    assert!(client.simple.task_open.as_deref() == Some("t1") && client.simple.flow.selected.contains("t1"));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, TALL);
    world.host.received.clear();
    drawn(&ctx, &mut world, &mut client, &mut view, TALL, click(last_at(&shown, "Open diff")));
    assert_eq!(client.simple.task_open, None, "the task closes for its diff");
    assert_eq!(client.simple.work, atomics_ui::simple::Work::Diff);
    let shown = settled(&ctx, &mut world, &mut client, &mut view, TALL);
    assert_eq!(view.desk.hints(&world.driver.remote).diff_target.as_deref(), Some(Path::new(WORKTREE)));
    assert!(world.sent().iter().any(|m| matches!(m, Message::DiffGet { .. })), "the diff is fetched");
    assert!(has(&shown, "src/a.rs") && has(&shown, "src/b.rs"), "the diff view draws its files: {shown:?}");
    // And back to the work.
    drawn(&ctx, &mut world, &mut client, &mut view, TALL, click(at(&shown, "‹  Work")));
    assert_eq!(client.simple.work, atomics_ui::simple::Work::Flow);
}

fn open_inbox(
    ctx: &egui::Context,
    world: &mut World,
    client: &mut Client,
    view: &mut View,
    size: (f32, f32),
) -> Vec<(String, Rect)> {
    let shown = settled(ctx, world, client, view, size);
    let count = atomics_ui::simple::waiting(&world.driver.remote);
    drawn(ctx, world, client, view, size, click(at(&shown, &format!("Needs you ({count})"))));
    settled(ctx, world, client, view, size)
}

#[test]
fn approvals_in_simple_mode_go_through_the_existing_flow() {
    let (ctx, mut world, mut client, mut view) = simple_live();
    let shown = open_inbox(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(has(&shown, "Crash on cold start") && has(&shown, "Run a command"), "{shown:?}");
    assert!(has(&shown, "cargo test -p atomics-core cold_start"));
    world.host.received.clear();
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(at(&shown, "Allow once")));
    assert!(client.approval_decisions.contains(&("s4".to_string(), "a4".to_string())));
    let decided = |world: &World| {
        world
            .sent()
            .iter()
            .filter(|m| matches!(m, Message::ApprovalDecide(d) if d.approval == "a4" && d.decision == Decision::Allow))
            .count()
    };
    assert_eq!(decided(&world), 1, "the banner's own decision: approval_decide for the request it names");
    // Pending, it cannot be decided again.
    let shown = drawn(&ctx, &mut world, &mut client, &mut view, WIDE, Vec::new());
    if has(&shown, "Allow") {
        drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(at(&shown, "Allow once")));
    }
    assert!(decided(&world) <= 1);

    // A plan that waits for approval is approved as the board approves it: by its digest.
    let (ctx, mut world, mut client, mut view) = simple_live();
    let mut plan = week(&world);
    plan.approved = false;
    let frames = world.host.event(|cursor| Message::PlanUpsert { cursor, plan });
    world.deliver(frames);
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    // Needs you counts the board's approval with the rest.
    assert!(has(&shown, "Waiting for your approval") && has(&shown, "Needs you (5)"), "{shown:?}");
    world.host.received.clear();
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(last_at(&shown, "Approve and start")));
    assert!(world.sent().iter().any(|m| matches!(m, Message::PlanCommand(c)
        if c.action == atomics_core::ops::PlanAction::ApproveAndStart
            && c.digest.as_deref() == Some("digest-1"))));
}

#[test]
fn hovering_a_summary_part_lists_its_tasks_and_a_click_picks_them_in_the_flow() {
    let (ctx, mut world, mut client, mut view) = simple_live();
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    let running = at(&shown, "4 running");
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, vec![egui::Event::PointerMoved(running)]);
    let mut listed = Vec::new();
    for _ in 0..40 {
        listed = drawn(&ctx, &mut world, &mut client, &mut view, WIDE, Vec::new());
        if has(&listed, "t8 · Keyboard access") {
            break;
        }
        world.advance(50);
        view.now_ms += 50.0;
    }
    for task in ["t1 · Parser speed-up", "t2 · Flaky lease test", "t4 · Crash on cold start", "t8 · Keyboard access"]
    {
        assert!(has(&listed, task), "the hover lists {task}: {listed:?}");
    }
    assert!(!has(&listed, "t3 · Dependency bumps"));
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(running));
    let picked: std::collections::BTreeSet<_> = client.simple.flow.selected.iter().map(String::as_str).collect();
    assert_eq!(picked, ["t1", "t2", "t4", "t8"].into_iter().collect());
}

#[test]
fn the_flow_follows_a_task_that_changes_status() {
    use atomics_core::plan::TaskStatus;
    let (ctx, mut world, mut client, mut view) = simple_live();
    settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(client.simple.shown.contains(&("t7".to_string(), TaskStatus::Planned)));
    let mut plan = week(&world);
    plan.tasks[6].status = TaskStatus::Running;
    let frames = world.host.event(|cursor| Message::PlanUpsert { cursor, plan });
    world.deliver(frames);
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(client.simple.shown.contains(&("t7".to_string(), TaskStatus::Running)));
    assert!(has(&shown, "5 running"), "the summary follows: {shown:?}");
}

#[test]
fn the_flows_traffic_is_driven_by_the_hosts_events_and_ends_after_its_window() {
    use atomics_ui::traffic::{End, FLIGHT, Kind, MARK};
    let (ctx, mut world, mut client, mut view) = simple_live();
    settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(client.simple.traffic.events.is_empty(), "what was there on connecting does not play");
    // t2 reports: a pulse from its row to the chief.
    let mut plan = week(&world);
    plan.tasks[1].report.as_mut().unwrap().at = world.now / 1000;
    let frames = world.host.event(|cursor| Message::PlanUpsert { cursor, plan });
    world.deliver(frames);
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, Vec::new());
    let now = view.now_ms / 1000.0;
    let pulses = client.simple.traffic.pulses(now, false);
    assert_eq!(pulses.len(), 1);
    assert_eq!(
        (pulses[0].event.kind, &pulses[0].event.from, &pulses[0].event.to),
        (Kind::Report, &End::Task("t2".into()), &End::Chief)
    );
    assert!(ctx.has_requested_repaint(), "a pulse in flight draws again");
    // It lands, its mark fades, and nothing is left to draw.
    view.now_ms += (FLIGHT + MARK + 1.0) * 1000.0;
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, Vec::new());
    let now = view.now_ms / 1000.0;
    assert!(!client.simple.traffic.active(now));
    assert!(client.simple.traffic.events.is_empty());
    // With reduced motion, the browser's own setting, the next one is a mark at once.
    client.reduce_motion = true;
    let mut plan = week(&world);
    plan.tasks[0].report.as_mut().unwrap().at = world.now / 1000;
    let frames = world.host.event(|cursor| Message::PlanUpsert { cursor, plan });
    world.deliver(frames);
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, Vec::new());
    let now = view.now_ms / 1000.0;
    assert!(client.simple.traffic.pulses(now, true).is_empty());
    assert_eq!(client.simple.traffic.marks(now, true).len(), 1);
}

#[test]
fn a_new_chat_centres_its_composer_with_short_suggestions_side_by_side_that_fill_in_a_whole_prompt() {
    let (ctx, mut world, mut client, mut view) = simple_live();
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(at(&shown, "New chat")));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    let (welcome, composer) = (at(&shown, "How can I help?"), at(&shown, "Message the chief…"));
    assert!(welcome.y < composer.y && composer.y < WIDE.1 / 2.0, "the composer sits above the window's middle");
    let chips =
        ["Explain this project", "Fix the failing tests", "Suggest improvements"].map(|label| at(&shown, label));
    assert!(chips.iter().all(|chip| chip.y > composer.y), "under the composer: {chips:?}");
    assert!(chips.windows(2).all(|pair| (pair[0].y - pair[1].y).abs() < 1.0), "side by side: {chips:?}");
    assert!(chips.windows(2).all(|pair| pair[0].x < pair[1].x));
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(chips[0]));
    assert_eq!(client.simple.composer, "Look around this project and tell me what it does");
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(!has(&shown, "Fix the failing tests"), "examples must not replace a draft");
}

#[test]
fn a_message_shows_its_time_and_copy_on_hover_and_your_latest_can_be_sent_again() {
    let (ctx, mut world, mut client, mut view) = simple_live();
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    let shows = |shown: &[(String, Rect)], label: &str| shown.iter().any(|(text, _)| text == label);
    assert!(!shows(&shown, "Copy") && !shows(&shown, "Retry"), "quiet until a message is hovered: {shown:?}");
    // The chief's reply: its time and Copy, which copies what it said.
    let reply = on(&shown, "Docs sweep is merged.");
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, vec![egui::Event::PointerMoved(reply)]);
    let shown = drawn(&ctx, &mut world, &mut client, &mut view, WIDE, Vec::new());
    assert!(shows(&shown, "Copy") && !shows(&shown, "Retry"), "Retry is for your own latest message: {shown:?}");
    view.now_ms += 16.0;
    let input = egui::RawInput {
        screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(WIDE.0, WIDE.1))),
        time: Some(view.now_ms / 1000.0),
        events: click(at(&shown, "Copy")),
        ..egui::RawInput::default()
    };
    let mut output = ctx.run_ui(input, |ui| draw(ui, &mut world.driver, &mut client, &mut view));
    output.textures_delta.clear();
    assert!(
        output
            .platform_output
            .commands
            .iter()
            .any(|c| matches!(c, egui::OutputCommand::CopyText(text) if text.starts_with("Docs sweep is merged."))),
        "{:?}",
        output.platform_output.commands
    );
    // Your latest message: Retry sends it to the chief again.
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    let mine = at(&shown, "Docs first if you have to choose.");
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, vec![egui::Event::PointerMoved(mine)]);
    let shown = drawn(&ctx, &mut world, &mut client, &mut view, WIDE, Vec::new());
    world.host.steered.clear();
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(at(&shown, "Retry")));
    settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(
        world
            .host
            .steered
            .iter()
            .any(|(session, text)| session == "chief" && text == "Docs first if you have to choose."),
        "{:?}",
        world.host.steered
    );
}

#[test]
fn simple_chrome_stays_calm_and_shows_tickets_only_once_a_ticket_system_is_connected() {
    let (ctx, mut world, mut client, mut view) = simple_live();
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    let shows = |shown: &[(String, Rect)], label: &str| shown.iter().any(|(text, _)| text == label);
    assert!(!has(&shown, "load "), "the machine's load is not an alarm in the top bar: {shown:?}");
    assert!(has(&shown, "In the VM · hardened"), "where the agents run stays in view");
    assert!(shown.iter().any(|(text, rect)| text == "This week's fixes" && rect.center().x < atomics_ui::simple::RAIL));
    for word in ["turn done", "starting", "Terminal  ›"] {
        assert!(!has(&shown, word), "the chief's header has no {word:?}: {shown:?}");
    }
    assert!(shows(&shown, "Work") && shows(&shown, "Board") && !shows(&shown, "Tickets"), "{shown:?}");
    // The terminal is one menu away.
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(at(&shown, "•••")));
    let shown = drawn(&ctx, &mut world, &mut client, &mut view, WIDE, Vec::new());
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(at(&shown, "Open terminal")));
    assert!(client.simple.chief_terminal);
    // With a ticket system, its tab is there.
    let mut host = fake_host::simple();
    host.board.host.tickets = fake_host::ticket_reader().board.host.tickets;
    let (ctx, mut world, mut client, mut view) = live_with(host);
    client.mode = Some(atomics_core::config::UiMode::Simple);
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(shows(&shown, "Tickets"), "{shown:?}");
}

#[test]
fn simple_usage_leaves_out_a_provider_it_has_no_reading_for_and_the_chat_leaves_out_atomics_notes() {
    let mut host = fake_host::simple();
    host.board.host.resources.as_mut().unwrap().codex = Default::default();
    let mut trace = host.trace.clone();
    let mut note = trace.entries.iter().find(|e| e.turn.is_some()).unwrap().clone();
    note.seq = 98;
    note.at = 950_500;
    note.turn = Some(atomics_core::trace::Turn {
        role: atomics_core::trace::TurnRole::User,
        text: "ATOMICS restarted. Call atomics_wait to receive the restart event, then carry on.".into(),
    });
    trace.entries.push(note);
    trace.entries.sort_by_key(|e| (e.at, e.seq));
    host.trace = trace;
    let (ctx, mut world, mut client, mut view) = live_with(host);
    client.mode = Some(atomics_core::config::UiMode::Simple);
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(has(&shown, "Claude") && !has(&shown, "Codex") && !has(&shown, "Unknown"), "{shown:?}");
    assert!(!has(&shown, "ATOMICS restarted"), "ATOMICS's notes to the chief are not the user's chat: {shown:?}");
    assert!(has(&shown, "Docs first if you have to choose."));
}

#[test]
fn a_proposed_plan_is_one_card_in_the_chat_with_its_review_folded_in_and_the_work_pane_only_says_it_waits() {
    let (ctx, mut world, mut client, mut view) = live_with(proposed_host());
    client.mode = Some(atomics_core::config::UiMode::Simple);
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    let count = |label: &str| shown.iter().filter(|(text, _)| text == label).count();
    assert_eq!(count("Approve and start"), 1, "one place to approve: {shown:?}");
    assert_eq!(count("Approve plan") + count("Plan ready to approve"), 0, "{shown:?}");
    assert!(has(&shown, "Waiting for your approval"), "the work pane says where things stand: {shown:?}");
    // The plan's own tasks are rows; the final review is a quiet line under them.
    let card = |label: &str| shown.iter().any(|(text, rect)| text == label && rect.right() < 900.0);
    assert!(card("Parser speed-up") && card("Dependency bumps"), "{shown:?}");
    assert!(!card("Final review of everything in this plan"), "{shown:?}");
    assert!(has(&shown, "+ An automatic review when they're done"), "{shown:?}");
    assert!(has(&shown, "Nothing runs until you approve"));
    world.host.received.clear();
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(at(&shown, "Approve and start")));
    assert!(world.sent().iter().any(|m| matches!(m, Message::PlanCommand(c)
        if matches!(c.action, atomics_core::ops::PlanAction::ApproveAndStart))));
}

#[test]
fn a_task_the_chief_adds_to_a_running_board_is_approved_under_that_change_and_in_needs_you() {
    use atomics_core::{hook::HookEvent, plan::TaskStatus, tickets::Cleaner, trace::TraceLog};
    let mut host = fake_host::simple();
    let plan = host.board.plans.iter_mut().find(|p| p.id == "p1").unwrap();
    let mut added = plan.tasks[0].clone();
    added.id = "t9".into();
    added.title = "Retry the sync".into();
    added.status = TaskStatus::Planned;
    added.session = None;
    added.report = None;
    plan.tasks.push(added);
    plan.approved = false;
    // The chief added it after its last answer.
    let mut log = TraceLog::default();
    let add = HookEvent::from_payload(&json!({
        "hook_event_name": "PostToolUse", "session_id": "chief", "tool_name": "mcp__atomics__atomics_plan_add",
        "tool_use_id": "add-1", "tool_input": {"plan": "p1", "task": {"id": "t9", "title": "Retry the sync"}},
        "tool_response": {"content": [{"type": "text", "text": "ok"}]}
    }))
    .unwrap();
    log.ingest_for_plan(&add, None, &Cleaner::default(), 952_000, Some("p1"));
    host.trace.entries.extend(log.entries);
    let (ctx, mut world, mut client, mut view) = live_with(host);
    client.mode = Some(atomics_core::config::UiMode::Simple);
    let shown = settled(&ctx, &mut world, &mut client, &mut view, TALL);
    let approvals: Vec<_> = shown.iter().filter(|(text, _)| text == "Approve and start").map(|(_, r)| *r).collect();
    assert_eq!(approvals.len(), 1, "one decision in the chat: {shown:?}");
    // Under the change and the chief's last answer, not at the board's first card.
    let change = on(&shown, "Add a task");
    let answer = shown.iter().find(|(text, _)| text.starts_with("Docs sweep is merged")).unwrap().1;
    assert!(approvals[0].top() > change.y && approvals[0].top() > answer.bottom(), "{shown:?}");
    assert!(has(&shown, "Changes proposed"), "{shown:?}");
    // Needs you counts it and asks for it too.
    assert!(has(&shown, "Needs you (5)"), "{shown:?}");
    drawn(&ctx, &mut world, &mut client, &mut view, TALL, click(at(&shown, "Needs you (5)")));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, TALL);
    assert!(has(&shown, "The chief changed the board"), "{shown:?}");
    let inbox = shown
        .iter()
        .filter(|(text, _)| text == "Approve and start")
        .map(|(_, r)| r.center())
        .find(|c| (c.y - approvals[0].center().y).abs() > 1.0 || c.x != approvals[0].center().x)
        .expect("Needs you has its own Approve and start");
    world.host.received.clear();
    drawn(&ctx, &mut world, &mut client, &mut view, TALL, click(inbox));
    assert!(world.sent().iter().any(|m| matches!(m, Message::PlanCommand(c)
        if matches!(c.action, atomics_core::ops::PlanAction::ApproveAndStart))));
}

#[test]
fn a_message_to_the_chief_is_steered_to_it() {
    let (ctx, mut world, mut client, mut view) = simple_live();
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(has(&shown, "Docs first if you have to choose."), "the conversation from the trace: {shown:?}");
    assert!(has(&shown, "Planned"), "with the plan it made");
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(at(&shown, "Message the chief…")));
    let key = |pressed| egui::Event::Key {
        key: egui::Key::Enter,
        physical_key: None,
        pressed,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    };
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, vec![egui::Event::Text("Ship the docs first".into())]);
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, vec![key(true), key(false)]);
    settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(
        world.host.steered.iter().any(|(session, text)| session == "chief" && text == "Ship the docs first"),
        "{:?}",
        world.host.steered
    );
    // The message says it came from simple mode; the chief hears so from the host, in ATOMICS's words.
    assert!(world.sent().iter().any(|m| matches!(m, Message::SessionCommand(c)
        if matches!(&c.action, atomics_core::ops::SessionAction::Steer { session, simple: true, .. } if session == "chief"))));
    assert!(client.simple.composer.is_empty());
}

#[test]
fn a_phone_shows_the_simple_panes_and_opens_an_agents_terminal_in_its_own() {
    let (ctx, mut world, mut client, mut view) = simple_live();
    client.simple.pane = atomics_ui::simple::Pane::Chief;
    let shown = settled(&ctx, &mut world, &mut client, &mut view, PHONE);
    for label in ["Chief", "Work", "Plans", "Message the chief…"] {
        assert!(has(&shown, label), "{label}: {shown:?}");
    }
    assert!(has(&shown, "4"), "the Work pane's badge counts what needs the user: {shown:?}");
    drawn(&ctx, &mut world, &mut client, &mut view, PHONE, click(at(&shown, "Work")));
    let shown = open_inbox(&ctx, &mut world, &mut client, &mut view, PHONE);
    assert!(
        has(&shown, "Needs you (4)") && has(&shown, "Your answer…"),
        "a question is answered in its card: {shown:?}"
    );
    // The chief's terminal opens in the phone's own pane for it, and the Chief pane again goes back.
    let shown = drawn(&ctx, &mut world, &mut client, &mut view, PHONE, click(last_at(&shown, "Chief")));
    let shown = if has(&shown, "•••") { shown } else { settled(&ctx, &mut world, &mut client, &mut view, PHONE) };
    open_chief_terminal(&ctx, &mut world, &mut client, &mut view, PHONE, &shown);
    settled(&ctx, &mut world, &mut client, &mut view, PHONE);
    assert_eq!(view.tab, Tab::Chief);
    let shown = settled(&ctx, &mut world, &mut client, &mut view, PHONE);
    drawn(&ctx, &mut world, &mut client, &mut view, PHONE, click(last_at(&shown, "Chief")));
    assert!(!client.simple.chief_terminal);
}

#[test]
fn a_phone_has_its_usage_under_the_plans_and_marks_plans_when_a_provider_runs_low() {
    let (ctx, mut world, mut client, mut view) = simple_live();
    client.simple.pane = atomics_ui::simple::Pane::Chief;
    let shown = settled(&ctx, &mut world, &mut client, &mut view, PHONE);
    assert!(shown.iter().any(|(t, _)| t == "!"), "Codex has 9% left: Plans is marked: {shown:?}");
    let shown = drawn(&ctx, &mut world, &mut client, &mut view, PHONE, click(last_at(&shown, "Plans")));
    let shown = if has(&shown, "Usage") { shown } else { settled(&ctx, &mut world, &mut client, &mut view, PHONE) };
    for wanted in
        ["This week's fixes", "Usage", "· running low", "Claude", "Codex", "Session  9%", "In the VM · hardened"]
    {
        assert!(has(&shown, wanted), "{wanted}: {shown:?}");
    }
    drawn(&ctx, &mut world, &mut client, &mut view, PHONE, click(at(&shown, "In the VM · hardened")));
    assert!(client.machine_open, "where the agents run opens Machine");
    // Plenty left: no mark.
    let mut host = world.host.board.host.clone();
    let resources = host.resources.as_mut().unwrap();
    resources.codex.session.as_mut().unwrap().left_percent = 80.0;
    let frames = world.host.publish_host(host);
    world.deliver(frames);
    client.machine_open = false;
    let shown = settled(&ctx, &mut world, &mut client, &mut view, PHONE);
    assert!(!shown.iter().any(|(t, _)| t == "!") && !has(&shown, "· running low"), "{shown:?}");
}

#[test]
fn the_setup_page_says_what_there_is_and_what_is_missing_and_leads_to_the_full_setup() {
    use atomics_core::ops::{HostAction, SettingsTool};
    let mut host = fake_host::simple();
    host.board.host.management = fake_host::management().board.host.management;
    let (ctx, mut world, mut client, mut view) = live_with(host);
    client.mode = Some(atomics_core::config::UiMode::Simple);
    // From the workspace's menu.
    let shown = settled(&ctx, &mut world, &mut client, &mut view, TALL);
    drawn(&ctx, &mut world, &mut client, &mut view, TALL, click(on(&shown, "repo")));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, TALL);
    drawn(&ctx, &mut world, &mut client, &mut view, TALL, click(at(&shown, "Setup…")));
    assert!(client.simple.setup_open);
    let shown = settled(&ctx, &mut world, &mut client, &mut view, TALL);
    for wanted in [
        "Agents",
        "Connected systems",
        "Claude Code",
        "~/.local/bin/claude · Usage available",
        "not found · npm install -g @openai/codex",
        "NixOS VM",
        "Projects",
        "/w/repo",
        "Where agents run",
        "In the VM · hardened",
        "Appearance",
        "Simple mode",
    ] {
        assert!(has(&shown, wanted), "{wanted}: {shown:?}");
    }
    // A click that needs nothing more runs here; light or dark is the host's theme.
    world.host.received.clear();
    drawn(&ctx, &mut world, &mut client, &mut view, TALL, click(last_at(&shown, "Install")));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, TALL);
    drawn(&ctx, &mut world, &mut client, &mut view, TALL, click(last_at(&shown, "Theme · Claude")));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, TALL);
    drawn(&ctx, &mut world, &mut client, &mut view, TALL, click(last_at(&shown, "Paper (light)")));
    let actions: Vec<HostAction> = world
        .sent()
        .iter()
        .filter_map(|m| if let Message::HostCommand(c) = m { Some(c.action.clone()) } else { None })
        .collect();
    assert!(
        actions.iter().any(|a| matches!(a, HostAction::SettingsTool { tool: SettingsTool::RunSetup { action, .. } }
            if *action == atomics_core::projection::SetupAction::InstallCodex)),
        "{actions:?}"
    );
    assert!(
        actions.iter().any(|a| matches!(a, HostAction::SelectTheme { name, .. } if name == "paper")),
        "{actions:?}"
    );
    let shown = settled(&ctx, &mut world, &mut client, &mut view, TALL);
    assert!(has(&shown, "Theme · Paper (light)"), "{shown:?}");
    drawn(&ctx, &mut world, &mut client, &mut view, TALL, click(last_at(&shown, "Pin theme")));
    settled(&ctx, &mut world, &mut client, &mut view, TALL);
    assert!(world.host.board.host.management.as_ref().unwrap().themes.pinned);
    // What takes more is in the full setup.
    let shown = settled(&ctx, &mut world, &mut client, &mut view, TALL);
    drawn(
        &ctx,
        &mut world,
        &mut client,
        &mut view,
        TALL,
        click(last_at(&shown, "The full setup, and every setting →")),
    );
    assert!(!client.simple.setup_open && client.management.settings);
}

#[test]
fn the_simple_views_marks_are_in_its_own_face_where_no_browser_draws_missing_ones() {
    use atomics_ui::theme::FontHook;
    // The native client draws with these fonts too, and has no browser to fill a glyph they lack.
    let ctx = egui::Context::default();
    BundledFonts.apply(&ctx, &atomics_ui::theme::Fonts::default());
    ctx.run_ui(Default::default(), |_| {}).textures_delta.clear();
    let family = egui::FontId::new(13.0, egui::FontFamily::Name(atomics_ui::theme::SIMPLE_FAMILY.into()));
    // Every character beyond ASCII the simple view writes; ▾, ▸ and ⚙ are not among them, since its faces lack them.
    let missing: String = "·“”…‹›←→↓−▶●".chars().filter(|&c| !ctx.fonts_mut(|f| f.has_glyph(&family, c))).collect();
    assert!(missing.is_empty(), "missing from the simple view's face: {missing}");
}

/// The simple fixture with a native client's tunnels: previews open from here.
fn with_tunnels(world: &mut World) {
    use atomics_core::wire::{Envelope, Limits, Resume, Role, Seq, VERSION};
    world.driver.remote.enable_native_previews();
    let mut welcome = world.driver.remote.welcome().unwrap();
    welcome.capabilities.push(atomics_core::wire::TUNNEL.into());
    let epoch = world.host.epoch.clone();
    let after = world.driver.remote.with_mirror(|m| m.resume_point().1.unwrap());
    world.driver.remote.receive(Envelope::host(
        &epoch,
        Message::Welcome {
            version: VERSION,
            capabilities: welcome.capabilities,
            limits: Limits::default(),
            role: Role::Controller,
            resume: Resume::Replay { after: Seq(after) },
            may: welcome.may,
        },
    ));
}

fn open_session_previews(world: &World, ports: &[(&str, u16)]) {
    world.driver.remote.set_preview_forwards(
        ports
            .iter()
            .map(|&(id, port)| atomics_ui::PreviewForward {
                source: Some(PreviewSource::Session(id.into())),
                preview: world.driver.remote.previews(Some(id)).into_iter().find(|p| p.port == port).unwrap(),
                status: atomics_ui::PreviewStatus::Open,
            })
            .collect(),
    );
}

fn simple_with_preview() -> (egui::Context, World, Client, View) {
    use atomics_core::preview::Preview;
    let mut host = fake_host::simple();
    let session = host.board.sessions.iter_mut().find(|s| s.id == "s1").unwrap();
    session.previews = vec![Preview { port: 5173, path: "/demo".into(), label: "Web".into(), ..Default::default() }];
    let (ctx, world, mut client, view) = live_with(host);
    client.mode = Some(atomics_core::config::UiMode::Simple);
    (ctx, world, client, view)
}

#[test]
fn simple_owns_the_frame_with_a_classic_diff_open_and_active_previews() {
    use atomics_core::{config::UiMode, preview::Preview};
    use atomics_ui::simple::{Pane, Work};
    let mut host = fake_host::simple();
    for (id, port, label) in [("s1", 5173, "Web"), ("s2", 8080, "API")] {
        let session = host.board.sessions.iter_mut().find(|s| s.id == id).unwrap();
        session.previews = vec![Preview { port, label: label.into(), ..Default::default() }];
    }
    let (ctx, mut world, mut client, mut view) = live_with(host);
    with_tunnels(&mut world);
    open_session_previews(&world, &[("s1", 5173), ("s2", 8080)]);
    client.mode = Some(UiMode::Full);
    client.send(Command::SetView(None));
    client.send(Command::Activate { session: "s1".into(), open_diff: true });
    client.send(Command::SetPanel(PanelMode::Diff));
    let classic = settled(&ctx, &mut world, &mut client, &mut view, BOARD);
    assert!(view.desk.diff_open);
    assert!(has(&classic, "EXPLORER") && has(&classic, "Steer") && has(&classic, "src/a.rs"), "{classic:?}");
    assert!(has(&classic, "Web · 5173"), "{classic:?}");
    assert!(!has(&classic, "Preview ·"), "{classic:?}");
    client.send(Command::Activate { session: "s2".into(), open_diff: true });
    let second_tile = settled(&ctx, &mut world, &mut client, &mut view, BOARD);
    assert!(has(&second_tile, "API · 8080"), "{second_tile:?}");
    assert!(!has(&second_tile, "Preview ·"), "{second_tile:?}");

    client.mode = Some(UiMode::Simple);
    client.simple.pane = Pane::Work;
    client.simple.work = Work::Board;
    let simple = settled(&ctx, &mut world, &mut client, &mut view, BOARD);
    assert!(view.desk.diff_open, "the classic diff remains selected");
    for label in ["EXPLORER", "Steer", "src/a.rs", "Preview ·"] {
        assert!(!has(&simple, label), "{label} leaked into simple mode: {simple:?}");
    }
    for (task, id, port, title) in
        [("Parser speed-up", "s1", 5173, "Web · 5173"), ("Flaky lease test", "s2", 8080, "API · 8080")]
    {
        let preview = on(&simple, title);
        let card = last_at(&simple, task);
        assert!(preview.y > card.y && preview.distance(card) < 180.0, "{simple:?}");
        let button = |label| {
            simple
                .iter()
                .find(|(text, rect)| {
                    text == label && (rect.center().y - preview.y).abs() < 6.0 && rect.center().x > preview.x
                })
                .unwrap()
                .1
                .center()
        };
        let open = button("Open");
        let stop = button("Stop");
        drawn(&ctx, &mut world, &mut client, &mut view, BOARD, click(open));
        assert!(
            matches!(world.driver.remote.take_preview_actions().as_slice(), [Command::OpenPreview { source: PreviewSource::Session(session), preview }] if session == id && preview.port == port)
        );
        drawn(&ctx, &mut world, &mut client, &mut view, BOARD, click(stop));
        assert_eq!(world.driver.remote.take_preview_actions(), vec![Command::StopPreview { port }]);
    }

    world.drop_socket(atomics_core::tunnel::close::ABNORMAL);
    assert!(matches!(world.driver.status(), Status::Reconnecting { .. }));
    let simple = settled(&ctx, &mut world, &mut client, &mut view, BOARD);
    assert!(!has(&simple, "Reconnecting. The board may be out of date"), "{simple:?}");
    assert!(has(&simple, "Web · 5173") && has(&simple, "API · 8080"), "{simple:?}");
}

#[test]
fn the_chiefs_preview_stays_with_its_chat_or_terminal() {
    use atomics_core::{config::UiMode, preview::Preview};
    let mut host = fake_host::simple();
    let chief = host.board.sessions.iter_mut().find(|session| session.chief).unwrap();
    chief.previews = vec![Preview { port: 5173, label: "Chief web".into(), ..Default::default() }];
    let (ctx, mut world, mut client, mut view) = live_with(host);
    with_tunnels(&mut world);
    open_session_previews(&world, &[("chief", 5173)]);
    for (mode, title) in [(UiMode::Full, "◆ CHIEF AGENT"), (UiMode::Simple, "Chief")] {
        client.mode = Some(mode);
        view.desk.chief.open = true;
        let shown = settled(&ctx, &mut world, &mut client, &mut view, BOARD);
        let header = on(&shown, title);
        let preview = on(&shown, "Chief web · 5173");
        assert!(preview.y > header.y && preview.y - header.y < 100.0, "{shown:?}");
    }
}

#[test]
fn a_rows_preview_opens_through_the_tiles_tunnel_and_elsewhere_says_where_it_is() {
    let (ctx, mut world, mut client, mut view) = simple_with_preview();
    // A browser has no tunnel: the row says where the preview is, and offers nothing dead.
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(has(&shown, "Preview on the Mac"), "{shown:?}");
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(at(&shown, "Preview on the Mac")));
    assert!(world.driver.remote.take_preview_actions().is_empty());
    // That click is the row's: its task opens, saying the same; it closes again.
    assert_eq!(client.simple.task_open.as_deref(), Some("t1"));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert_eq!(shown.iter().filter(|(text, _)| text == "Preview on the Mac").count(), 2, "{shown:?}");
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(last_at(&shown, "Close")));
    assert_eq!(client.simple.task_open, None);
    // A native client opens it as the tile does: OpenPreview with the session, port and path.
    with_tunnels(&mut world);
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(!has(&shown, "▶ t1 · Web · 5173"), "the preview belongs to its task row");
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(at(&shown, "▶ Preview")));
    assert!(matches!(world.driver.remote.take_preview_actions().as_slice(),
        [Command::OpenPreview { source: atomics_core::preview::PreviewSource::Session(session), preview }] if session == "s1" && preview.port == 5173 && preview.path == "/demo"));
    open_session_previews(&world, &[("s1", 5173)]);
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(at(&shown, "Stop preview")));
    assert_eq!(world.driver.remote.take_preview_actions(), vec![Command::StopPreview { port: 5173 }]);
}

#[test]
fn secondary_ports_stay_in_the_menu_and_open_the_selected_listener() {
    use atomics_core::preview::Preview;
    let mut host = fake_host::simple();
    let session = host.board.sessions.iter_mut().find(|s| s.id == "s1").unwrap();
    session.previews = vec![
        Preview { port: 5173, label: "Web".into(), ..Default::default() },
        Preview { port: 8080, label: "API docs".into(), path: "/docs".into(), ..Default::default() },
        Preview { port: 7001, secondary: true, ..Default::default() },
    ];
    let (ctx, mut world, mut client, mut view) = live_with(host);
    client.mode = Some(atomics_core::config::UiMode::Simple);
    with_tunnels(&mut world);
    let shown = settled(&ctx, &mut world, &mut client, &mut view, TALL);
    assert!(has(&shown, "▶ 2 previews"));
    drawn(&ctx, &mut world, &mut client, &mut view, TALL, click(last_at(&shown, "Parser speed-up")));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, TALL);
    assert!(has(&shown, "Web · 5173") && has(&shown, "API docs · 8080"), "{shown:?}");
    assert!(!has(&shown, "Port 7001"));
    drawn(&ctx, &mut world, &mut client, &mut view, TALL, click(on(&shown, "Other ports")));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, TALL);
    let port_row = on(&shown, "Port 7001");
    let open = shown
        .iter()
        .find(|(label, rect)| label == "Open" && (rect.center().y - port_row.y).abs() < 6.0)
        .unwrap()
        .1
        .center();
    drawn(&ctx, &mut world, &mut client, &mut view, TALL, click(open));
    assert!(matches!(world.driver.remote.take_preview_actions().as_slice(),
        [Command::OpenPreview { preview, .. }] if preview.port == 7001));
}

#[test]
fn a_rows_message_and_stop_use_the_existing_send_and_confirmation() {
    let (ctx, mut world, mut client, mut view) = simple_live();
    let shown = settled(&ctx, &mut world, &mut client, &mut view, TALL);
    drawn(&ctx, &mut world, &mut client, &mut view, TALL, click(last_at(&shown, "Flaky lease test")));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, TALL);
    drawn(&ctx, &mut world, &mut client, &mut view, TALL, click(at(&shown, "Message")));
    assert_eq!(client.simple.flow.messaging.as_deref(), Some("t2"));
    settled(&ctx, &mut world, &mut client, &mut view, TALL);
    let key = |pressed| egui::Event::Key {
        key: egui::Key::Enter,
        physical_key: None,
        pressed,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    };
    drawn(&ctx, &mut world, &mut client, &mut view, TALL, vec![egui::Event::Text("Use a temp dir".into())]);
    drawn(&ctx, &mut world, &mut client, &mut view, TALL, vec![key(true), key(false)]);
    settled(&ctx, &mut world, &mut client, &mut view, TALL);
    assert!(world.host.steered.iter().any(|(s, t)| s == "s2" && t == "Use a temp dir"), "{:?}", world.host.steered);
    assert_eq!(client.simple.flow.messaging, None);
    let shown = settled(&ctx, &mut world, &mut client, &mut view, TALL);
    drawn(&ctx, &mut world, &mut client, &mut view, TALL, click(last_at(&shown, "Stop")));
    assert_eq!(client.confirm_close.as_deref(), Some("s2"), "the stop waits for the same confirmation as elsewhere");
}

#[test]
fn a_question_is_answered_in_its_card_and_work_to_review_is_accepted_there() {
    let (ctx, mut world, mut client, mut view) = simple_live();
    let shown = open_inbox(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert_eq!(atomics_ui::simple::waiting(&world.driver.remote), 4, "permission, question, review and a held message");
    assert!(
        has(&shown, "Keyboard access asks you") && has(&shown, "Dependency bumps is ready for review"),
        "{shown:?}"
    );
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(at(&shown, "Your answer…")));
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, vec![egui::Event::Text("Stay in the terminal".into())]);
    let enter = |pressed| egui::Event::Key {
        key: egui::Key::Enter,
        physical_key: None,
        pressed,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    };
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, vec![enter(true), enter(false)]);
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(
        world.host.steered.iter().any(|(s, t)| s == "s8" && t == "Stay in the terminal"),
        "{:?}",
        world.host.steered
    );
    world.host.received.clear();
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(at(&shown, "Accept")));
    assert!(world.sent().iter().any(|m| matches!(m, Message::PlanCommand(c)
        if matches!(&c.action, atomics_core::ops::PlanAction::Update { task, status: Some(atomics_core::plan::TaskStatus::Done), .. } if task == "t3"))));
}

#[test]
fn a_plan_the_chief_proposes_is_a_card_in_the_chat_to_approve_or_change() {
    let (ctx, mut world, mut client, mut view) = simple_live();
    let mut plan = week(&world);
    plan.approved = false;
    let frames = world.host.event(|cursor| Message::PlanUpsert { cursor, plan });
    world.deliver(frames);
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(has(&shown, "Approve and start") && has(&shown, "Change"), "{shown:?}");
    assert!(has(&shown, "GPT-6.1 Sol (high)"), "who would run each task: {shown:?}");
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(at(&shown, "Change")));
    assert_eq!(client.simple.composer, "About the plan: ");
    world.host.received.clear();
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(at(&shown, "Approve and start")));
    assert!(world.sent().iter().any(|m| matches!(m, Message::PlanCommand(c)
        if matches!(c.action, atomics_core::ops::PlanAction::ApproveAndStart) && c.digest.as_deref() == Some("digest-1"))));
}

#[test]
fn simple_approval_shows_agents_starting_until_a_session_connects() {
    let (ctx, mut world, mut client, mut view) = simple_live();
    let mut plan = week(&world);
    plan.approved = true;
    for task in &mut plan.tasks {
        task.status = atomics_core::plan::TaskStatus::Planned;
        task.session = None;
    }
    plan.tasks[0].status = atomics_core::plan::TaskStatus::Running;
    let frames = world.host.event(|cursor| Message::PlanUpsert { cursor, plan });
    world.deliver(frames);
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(has(&shown, "Starting 1 agent…"));
}

#[test]
fn a_planned_task_opens_with_its_brief_and_checks_and_leaves_approval_in_chat() {
    let (ctx, mut world, mut client, mut view) = simple_live();
    let mut plan = week(&world);
    plan.approved = false;
    let frames = world.host.event(|cursor| Message::PlanUpsert { cursor, plan });
    world.deliver(frames);
    let shown = settled(&ctx, &mut world, &mut client, &mut view, TALL);
    let chat_approval = last_at(&shown, "Approve and start");
    drawn(&ctx, &mut world, &mut client, &mut view, TALL, click(last_at(&shown, "Rename the session store")));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, TALL);
    assert_eq!(client.simple.task_open.as_deref(), Some("t7"));
    for wanted in ["Brief", "Goal", "Rename the module and its types.", "Acceptance checks", "Old files migrate"] {
        assert!(has(&shown, wanted), "{wanted}: {shown:?}");
    }
    assert!(has(&shown, "After Parser speed-up") && has(&shown, "Claude Sonnet 5.5"), "{shown:?}");
    // Long, it shows folded until asked.
    let wire = |shown: &[(String, Rect)]| shown.iter().any(|(text, _)| text.contains("anything the wire carries"));
    assert!(!wire(&shown) && has(&shown, "Show all"), "{shown:?}");
    drawn(&ctx, &mut world, &mut client, &mut view, TALL, click(last_at(&shown, "Show all")));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, TALL);
    assert!(wire(&shown) && has(&shown, "Show less"), "{shown:?}");
    // The card may still be painted behind the modal, but the modal adds no approval control.
    for (label, rect) in &shown {
        if label == "Approve and start" {
            assert_eq!(rect.center(), chat_approval, "only the chat card can offer approval");
        }
    }
    world.host.received.clear();
    drawn(&ctx, &mut world, &mut client, &mut view, TALL, click(chat_approval));
    assert!(!world.sent().iter().any(|m| matches!(m, Message::PlanCommand(_))));
}

#[test]
fn asking_the_chief_to_change_a_task_starts_a_message_about_it_and_escape_closes_the_task() {
    let (ctx, mut world, mut client, mut view) = simple_live();
    let mut plan = week(&world);
    plan.approved = false;
    let frames = world.host.event(|cursor| Message::PlanUpsert { cursor, plan });
    world.deliver(frames);
    atomics_ui::simple::open_task(&mut client, "t7");
    let shown = settled(&ctx, &mut world, &mut client, &mut view, TALL);
    drawn(&ctx, &mut world, &mut client, &mut view, TALL, click(at(&shown, "Ask the chief to change this task")));
    assert_eq!(client.simple.composer, "About task t7 “Rename the session store”: ");
    assert_eq!(client.simple.task_open, None);
    atomics_ui::simple::open_task(&mut client, "t1");
    let shown = settled(&ctx, &mut world, &mut client, &mut view, TALL);
    assert!(has(&shown, "Last report") && has(&shown, "Open diff"), "a running task's report: {shown:?}");
    let escape = |pressed| egui::Event::Key {
        key: egui::Key::Escape,
        physical_key: None,
        pressed,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    };
    drawn(&ctx, &mut world, &mut client, &mut view, TALL, vec![escape(true), escape(false)]);
    settled(&ctx, &mut world, &mut client, &mut view, TALL);
    assert_eq!(client.simple.task_open, None);
}

/// The simple fixture's chief, changed by `change`, as the host sends it.
fn chief_becomes(world: &mut World, change: impl FnOnce(&mut atomics_core::projection::SessionInfo)) {
    let mut chief = world.host.board.sessions.iter().find(|s| s.chief).unwrap().clone();
    change(&mut chief);
    let frames = world.host.event(|cursor| Message::SessionUpsert { cursor, session: chief });
    world.deliver(frames);
}

fn send_text(ctx: &egui::Context, world: &mut World, client: &mut Client, view: &mut View, text: &str) {
    let shown = settled(ctx, world, client, view, WIDE);
    let field = shown.iter().find(|(t, _)| {
        t.starts_with("Message the chief") || t.starts_with("Ask a question or describe what you want to change…")
    });
    drawn(ctx, world, client, view, WIDE, click(field.expect("the composer").1.center()));
    drawn(ctx, world, client, view, WIDE, vec![egui::Event::Text(text.into())]);
    let enter = |pressed| egui::Event::Key {
        key: egui::Key::Enter,
        physical_key: None,
        pressed,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    };
    drawn(ctx, world, client, view, WIDE, vec![enter(true), enter(false)]);
}

fn codex_permission_host() -> fake_host::FakeHost {
    let mut host = fake_host::simple();
    let chief = host.board.sessions.iter_mut().find(|s| s.chief).unwrap();
    chief.agent = "codex".into();
    chief.status = atomics_core::session::AgentStatus::NeedsInput;
    chief.pending_approvals = 1;
    let mut ask = host.board.approvals[0].clone();
    ask.id = "start-reviewer".into();
    ask.session = chief.id.clone();
    ask.tool = "mcp__atomics__atomics_start".into();
    ask.command = None;
    ask.reason = None;
    ask.input = json!({"agent":"codex","folder":"/work/cox","args":["-m","gpt-6.2-sol"],"prompt":"Review the six smoke-task reports."});
    host.board.approvals.push(ask);
    host
}

#[test]
fn simple_permission_card_shows_scope_inline_and_exposes_exact_arguments_before_a_decision() {
    for size in [WIDE, PHONE] {
        let (ctx, mut world, mut client, mut view) = live_with(codex_permission_host());
        client.mode = Some(atomics_core::config::UiMode::Simple);
        client.simple.pane = atomics_ui::simple::Pane::Chief;
        let shown = settled(&ctx, &mut world, &mut client, &mut view, size);
        assert!(has(&shown, "Start a Codex agent") && has(&shown, "/work/cox"));
        assert!(!has(&shown, "mcp__atomics__atomics_start"));
        assert!(at(&shown, "Start a Codex agent").y < at(&shown, "Allow once").y);
        assert!(at(&shown, "Allow once").y < at(&shown, atomics_ui::icons::ATTACH).y);
        click_on(&ctx, &mut world, &mut client, &mut view, size, "Request details");
        view.now_ms += 200.0;
        let details = settled(&ctx, &mut world, &mut client, &mut view, size);
        assert!(
            details.iter().any(|(s, _)| s.contains("mcp__atomics__atomics_start"))
                && details.iter().any(|(s, _)| s.contains("gpt-6.2-sol")),
            "{size:?} {details:?}"
        );
        assert!(client.approval_decisions.is_empty());
        click_on(&ctx, &mut world, &mut client, &mut view, size, "Deny");
        assert!(world.sent().iter().any(|m| matches!(m, Message::ApprovalDecide(d) if d.approval == "start-reviewer" && d.decision == Decision::Deny)));
    }
}

#[test]
fn simple_composer_has_a_stable_accessible_name_and_an_ime_commit_does_not_send() {
    let (ctx, mut world, mut client, mut view) = simple_live();
    ctx.enable_accesskit();
    chief_becomes(&mut world, |c| c.status = atomics_core::session::AgentStatus::Idle);
    click_on(&ctx, &mut world, &mut client, &mut view, WIDE, "Message the chief");
    let mut frame = |events| {
        view.now_ms += 16.0;
        let mut output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(WIDE.0, WIDE.1))),
                time: Some(view.now_ms / 1000.0),
                events,
                ..Default::default()
            },
            |ui| draw(ui, &mut world.driver, &mut client, &mut view),
        );
        output.textures_delta.clear();
        world.pump();
        output.platform_output.accesskit_update.unwrap()
    };
    let mut update = frame(text("Draft "));
    let field = update
        .nodes
        .iter()
        .find(|(_, n)| n.role() == egui::Role::MultilineTextInput && n.label() == Some("Message the chief"))
        .unwrap();
    assert!(field.1.description().unwrap().contains("Shift+Enter"));
    let id = field.0;
    assert_eq!(update.focus, id);
    frame(vec![egui::Event::Ime(egui::ImeEvent::Preedit { text: "好".into(), active_range_chars: None })]);
    let mut commit = vec![egui::Event::Ime(egui::ImeEvent::Commit("好".into()))];
    commit.extend(key(egui::Key::Enter));
    update = frame(commit);
    assert_eq!(update.focus, id);
    let tab = frame(key(egui::Key::Tab));
    let target = tab.nodes.iter().find(|(id, _)| *id == tab.focus).unwrap();
    assert!(
        target.1.label().is_some_and(|label| label.contains("Attach files")),
        "focus after the editor: {:?}",
        target.1.label()
    );
    assert!(client.simple.composer.contains("好"));
    assert!(world.host.steered.is_empty());
}

#[test]
fn simple_attachment_picker_reviews_files_and_cancel_preserves_the_draft() {
    use atomics_core::attachments::{FileInfo, hash};
    use atomics_ui::attachments::{Picking, Prepared, Selection, Source};
    use std::sync::{Arc, mpsc};

    struct Picker;
    impl Source for Picker {
        fn pick(&self) -> Option<Picking> {
            let (tx, rx) = mpsc::channel();
            let selected: Selection = Box::new(|_| {
                let bytes: Arc<[u8]> = Arc::from(&b"test"[..]);
                let info = FileInfo { name: "sample.txt".into(), size: bytes.len() as u64, sha256: hash(&bytes) };
                let (tx, rx) = mpsc::channel();
                tx.send(Ok(vec![Prepared { info, bytes }])).unwrap();
                rx
            });
            tx.send(Ok(Some(selected))).unwrap();
            Some(rx)
        }

        fn select(&self, _: Vec<egui::DroppedFileHandle>) -> Result<Selection, String> {
            panic!("the composer opens the picker")
        }
    }

    for size in [WIDE, PHONE] {
        let (ctx, mut world, mut client, mut view) = simple_live();
        world.driver.remote.set_attachment_source(Arc::new(Picker));
        client.simple.composer = "Keep this draft".into();
        let review = click_on(&ctx, &mut world, &mut client, &mut view, size, atomics_ui::icons::ATTACH);
        assert!(has(&review, "sample.txt · 4 bytes") && has(&review, "Send to chief"));
        let closed = click_on(&ctx, &mut world, &mut client, &mut view, size, "Cancel");
        assert!(!has(&closed, "Files for the chief"));
        assert_eq!(client.simple.composer, "Keep this draft");
        assert!(world.host.steered.is_empty());
    }
}

#[test]
fn clicking_the_composer_padding_and_escaping_blank_lines_keeps_the_draft_editable() {
    for expanded in [false, true] {
        let (ctx, mut world, mut client, mut view) = simple_live();
        client.simple.chat_focus = expanded;
        let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
        let padding = at(&shown, "Message the chief…") + vec2(15.0, 54.0);
        drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(padding));
        drawn(&ctx, &mut world, &mut client, &mut view, WIDE, text("Läs  "));
        assert_eq!(client.simple.composer, "Läs  ");
        let newline = press(egui::Key::Enter, egui::Modifiers::SHIFT);
        drawn(&ctx, &mut world, &mut client, &mut view, WIDE, newline.clone());
        drawn(&ctx, &mut world, &mut client, &mut view, WIDE, text("rad två"));
        drawn(&ctx, &mut world, &mut client, &mut view, WIDE, newline.clone());
        drawn(&ctx, &mut world, &mut client, &mut view, WIDE, newline);
        assert_eq!(client.simple.composer, "Läs  \nrad två\n\n");
        drawn(&ctx, &mut world, &mut client, &mut view, WIDE, key(egui::Key::Escape));
        assert_eq!(client.simple.composer, "Läs  \nrad två");
        assert_eq!(client.simple.chat_focus, expanded);
        drawn(&ctx, &mut world, &mut client, &mut view, WIDE, text("!"));
        assert_eq!(client.simple.composer, "Läs  \nrad två!");
        assert!(world.host.steered.is_empty());
        drawn(&ctx, &mut world, &mut client, &mut view, WIDE, key(egui::Key::Escape));
        assert!(!client.simple.chat_focus);
    }
}

#[test]
fn simple_composer_shift_enter_grows_the_box_and_plain_enter_sends() {
    use egui::os::OperatingSystem;
    for os in [OperatingSystem::Mac, OperatingSystem::Nix] {
        let (ctx, mut world, mut client, mut view) = simple_live();
        ctx.set_os(os);
        chief_becomes(&mut world, |c| c.status = atomics_core::session::AgentStatus::Idle);
        click_on(&ctx, &mut world, &mut client, &mut view, WIDE, "Message the chief");
        drawn(&ctx, &mut world, &mut client, &mut view, WIDE, text("line 1"));
        let before = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
        let shift = egui::Modifiers::SHIFT;
        let mut chord = vec![egui::Event::ModifiersChanged(shift)];
        chord.extend(press(egui::Key::Enter, shift));
        chord.push(egui::Event::ModifiersChanged(egui::Modifiers::NONE));
        drawn(&ctx, &mut world, &mut client, &mut view, WIDE, chord);
        assert_eq!(client.simple.composer, "line 1\n");
        assert!(world.host.steered.is_empty());

        drawn(&ctx, &mut world, &mut client, &mut view, WIDE, text("line 2"));
        let after = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
        let message = "line 1\nline 2";
        assert!(at(&after, message).y < at(&before, "line 1").y, "the composer grows up from the bottom");
        let visible: Vec<String> = ctx.data(|data| data.get_temp(egui::Id::NULL.with("visible-view-text"))).unwrap();
        assert!(visible.iter().any(|text| text == message));
        drawn(&ctx, &mut world, &mut client, &mut view, WIDE, press(egui::Key::Enter, egui::Modifiers::NONE));
        assert!(client.simple.composer.is_empty());
        assert_eq!(world.host.steered, [("chief".into(), message.into())]);
    }
}

#[test]
fn a_message_says_which_project_it_is_about_where_several_are_open() {
    let (ctx, mut world, mut client, mut view) = simple_live();
    chief_becomes(&mut world, |c| c.status = atomics_core::session::AgentStatus::Idle);
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(!has(&shown, "in: repo"), "project selection belongs to the toolbar");
    send_text(&ctx, &mut world, &mut client, &mut view, "Fix the docs");
    assert!(world.host.steered.iter().any(|(s, t)| s == "chief" && t == "Fix the docs"), "{:?}", world.host.steered);
    // A second project opens: the message names the one picked.
    let mut host = world.host.board.host.clone();
    host.projects.push(atomics_core::projection::ProjectInfo { root: "/w/other".into(), worktrees: Vec::new() });
    let frames = world.host.publish_host(host);
    world.deliver(frames);
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(at(&shown, "Workspace")));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(at(&shown, "other")));
    assert_eq!(client.simple.project.as_deref(), Some(Path::new("/w/other")));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(has(&shown, "other"), "{shown:?}");
    send_text(&ctx, &mut world, &mut client, &mut view, "Add a README");
    assert!(
        world.host.steered.iter().any(|(s, t)| s == "chief" && t == "In other: Add a README"),
        "{:?}",
        world.host.steered
    );
}

#[test]
fn a_message_shows_at_once_with_where_it_stands_until_the_conversation_has_it() {
    use atomics_core::ops::SessionAction;
    let (ctx, mut world, mut client, mut view) = simple_live();
    chief_becomes(&mut world, |c| c.status = atomics_core::session::AgentStatus::Working);
    send_text(&ctx, &mut world, &mut client, &mut view, "Ship the docs first");
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(has(&shown, "Ship the docs first") && has(&shown, "Waiting for the chief to finish its step"), "{shown:?}");
    click_on(&ctx, &mut world, &mut client, &mut view, WIDE, "Send now");
    assert!(world.sent().iter().any(|m| matches!(m, Message::SessionCommand(c)
        if matches!(&c.action, SessionAction::SendChiefNow { session, text } if session == "chief" && text == "Ship the docs first"))));
    assert_eq!(world.host.steered.iter().filter(|(_, text)| text == "Ship the docs first").count(), 1);
    // The user turn acknowledges the delivery and supplies its time.
    let mut trace = world.host.trace.clone();
    let mut prompt = trace.entries.iter().find(|e| e.turn.is_some()).unwrap().clone();
    prompt.seq = 77;
    prompt.at = world.driver.remote.trace_now_ms();
    prompt.turn = Some(atomics_core::trace::Turn {
        role: atomics_core::trace::TurnRole::User,
        text: "Ship the docs first".into(),
    });
    trace.entries.push(prompt);
    let frames = world.host.publish_trace(trace);
    world.deliver(frames);
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(client.simple.outbox.is_empty());
    assert_eq!(shown.iter().filter(|(t, _)| t == "Ship the docs first").count(), 1);
    assert!(has(&shown, "Delivered · just now"));
    assert!(!has(&shown, "Waiting for the chief to finish its step"));
}

#[test]
fn the_simple_composer_sends_now_with_the_classic_chord_and_stops_a_working_chief() {
    use atomics_core::ops::SessionAction;
    use atomics_core::session::AgentStatus;
    let (ctx, mut world, mut client, mut view) = simple_live();
    chief_becomes(&mut world, |c| c.status = AgentStatus::Working);
    client.simple.composer = "Check this immediately".into();
    client.simple.focus_composer = true;
    settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    drawn(
        &ctx,
        &mut world,
        &mut client,
        &mut view,
        WIDE,
        vec![egui::Event::Key {
            key: egui::Key::Enter,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::COMMAND,
        }],
    );
    assert!(world.sent().iter().any(|m| matches!(m, Message::SessionCommand(c)
        if matches!(&c.action, SessionAction::Steer { session, text, now: true, .. }
            if session == "chief" && text == "Check this immediately"))));
    client.simple.composer = "A draft for after the stop".into();
    let shown = click_on(&ctx, &mut world, &mut client, &mut view, WIDE, "Stop");
    assert!(!shown.iter().any(|(text, _)| text == "Stop"));
    assert_eq!(client.simple.composer, "A draft for after the stop");
    assert!(world.host.board.sessions.iter().any(|s| s.chief && s.id == "chief" && s.status == AgentStatus::Idle));
}

#[test]
fn before_the_chief_runs_the_first_message_starts_it_and_waits_for_it() {
    let mut host = fake_host::simple();
    host.board.sessions.retain(|s| !s.chief);
    host.trace = Default::default();
    let (ctx, mut world, mut client, mut view) = live_with(host);
    client.mode = Some(atomics_core::config::UiMode::Simple);
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(has(&shown, "What would you like to do?") && !has(&shown, "Start the chief"), "{shown:?}");
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(on(&shown, "Fix the failing tests")));
    assert_eq!(client.simple.composer, "Fix the failing tests and explain what was wrong");
    world.host.received.clear();
    // The example took the keyboard with it: Enter sends.
    settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    let enter = |pressed| egui::Event::Key {
        key: egui::Key::Enter,
        physical_key: None,
        pressed,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    };
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, vec![enter(true), enter(false)]);
    settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(
        world.host.host_commands.iter().any(|a| matches!(a, atomics_core::ops::HostAction::StartChief)),
        "the first message starts the chief"
    );
    // This host's chief is ready at once: the message goes to it, saying simple mode.
    settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(world.sent().iter().any(|m| matches!(m, Message::SessionCommand(c)
        if matches!(&c.action, atomics_core::ops::SessionAction::Steer { session, text, simple: true, .. }
            if session == "chief" && text == "Fix the failing tests and explain what was wrong"))));
}

#[test]
fn a_chief_at_its_own_question_shows_its_terminal_in_the_chat() {
    let (ctx, mut world, mut client, mut view) = simple_live();
    chief_becomes(&mut world, |c| c.status = atomics_core::session::AgentStatus::Starting);
    send_text(&ctx, &mut world, &mut client, &mut view, "Plan the week");
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(has(&shown, "Starting the chief…") && !has(&shown, "The chief needs a quick answer"));
    assert!(has(&shown, "waiting for the chief to be ready…"), "a message waits for it: {shown:?}");
    view.now_ms += (atomics_ui::simple::QUICK_ANSWER_AFTER + 1.0) * 1000.0;
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(has(&shown, "The chief needs a quick answer"), "{shown:?}");
    assert!(world.host.terminals["chief"].followed, "its terminal, right in the chat");
    chief_becomes(&mut world, |c| c.status = atomics_core::session::AgentStatus::Idle);
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(!has(&shown, "The chief needs a quick answer"), "the chat comes back");
}

#[test]
fn the_chiefs_terminal_opens_in_place_and_comes_back_to_the_chat() {
    use atomics_core::config::UiMode;
    let (ctx, mut world, mut client, mut view) = simple_live();
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    open_chief_terminal(&ctx, &mut world, &mut client, &mut view, WIDE, &shown);
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert_eq!(client.mode, Some(UiMode::Simple), "still simple mode");
    assert!(client.simple.chief_terminal && has(&shown, "←  Chat") && has(&shown, "Needs you (4)"), "{shown:?}");
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(at(&shown, "←  Chat")));
    assert!(!client.simple.chief_terminal);
}

#[test]
fn the_chief_shows_progress_before_the_first_transcript_event_arrives() {
    let mut host = fake_host::simple();
    host.trace = Default::default();
    host.board.plans.clear();
    let (ctx, mut world, mut client, mut view) = live_with(host);
    client.mode = Some(atomics_core::config::UiMode::Simple);
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(has(&shown, "Cogitating…") && !has(&shown, "Explain this project"), "{shown:?}");

    chief_becomes(&mut world, |chief| chief.status = atomics_core::session::AgentStatus::Idle);
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(!has(&shown, "Explain this project"), "no flash of the welcome screen while the trace catches up");
    view.now_ms += 1000.0;
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(!has(&shown, "Cogitating…") && has(&shown, "Explain this project"), "{shown:?}");
}

#[test]
fn a_working_chief_says_what_it_is_doing_and_an_empty_plan_is_not_shown() {
    let mut host = fake_host::simple();
    let chief = host.board.sessions.iter_mut().find(|s| s.chief).unwrap();
    chief.activity = Some(atomics_core::projection::ActivityInfo {
        steps: 3,
        threads: vec![
            atomics_core::projection::ThreadInfo {
                kind: "Explore".into(),
                running: true,
                steps: 3,
                ..Default::default()
            },
            atomics_core::projection::ThreadInfo { kind: "Finished".into(), running: false, ..Default::default() },
        ],
        recent_tools: ["mcp__atomics__atomics_plan_set", "Read"]
            .map(atomics_core::projection::ActivityStep::from_tool)
            .into(),
        ..Default::default()
    });
    host.board.plans.push(fake_host::closed_plan("blank", atomics_core::plan::PlanStatus::Open, ""));
    let (ctx, mut world, mut client, mut view) = live_with(host);
    client.mode = Some(atomics_core::config::UiMode::Simple);
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(has(&shown, "Working…") && has(&shown, "Updating the plan"), "{shown:?}");
    assert!(!has(&shown, "    Reading · Read"), "the rest is folded");
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(on(&shown, "Updating the plan")));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(!has(&shown, "    Reading · Read"), "chief tool calls stay in the terminal");
    assert!(has(&shown, "1 agent working") && !has(&shown, "Explore agent"), "{shown:?}");
    let shown = click_on(&ctx, &mut world, &mut client, &mut view, WIDE, "1 agent working");
    assert!(has(&shown, "Explore agent · 3 steps") && !has(&shown, "Finished agent"), "{shown:?}");
    assert!(!has(&shown, "Untitled plan"), "an empty plan is nothing yet");
}

#[test]
fn the_working_line_is_the_agents_own_status_and_ticks_on_between_readings() {
    use atomics_core::projection::ActivityInfo;
    use atomics_core::status_line::LiveLine;
    let mut host = fake_host::simple();
    let chief = host.board.sessions.iter_mut().find(|s| s.chief).unwrap();
    chief.activity = Some(ActivityInfo {
        live: Some(LiveLine { verb: "Fermenting".into(), elapsed: Some(14), tokens: Some(1100), thought: Some(1) }),
        ..Default::default()
    });
    let (ctx, mut world, mut client, mut view) = live_with(host);
    client.mode = Some(atomics_core::config::UiMode::Simple);
    let shown = settled(&ctx, &mut world, &mut client, &mut view, TALL);
    assert!(
        has(&shown, "Fermenting…") && shown.iter().any(|(t, _)| t == "14s") && !has(&shown, "thought for 1s"),
        "{shown:?}"
    );
    assert!(has(&shown, "Fermenting… 14s · 1.1k"), "the parser's row, short: {shown:?}");
    // Three seconds on with no new reading: the timer ticked on here.
    view.now_ms += 3000.0;
    let shown = settled(&ctx, &mut world, &mut client, &mut view, TALL);
    assert!(shown.iter().any(|(t, _)| t == "17s"), "{shown:?}");
    // A turn whose agent shows no status line counts from when it began.
    let began = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() - 125;
    chief_becomes(&mut world, |c| c.activity = Some(ActivityInfo { since: Some(began), ..Default::default() }));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, TALL);
    assert!(has(&shown, "Working…") && has(&shown, "2m "), "{shown:?}");
}

/// The work's tabs, as PNGs for the design review: the board and the tickets, wide and on a phone. Ignored by default;
/// `ATOMICS_WEB_HEADLESS_SHOTS=<folder>` says where they go.
#[test]
#[ignore]
fn headless_simple_tab_shots() {
    use atomics_ui::simple::{Pane, Work};
    let Some(dir) = std::env::var_os("ATOMICS_WEB_HEADLESS_SHOTS").map(PathBuf::from) else { return };
    std::fs::create_dir_all(&dir).unwrap();
    for theme in ["codex", "claude", "paper"] {
        for (name, size, work) in [
            ("wide-board", WIDE, Work::Board),
            ("phone-board", PHONE, Work::Board),
            ("wide-tickets", WIDE, Work::Tickets),
            ("phone-tickets", PHONE, Work::Tickets),
            ("wide-waves", WIDE, Work::Flow),
            ("phone-waves", PHONE, Work::Flow),
            ("wide-focus", WIDE, Work::Flow),
            ("phone-focus", PHONE, Work::Flow),
            ("wide-setup", WIDE, Work::Flow),
            ("phone-setup", PHONE, Work::Flow),
            ("wide-systems", WIDE, Work::Flow),
            ("phone-systems", PHONE, Work::Flow),
            ("wide-models", WIDE, Work::Flow),
            ("phone-models", PHONE, Work::Flow),
            ("wide-permission", WIDE, Work::Flow),
            ("phone-permission", PHONE, Work::Flow),
            ("wide-history", WIDE, Work::Flow),
            ("phone-history", PHONE, Work::Flow),
        ] {
            let mut host = if name.ends_with("permission") {
                codex_permission_host()
            } else if name.ends_with("waves") {
                migration_board()
            } else if name.ends_with("systems") {
                systems_host()
            } else if name.ends_with("models") {
                provider_host()
            } else {
                fake_host::simple()
            };
            if work == Work::Tickets {
                host.board.host.tickets = fake_host::ticket_reader().board.host.tickets;
            }
            if name.ends_with("setup") {
                host.board.host.management = fake_host::management().board.host.management;
            }
            let (ctx, mut world, mut client, mut view) = live_with(host);
            client.mode = Some(atomics_core::config::UiMode::Simple);
            view.looks = Looks::new(&atomics_core::theme::builtin(theme).unwrap());
            client.simple.chat_focus = name.ends_with("focus") || name.ends_with("history");
            client.simple.setup_open = name.ends_with("setup") || name.ends_with("systems");
            client.simple.systems_open = name.ends_with("systems");
            client.simple.work = work;
            client.simple.pane =
                if name.ends_with("models") || name.ends_with("permission") { Pane::Chief } else { Pane::Work };
            let mut raster = crate::test_raster::Raster::default();
            let mut last = None;
            let mut events = Vec::new();
            for frame in 0..40 {
                view.now_ms += 16.0;
                let input = egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(size.0, size.1))),
                    time: Some(view.now_ms / 1000.0),
                    events: std::mem::take(&mut events),
                    ..egui::RawInput::default()
                };
                let mut output = ctx.run_ui(input, |ui| draw(ui, &mut world.driver, &mut client, &mut view));
                if frame == 10 && (name.ends_with("models") || name.ends_with("history")) {
                    let label = match name {
                        "wide-history" => "Browse history",
                        "phone-history" => "This week's fixes",
                        _ => "Claude · sonnet",
                    };
                    let rect = output
                        .shapes
                        .iter()
                        .find_map(|shape| match &shape.shape {
                            egui::Shape::Text(t) if t.galley.text() == label => Some(t.visual_bounding_rect()),
                            _ => None,
                        })
                        .unwrap();
                    events = click(rect.center());
                }
                raster.feed(&output);
                output.textures_delta.clear();
                world.pump();
                last = Some(output);
            }
            let output = last.unwrap();
            let ppp = output.pixels_per_point;
            let px = [(size.0 * ppp).round() as usize, (size.1 * ppp).round() as usize];
            let image = raster.paint(&ctx, output, px, client.palette.background);
            let path = dir.join(format!("simple-{theme}-{name}.png"));
            crate::test_raster::save_png(&path, &image).unwrap();
            println!("saved {}", path.display());
        }
    }
}

#[test]
fn chief_messages_render_lists_emphasis_and_code_in_the_transcript() {
    let mut host = fake_host::simple();
    let reply = host
        .trace
        .entries
        .iter_mut()
        .rev()
        .find_map(|entry| entry.turn.as_mut().filter(|turn| turn.role == atomics_core::trace::TurnRole::Chief))
        .unwrap();
    reply.text = "## Release notes\n\n- **Coast** uses `coast.html`. It is *ready*.\n1. Read the [guide](https://example.org/guide).\n\n```sh\ncargo check\n```\n\n| Page | Content | Agent |\n|---|---|---|\n| `sun.html` | Solar layers | Haiku |\n| `moon.html` | Phases | Haiku |".into();
    let (ctx, mut world, mut client, mut view) = live_with(host);
    client.mode = Some(atomics_core::config::UiMode::Simple);
    let shown = settled(&ctx, &mut world, &mut client, &mut view, PHONE);
    assert!(has(&shown, "Page") && has(&shown, "Solar layers") && has(&shown, "moon.html"));
    // Each run of text is laid out whole, its markers gone: the bullet is drawn, the number stays.
    for text in ["Release notes", "Coast uses coast.html. It is ready.", "1.", "Read the guide.", "cargo check"] {
        assert!(shown.iter().any(|(s, _)| s == text), "missing rendered {text}: {shown:?}");
    }
    assert!(!shown.iter().any(|(text, _)| text.contains("|---")));
    assert!(
        !shown.iter().any(|(s, _)| s.contains("**") || s.contains('`') || s.starts_with("- ") || s.contains("](")),
        "no Markdown syntax left: {shown:?}"
    );
}

#[test]
fn the_chief_reply_is_in_the_chat_typeface_with_its_code_in_the_monospace_one() {
    let mut host = fake_host::simple();
    let turn = host
        .trace
        .entries
        .iter_mut()
        .rev()
        .find_map(|entry| entry.turn.as_mut().filter(|t| t.role == atomics_core::trace::TurnRole::Chief))
        .unwrap();
    turn.text = "**Verified**. Written to `coast.html`.".into();
    let (ctx, mut world, mut client, mut view) = live_with(host);
    client.mode = Some(atomics_core::config::UiMode::Simple);
    settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    let output = ctx.run_ui(
        egui::RawInput {
            screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(WIDE.0, WIDE.1))),
            ..Default::default()
        },
        |ui| draw(ui, &mut world.driver, &mut client, &mut view),
    );
    let galley = |label: &str| {
        output
            .shapes
            .iter()
            .find_map(|s| match &s.shape {
                egui::Shape::Text(t) if t.galley.text() == label => Some(t.galley.clone()),
                _ => None,
            })
            .unwrap_or_else(|| panic!("{label:?} is not drawn"))
    };
    let chief = galley("Chief").job.sections[0].format.font_id.family.clone();
    // One paragraph, one galley: the bold word, the words after it and the code wrap and sit together.
    let reply = galley("Verified. Written to coast.html.");
    let format = |words: &str| {
        let at = reply.job.text.find(words).unwrap();
        &reply.job.sections.iter().find(|s| (s.byte_range.start.0..s.byte_range.end.0).contains(&at)).unwrap().format
    };
    assert_ne!(format("Verified").coords, Default::default(), "bold asks the chat's typeface for a weight");
    assert_eq!(format("Verified").font_id.family, chief);
    assert_eq!(format("Written").font_id.family, chief, "the reply is in the chat's typeface, not the theme's mono");
    assert_ne!(format("coast.html").font_id.family, chief, "code is in the monospace face");
    assert!(format("coast.html").font_id.size < format("Written").font_id.size, "and a step smaller to match");
}

#[test]
fn simple_usage_tracks_span_the_rail_and_the_model_sits_beside_the_chief() {
    for size in [WIDE, PHONE] {
        let (ctx, mut world, mut client, mut view) = live_with(provider_host());
        client.mode = Some(atomics_core::config::UiMode::Simple);
        let shown = settled(&ctx, &mut world, &mut client, &mut view, size);
        let title = at(&shown, "Chief");
        let model = at(&shown, "Claude · sonnet");
        assert!((title.y - model.y).abs() < 8.0 && (model.x - title.x).abs() < 105.0, "{size:?} {title:?} {model:?}");
        if size == WIDE {
            let output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(WIDE.0, WIDE.1))),
                    ..Default::default()
                },
                |ui| draw(ui, &mut world.driver, &mut client, &mut view),
            );
            // A full window's fill covers its track, so tracks are counted by where they sit.
            let tracks = output
                .shapes
                .iter()
                .filter_map(|s| match &s.shape {
                    egui::Shape::Rect(r)
                        if r.rect.top() > WIDE.1 - 105.0
                            && r.rect.right() <= atomics_ui::simple::RAIL
                            && r.rect.width() >= atomics_ui::simple::RAIL - 30.0
                            && (r.rect.height() - 3.0).abs() < 0.01 =>
                    {
                        Some((r.rect.top() * 10.0).round() as i64)
                    }
                    _ => None,
                })
                .collect::<std::collections::BTreeSet<_>>()
                .len();
            assert_eq!(tracks, 4, "each provider has a full-width track for its five-hour and weekly windows");
        }
    }
}

#[test]
fn provider_usage_is_pinned_below_the_plans_and_the_header_keeps_one_inbox_count() {
    let (ctx, mut world, mut client, mut view) = simple_host(None);
    client.mode = Some(atomics_core::config::UiMode::Simple);
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    let waiting = atomics_ui::simple::waiting(&world.driver.remote);
    assert!(has(&shown, &format!("●  {waiting} need you")), "the same count as the list: {shown:?}");
    for provider in ["Claude", "Codex"] {
        let rect =
            shown.iter().find(|(t, r)| t == provider && r.left() < atomics_ui::simple::RAIL).expect("provider meter").1;
        assert!(
            rect.right() <= atomics_ui::simple::RAIL && rect.top() > WIDE.1 - 105.0,
            "meter in the rail footer: {rect:?}"
        );
    }
    // The workspace's menu: its projects and the Project menu's own items.
    let workspace = shown.iter().find(|(t, r)| t == "repo" && r.top() < 40.0).expect("the workspace").1.center();
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(workspace));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(has(&shown, "Projects") && has(&shown, "Open project…"), "{shown:?}");
}

#[test]
fn work_opens_on_the_flow_and_keeps_every_request_one_click_away() {
    for size in [WIDE, PHONE] {
        let (ctx, mut world, mut client, mut view) = simple_live();
        client.simple.pane = atomics_ui::simple::Pane::Work;
        let shown = settled(&ctx, &mut world, &mut client, &mut view, size);
        let inbox = at(&shown, "Needs you (4)");
        assert!(!has(&shown, "Your answer…"));
        let row = last_at(&shown, "Parser speed-up");
        assert!(row.y < size.1 * 0.6, "first task is visible above the fold: {row:?}");
        drawn(&ctx, &mut world, &mut client, &mut view, size, click(inbox));
        let shown = settled(&ctx, &mut world, &mut client, &mut view, size);
        assert!(has(&shown, "Your answer…") && has(&shown, "Allow"), "{shown:?}");
    }
}

#[test]
fn simple_tickets_keeps_the_reader_and_its_search_in_the_tab() {
    let mut host = fake_host::simple();
    let new_plan = host.board.plans.remove(0);
    host.board.plans.clear();
    host.board.host.tickets = fake_host::ticket_reader().board.host.tickets;
    let (ctx, mut world, mut client, mut view) = live_with(host);
    client.mode = Some(atomics_core::config::UiMode::Simple);
    client.simple.work = atomics_ui::simple::Work::Tickets;
    client.simple.pane = atomics_ui::simple::Pane::Work;
    let shown = settled(&ctx, &mut world, &mut client, &mut view, PHONE);
    assert!(has(&shown, "Search tickets…"));
    assert!(!shown.iter().any(|(word, _)| word == "×"), "an embedded reader has no close-panel control");
    drawn(&ctx, &mut world, &mut client, &mut view, PHONE, click(at(&shown, "ENG-123")));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, PHONE);
    assert!(has(&shown, "Back to results"), "{shown:?}");
    drawn(&ctx, &mut world, &mut client, &mut view, PHONE, click(at(&shown, "Plan with chief")));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, PHONE);
    world.host.board.plans.push(new_plan.clone());
    drawn(&ctx, &mut world, &mut client, &mut view, PHONE, click(on(&shown, "Plan with chief ⏎")));
    assert!(world.host.host_commands.iter().any(|action| matches!(action, atomics_core::ops::HostAction::Tickets {ticket, ..}
        if matches!(ticket.as_ref(), atomics_core::ticket_ui::TicketAction::Plan {ticket, ..} if ticket.key.as_deref() == Some("ENG-123")))));
    let frames = world.host.event(|cursor| Message::PlanUpsert { cursor, plan: new_plan.clone() });
    world.deliver(frames);
    settled(&ctx, &mut world, &mut client, &mut view, PHONE);
    assert_eq!(client.simple.pane, atomics_ui::simple::Pane::Chief);
    assert_eq!(view.desk.plan.as_deref(), Some(new_plan.id.as_str()));
}

#[test]
fn a_phone_finds_a_finished_board_by_title_and_opens_its_history() {
    let (ctx, mut world, mut client, mut view) = simple_live();
    client.simple.pane = atomics_ui::simple::Pane::Plans;
    let shown = settled(&ctx, &mut world, &mut client, &mut view, PHONE);
    drawn(&ctx, &mut world, &mut client, &mut view, PHONE, click(at(&shown, "Find a chat or plan…")));
    drawn(&ctx, &mut world, &mut client, &mut view, PHONE, vec![egui::Event::Text("THEME".into())]);
    let shown = settled(&ctx, &mut world, &mut client, &mut view, PHONE);
    assert!(has(&shown, "Theme picker") && !has(&shown, "This week's fixes"));
    drawn(&ctx, &mut world, &mut client, &mut view, PHONE, click(at(&shown, "Theme picker")));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, PHONE);
    assert!(has(&shown, "Theme picker") && client.simple.pane == atomics_ui::simple::Pane::Work, "{shown:?}");
}

#[test]
fn a_wide_window_can_resize_the_even_split_between_chief_and_work() {
    let (ctx, mut world, mut client, mut view) = simple_live();
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    let initial = at(&shown, "•••").x;
    let divider = pos2((WIDE.0 + atomics_ui::simple::RAIL) / 2.0, WIDE.1 / 2.0);
    let moved = divider + vec2(150.0, 0.0);
    for events in [pointer(divider, true), vec![egui::Event::PointerMoved(moved)], pointer(moved, false)] {
        drawn(&ctx, &mut world, &mut client, &mut view, WIDE, events);
    }
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!((at(&shown, "•••").x - initial - 150.0).abs() < 2.0, "dragging widens the chat");
    assert!(has(&shown, "Needs you") && has(&shown, "Message the chief…"));
    settled(&ctx, &mut world, &mut client, &mut view, PHONE);
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!((at(&shown, "•••").x - initial - 150.0).abs() < 2.0, "return to the chosen split");
    for _ in 0..2 {
        drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(moved));
    }
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!((at(&shown, "•••").x - initial).abs() < 2.0, "double-click restores equal widths");
}

#[test]
fn expanded_chat_restores_the_board_tab_and_draft() {
    let (ctx, mut world, mut client, mut view) = simple_live();
    client.simple.work = atomics_ui::simple::Work::Board;
    client.simple.composer = "Keep this draft".into();
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    // The expand button sits right of the chief's "•••" menu.
    let menu = at(&shown, "•••");
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(menu + vec2(36.0, 0.0)));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    let tabs = |shown: &[(String, Rect)]| shown.iter().any(|(text, _)| text == "Board");
    assert!(has(&shown, "Keep this draft") && !tabs(&shown), "{shown:?}");
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, key(egui::Key::Escape));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(tabs(&shown) && client.simple.work == atomics_ui::simple::Work::Board);
}

#[test]
fn internal_review_and_the_delivery_route_are_visible_in_the_flow() {
    let (ctx, mut world, mut client, mut view) = simple_live();
    let mut plan = week(&world);
    let mut review = plan.tasks[0].clone();
    review.id = atomics_core::plan::REVIEW_TASK.into();
    review.title = "Final review".into();
    review.status = atomics_core::plan::TaskStatus::Running;
    plan.tasks.push(review);
    let frames = world.host.event(|cursor| Message::PlanUpsert { cursor, plan });
    world.deliver(frames);
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(
        has(&shown, "Final review in progress")
            && has(&shown, "Inspecting the integrated changes")
            && !has(&shown, "Final review passed")
    );
}

fn migration_board() -> fake_host::FakeHost {
    use atomics_core::plan::TaskStatus;
    let mut host = fake_host::simple();
    let plan = host.board.plans.iter_mut().find(|p| p.id == "p1").unwrap();
    plan.goal = "Frontend migration".into();
    plan.notebook.clear();
    let template = plan.tasks[0].clone();
    let agent = host.board.sessions.iter().find(|s| s.id == "s1").unwrap().clone();
    host.board.sessions.retain(|s| s.chief);
    plan.tasks = (0..100)
        .map(|i| {
            let mut task = template.clone();
            task.id = format!("task-{i}");
            task.title = format!("Component {i}");
            task.depends_on = (i >= 20).then(|| format!("task-{}", i - 20)).into_iter().collect();
            task.status = match i {
                0..20 => TaskStatus::Done,
                20..40 => TaskStatus::Running,
                _ => TaskStatus::Planned,
            };
            task.session = None;
            task.report = None;
            task.brief = format!("Migrate {} and verify its behavior.", task.title);
            if task.status == TaskStatus::Running {
                let mut session = agent.clone();
                session.id = format!("agent-{i}");
                session.title = task.title.clone();
                session.task =
                    Some(atomics_core::projection::TaskLink { plan: plan.id.clone(), task: task.id.clone() });
                task.session = Some(session.id.clone());
                host.board.sessions.push(session);
            }
            task
        })
        .collect();
    host
}

#[test]
fn large_boards_open_on_the_active_dependency_wave_and_search_across_waves() {
    let host = migration_board();
    let (ctx, mut world, mut client, mut view) = live_with(host);
    client.mode = Some(atomics_core::config::UiMode::Simple);
    client.simple.pane = atomics_ui::simple::Pane::Work;
    let shown = settled(&ctx, &mut world, &mut client, &mut view, PHONE);
    assert!(has(&shown, "Wave 2 of 5"), "the running wave opens first");
    assert!(has(&shown, "20 running") && has(&shown, "Component 20"));
    drawn(&ctx, &mut world, &mut client, &mut view, PHONE, click(at(&shown, "Find a task…")));
    drawn(&ctx, &mut world, &mut client, &mut view, PHONE, vec![egui::Event::Text("Component 99".into())]);
    let shown = settled(&ctx, &mut world, &mut client, &mut view, PHONE);
    assert!(has(&shown, "Component 99") && !has(&shown, "Component 20"));
    drawn(&ctx, &mut world, &mut client, &mut view, PHONE, click(last_at(&shown, "Component 99")));
    assert_eq!(client.simple.task_open.as_deref(), Some("task-99"));
}

#[test]
fn all_five_flow_counts_fit_the_phone() {
    let (ctx, mut world, mut client, mut view) = simple_live();
    client.simple.pane = atomics_ui::simple::Pane::Work;
    let size = (350.0, 800.0);
    let drawn = settled(&ctx, &mut world, &mut client, &mut view, size);
    for label in ["4 running", "1 review", "1 blocked", "1 planned", "1 done"] {
        let bounds = drawn.iter().find(|(s, _)| s == label).unwrap().1;
        assert!(bounds.right() <= size.0 - 10.0, "{label} is clipped at {bounds:?}");
    }
}

#[test]
fn completing_the_open_board_keeps_its_final_flow_on_screen() {
    use atomics_core::plan::{PlanStatus, TaskStatus};
    let (ctx, mut world, mut client, mut view) = simple_live();
    client.simple.pane = atomics_ui::simple::Pane::Work;
    let _ = settled(&ctx, &mut world, &mut client, &mut view, PHONE);
    let mut finished = week(&world);
    let mut next = finished.clone();
    next.id = "next".into();
    next.goal = "Next release".into();
    let frames = world.host.event(|cursor| Message::PlanUpsert { cursor, plan: next });
    world.deliver(frames);
    finished.status = PlanStatus::Completed;
    for task in &mut finished.tasks {
        task.status = TaskStatus::Done;
    }
    let frames = world.host.event(|cursor| Message::PlanUpsert { cursor, plan: finished });
    world.deliver(frames);
    let drawn = settled(&ctx, &mut world, &mut client, &mut view, PHONE);
    assert!(has(&drawn, "This week's fixes") && has(&drawn, "8 done") && !has(&drawn, "Needs you ("));
}

fn provider_host() -> fake_host::FakeHost {
    use atomics_core::config::ChiefAgent::{Claude, Codex, Opencode};
    use atomics_core::projection::{AvailableChiefs, ChiefAuth, ChiefProvider, ChiefSelection};
    let mut host = fake_host::simple();
    host.board.host.management = fake_host::management().board.host.management;
    host.board.host.available_chiefs = Some(AvailableChiefs {
        selected: ChiefSelection { agent: Claude, model: Some("sonnet".into()) },
        providers: vec![
            ChiefProvider {
                agent: Claude,
                auth: ChiefAuth::SignedIn,
                installed: true,
                models: vec!["sonnet".into()],
                ..Default::default()
            },
            ChiefProvider {
                agent: Codex,
                auth: ChiefAuth::SignedIn,
                installed: true,
                models: vec!["gpt-6.2-sol".into()],
                ..Default::default()
            },
            ChiefProvider {
                agent: Opencode,
                unavailable_reason: Some("Provider unavailable".into()),
                ..Default::default()
            },
        ],
        needs_confirmation: true,
        switching: false,
    });
    host
}

#[test]
fn simple_chief_picker_opens_and_selects_a_model_for_each_provider() {
    use atomics_core::config::ChiefAgent::{Claude, Codex};

    for (agent, name, initial, next) in
        [(Claude, "Claude", "sonnet", "opus"), (Codex, "Codex", "gpt-6.2-sol", "gpt-6.2-astra")]
    {
        let mut host = provider_host();
        host.host_confirmed = false;
        host.headless = true;
        let options = host.board.host.available_chiefs.as_mut().unwrap();
        options.selected.agent = agent;
        options.selected.model = Some(initial.into());
        options.needs_confirmation = false;
        options.providers.iter_mut().find(|p| p.agent == agent).unwrap().models.push(next.into());
        let chief = host.board.sessions.iter_mut().find(|s| s.chief).unwrap();
        chief.agent = agent.name().into();
        chief.status = atomics_core::session::AgentStatus::Idle;
        let (ctx, mut world, mut client, mut view) = live_with(host);
        client.mode = Some(atomics_core::config::UiMode::Simple);
        let menu = click_on(&ctx, &mut world, &mut client, &mut view, WIDE, &format!("{name} · {initial}"));
        assert!(has(&menu, next), "the picker for {agent:?} did not open");
        drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(at(&menu, next)));
        assert!(world.host.host_commands.iter().any(|a| matches!(a,
            HostAction::SetChiefModel { agent: sent, model, expected_session: Some(session), confirm_interrupt: false }
                if *sent == agent && model == next && session == "chief"
        )));
    }
}

#[test]
fn simple_chief_picker_opens_without_host_access_and_explains_the_disabled_models() {
    let mut host = provider_host();
    host.host_confirmed = false;
    let (ctx, mut world, mut client, mut view) = live_with(host);
    client.mode = Some(atomics_core::config::UiMode::Simple);
    let menu = click_on(&ctx, &mut world, &mut client, &mut view, WIDE, "Claude · sonnet");
    assert!(has(&menu, "Changing the chief model requires Host access."));
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(at(&menu, "gpt-6.2-sol")));
    assert!(world.host.host_commands.is_empty());
}

#[test]
fn codex_chief_picker_submits_a_custom_model_in_both_views() {
    use atomics_core::config::{ChiefAgent::Codex, UiMode};
    for mode in [UiMode::Simple, UiMode::Full] {
        let mut host = provider_host();
        host.headless = true;
        host.host_confirmed = false;
        let options = host.board.host.available_chiefs.as_mut().unwrap();
        options.selected.agent = Codex;
        options.selected.model = Some("gpt-6.2-sol".into());
        options.needs_confirmation = false;
        let (ctx, mut world, mut client, mut view) = live_with(host);
        client.mode = Some(mode);
        let label = if mode == UiMode::Simple { "Codex ·" } else { "codex ·" };
        let menu = click_on(&ctx, &mut world, &mut client, &mut view, WIDE, label);
        drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(at(&menu, "Custom model…")));
        click_on(&ctx, &mut world, &mut client, &mut view, WIDE, "Model name");
        drawn(&ctx, &mut world, &mut client, &mut view, WIDE, text("gpt-6.2-custom"));
        click_on(&ctx, &mut world, &mut client, &mut view, WIDE, "Use model");
        assert!(world.host.host_commands.iter().any(|a| matches!(a,
            HostAction::SetChiefModel { agent: Codex, model, expected_session: Some(session), confirm_interrupt: false }
                if model == "gpt-6.2-custom" && session == "chief"
        )), "{mode:?}: {:?}", world.host.host_commands);
    }
}

#[test]
fn a_finished_board_opened_from_history_can_follow_up_in_its_thread() {
    let mut host = fake_host::simple();
    host.board.plans.retain(|p| p.status == atomics_core::plan::PlanStatus::Completed);
    let finished = host.board.plans[0].id.clone();
    let (ctx, mut world, mut client, mut view) = live_with(host);
    client.mode = Some(atomics_core::config::UiMode::Simple);
    chief_becomes(&mut world, |c| c.status = atomics_core::session::AgentStatus::Idle);
    let title = world.host.board.plans[0].goal.clone();
    client.simple.plan_query = title.to_lowercase();
    let history = click_on(&ctx, &mut world, &mut client, &mut view, WIDE, "Browse history");
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(last_at(&history, &title)));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(has(&shown, "Plan history") && has(&shown, "Message the chief…"));
    send_text(&ctx, &mut world, &mut client, &mut view, "What did the reviewer verify?");
    let prompt = format!("[Plan {finished}]\nWhat did the reviewer verify?");
    assert!(world.host.steered.iter().any(|(session, text)| session == "chief" && text == &prompt));
    assert_eq!(world.host.board.plans[0].status, atomics_core::plan::PlanStatus::Completed);
}

#[test]
fn a_pending_chief_switch_keeps_the_current_provider_and_model_visible() {
    let mut host = provider_host();
    host.board.host.available_chiefs.as_mut().unwrap().switching = true;
    let (ctx, mut world, mut client, mut view) = live_with(host);
    client.mode = Some(atomics_core::config::UiMode::Simple);
    let shown = settled(&ctx, &mut world, &mut client, &mut view, PHONE);
    assert!(has(&shown, "Claude · sonnet") && has(&shown, "Switching chief…"));
    drawn(&ctx, &mut world, &mut client, &mut view, PHONE, click(at(&shown, "Claude · sonnet")));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, PHONE);
    assert!(!has(&shown, "gpt-6.2-sol"));
}

#[test]
fn simple_provider_picker_confirms_a_busy_handoff_against_the_displayed_session() {
    use atomics_core::config::ChiefAgent::Codex;
    let host = provider_host();
    let (ctx, mut world, mut client, mut view) = live_with(host);
    client.mode = Some(atomics_core::config::UiMode::Simple);
    let shown = settled(&ctx, &mut world, &mut client, &mut view, PHONE);
    drawn(&ctx, &mut world, &mut client, &mut view, PHONE, click(at(&shown, "Claude · sonnet")));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, PHONE);
    assert!(has(&shown, "Provider unavailable") && has(&shown, "Signed in"));
    drawn(&ctx, &mut world, &mut client, &mut view, PHONE, click(at(&shown, "gpt-6.2-sol")));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, PHONE);
    assert!(
        shown.iter().any(|(s, _)| s.contains("handoff"))
            && !world.host.host_commands.iter().any(|a| matches!(a, HostAction::SetChiefModel { .. }))
    );
    drawn(&ctx, &mut world, &mut client, &mut view, PHONE, click(at(&shown, "Switch chief")));
    assert!(world.host.host_commands.iter().any(|a|matches!(a, HostAction::SetChiefModel { agent:Codex, model, expected_session:Some(s), confirm_interrupt:true } if model=="gpt-6.2-sol" && s=="chief")));
}

#[test]
fn fullscreen_rail_lists_open_sessions_and_opens_earlier_chats_from_history() {
    let mut host = fake_host::simple();
    let mut earlier = host.trace.entries.iter().find(|e| e.turn.is_some()).unwrap().clone();
    earlier.session_id = "earlier-chief".into();
    earlier.plan_id = None;
    earlier.turn = Some(atomics_core::trace::Turn {
        role: atomics_core::trace::TurnRole::User,
        text: "Where does the importer read files?".into(),
    });
    host.trace.entries.insert(0, earlier);
    let (ctx, mut world, mut client, mut view) = live_with(host);
    client.mode = Some(atomics_core::config::UiMode::Simple);
    client.simple.chat_focus = true;
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(has(&shown, "New plan") && has(&shown, "Active session"));
    assert!(!has(&shown, "Chats") && !has(&shown, "Where does the importer read files?"));
    click_on(&ctx, &mut world, &mut client, &mut view, WIDE, "Browse history");
    click_on(&ctx, &mut world, &mut client, &mut view, WIDE, "Where does the importer read files?");
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(client.simple.chat_focus && has(&shown, "Back to current chat"));
    assert!(!has(&shown, "Message the chief…"), "a saved conversation cannot accidentally steer the active chief");
    click_on(&ctx, &mut world, &mut client, &mut view, WIDE, "Back to current chat");
    assert!(has(&settled(&ctx, &mut world, &mut client, &mut view, WIDE), "Message the chief…"));
}

#[test]
fn focused_chat_can_search_an_older_plan_without_leaving_fullscreen() {
    let (ctx, mut world, mut client, mut view) = simple_live();
    client.simple.chat_focus = true;
    let shown = settled(&ctx, &mut world, &mut client, &mut view, PHONE);
    drawn(&ctx, &mut world, &mut client, &mut view, PHONE, click(at(&shown, "This week's fixes")));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, PHONE);
    drawn(&ctx, &mut world, &mut client, &mut view, PHONE, click(at(&shown, "Find a chat or plan…")));
    drawn(&ctx, &mut world, &mut client, &mut view, PHONE, vec![egui::Event::Text("theme".into())]);
    let shown = settled(&ctx, &mut world, &mut client, &mut view, PHONE);
    drawn(&ctx, &mut world, &mut client, &mut view, PHONE, click(at(&shown, "Theme picker")));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, PHONE);
    assert!(
        client.simple.chat_focus && has(&shown, "Theme picker") && !has(&shown, "Docs first if you have to choose.")
    );
}

#[test]
fn archived_plans_offer_the_final_board_without_a_follow_up() {
    let mut host = fake_host::simple();
    host.board.plans.retain(|p| p.id == "p0");
    host.board.plans[0].status = atomics_core::plan::PlanStatus::Archived;
    let (ctx, mut world, mut client, mut view) = live_with(host);
    client.mode = Some(atomics_core::config::UiMode::Simple);
    let title = world.host.board.plans[0].goal.clone();
    client.simple.plan_query = title.to_lowercase();
    let history = click_on(&ctx, &mut world, &mut client, &mut view, WIDE, "Browse history");
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(last_at(&history, &title)));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(has(&shown, "Archived ·") && has(&shown, "View final board"));
    assert!(!has(&shown, "Message the chief…"), "archived boards discard new turns");
}

#[test]
fn reopened_old_chat_keeps_the_conversation_layout() {
    use atomics_core::trace::{Turn, TurnRole};
    for id in ["earlier-chief", "chat-1234567890abcdef1234567890abcdef"] {
        let mut host = fake_host::simple();
        let template = host.trace.entries.iter().find(|e| e.turn.is_some()).unwrap().clone();
        for (n, (role, text)) in [
            (TurnRole::User, "A saved conversation"),
            (TurnRole::Chief, "The earlier answer"),
            (TurnRole::User, "A follow-up"),
        ]
        .into_iter()
        .enumerate()
        {
            let mut entry = template.clone();
            entry.seq += 100 + n as u64;
            entry.session_id = id.into();
            entry.chat_id = id.starts_with("chat-").then(|| id.to_owned());
            entry.plan_id = None;
            entry.turn = Some(Turn { role, text: text.into() });
            host.trace.entries.push(entry);
        }
        let (ctx, mut world, mut client, mut view) = live_with(host);
        client.mode = Some(atomics_core::config::UiMode::Simple);
        let menu = click_on(&ctx, &mut world, &mut client, &mut view, WIDE, "Browse history");
        drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(last_at(&menu, "A saved conversation")));
        let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
        let left = at(&shown, "The earlier answer");
        let right = at(&shown, "A follow-up");
        let centre = (WIDE.0 + atomics_ui::simple::RAIL) / 2.0;
        assert!((left.x - (centre - 320.0)).abs() < 85.0, "{id}: {left:?}");
        assert!((right.x - (centre + 320.0)).abs() < 75.0, "{id}: {right:?}");
        assert!(left.y < right.y && right.y < WIDE.1 * 0.45);
        assert!(!has(&shown, "How can I help?") && !has(&shown, "Your work shows here"));
        if id.starts_with("chat-") {
            assert!(at(&shown, "Message the chief…").y > WIDE.1 * 0.8);
        }
    }
}

#[test]
fn welcome_and_rail_buttons_paint_hover_on_entry_and_press_under_the_pointer() {
    for label in ["Explain this project", "Fix the failing tests", "Suggest improvements", "New plan", "Browse history"]
    {
        let (ctx, mut world, mut client, mut view) = simple_live();
        let shown = click_on(&ctx, &mut world, &mut client, &mut view, WIDE, "New chat");
        let point = at(&shown, label);
        let mut frame = |events| {
            view.now_ms += 16.0;
            let output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(WIDE.0, WIDE.1))),
                    time: Some(view.now_ms / 1000.0),
                    events,
                    ..Default::default()
                },
                |ui| draw(ui, &mut world.driver, &mut client, &mut view),
            );
            let styles: Vec<_> = output
                .shapes
                .iter()
                .filter_map(|shape| {
                    if let egui::Shape::Rect(rect) = &shape.shape
                        && shape.clip_rect.contains(point)
                        && rect.rect.contains(point)
                        && rect.rect.height() < 50.0
                    {
                        Some((rect.fill, rect.stroke.color))
                    } else {
                        None
                    }
                })
                .collect();
            output.drop_without_applying_deltas();
            world.pump();
            styles
        };
        let resting = frame(vec![egui::Event::PointerGone]);
        let hover = frame(vec![egui::Event::PointerMoved(point)]);
        assert_ne!(resting, hover, "{label} must answer the first hover frame");
        let pressed = frame(vec![egui::Event::PointerButton {
            pos: point,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: egui::Modifiers::NONE,
        }]);
        assert_ne!(hover, pressed, "{label} needs distinct pressed feedback");
    }
}

#[test]
fn history_disclosures_stay_open_and_escape_or_select_dismisses_the_popup() {
    let (ctx, mut world, mut client, mut view) = simple_live();
    click_on(&ctx, &mut world, &mut client, &mut view, WIDE, "Browse history");
    for open in [true, false, true] {
        click_on(&ctx, &mut world, &mut client, &mut view, WIDE, "Completed (1)");
        view.now_ms += 180.0;
        let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
        assert!(egui::Popup::is_any_open(&ctx));
        assert_eq!(has(&shown, "Theme picker"), open);
    }
    click_on(&ctx, &mut world, &mut client, &mut view, WIDE, "Theme picker");
    assert!(!egui::Popup::is_any_open(&ctx));
    click_on(&ctx, &mut world, &mut client, &mut view, WIDE, "Browse history");
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, key(egui::Key::Escape));
    assert!(!egui::Popup::is_any_open(&ctx));
}

#[test]
fn chat_and_board_can_switch_directly_from_the_rail_without_losing_the_draft() {
    let mut host = fake_host::simple();
    host.board.host.active_chief_chat = Some(String::new());
    host.host_confirmed = true;
    let (ctx, mut world, mut client, mut view) = live_with(host);
    client.mode = Some(atomics_core::config::UiMode::Simple);
    let fresh = click_on(&ctx, &mut world, &mut client, &mut view, WIDE, "New chat");
    assert!(has(&fresh, "Untitled chat") && has(&fresh, "Back to board"));
    let chat = world.host.board.host.active_chief_chat.clone().unwrap();
    assert!(atomics_core::trace::valid_chat_id(&chat));
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, text("Draft about the release"));
    for turn in 0..24 {
        let size = if turn % 4 < 2 { WIDE } else { (890.0, 620.0) };
        drawn(&ctx, &mut world, &mut client, &mut view, size, mode_key());
        let shown = settled(&ctx, &mut world, &mut client, &mut view, size);
        assert_eq!(atomics_ui::simple::on(&world.driver.remote, &client), turn % 2 == 1);
        assert_eq!(world.host.board.host.active_chief_chat.as_deref(), Some(chat.as_str()), "{turn}");
        assert_eq!(client.simple.composer, "Draft about the release");
        assert!(!has(&shown, "Steer · Enter sends"), "no unrelated board while switching a chat");
    }
    let board = click_on(&ctx, &mut world, &mut client, &mut view, WIDE, "This week's fixes");
    assert!(!has(&board, "Back to board"));
    assert_eq!(world.host.board.host.active_chief_chat.as_deref(), Some(""));
    click_on(&ctx, &mut world, &mut client, &mut view, WIDE, "Draft about the release");
    assert_eq!(world.host.board.host.active_chief_chat.as_deref(), Some(chat.as_str()));
    assert_eq!(client.simple.composer, "Draft about the release");
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, key(egui::Key::Enter));
    assert!(
        world.host.steered.iter().any(|(_, text)| text.contains(&chat) && text.contains("Draft about the release"))
    );
}

/// A host with its workspace's chief in front, whose conversation holds much.
fn with_a_large_chief() -> fake_host::FakeHost {
    let mut host = fake_host::simple();
    host.board.host.active_chief_chat = Some(String::new());
    host.host_confirmed = true;
    let chief = host.board.sessions.iter_mut().find(|s| s.chief).unwrap();
    (chief.thread, chief.context) = (Some(String::new()), Some(857_123));
    host
}

#[test]
fn a_new_chat_starts_with_fresh_context_and_joins_the_session_where_the_box_is_cleared() {
    let (ctx, mut world, mut client, mut view) = live_with(with_a_large_chief());
    client.mode = Some(atomics_core::config::UiMode::Simple);
    let shown = click_on(&ctx, &mut world, &mut client, &mut view, WIDE, "New chat");
    assert!(has(&shown, "This session holds 857k tokens; a fresh one is quicker and cheaper."), "{shown:?}");
    let front = |world: &World| world.host.board.host.active_chief_chat.clone().unwrap();
    assert!(atomics_core::trace::valid_chat_id(&front(&world)), "a thread of its own by default");
    assert!(world.host.host_commands.iter().all(|a| !matches!(a, atomics_core::ops::HostAction::StartChief)));
    // Cleared, the session it was in takes the chat; checked again, it is one of its own again.
    click_on(&ctx, &mut world, &mut client, &mut view, WIDE, "Start with fresh context");
    assert_eq!(front(&world), "");
    click_on(&ctx, &mut world, &mut client, &mut view, WIDE, "Start with fresh context");
    assert!(atomics_core::trace::valid_chat_id(&front(&world)));
    click_on(&ctx, &mut world, &mut client, &mut view, WIDE, "Start with fresh context");
    client.simple.focus_composer = true;
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, vec![]);
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, text("And the docs?"));
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, key(egui::Key::Enter));
    assert!(
        world.host.steered.iter().any(|(to, text)| to == "chief" && text.ends_with("And the docs?")),
        "{:?}",
        world.host.steered
    );
    // Said, the choice is made.
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(!has(&shown, "Start with fresh context"), "{shown:?}");
}

#[test]
fn a_fresh_chats_first_message_starts_its_own_chief_and_leaves_the_other_at_work() {
    use atomics_core::ops::HostAction;
    let (ctx, mut world, mut client, mut view) = live_with(with_a_large_chief());
    client.mode = Some(atomics_core::config::UiMode::Simple);
    let shown = click_on(&ctx, &mut world, &mut client, &mut view, WIDE, "New chat");
    assert!(!has(&shown, "Cogitating…"), "the other session's work is not this one's: {shown:?}");
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, text("A question"));
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, key(egui::Key::Enter));
    for _ in 0..5 {
        settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    }
    let starts = world.host.host_commands.iter().filter(|a| matches!(a, HostAction::StartChief)).count();
    assert_eq!(starts, 1, "{:?}", world.host.host_commands);
    assert!(world.host.steered.iter().all(|(_, text)| !text.contains("A question")), "not the other's to answer");
}

#[test]
fn a_new_plan_goes_to_the_session_in_front_unless_fresh_context_is_asked_for() {
    let start = |box_checked: bool| {
        let (ctx, mut world, mut client, mut view) = live_with(with_a_large_chief());
        client.mode = Some(atomics_core::config::UiMode::Simple);
        let shown = click_on(&ctx, &mut world, &mut client, &mut view, WIDE, "New plan");
        assert!(has(&shown, "Start with fresh context") && has(&shown, "This session holds 857k tokens"), "{shown:?}");
        drawn(&ctx, &mut world, &mut client, &mut view, WIDE, vec![egui::Event::Text("Plan a release".into())]);
        if box_checked {
            click_on(&ctx, &mut world, &mut client, &mut view, WIDE, "Start with fresh context");
        }
        click_on(&ctx, &mut world, &mut client, &mut view, WIDE, "Start plan");
        world.host.host_commands.iter().find_map(|action| match action {
            atomics_core::ops::HostAction::StartPlan { fresh, .. } => Some(*fresh),
            _ => None,
        })
    };
    assert_eq!((start(false), start(true)), (Some(false), Some(true)));
    // A host that keeps one chief offers no choice.
    let (ctx, mut world, mut client, mut view) = simple_live();
    let shown = click_on(&ctx, &mut world, &mut client, &mut view, WIDE, "New plan");
    assert!(!has(&shown, "Start with fresh context"), "{shown:?}");
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, key(egui::Key::Escape));
    let shown = click_on(&ctx, &mut world, &mut client, &mut view, WIDE, "New chat");
    assert!(!has(&shown, "Start with fresh context"), "{shown:?}");
}

#[test]
fn new_plan_uses_only_a_project_picked_in_this_window() {
    use atomics_core::{ops::HostAction, projection::ProjectInfo};
    for pick in [false, true] {
        let mut host = with_a_large_chief();
        host.board.host.projects =
            ["ATOMICS", "RELAY"].map(|name| ProjectInfo { root: format!("/w/{name}"), worktrees: Vec::new() }).into();
        let (ctx, mut world, mut client, mut view) = live_with(host);
        client.mode = Some(atomics_core::config::UiMode::Simple);
        if pick {
            click_on(&ctx, &mut world, &mut client, &mut view, WIDE, "Workspace");
            click_on(&ctx, &mut world, &mut client, &mut view, WIDE, "RELAY");
        }
        let shown = click_on(&ctx, &mut world, &mut client, &mut view, WIDE, "New plan");
        assert_eq!(has(&shown, "Choose a project…"), !pick, "{shown:?}");
        drawn(&ctx, &mut world, &mut client, &mut view, WIDE, text("Plan the release"));
        click_on(&ctx, &mut world, &mut client, &mut view, WIDE, "Start plan");
        let project = world.host.host_commands.iter().find_map(|action| match action {
            HostAction::StartPlan { project, .. } => Some(project.as_deref()),
            _ => None,
        });
        assert_eq!(project, Some(pick.then_some("/w/RELAY")));
    }
}

#[test]
fn a_fresh_plan_or_chat_starts_the_chief_picked_under_the_box_with_each_providers_default_preselected() {
    use atomics_core::config::ChiefAgent::{Claude, Codex};
    use atomics_core::ops::HostAction;
    use atomics_core::projection::ChiefSelection;
    let astra = ChiefSelection { agent: Codex, model: Some("gpt-6.2-astra".into()) };
    let sol = ChiefSelection { agent: Codex, model: Some("gpt-6.2-sol".into()) };
    let host = || {
        let mut host = with_a_large_chief();
        let mut chiefs = provider_host().board.host.available_chiefs.unwrap();
        let codex = chiefs.providers.iter_mut().find(|row| row.agent == Codex).unwrap();
        codex.models = vec!["gpt-6.2-sol".into(), "gpt-6.2-astra".into(), "gpt-6.1-terra".into()];
        codex.default_model = Some("gpt-6.2-astra".into());
        host.board.host.available_chiefs = Some(chiefs);
        host
    };
    // The dialog's picker is drawn after the header's, which names the same chief.
    let last = |shown: &[(String, Rect)], label: &str| {
        let found = shown.iter().rev().find(|(text, _)| text == label);
        found.unwrap_or_else(|| panic!("{label} is not drawn: {shown:?}")).1.center()
    };
    // Picks `provider`, then `model` where one is named; what the picker shows after.
    let pick = |ctx: &egui::Context,
                world: &mut World,
                client: &mut Client,
                view: &mut View,
                provider: &str,
                model: Option<&str>| {
        // The usage panel names the providers too: the picker's are drawn last.
        let mut choose = |label: &str| {
            let shown = settled(ctx, world, client, view, WIDE);
            drawn(ctx, world, client, view, WIDE, click(last(&shown, label)));
            settled(ctx, world, client, view, WIDE)
        };
        choose("Claude");
        let mut shown = choose(provider);
        if let Some(model) = model {
            choose("gpt-6.2-astra");
            shown = choose(model);
        }
        shown
    };
    let start = |provider: Option<(&str, Option<&str>)>, fresh: bool| {
        let (ctx, mut world, mut client, mut view) = live_with(host());
        client.mode = Some(atomics_core::config::UiMode::Simple);
        let shown = click_on(&ctx, &mut world, &mut client, &mut view, WIDE, "New plan");
        assert!(has(&shown, "Chief") && shown.iter().any(|(t, _)| t == "sonnet"), "{shown:?}");
        drawn(&ctx, &mut world, &mut client, &mut view, WIDE, vec![egui::Event::Text("Plan a release".into())]);
        if fresh {
            click_on(&ctx, &mut world, &mut client, &mut view, WIDE, "Start with fresh context");
        }
        if let Some((provider, model)) = provider {
            let shown = pick(&ctx, &mut world, &mut client, &mut view, provider, model);
            if provider == "Codex" {
                // Each provider's whole list is its own: the model the host names is preselected.
                assert!(shown.iter().any(|(t, _)| t == model.unwrap_or("gpt-6.2-astra")), "{shown:?}");
            } else {
                // Greyed out, with why: the list and the dialog stay open, and picking the current one closes the list.
                assert!(has(&shown, "Provider unavailable") && has(&shown, "Start plan"), "{shown:?}");
                drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(last(&shown, "Claude")));
            }
        }
        click_on(&ctx, &mut world, &mut client, &mut view, WIDE, "Start plan");
        world.host.host_commands.iter().find_map(|action| match action {
            HostAction::StartPlan { fresh, chief, .. } => Some((*fresh, chief.clone())),
            _ => None,
        })
    };
    let current = ChiefSelection { agent: Claude, model: Some("sonnet".into()) };
    assert_eq!(start(None, true), Some((true, Some(current))), "the current chief's choice by default");
    assert_eq!(start(Some(("Codex", None)), true), Some((true, Some(astra.clone()))), "Codex's default");
    assert_eq!(start(Some(("Codex", Some("gpt-6.2-sol"))), true), Some((true, Some(sol.clone()))));
    // A provider the host cannot start shows why and cannot be picked.
    assert_eq!(start(Some(("OpenCode", None)), true).map(|(_, chief)| chief.unwrap().agent), Some(Claude));
    // Without a fresh context the picker is off: the chief in front takes the plan.
    assert_eq!(start(None, false), Some((false, None)));

    // A new chat, fresh by default, tells the host which chief its first message starts.
    let (ctx, mut world, mut client, mut view) = live_with(host());
    client.mode = Some(atomics_core::config::UiMode::Simple);
    let shown = click_on(&ctx, &mut world, &mut client, &mut view, WIDE, "New chat");
    assert!(has(&shown, "Start with fresh context") && has(&shown, "Chief"), "{shown:?}");
    let shown = pick(&ctx, &mut world, &mut client, &mut view, "Codex", None);
    assert!(shown.iter().any(|(t, _)| t == "gpt-6.2-astra"), "{shown:?}");
    let chat = world.host.board.host.active_chief_chat.clone().unwrap();
    assert!(atomics_core::trace::valid_chat_id(&chat));
    let picked = world.host.host_commands.iter().find_map(|action| match action {
        HostAction::OpenChiefChat { chat, chief: Some(chief), .. } => Some((chat.clone(), chief.clone())),
        _ => None,
    });
    assert_eq!(picked, Some((chat, astra)));
}

#[test]
fn two_sessions_show_side_by_side_and_each_board_brings_its_own_in_front() {
    let chat = "chat-0123456789abcdef0123456789abcdef";
    let mut host = with_a_large_chief();
    let mut second = host.board.sessions.iter().find(|s| s.chief).unwrap().clone();
    (second.id, second.title) = ("chief2".into(), "Second".into());
    (second.thread, second.context) = (Some(chat.into()), Some(12_000));
    second.status = atomics_core::session::AgentStatus::Idle;
    second.activity = None;
    host.board.sessions.push(second);
    let mut plan = host.board.plans[0].clone();
    (plan.id, plan.goal) = ("p2".into(), "Release checks".into());
    plan.thread = chat.into();
    host.board.plans.push(plan);
    let (ctx, mut world, mut client, mut view) = live_with(host);
    client.mode = Some(atomics_core::config::UiMode::Simple);
    click_on(&ctx, &mut world, &mut client, &mut view, WIDE, "Release checks");
    assert_eq!(world.host.board.host.active_chief_chat.as_deref(), Some(chat));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(has(&shown, "12k tokens") && !has(&shown, "857k tokens"), "{shown:?}");
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, vec![]);
    client.simple.focus_composer = true;
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, vec![]);
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, text("Ready?"));
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, key(egui::Key::Enter));
    assert!(
        world.host.steered.iter().any(|(to, text)| to == "chief2" && text.ends_with("Ready?")),
        "{:?}",
        world.host.steered
    );
    click_on(&ctx, &mut world, &mut client, &mut view, WIDE, "This week's fixes");
    assert_eq!(world.host.board.host.active_chief_chat.as_deref(), Some(""));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(has(&shown, "857k tokens"), "{shown:?}");
    assert!(world.host.host_commands.iter().all(|a| !matches!(a, atomics_core::ops::HostAction::StartChief)));
}

#[test]
fn simple_mode_comes_back_to_the_session_the_full_window_brought_in_front() {
    use atomics_core::config::UiMode;
    let chat = "chat-0123456789abcdef0123456789abcdef";
    let (ctx, mut world, mut client, mut view) = live_with(with_a_large_chief());
    let front = |world: &mut World, client: &mut Client, view: &mut View, chat: &str| {
        client.mode = Some(UiMode::Full);
        settled(&ctx, world, client, view, WIDE);
        world.driver.remote.send(Command::Manage(atomics_core::ops::HostAction::OpenChiefChat {
            chat: chat.into(),
            expected_session: None,
            chief: None,
        }));
        settled(&ctx, world, client, view, WIDE);
        assert_eq!(world.host.board.host.active_chief_chat.as_deref(), Some(chat));
        client.mode = Some(UiMode::Simple);
        settled(&ctx, world, client, view, WIDE)
    };
    client.mode = Some(UiMode::Simple);
    settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    // What shows is what a message goes to.
    let shown = front(&mut world, &mut client, &mut view, chat);
    assert!(has(&shown, "Back to board") && has(&shown, "How can I help?"), "{shown:?}");
    client.simple.focus_composer = true;
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, vec![]);
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, text("For the chat"));
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, key(egui::Key::Enter));
    assert!(world.host.steered.iter().all(|(_, text)| !text.contains("For the chat")), "{:?}", world.host.steered);
    assert_eq!(world.host.board.host.active_chief_chat.as_deref(), Some(chat), "it stays in front");
    // And back to the workspace's own, on its board.
    let shown = front(&mut world, &mut client, &mut view, "");
    assert!(!has(&shown, "Back to board") && has(&shown, "857k tokens"), "{shown:?}");
    client.simple.focus_composer = true;
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, vec![]);
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, text("For the board"));
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, key(egui::Key::Enter));
    let to = world.host.steered.iter().find(|(_, text)| text.ends_with("For the board")).map(|(to, _)| to.as_str());
    assert_eq!(to, Some("chief"), "{:?}", world.host.steered);
}

#[test]
fn a_boards_pull_requests_and_links_show_as_its_output_in_both_layouts() {
    use atomics_core::output::Output;
    let mut host = fake_host::simple();
    let made = |url: &str, title: &str, at| Output { url: url.into(), title: title.into(), task: None, at };
    host.board.plans[0].output = vec![
        made("https://github.com/o/parser/pull/118", "", 1),
        made("https://github.com/o/site/pull/7", "", 2),
        made("https://a.example/report", "Benchmark", 3),
    ];
    let (ctx, mut world, mut client, mut view) = live_with(host);
    let shows = |shown: &[(String, Rect)]| {
        assert!(has(shown, "Output"), "{shown:?}");
        // The latest first.
        let at: Vec<_> = ["Benchmark", "site #7", "parser #118"].map(|name| at(shown, name)).into();
        assert!(at.is_sorted_by_key(|at| (at.y.round() as i64, at.x.round() as i64)), "{at:?}");
    };
    client.mode = Some(atomics_core::config::UiMode::Full);
    let board = world.driver.remote.plan_list().iter().position(|row| row.id == "p1").unwrap();
    for command in [Command::ShowPlan(board), Command::SetPanel(PanelMode::Plan), Command::OpenDiff] {
        view.desk.apply(command, &world.driver.remote);
    }
    shows(&settled(&ctx, &mut world, &mut client, &mut view, BOARD));
    client.mode = Some(atomics_core::config::UiMode::Simple);
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    shows(&shown);
    let input = egui::RawInput {
        screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(WIDE.0, WIDE.1))),
        events: click(at(&shown, "site #7")),
        ..egui::RawInput::default()
    };
    let output = ctx.run_ui(input, |ui| draw(ui, &mut world.driver, &mut client, &mut view));
    let opened: Vec<_> = output
        .platform_output
        .commands
        .iter()
        .filter_map(|command| match command {
            egui::OutputCommand::OpenUrl(open) => Some(open.url.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(opened, ["https://github.com/o/site/pull/7"]);
}

#[test]
fn plain_chat_centres_the_welcome_and_docks_the_composer_after_sending() {
    let (ctx, mut world, mut client, mut view) = simple_live();
    let shown = click_on(&ctx, &mut world, &mut client, &mut view, WIDE, "New chat");
    assert!(!has(&shown, "Your work shows here"));
    let composer = at(&shown, "Message the chief…");
    assert!((composer.y - WIDE.1 / 2.0).abs() < WIDE.1 * 0.17, "{composer:?}");
    assert!(composer.x > atomics_ui::simple::RAIL + 150.0);
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, text("Let's talk"));
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, key(egui::Key::Enter));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(at(&shown, "Message the chief…").y > WIDE.1 * 0.8);
    assert!(!has(&shown, "Your work shows here"));
}

#[test]
fn a_wide_simple_window_keeps_the_users_zoom() {
    let (ctx, mut world, mut client, mut view) = simple_live();
    let size = (2560.0, 1378.0);
    settled(&ctx, &mut world, &mut client, &mut view, size);
    assert_eq!(ctx.zoom_factor(), 1.0);
    ctx.set_zoom_factor(1.25);
    click_on(&ctx, &mut world, &mut client, &mut view, size, "New chat");
    assert_eq!(ctx.zoom_factor(), 1.25);
}

#[test]
fn a_recently_finished_board_opens_its_report_directly_from_the_rail() {
    let mut host = fake_host::simple();
    let plan = host.board.plans.iter_mut().find(|p| p.id == "p0").unwrap();
    plan.created_at = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64;
    let title = plan.goal.clone();
    let (ctx, mut world, mut client, mut view) = live_with(host);
    client.mode = Some(atomics_core::config::UiMode::Simple);
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(at(&shown, "Recently finished").x < atomics_ui::simple::RAIL);
    assert!(at(&shown, &title).x < atomics_ui::simple::RAIL);
    let shown = click_on(&ctx, &mut world, &mut client, &mut view, WIDE, &title);
    assert!(has(&shown, "Plan history") && !egui::Popup::is_any_open(&ctx));
}

#[test]
fn a_working_agent_lights_an_idle_chief_and_sends_a_pulse_toward_its_card() {
    let (ctx, mut world, mut client, mut view) = simple_live();
    chief_becomes(&mut world, |chief| chief.status = atomics_core::session::AgentStatus::Idle);
    settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    let mut frame = |time: f64, reduce: bool| {
        view.viewport.reduce_motion = reduce;
        view.now_ms = time * 1000.0;
        let result = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(WIDE.0, WIDE.1))),
                time: Some(time),
                ..Default::default()
            },
            |ui| draw(ui, &mut world.driver, &mut client, &mut view),
        );
        let mut heads = Vec::new();
        let mut halo = false;
        for clipped in &result.shapes {
            if let egui::Shape::Circle(circle) = &clipped.shape {
                if circle.center.x <= WIDE.0 * 0.5 {
                    continue;
                }
                if (circle.radius - 2.6).abs() < 0.01 {
                    heads.push(circle.center.x);
                }
                if (24.0..=26.0).contains(&circle.radius) {
                    halo = true;
                }
            }
        }
        result.drop_without_applying_deltas();
        (heads, halo)
    };
    let (first, halo) = frame(32.5, false);
    let (later, _) = frame(33.4, false);
    assert!(halo && !first.is_empty(), "a worker should illuminate the board while its chief is idle");
    assert_eq!(first.len(), later.len());
    assert!(first.iter().zip(later).all(|(a, b)| b > *a + 4.0));
    let (still, halo) = frame(33.5, true);
    assert!(still.is_empty() && halo, "reduced motion retains a steady activity cue");
}

#[test]
fn clicking_each_of_four_open_sessions_restores_its_chief_reply_outside_the_live_trace() {
    use atomics_core::plan::PlanStatus;
    use atomics_core::trace::{Turn, TurnRole};
    let mut host = fake_host::simple();
    let template = host.board.plans[0].clone();
    let mut entry = host.trace.entries.iter().find(|e| e.turn.is_some()).unwrap().clone();
    let names = ["Navigation checks", "Composer checks", "Activity checks", "Type checks"];
    host.board.plans = names
        .iter()
        .enumerate()
        .map(|(i, title)| {
            let mut plan = template.clone();
            plan.id = format!("qa-{i}");
            plan.goal = (*title).into();
            plan.status = PlanStatus::Open;
            plan
        })
        .collect();
    host.trace.entries.clear();
    let (ctx, mut world, mut client, mut view) = live_with(host);
    client.mode = Some(atomics_core::config::UiMode::Simple);
    // The live feed is already published. Only the host's per-board turns query knows these replies.
    for (i, title) in names.iter().enumerate() {
        entry.seq += 1;
        entry.plan_id = Some(format!("qa-{i}"));
        entry.turn = Some(Turn { role: TurnRole::Chief, text: format!("Verified {title}") });
        world.host.trace.entries.push(entry.clone());
    }
    for i in [3, 1, 0, 2, 3] {
        let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
        let rect =
            shown.iter().find(|(text, r)| text == names[i] && r.center().x < atomics_ui::simple::RAIL).unwrap().1;
        drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(rect.center()));
        let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
        for (j, name) in names.iter().enumerate() {
            assert_eq!(has(&shown, &format!("Verified {name}")), i == j, "selected {}", names[i]);
        }
    }
}

#[test]
fn switching_between_open_board_rows_preserves_drafts_and_scopes_the_working_indicator() {
    use atomics_core::plan::PlanStatus;
    use atomics_core::projection::ActivityInfo;
    use atomics_core::session::AgentStatus;
    let mut host = fake_host::simple();
    let other = host.board.plans.iter_mut().find(|p| p.id == "p0").unwrap();
    other.status = PlanStatus::Open;
    other.goal = "Release checks".into();
    let chief = host.board.sessions.iter_mut().find(|s| s.chief).unwrap();
    chief.status = AgentStatus::Working;
    chief.activity = Some(ActivityInfo { plan: Some("p1".into()), ..Default::default() });
    let (ctx, mut world, mut client, mut view) = live_with(host);
    client.mode = Some(atomics_core::config::UiMode::Simple);
    let switch = |world: &mut World, client: &mut Client, view: &mut View, title: &str| {
        let shown = settled(&ctx, world, client, view, WIDE);
        let row = shown.iter().find(|(text, r)| text == title && r.left() < atomics_ui::simple::RAIL).unwrap().1;
        drawn(&ctx, world, client, view, WIDE, click(row.center()));
        settled(&ctx, world, client, view, WIDE)
    };
    let working = |shown: &[(String, Rect)]| {
        shown
            .iter()
            .any(|(text, r)| text.contains("Working") && r.left() > atomics_ui::simple::RAIL && r.left() < WIDE.0 * 0.6)
    };
    let first = switch(&mut world, &mut client, &mut view, "This week's fixes");
    assert!(working(&first), "{first:?}");
    client.simple.composer = "Parser draft".into();
    let other = switch(&mut world, &mut client, &mut view, "Release checks");
    assert!(!working(&other), "{other:?}");
    assert!(client.simple.composer.is_empty());
    client.simple.composer = "Release draft".into();
    let first = switch(&mut world, &mut client, &mut view, "This week's fixes");
    assert!(working(&first));
    assert_eq!(client.simple.composer, "Parser draft");
    switch(&mut world, &mut client, &mut view, "Release checks");
    assert_eq!(client.simple.composer, "Release draft");

    // Both boards share a chief. Selecting a different board in Pro must also switch the draft.
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, mode_key());
    settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    let parser = world.driver.remote.plan_list().iter().position(|row| row.id == "p1").unwrap();
    view.desk.apply(Command::ShowPlan(parser), &world.driver.remote);
    settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, mode_key());
    settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert_eq!(client.simple.composer, "Parser draft");
    switch(&mut world, &mut client, &mut view, "Release checks");
    assert_eq!(client.simple.composer, "Release draft");
}

#[test]
fn new_plan_dialog_starts_in_the_chosen_project_and_new_chat_needs_no_project() {
    let (ctx, mut world, mut client, mut view) = simple_live();
    client.simple.composer = "Keep this draft".into();
    let shown = click_on(&ctx, &mut world, &mut client, &mut view, WIDE, "New plan");
    assert!(has(&shown, "Project or workspace") && has(&shown, "Start plan"));
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, key(egui::Key::Escape));
    assert_eq!(client.simple.composer, "Keep this draft");
    click_on(&ctx, &mut world, &mut client, &mut view, WIDE, "New plan");
    let shown = click_on(&ctx, &mut world, &mut client, &mut view, WIDE, "Choose a project…");
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(last_at(&shown, "repo")));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    assert!(!has(&shown, "Choose a project…"), "the picked project should be shown");
    let shown = drawn(&ctx, &mut world, &mut client, &mut view, WIDE, text("Plan a release"));
    assert!(has(&shown, "Plan a release"), "the plan field should have focus");
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, key(egui::Key::Enter));
    assert!(
        world.host.host_commands.iter().any(|action| {
            let data = serde_json::to_value(action).unwrap();
            data["action"] == "start_plan" && data["text"] == "Plan a release" && data["project"] == "/w/repo"
        }),
        "{:?}",
        world.host.host_commands
    );
    let (ctx, mut world, mut client, mut view) = simple_live();
    click_on(&ctx, &mut world, &mut client, &mut view, WIDE, "New plan");
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, vec![egui::Event::Text("First line".into())]);
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, press(egui::Key::Enter, egui::Modifiers::SHIFT));
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, vec![egui::Event::Text("Second line".into())]);
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, press(egui::Key::Enter, egui::Modifiers::COMMAND));
    assert!(
        world.host.host_commands.iter().any(|a| serde_json::to_value(a).unwrap()["text"] == "First line\nSecond line"),
        "{:?}",
        world.host.host_commands
    );
    let (ctx, mut world, mut client, mut view) = simple_live();
    let shown = click_on(&ctx, &mut world, &mut client, &mut view, WIDE, "New chat");
    assert!(!has(&shown, "Project or workspace") && !has(&shown, "Parser speed-up"));
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, vec![egui::Event::Text("Hello from a new chat".into())]);
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, key(egui::Key::Enter));
    assert!(world.host.host_commands.iter().all(|a| serde_json::to_value(a).unwrap()["action"] != "start_plan"));
    assert!(
        client
            .simple
            .outbox
            .iter()
            .any(|out| out.text.starts_with("[Chat ") && out.text.ends_with("Hello from a new chat"))
    );
}

#[test]
fn a_long_paste_fills_the_window_with_the_new_plan_field_and_keeps_the_dialog_on_screen() {
    let paste: String = (1..=200).map(|n| format!("Step {n} of a long pasted brief\n")).collect();
    // A short laptop window as well as the wide one: where the dialog grew past the window first.
    for size in [WIDE, (1280.0, 640.0)] {
        let (ctx, mut world, mut client, mut view) = simple_live();
        click_on(&ctx, &mut world, &mut client, &mut view, size, "New plan");
        drawn(&ctx, &mut world, &mut client, &mut view, size, vec![egui::Event::Paste(paste.clone())]);
        let shown = settled(&ctx, &mut world, &mut client, &mut view, size);
        let screen = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(size.0, size.1));
        let rect = |label: &str| {
            let rect = shown.iter().rev().find(|(text, _)| text == label).map(|(_, r)| *r);
            let rect = rect.unwrap_or_else(|| panic!("{label} is not drawn at {size:?}: {shown:?}"));
            assert!(screen.contains_rect(rect), "{label} is off the {size:?} window: {rect:?}");
            rect
        };
        let (top, bottom) = (rect("Project or workspace"), rect("Start plan"));
        rect("Cancel");
        assert!(
            top.top() < size.1 * 0.15 && bottom.bottom() > size.1 * 0.85,
            "the field leaves the window unused at {size:?}: {top:?} to {bottom:?}"
        );
    }
}

#[test]
fn new_plan_in_fullscreen_returns_from_history_to_an_empty_composer() {
    let (ctx, mut world, mut client, mut view) = simple_live();
    client.simple.chat_focus = true;
    click_on(&ctx, &mut world, &mut client, &mut view, PHONE, "This week's fixes");
    click_on(&ctx, &mut world, &mut client, &mut view, PHONE, "Completed (1)");
    click_on(&ctx, &mut world, &mut client, &mut view, PHONE, "Theme picker");
    let shown = settled(&ctx, &mut world, &mut client, &mut view, PHONE);
    assert!(has(&shown, "Plan history"), "{}", shown.iter().map(|(s, _)| s.as_str()).collect::<Vec<_>>().join(" | "));
    assert!(has(&shown, "Message the chief…"), "a completed conversation keeps its composer");
    assert!(!egui::Popup::is_any_open(&ctx), "selecting the history item closes its menu");
    drawn(&ctx, &mut world, &mut client, &mut view, PHONE, click(on_bar(&shown, "Theme picker")));
    click_on(&ctx, &mut world, &mut client, &mut view, PHONE, "New chat");
    let shown = settled(&ctx, &mut world, &mut client, &mut view, PHONE);
    assert!(
        client.simple.chat_focus && has(&shown, "Message the chief…") && !has(&shown, "Plan history"),
        "focus {}, terminal {}, status {:?}, close {:?}, rendered {:?}",
        client.simple.chat_focus,
        client.simple.chief_terminal,
        world.driver.status(),
        world.closed,
        shown.iter().map(|(s, _)| s.as_str()).collect::<Vec<_>>()
    );
}

fn systems_host() -> fake_host::FakeHost {
    let mut host = fake_host::simple();
    let mut management = fake_host::management().board.host.management.unwrap();
    management.tools["connections"] = json!({"rows":[
        {"name":"design","source":"Claude Code","status":"connected"},
        {"name":"catalog","source":"Codex","status":null,"env":0}
    ]});
    host.board.host.management = Some(management);
    host
}

#[test]
fn connected_systems_shows_sources_and_connects_the_chosen_server_in_the_vm() {
    let host = systems_host();
    let (ctx, mut world, mut client, mut view) = live_with(host);
    client.mode = Some(atomics_core::config::UiMode::Simple);
    client.simple.setup_open = true;
    let shown = settled(&ctx, &mut world, &mut client, &mut view, TALL);
    assert!(has(&shown, "NixOS VM"));
    drawn(&ctx, &mut world, &mut client, &mut view, TALL, click(at(&shown, "Connected systems")));
    let shown = settled(&ctx, &mut world, &mut client, &mut view, TALL);
    for label in ["design", "catalog", "From Claude Code", "From Codex", "Import MCP servers"] {
        assert!(has(&shown, label), "{label}");
    }
    drawn(&ctx, &mut world, &mut client, &mut view, TALL, click(at(&shown, "Connect")));
    assert!(world.host.host_commands.iter().any(|a|matches!(a,HostAction::SettingsTool{tool:atomics_core::ops::SettingsTool::Connect{name,store_env:false}} if name=="catalog")));
}

#[test]
fn simple_linear_setup_proposes_the_shipped_profile_for_the_chosen_team() {
    let mut host = systems_host();
    host.board.host.sign_in = None;
    host.board.host.tickets = None;
    host.board.host.workspace = Some("field-guide".into());
    let (ctx, mut world, mut client, mut view) = live_with(host);
    client.mode = Some(atomics_core::config::UiMode::Simple);
    client.simple.setup_open = true;
    client.simple.systems_open = true;
    click_on(&ctx, &mut world, &mut client, &mut view, TALL, "Connect Linear");
    click_on(&ctx, &mut world, &mut client, &mut view, TALL, "Team identifier");
    drawn(&ctx, &mut world, &mut client, &mut view, TALL, vec![egui::Event::Text("DEMO".into())]);
    click_on(&ctx, &mut world, &mut client, &mut view, TALL, "Review Linear setup");
    let profile = world
        .host
        .host_commands
        .iter()
        .find_map(|a| match a {
            HostAction::ConfigPropose { scope: atomics_core::selfconfig::Scope::Workspace, toml, .. } => Some(toml),
            _ => None,
        })
        .expect("the workspace profile is proposed for confirmation");
    assert!(profile.contains("team = \"DEMO\"") && profile.contains("tool = \"get_issue\""));
}

#[test]
fn typing_in_the_composer_paints_no_band_across_it() {
    fn frame(
        ctx: &egui::Context,
        world: &mut World,
        client: &mut Client,
        view: &mut View,
        events: Vec<egui::Event>,
    ) -> Vec<egui::epaint::ClippedShape> {
        view.now_ms += 16.0;
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(WIDE.0, WIDE.1))),
            time: Some(view.now_ms / 1000.0),
            events,
            focused: true,
            ..egui::RawInput::default()
        };
        let mut output = ctx.run_ui(input, |ui| draw(ui, &mut world.driver, client, view));
        output.textures_delta.clear();
        world.pump();
        output.shapes
    }
    let (ctx, mut world, mut client, mut view) = simple_live();
    let shown = settled(&ctx, &mut world, &mut client, &mut view, WIDE);
    let composer = shown.iter().find(|(text, _)| text == "Message the chief…").unwrap().1.expand2(vec2(20.0, 30.0));
    drawn(&ctx, &mut world, &mut client, &mut view, WIDE, click(composer.center()));
    let key = |pressed| egui::Event::Key {
        key: egui::Key::B,
        physical_key: Some(egui::Key::B),
        pressed,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    };
    // egui's scroll fade was a gradient mesh over the field, of a strength that changed with every key.
    let band = |shapes: &[egui::epaint::ClippedShape]| {
        shapes
            .iter()
            .any(|s| matches!(s.shape, egui::Shape::Mesh(_)) && s.shape.visual_bounding_rect().intersects(composer))
    };
    for _ in 0..6 {
        for events in [vec![key(true), egui::Event::Text("b".into())], vec![key(false)], Vec::new()] {
            assert!(!band(&frame(&ctx, &mut world, &mut client, &mut view, events)));
        }
    }
    assert_eq!(client.simple.composer, "bbbbbb");
}
