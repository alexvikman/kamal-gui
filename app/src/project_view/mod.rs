mod accessories;
mod pickers;
mod unit_card;

use crate::app::{Confirm, Intent, Request};
use crate::history_view::{HistoryView, truncate};
use crate::task::{self, Task};
use crate::theme::{self, Palette};
use egui::{Align, Layout, RichText, ScrollArea, Ui};
use kgui_core::git::{self, RefList};
use kgui_core::history::Run;
use kgui_core::kamal::Action;
use kgui_core::project::{self, ProjectDetail, Target};
use kgui_core::status::{self, ProjectStatus, VersionInfo};
use pickers::{branch_menu, ref_label, ref_picker, selected_sha};
use std::collections::HashMap;
use std::time::{Duration, Instant};
use unit_card::{UnitCtx, unit_rows};

#[derive(PartialEq, Eq, Clone, Copy)]
enum Tab {
    Overview,
    History,
}

/// What a project view starts from, all read from disk.
struct Loaded {
    detail: ProjectDetail,
    /// The last server status saved by a check, if any.
    status: Option<ProjectStatus>,
    /// When the clone was last fetched.
    fetched_at: Option<i64>,
}

/// A kamal run in progress in this project (from the console).
pub struct RunningRun {
    pub key: String,
    pub label: String,
    pub units: Vec<String>,
    pub started_at: i64,
    /// Waiting for a free deploy slot.
    pub queued: bool,
}

fn elapsed(started_at: i64) -> String {
    let s = ((chrono::Utc::now().timestamp_millis() - started_at) / 1000).max(0);
    if s < 60 { format!("{s}s") } else { format!("{}m {:02}s", s / 60, s % 60) }
}

pub struct ProjectView {
    pub name: String,
    detail: Option<ProjectDetail>,
    refs: Option<RefList>,
    status: Option<ProjectStatus>,
    load: Option<Task<Loaded>>,
    fetch: Option<Task<ProjectDetail>>,
    refs_task: Option<Task<RefList>>,
    /// Switching the branch the project follows.
    branch_task: Option<Task<ProjectDetail>>,
    /// Re-reading the clone after a run, which fetched it (a new base image
    /// in the Dockerfile, new config).
    reload_task: Option<Task<ProjectDetail>>,
    status_task: Option<Task<ProjectStatus>>,
    /// Recomputing "latest" / "N behind" in the background after the clone updates.
    versions_task: Option<Task<HashMap<String, VersionInfo>>>,
    /// Chain a server status check right after the in-flight fetch finishes (Refresh),
    /// so `refresh_status` reads the newly fetched configs and never races `git fetch`.
    refresh_status_after_fetch: bool,
    /// What the status check is waiting on, and since when.
    status_progress: status::Progress,
    status_started: Option<Instant>,
    fetch_started: Option<Instant>,
    fetched_at: Option<i64>,
    error: Option<String>,
    /// Selected ref per target id.
    selected: HashMap<String, String>,
    tab: Tab,
    history: HistoryView,
}

impl ProjectView {
    pub fn new(ctx: &egui::Context, name: &str) -> Self {
        let mut v = Self {
            name: name.to_string(),
            detail: None,
            refs: None,
            status: None,
            load: None,
            fetch: None,
            refs_task: None,
            branch_task: None,
            reload_task: None,
            status_task: None,
            versions_task: None,
            refresh_status_after_fetch: false,
            status_progress: status::Progress::default(),
            status_started: None,
            fetch_started: None,
            fetched_at: None,
            error: None,
            selected: HashMap::new(),
            tab: Tab::Overview,
            history: HistoryView::new(Some(name.to_string())),
        };
        // Everything from disk: the clone, and the last server status. Origin
        // and the servers are only asked on Refresh (or after a run here),
        // except for a project that has never been checked (see `poll`).
        let n = v.name.clone();
        v.load = Some(Task::spawn(ctx, move || {
            let detail = project::load_detail(project::find(&n)?)?;
            let status = status::load_saved(&n).map(|mut s| {
                s.update_versions(&detail);
                s
            });
            Ok(Loaded { fetched_at: git::last_fetch(&n), detail, status })
        }));
        v.load_refs(ctx);
        v
    }

    /// The last deploy the latest status check saw on the servers.
    pub fn last_deploy(&self) -> Option<i64> {
        self.status.as_ref()?.last_deploy
    }

    fn load_refs(&mut self, ctx: &egui::Context) {
        let n = self.name.clone();
        self.refs_task = Some(Task::spawn(ctx, move || git::ref_list(&n, project::find(&n)?.branch.as_deref())));
    }

    /// Follow `branch` instead of origin's default branch (`None`: go back to it).
    fn follow_branch(&mut self, ctx: &egui::Context, branch: Option<String>) {
        let n = self.name.clone();
        self.branch_task = Some(Task::spawn(ctx, move || {
            project::set_branch(&n, branch.as_deref())?;
            project::load_detail(project::find(&n)?)
        }));
    }

    fn fetch_origin(&mut self, ctx: &egui::Context) {
        self.fetch_started = Some(Instant::now());
        let n = self.name.clone();
        self.fetch = Some(Task::spawn(ctx, move || {
            project::fetch(&n)?;
            project::load_detail(project::find(&n)?)
        }));
    }

    fn refresh_status(&mut self, ctx: &egui::Context) {
        let n = self.name.clone();
        let progress = status::Progress::default();
        self.status_progress = progress.clone();
        self.status_started = Some(Instant::now());
        self.status_task = Some(Task::spawn(ctx, move || {
            let detail = project::load_detail(project::find(&n)?)?;
            Ok(status::project_status(&detail, &progress))
        }));
    }

    fn recompute_versions(&mut self, ctx: &egui::Context) {
        let (Some(detail), Some(status)) = (self.detail.clone(), self.status.as_ref()) else { return };
        let hosts = status.hosts.clone();
        self.versions_task = Some(Task::spawn(ctx, move || Ok(status::versions_of(&detail, &hosts))));
    }

    /// Stop waiting for a fetch that hangs. Its git process is stopped by its
    /// own time limit; until then, carry on with the local clone.
    fn stop_fetch(&mut self, ctx: &egui::Context) {
        self.fetch = None;
        self.fetch_started = None;
        self.load_refs(ctx);
        let chain = std::mem::take(&mut self.refresh_status_after_fetch);
        if (chain || self.status.is_none()) && self.status_task.is_none() {
            self.refresh_status(ctx);
        }
    }

    /// Coming back to a project already open in this session: show what was
    /// loaded then. Fetching and the server check happen when it is first
    /// opened, after a run in it ends, and on Refresh; nothing else changes it
    /// while you work from here. Only the local run history is re-read.
    pub fn on_shown(&mut self) {
        self.history.reload();
    }

    pub fn on_run_updated(&mut self, ctx: &egui::Context, run: &Run) {
        self.history.on_run_updated(run);
        if run.project == self.name && run.status != "running" {
            let n = self.name.clone();
            self.reload_task = Some(Task::spawn(ctx, move || project::load_detail(project::find(&n)?)));
            self.refresh_status(ctx);
            self.load_refs(ctx);
        }
    }

    /// Take in finished background work and start what follows (the server
    /// check after a fetch). Called every frame for every open project, not
    /// just the one on screen, so work started there carries on while you're
    /// looking at another.
    pub fn poll(&mut self, ctx: &egui::Context) {
        match task::poll(&mut self.load) {
            Some(Ok(l)) => {
                if self.detail.is_none() {
                    self.detail = Some(l.detail);
                }
                self.fetched_at = self.fetched_at.or(l.fetched_at);
                match l.status {
                    Some(s) if self.status.is_none() => self.status = Some(s),
                    Some(_) => {}
                    // Never checked: fetch, then check the servers. GitHub
                    // first, so the SSH agent asks for its keys one at a time.
                    None if self.fetch.is_none() && self.status_task.is_none() => self.fetch_origin(ctx),
                    None => {}
                }
            }
            Some(Err(e)) => self.error = Some(e),
            None => {}
        }
        let fetched = task::poll(&mut self.fetch);
        let fetch_finished = fetched.is_some();
        match fetched {
            Some(Ok(d)) => {
                self.detail = Some(d);
                self.fetched_at = Some(chrono::Utc::now().timestamp_millis());
            }
            Some(Err(e)) => self.error = Some(format!("Fetching from origin failed: {e}")),
            None => {}
        }
        if fetch_finished {
            self.fetch_started = None;
            // Also after a failed fetch: the local clone still has refs.
            self.load_refs(ctx);
            let chain_status = std::mem::take(&mut self.refresh_status_after_fetch);
            if (chain_status || self.status.is_none()) && self.status_task.is_none() {
                self.refresh_status(ctx);
            } else if self.status_task.is_none() {
                // A fetch can move the default branch: recompute "N behind" off the UI thread.
                self.recompute_versions(ctx);
            }
        }
        match task::poll(&mut self.branch_task) {
            Some(Ok(d)) => {
                // Picks in the deploy menus were made against the old branch.
                self.selected.clear();
                self.detail = Some(d);
                self.recompute_versions(ctx);
                self.load_refs(ctx);
            }
            Some(Err(e)) => self.error = Some(format!("Couldn't change the branch: {e}")),
            None => {}
        }
        match task::poll(&mut self.reload_task) {
            Some(Ok(d)) => {
                self.detail = Some(d);
                if self.status_task.is_none() {
                    self.recompute_versions(ctx);
                }
                self.fetched_at = git::last_fetch(&self.name).or(self.fetched_at);
            }
            Some(Err(e)) => self.error = Some(e),
            None => {}
        }
        match task::poll(&mut self.refs_task) {
            Some(Ok(r)) => self.refs = Some(r),
            // While the first fetch is still cloning, a missing clone is expected.
            Some(Err(e)) if self.fetch.is_none() => self.error = Some(e),
            Some(Err(_)) | None => {}
        }
        match task::poll(&mut self.status_task) {
            Some(Ok(s)) => {
                self.status = Some(s);
                self.versions_task = None;
            }
            Some(Err(e)) => self.error = Some(e),
            None => {}
        }
        if let Some(Ok(versions)) = task::poll(&mut self.versions_task)
            && let Some(s) = &mut self.status
        {
            s.versions = versions;
        }
        if self.status_task.is_none() {
            self.status_started = None;
        }
    }

    /// What's being fetched or checked right now, how long it has taken, and
    /// a way to stop waiting.
    fn activity(&mut self, ui: &mut Ui, p: &Palette) {
        const SLOW: Duration = Duration::from_secs(8);
        let ctx = ui.ctx().clone();
        let secs = |t: Instant| t.elapsed().as_secs();
        let mut slow = false;
        let mut stop_fetch = false;
        let mut stop_status = false;
        let line = |ui: &mut Ui, text: String, stop: &mut bool| {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(RichText::new(text).size(12.5).color(p.muted));
                if theme::link(ui, "Stop").on_hover_text("Stop waiting and use what's there").clicked() {
                    *stop = true;
                }
            });
        };
        if let Some(t) = self.fetch_started.filter(|_| self.fetch.is_some()) {
            slow |= t.elapsed() > SLOW;
            line(ui, format!("Fetching from origin… {} s", secs(t)), &mut stop_fetch);
        }
        if let Some(t) = self.status_started.filter(|_| self.status_task.is_some()) {
            let active = self.status_progress.active();
            slow |= active.iter().any(|s| s.started.elapsed() > SLOW);
            let text = if active.is_empty() {
                format!("Checking the servers… {} s", secs(t))
            } else {
                let what: Vec<String> = active.iter().map(|s| format!("{} ({} s)", s.label, secs(s.started))).collect();
                format!("Waiting for {}", what.join(", "))
            };
            line(ui, text, &mut stop_status);
        }
        if slow {
            ui.label(theme::caption(format!(
                "No answer yet. If 1Password asks to approve an SSH key, approve it; otherwise check that the VPN is on. Servers get {} s.",
                status::HOST_TIMEOUT.as_secs()
            )));
        }
        if self.fetch.is_some() || self.status_task.is_some() {
            ui.add_space(10.0);
            ctx.request_repaint_after(Duration::from_millis(500));
        }
        if stop_fetch {
            self.stop_fetch(&ctx);
        }
        if stop_status {
            self.status_task = None;
            self.status_started = None;
        }
    }

    pub fn ui(&mut self, ui: &mut Ui, requests: &mut Vec<Request>, running: Option<&RunningRun>) {
        let ctx = ui.ctx().clone();
        self.poll(&ctx);
        let p = theme::palette(ui);

        self.header(ui, &ctx, &p, requests);
        ui.add_space(14.0);
        theme::tabs(ui, &mut self.tab, &[(Tab::Overview, "Overview"), (Tab::History, "History")]);
        ui.add_space(14.0);

        match self.tab {
            // The history table scrolls (and virtualizes) on its own.
            // Errors are about the project's state, not its
            // history; only an in-progress run is shown here.
            Tab::History => {
                if let Some(run) = running {
                    running_banner(ui, &p, run, requests);
                    ui.add_space(12.0);
                }
                let repo = self.detail.as_ref().and_then(|d| theme::github_web(&d.project.url));
                if let Some(run) = self.history.ui(ui, &|_| repo.clone()) {
                    requests.push(Request::OpenRunLog(run));
                }
            }
            // Banners live inside the scroll area so they line up with (and
            // scroll with) the content instead of spanning the scrollbar lane.
            Tab::Overview => {
                ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                    self.banners(ui, &p, running, requests);
                    self.overview(ui, &p, requests, running);
                    // Room to scroll the last service out from under the terminal.
                    ui.add_space(crate::console::overlay_space(ui.ctx()));
                });
            }
        }
    }

    /// Run in progress and errors, above the tab's content.
    fn banners(&mut self, ui: &mut Ui, p: &Palette, running: Option<&RunningRun>, requests: &mut Vec<Request>) {
        if let Some(run) = running {
            running_banner(ui, p, run, requests);
            ui.add_space(12.0);
        }
        if let Some(msg) = self.error.clone() {
            if theme::dismissable(ui, p.bad, p.bad_soft, &msg) {
                self.error = None;
            }
            ui.add_space(8.0);
        }
    }

    fn header(&mut self, ui: &mut Ui, ctx: &egui::Context, p: &Palette, requests: &mut Vec<Request>) {
        ui.horizontal(|ui| {
            ui.label(theme::title(&self.name, 24.0));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                theme::more_menu(ui, "Project actions", |ui| {
                    if let Some(web) = self.detail.as_ref().and_then(|d| theme::github_web(&d.project.url))
                        && ui.button("Open on GitHub").clicked()
                    {
                        ctx.open_url(egui::OpenUrl::new_tab(web));
                        ui.close();
                    }
                    if ui.button("Fetch from origin").clicked() {
                        self.fetch_origin(ctx);
                        ui.close();
                    }
                    if ui.button("Check server status").clicked() {
                        self.refresh_status(ctx);
                        ui.close();
                    }
                    ui.separator();
                    if ui.add(theme::danger(ui, "Remove project…")).clicked() {
                        requests.push(Request::Confirm(Confirm {
                            title: format!("Remove {}?", self.name),
                            body: Some("Deletes the app's clone and deploy worktree. Nothing on GitHub or on the servers is touched, and run history is kept.".into()),
                            details: vec![],
                            button: "Remove".into(),
                            danger: true,
                            intent: Intent::RemoveProject(self.name.clone()),
                        }));
                        ui.close();
                    }
                });
                let busy = self.fetch.is_some() || self.status_task.is_some();
                let label = if busy { "Refreshing…" } else { "Refresh" };
                if ui
                    .add_enabled(!busy, theme::secondary(label))
                    .on_hover_text("Fetch from origin and check the servers")
                    .clicked()
                {
                    // Fetch first, then check servers so new deploy configs are picked up
                    // without racing `git fetch --prune` on the bare mirror.
                    self.refresh_status_after_fetch = true;
                    self.fetch_origin(ctx);
                }
            });
        });

        let muted = |s: String| RichText::new(s).size(12.5).color(p.muted);
        let mut parts = Vec::new();
        let mut follow = None;
        // Changing branch while origin or the servers are being asked would
        // let their answer (for the old branch) land after the switch.
        let busy = self.fetch.is_some() || self.status_task.is_some() || self.branch_task.is_some();
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            if let Some(d) = &self.detail {
                let web = theme::github_web(&d.project.url);
                theme::subtle_link(ui, muted(theme::short_url(&d.project.url)), web.as_deref());
                ui.label(muted("  ·  ".into()));
                follow = branch_menu(ui, d, self.refs.as_ref(), busy, muted);
                if let Some(c) = &d.commit {
                    ui.label(muted(" @ ".into()));
                    let commit_url = web.as_ref().map(|w| format!("{w}/commit/{}", c.sha));
                    theme::subtle_link(
                        ui,
                        muted(format!("{} {}", c.short, truncate(&c.subject, 60))),
                        commit_url.as_deref(),
                    );
                }
            }
            self.header_status(&mut parts);
            for part in parts {
                ui.label(muted(format!("  ·  {part}")));
            }
        });
        if let Some(branch) = follow {
            self.follow_branch(ctx, branch);
        }
    }

    fn header_status(&self, parts: &mut Vec<String>) {
        if self.fetch.is_some() {
            parts.push("fetching…".into());
        } else if let Some(t) = self.fetched_at {
            parts.push(format!("fetched {}", theme::ago(t)));
        }
        if let Some(s) = &self.status {
            parts.push(format!("status checked {}", theme::ago(s.checked_at)));
        }
    }

    fn overview(&mut self, ui: &mut Ui, p: &Palette, requests: &mut Vec<Request>, running: Option<&RunningRun>) {
        self.activity(ui, p);
        if let Some(s) = &self.status {
            let failed: Vec<_> = s.hosts.iter().filter(|h| !h.ok).collect();
            if !failed.is_empty() {
                theme::banner(ui, p.warn, p.warn_soft, |ui| {
                    let hosts: Vec<&str> = failed.iter().map(|h| h.host.as_str()).collect();
                    ui.label(
                        RichText::new(format!("Can't reach {}. Is the VPN up?", hosts.join(", ")))
                            .family(theme::medium()),
                    );
                    for h in failed {
                        ui.label(RichText::new(format!("{}: {}", h.host, h.error.as_deref().unwrap_or(""))).size(12.0));
                    }
                });
                ui.add_space(16.0);
            }
        }

        let Some(detail) = &self.detail else {
            ui.label(RichText::new("Reading config…").color(p.muted));
            return;
        };
        for e in &detail.errors {
            theme::banner(ui, p.bad, p.bad_soft, |ui| {
                ui.label(e);
            });
            ui.add_space(8.0);
        }
        let repo = theme::github_web(&detail.project.url);
        let branch = detail.branch.trim_start_matches("origin/");
        for t in &detail.targets {
            let current =
                self.refs.as_ref().map(|r| self.selected.get(&t.id).cloned().unwrap_or_else(|| r.branch.clone()));
            let mut new_selection = None;
            target_header(
                ui,
                p,
                &self.name,
                t,
                self.refs.as_ref(),
                current.as_deref(),
                running,
                &mut new_selection,
                requests,
            );
            ui.add_space(10.0);
            {
                let sha = selected_sha(self.refs.as_ref(), current.as_deref());
                let label = ref_label(self.refs.as_ref(), current.as_deref());
                for unit in &t.units {
                    let cx = UnitCtx {
                        project: &self.name,
                        status: self.status.as_ref(),
                        checking: self.status_task.is_some() || self.fetch.is_some(),
                        git_ref: current.clone(),
                        ref_label: label.clone(),
                        can_deploy: self.refs.is_some() && running.is_none(),
                        busy: running.is_some(),
                        deploying: running.is_some_and(|r| r.units.contains(&unit.id)),
                        queued: running.is_some_and(|r| r.queued),
                        repo: repo.clone(),
                        branch: branch.to_string(),
                        sha: sha.clone(),
                    };
                    unit_rows(ui, p, unit, &cx, requests);
                }
            }
            if let Some(sel) = new_selection {
                self.selected.insert(t.id.clone(), sel);
            }
            ui.add_space(18.0);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn target_header(
    ui: &mut Ui,
    p: &Palette,
    project: &str,
    t: &Target,
    refs: Option<&RefList>,
    current: Option<&str>,
    running: Option<&RunningRun>,
    new_selection: &mut Option<String>,
    requests: &mut Vec<Request>,
) {
    ui.horizontal(|ui| {
        ui.label(theme::title(if t.id == "default" { "Production" } else { &t.id }, 17.0));
        let caption = if t.id == "default" {
            None
        } else if t.units.iter().any(|u| u.destination.is_some()) {
            Some(format!("Kamal destination  ·  -d {}", t.id))
        } else {
            Some("Separate deploy configuration".to_string())
        };
        if let Some(c) = caption {
            ui.label(theme::caption(c));
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let this_target = running.is_some_and(|r| t.units.iter().any(|u| r.units.contains(&u.id)));
            let label = if this_target {
                "Deploying…"
            } else if t.units.len() > 1 {
                "Deploy all"
            } else {
                "Deploy"
            };
            let disabled_reason = if running.is_some() {
                "A run is already in progress in this project"
            } else {
                "Waiting for the project to load"
            };
            let r = ui
                .add_enabled(refs.is_some() && running.is_none(), theme::primary(label))
                .on_hover_ui(|ui| {
                    let services: Vec<&str> =
                        t.units.iter().map(|u| u.config.service.as_deref().unwrap_or(u.id.as_str())).collect();
                    ui.label(format!("Deploys {}", services.join(" and ")));
                })
                .on_disabled_hover_text(disabled_reason);
            if this_target {
                ui.add(egui::Spinner::new().color(theme::ACCENT));
            }
            if r.clicked() {
                let target_name =
                    if t.id == "default" { project.to_string() } else { format!("{project} · {}", t.id) };
                requests.push(Request::Confirm(Confirm {
                    title: format!("Deploy {target_name}?"),
                    body: Some(format!(
                        "From {}.{}",
                        ref_label(refs, current),
                        if t.units.len() > 1 { " Runs one after another and stops at the first failure." } else { "" }
                    )),
                    details: t.units.iter().map(|u| format!("kamal deploy {}", u.kamal_args().join(" "))).collect(),
                    button: "Deploy".into(),
                    danger: false,
                    intent: Intent::Run {
                        project: project.to_string(),
                        units: t.units.iter().map(|u| u.id.clone()).collect(),
                        action: Action::Deploy,
                        git_ref: current.map(String::from),
                        label: format!("deploy {}", t.id),
                    },
                }));
            }
            if let (Some(refs), Some(cur)) = (refs, current) {
                ref_picker(ui, &t.id, refs, cur, new_selection);
            }
            let _ = p;
        });
    });
}

/// Shown at the top of the project while a kamal run is in progress.
fn running_banner(ui: &mut Ui, p: &Palette, run: &RunningRun, requests: &mut Vec<Request>) {
    let _ = p;
    egui::Frame::new()
        .fill(egui::Color32::from_rgb(0xea, 0xf1, 0xfe))
        .stroke(egui::Stroke::new(1.0, egui::Color32::from_rgb(0xc7, 0xd9, 0xfb)))
        .corner_radius(egui::CornerRadius::same(8))
        .inner_margin(egui::Margin::symmetric(14, 10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.add(egui::Spinner::new().size(16.0).color(theme::ACCENT));
                ui.add_space(4.0);
                ui.vertical(|ui| {
                    let what = if run.label.is_empty() { "Running".to_string() } else { run.label.clone() };
                    let state = if run.queued { "queued" } else { "in progress" };
                    ui.label(RichText::new(format!("{what} {state}")).family(theme::medium()).color(theme::ACCENT));
                    let units: Vec<String> =
                        run.units.iter().map(|u| u.trim_start_matches("config/").replace(".yml", "")).collect();
                    let detail = if run.queued {
                        format!(
                            "{}  ·  {} deploys are already running; this one starts when one of them finishes",
                            units.join(", "),
                            kgui_core::runner::MAX_PARALLEL_DEPLOYS
                        )
                    } else {
                        format!("{}  ·  {}", units.join(", "), elapsed(run.started_at))
                    };
                    ui.label(theme::caption(detail));
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.add(theme::danger(ui, "Cancel")).clicked() {
                        requests.push(Request::Confirm(Confirm {
                            title: "Cancel the run?".into(),
                            body: Some(
                                "Stops kamal and everything it started. A deploy stopped halfway can leave the deploy lock held; release it from the service’s actions menu if so."
                                    .into(),
                            ),
                            details: vec![],
                            button: "Cancel run".into(),
                            danger: true,
                            intent: Intent::Cancel(run.key.clone()),
                        }));
                    }
                    if ui.add(theme::secondary("Show output")).clicked() {
                        requests.push(Request::FocusSession(run.key.clone()));
                    }
                });
            });
        });
}

#[cfg(test)]
mod bench {
    //! `KGUI_BENCH_PROJECT=my-app cargo test --release -p kamal-gui project_frame_cost -- --ignored --nocapture`
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    #[ignore]
    fn project_frame_cost() {
        let name = std::env::var("KGUI_BENCH_PROJECT")
            .ok()
            .or_else(|| project::list().into_iter().next().map(|p| p.name))
            .expect("add a project or set KGUI_BENCH_PROJECT");
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        let mut view = ProjectView::new(&ctx, &name);
        let input = || egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1100.0, 800.0))),
            ..Default::default()
        };
        let frame = |view: &mut ProjectView| {
            let mut requests = Vec::new();
            let mut out = ctx.run_ui(input(), |ui| {
                egui::CentralPanel::default().show(ui, |ui| view.ui(ui, &mut requests, None));
            });
            out.textures_delta.clear();
            let _ = ctx.tessellate(out.shapes, out.pixels_per_point);
        };
        let deadline = Instant::now() + Duration::from_secs(15);
        while (view.detail.is_none() || view.refs.is_none()) && Instant::now() < deadline {
            frame(&mut view);
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(view.detail.is_some(), "project did not load");
        for _ in 0..3 {
            frame(&mut view);
        }
        let n = 60;
        let t = Instant::now();
        for _ in 0..n {
            frame(&mut view);
        }
        let targets = view.detail.as_ref().map(|d| d.targets.len()).unwrap_or(0);
        println!("{name}: {targets} targets  steady frame {:?}", t.elapsed() / n);
    }
}
