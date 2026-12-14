use crate::app::{Confirm, Intent, Prompt, Request};
use crate::history_view::{HistoryView, truncate};
use crate::task::{self, Task};
use crate::theme::{self, Palette};
use egui::{Align, Layout, RichText, ScrollArea, Ui, vec2};
use kgui_core::git::{self, RefList};
use kgui_core::history::Run;
use kgui_core::images;
use kgui_core::kamal::{ALL_ACCESSORIES, AccessoryVerb, Action};
use kgui_core::project::{self, ProjectDetail, Target, Unit};
use kgui_core::status::{self, Container, ProjectStatus};
use std::collections::{BTreeSet, HashMap};
use std::time::{Duration, Instant};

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

    /// Stop waiting for a fetch that hangs. Its git process is stopped by its
    /// own time limit; until then, carry on with the local clone.
    fn stop_fetch(&mut self, ctx: &egui::Context) {
        self.fetch = None;
        self.fetch_started = None;
        self.load_refs(ctx);
        if self.status.is_none() && self.status_task.is_none() {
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
        }
        if fetch_finished && self.status.is_none() && self.status_task.is_none() {
            self.refresh_status(ctx);
        }
        // A fetch can move the default branch: "N behind" is recomputed from
        // the clone (no server needed).
        if fetch_finished
            && self.status_task.is_none()
            && let (Some(s), Some(d)) = (&mut self.status, &self.detail)
        {
            s.update_versions(d);
        }
        match task::poll(&mut self.branch_task) {
            Some(Ok(d)) => {
                // Picks in the deploy menus were made against the old branch.
                self.selected.clear();
                if let Some(s) = &mut self.status {
                    s.update_versions(&d);
                }
                self.detail = Some(d);
                self.load_refs(ctx);
            }
            Some(Err(e)) => self.error = Some(format!("Couldn't change the branch: {e}")),
            None => {}
        }
        match task::poll(&mut self.reload_task) {
            Some(Ok(d)) => {
                if self.status_task.is_none()
                    && let Some(s) = &mut self.status
                {
                    s.update_versions(&d);
                }
                self.detail = Some(d);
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
            Some(Ok(s)) => self.status = Some(s),
            Some(Err(e)) => self.error = Some(e),
            None => {}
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
                if ui.add_enabled(!busy, theme::secondary(label)).on_hover_text("Fetch from origin and check the servers").clicked() {
                    self.fetch_origin(ctx);
                    self.refresh_status(ctx);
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
                for unit in &t.units {
                    let cx = UnitCtx {
                        project: &self.name,
                        status: self.status.as_ref(),
                        checking: self.status_task.is_some() || self.fetch.is_some(),
                        git_ref: current.clone(),
                        ref_label: ref_label(self.refs.as_ref(), current.as_deref()),
                        can_deploy: self.refs.is_some() && running.is_none(),
                        busy: running.is_some(),
                        deploying: running.is_some_and(|r| r.units.contains(&unit.id)),
                        queued: running.is_some_and(|r| r.queued),
                        repo: theme::github_web(&detail.project.url),
                        branch: detail.branch.trim_start_matches("origin/").to_string(),
                        sha: selected_sha(self.refs.as_ref(), current.as_deref()),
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

/// The commit a selected ref (commit, branch or tag) points at.
fn selected_sha(refs: Option<&RefList>, r: Option<&str>) -> Option<String> {
    let (refs, r) = (refs?, r?);
    if refs.commits.iter().any(|c| c.sha == r) {
        return Some(r.to_string());
    }
    let full = git::full_rev(r);
    refs.refs.iter().find(|g| g.rev() == full).map(|g| g.sha.clone())
}

fn ref_label(refs: Option<&RefList>, r: Option<&str>) -> String {
    let (Some(refs), Some(r)) = (refs, r) else { return "the default branch".into() };
    if let Some(c) = refs.commits.iter().find(|c| c.sha == r) {
        return format!("{} {}", c.short, c.subject);
    }
    // By full ref name: a tag and a branch can share a short name.
    let full = git::full_rev(r);
    if let Some(g) = refs.refs.iter().find(|g| g.rev() == full) {
        return format!("{} ({} {})", g.name, &g.sha[..g.sha.len().min(7)], g.subject);
    }
    git::short_rev(r).to_string()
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
            let target_name = if t.id == "default" { project.to_string() } else { format!("{project} · {}", t.id) };
            let services: Vec<String> =
                t.units.iter().map(|u| u.config.service.clone().unwrap_or_else(|| u.id.clone())).collect();
            let disabled_reason = if running.is_some() {
                "A run is already in progress in this project"
            } else {
                "Waiting for the project to load"
            };
            let r = ui
                .add_enabled(refs.is_some() && running.is_none(), theme::primary(label))
                .on_hover_text(format!("Deploys {}", services.join(" and ")))
                .on_disabled_hover_text(disabled_reason);
            if this_target {
                ui.add(egui::Spinner::new().color(theme::ACCENT));
            }
            if r.clicked() {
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

/// The followed branch in the header, as a menu to follow another one.
/// Returns the new choice: `Some(None)` for origin's default branch.
fn branch_menu(
    ui: &mut Ui,
    d: &ProjectDetail,
    refs: Option<&RefList>,
    busy: bool,
    muted: impl Fn(String) -> RichText,
) -> Option<Option<String>> {
    let short = |b: &str| b.trim_start_matches("origin/").to_string();
    let current = short(&d.branch);
    let default = short(&d.default_branch);
    let hover = if busy {
        "Branch this project follows. Can be changed once the refresh is done."
    } else {
        "Branch this project follows: what Deploy uses and what \"behind\" counts from. Click to change."
    };
    let resp = theme::menu_label(ui, muted(current.clone()), !busy);
    let resp = if busy { resp.on_disabled_hover_text(hover) } else { resp.on_hover_text(hover) };
    let mut pick = None;
    egui::Popup::menu(&resp).align(egui::RectAlign::BOTTOM_START).show(|ui| {
        ui.set_min_width(240.0);
        ui.label(theme::caption("Follow branch"));
        if theme::check_item(ui, &format!("{default} (default)"), d.project.branch.is_none()).clicked() {
            pick = Some(None);
        }
        let branches: Vec<String> = refs
            .map(|r| r.refs.iter().filter(|r| r.kind == "branch").map(|r| short(&r.name)).collect())
            .unwrap_or_default();
        let others: Vec<&String> = branches.iter().filter(|b| **b != default).collect();
        if !others.is_empty() {
            ui.separator();
            ScrollArea::vertical().max_height(360.0).show(ui, |ui| {
                for b in others {
                    if theme::check_item(ui, b, d.project.branch.as_deref() == Some(b.as_str())).clicked() {
                        pick = Some(Some(b.clone()));
                    }
                }
            });
        }
        if let Some(web) = theme::github_web(&d.project.url) {
            ui.separator();
            if ui.button(format!("Open {current} on GitHub")).clicked() {
                ui.ctx().open_url(egui::OpenUrl::new_tab(format!("{web}/tree/{current}")));
                ui.close();
            }
        }
    });
    // Picking what's already followed changes nothing.
    pick.filter(|p| p.as_deref() != d.project.branch.as_deref())
}

fn ref_picker(ui: &mut Ui, target: &str, refs: &RefList, current: &str, new_selection: &mut Option<String>) {
    let mut sel = current.to_string();
    let short = |s: &str| truncate(s, 56);
    let latest = format!("{} (latest)", refs.branch.trim_start_matches("origin/"));
    egui::ComboBox::from_id_salt(("ref", target))
        .width(280.0)
        .height(480.0)
        .selected_text(if sel == refs.branch { latest.clone() } else { short(&ref_label(Some(refs), Some(&sel))) })
        .show_ui(ui, |ui| {
            ui.selectable_value(&mut sel, refs.branch.clone(), latest);
            ui.separator();
            ui.label(theme::caption(format!("Recent commits on {}", refs.branch.trim_start_matches("origin/"))));
            for c in &refs.commits {
                ui.selectable_value(
                    &mut sel,
                    c.sha.clone(),
                    format!("{}  {}  ·  {}", c.short, short(&c.subject), c.author),
                );
            }
            let branches: Vec<_> = refs.refs.iter().filter(|r| r.kind == "branch").collect();
            if !branches.is_empty() {
                ui.separator();
                ui.label(theme::caption("Branches"));
                for b in branches {
                    ui.selectable_value(&mut sel, b.rev(), b.name.trim_start_matches("origin/"));
                }
            }
            let tags: Vec<_> = refs.refs.iter().filter(|r| r.kind == "tag").take(30).collect();
            if !tags.is_empty() {
                ui.separator();
                ui.label(theme::caption("Tags"));
                for t in tags {
                    ui.selectable_value(&mut sel, t.rev(), &t.name);
                }
            }
        });
    if sel != current {
        *new_selection = Some(sel);
    }
}

struct UnitCtx<'a> {
    project: &'a str,
    status: Option<&'a ProjectStatus>,
    /// A status check is under way (or waiting on the fetch).
    checking: bool,
    git_ref: Option<String>,
    ref_label: String,
    can_deploy: bool,
    /// Some run is in progress in this project.
    busy: bool,
    /// This unit is part of the run in progress.
    deploying: bool,
    /// That run is waiting for a free deploy slot.
    queued: bool,
    /// `https://github.com/org/app`, for links.
    repo: Option<String>,
    /// Default branch (`master`), for compare links.
    branch: String,
    /// Commit the selected ref points at: what a deploy would check out.
    sha: Option<String>,
}

/// Kamal labels app containers with `service` and, when deployed with -d,
/// `destination`. Match both, so destinations that keep the base service name
/// don't show each other's containers.
fn own_container(unit: &Unit, c: &Container) -> bool {
    unit.config.service.as_deref() == Some(c.service.as_str()) && c.destination == unit.destination
}

/// The shell "Open shell" starts in a container: bash when the image has it
/// (line editing, tab completion), else sh. Kamal passes the command on to the
/// remote shell as-is, so the inner quotes survive. `exec bash || exec sh`
/// wouldn't do: sh exits when an exec fails.
const SHELL: &str = "sh -c 'command -v bash >/dev/null && exec bash || exec sh'";

/// `kamal app exec` into one running app container. With both `--hosts` and
/// `--roles`, kamal takes that host as the primary one and that role as the
/// primary role, so `--reuse` execs into exactly that container.
fn container_shell_args(host: &str, role: Option<&str>) -> Vec<String> {
    let mut args: Vec<String> = ["app", "exec", "-i", "--reuse", "--hosts", host].map(String::from).to_vec();
    if let Some(role) = role {
        args.extend(["--roles".to_string(), role.to_string()]);
    }
    args.push(SHELL.to_string());
    args
}

fn interactive(cmd: &str) -> bool {
    let words: Vec<&str> = cmd.split_whitespace().collect();
    words.contains(&"exec") && (words.contains(&"-i") || words.contains(&"--interactive"))
}

fn kind_label(kind: &str) -> String {
    let mut c = kind.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
}

/// What the latest status check found for one service.
struct Live<'a> {
    status: &'a ProjectStatus,
    /// Running app containers and the host each runs on.
    running: Vec<(&'a str, &'a Container)>,
    /// Accessory name, host, and its container if there is one.
    accessories: Vec<(&'a str, &'a str, Option<&'a Container>)>,
    /// None of the service's hosts answered.
    all_unreachable: bool,
}

fn live<'a>(unit: &'a Unit, status: &'a ProjectStatus) -> Live<'a> {
    let cfg = &unit.config;
    let unit_hosts: BTreeSet<&str> = cfg.servers.iter().map(|s| s.host.as_str()).collect();
    let unreachable = status.hosts.iter().filter(|h| !h.ok && unit_hosts.contains(h.host.as_str())).count();
    let running = status
        .hosts
        .iter()
        .flat_map(|h| {
            h.containers
                .iter()
                .filter(|c| own_container(unit, c) && c.state == "running")
                .map(move |c| (h.host.as_str(), c))
        })
        .collect();
    let accessories = cfg
        .accessories
        .iter()
        .flat_map(|a| {
            let found: Vec<(&str, &str, Option<&Container>)> = status
                .hosts
                .iter()
                .flat_map(|h| {
                    h.containers
                        .iter()
                        .filter(|c| c.service == a.service)
                        .map(move |c| (a.name.as_str(), h.host.as_str(), Some(c)))
                })
                .collect();
            if found.is_empty() { vec![(a.name.as_str(), "", None)] } else { found }
        })
        .collect();
    Live { status, running, accessories, all_unreachable: !unit_hosts.is_empty() && unreachable == unit_hosts.len() }
}

/// "latest" / "3 behind" for a running version, its color and a compare link.
fn freshness(
    p: &Palette,
    cx: &UnitCtx,
    status: &ProjectStatus,
    c: &Container,
) -> Option<(String, egui::Color32, Option<String>)> {
    let sha = c.version.split('_').next().unwrap_or(&c.version);
    match status.versions.get(&c.version).and_then(|i| i.behind) {
        Some(0) => Some(("latest".to_string(), p.ok, None)),
        // What's on the default branch but not on the server.
        Some(n) => Some((
            format!("{n} behind"),
            p.warn,
            cx.repo.as_ref().map(|r| format!("{r}/compare/{sha}...{}", cx.branch)),
        )),
        None => None,
    }
}

const T: f32 = theme::ROW_TEXT;
const STRIPE: egui::Color32 = theme::STRIPE;

fn muted(p: &Palette, s: impl Into<String>) -> RichText {
    RichText::new(s).size(T).color(p.muted)
}

/// Rows of one block, counted so every other one is tinted and the last
/// one gets the block's rounded corners.
struct Stripes {
    next: usize,
    total: usize,
}

fn striped<R>(ui: &mut Ui, stripes: &mut Stripes, add: impl FnOnce(&mut Ui) -> R) -> R {
    let i = stripes.next;
    stripes.next += 1;
    let corners = if i + 1 >= stripes.total {
        egui::CornerRadius { nw: 0, ne: 0, sw: 7, se: 7 }
    } else {
        egui::CornerRadius::ZERO
    };
    egui::Frame::new()
        .fill(if i % 2 == 1 { STRIPE } else { egui::Color32::TRANSPARENT })
        .corner_radius(corners)
        .inner_margin(egui::Margin { left: 14, right: 8, top: 0, bottom: 0 })
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.set_min_height(34.0);
                add(ui)
            })
            .inner
        })
        .inner
}

/// One service as a block: a header with what applies to the whole service
/// (name, config file, how current it is, its actions), then a row per
/// container and accessory, then its base image.
fn unit_rows(ui: &mut Ui, p: &Palette, unit: &Unit, cx: &UnitCtx, requests: &mut Vec<Request>) {
    let service = unit.config.service.clone().unwrap_or_else(|| "(no service)".into());
    let live = cx.status.map(|s| live(unit, s));
    egui::Frame::new().fill(p.card).stroke(egui::Stroke::new(1.0, p.border)).corner_radius(8).inner_margin(1).show(
        ui,
        |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 0.0;
            egui::Frame::new().inner_margin(egui::Margin { left: 14, right: 8, top: 9, bottom: 9 }).show(ui, |ui| {
                unit_header(ui, p, unit, cx, &service, live.as_ref(), requests);
            });
            let (line, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), egui::Sense::hover());
            ui.painter().rect_filled(line, 0.0, p.border);
            let total = match &live {
                None => 1,
                Some(l) => usize::from(l.running.is_empty()) + l.running.len() + l.accessories.len(),
            } + usize::from(unit.base_image.is_some());
            let mut stripes = Stripes { next: 0, total };
            containers(ui, p, unit, cx, live.as_ref(), &mut stripes, requests);
            image_line(ui, p, &mut stripes, unit, cx.status);
        },
    );
    ui.add_space(10.0);
}

fn unit_header(
    ui: &mut Ui,
    p: &Palette,
    unit: &Unit,
    cx: &UnitCtx,
    service: &str,
    live: Option<&Live>,
    requests: &mut Vec<Request>,
) {
    let file = unit.config_file.trim_start_matches("config/");
    let config_url = config_url(unit, cx);
    let first = live.and_then(|l| l.running.first());
    let deployed = live.and_then(|l| l.running.iter().filter_map(|(_, c)| c.created_ms()).max());
    ui.horizontal(|ui| {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let mut menu_requests = Vec::new();
            unit_menu(ui, unit, cx, service, &mut menu_requests);
            requests.extend(menu_requests);
            if cx.deploying {
                ui.label(RichText::new(if cx.queued { "Queued…" } else { "Deploying…" }).size(T).color(theme::ACCENT));
                ui.add(egui::Spinner::new().size(12.0).color(theme::ACCENT));
            } else {
                if let Some(t) = deployed {
                    ui.label(muted(p, format!("deployed {}", theme::ago(t)))).on_hover_text(theme::date_time(t));
                }
                if let (Some((_, c)), Some(status)) = (first, cx.status)
                    && let Some((text, color, url)) = freshness(p, cx, status, c)
                {
                    let fill = if color == p.ok { p.ok_soft } else { p.warn_soft };
                    theme::pill(ui, &text, color, fill, url.as_deref());
                }
            }
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                ui.label(RichText::new(service).family(theme::medium()).size(T));
                ui.label(muted(p, format!("{}  ·", kind_label(&unit.kind))));
                ui.spacing_mut().item_spacing.x = 4.0;
                match &config_url {
                    Some(url) => {
                        let r = ui
                            .add(egui::Label::new(muted(p, file)).sense(egui::Sense::click()))
                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                            .on_hover_text("Open on GitHub");
                        if r.hovered() {
                            ui.painter().hline(r.rect.x_range(), r.rect.bottom(), egui::Stroke::new(1.0, p.muted));
                        }
                        if r.clicked() {
                            ui.ctx().open_url(egui::OpenUrl::new_tab(url));
                        }
                    }
                    None => {
                        ui.label(muted(p, file));
                    }
                }
                if let Some(d) = &unit.destination {
                    ui.add(egui::Label::new(muted(p, format!("-d {d}"))).truncate());
                }
            });
        });
    });
}

/// The unit's config on GitHub, at the commit a deploy would use (the branch
/// until refs are loaded): the destination file when there is one, else the config itself.
fn config_url(unit: &Unit, cx: &UnitCtx) -> Option<String> {
    let repo = cx.repo.as_ref()?;
    let file = match &unit.destination {
        Some(d) => format!("{}.{d}.yml", unit.config_file.trim_end_matches(".yml")),
        None => unit.config_file.clone(),
    };
    Some(format!("{repo}/blob/{}/{file}", cx.sha.as_deref().unwrap_or(&cx.branch)))
}

/// Fixed columns, so rows line up within and across services.
const ROLE_COL: f32 = 120.0;
const VERSION_COL: f32 = 72.0;
const HOST_COL: f32 = 96.0;
const STATE_COL: f32 = 150.0;

/// A cell of fixed width; its content truncates.
fn cell(ui: &mut Ui, width: f32, add: impl FnOnce(&mut Ui)) {
    ui.allocate_ui_with_layout(vec2(width, 22.0), Layout::left_to_right(Align::Center), |ui| {
        ui.set_width(width);
        add(ui);
    });
}

fn containers(
    ui: &mut Ui,
    p: &Palette,
    unit: &Unit,
    cx: &UnitCtx,
    live: Option<&Live>,
    stripes: &mut Stripes,
    requests: &mut Vec<Request>,
) {
    let cfg = &unit.config;
    let Some(live) = live else {
        let hosts: Vec<String> = cfg.servers.iter().map(|s| format!("{} on {}", s.role, s.host)).collect();
        let text = if cx.checking {
            format!("Checking {}…", hosts.join(", "))
        } else {
            format!("Status of {} not checked. Refresh to try again.", hosts.join(", "))
        };
        message_row(ui, p, stripes, text);
        return;
    };
    let status = live.status;
    if live.running.is_empty() {
        let text = if live.all_unreachable {
            let hosts: BTreeSet<&str> = cfg.servers.iter().map(|s| s.host.as_str()).collect();
            format!("Status unknown  ·  can't reach {}", hosts.into_iter().collect::<Vec<_>>().join(", "))
        } else {
            "Not running".to_string()
        };
        message_row(ui, p, stripes, text);
        // Fall through: accessories still get their rows (and Boot).
    }

    let logs = |requests: &mut Vec<Request>, host: &str, c: &Container| {
        requests.push(Request::Do(Intent::Logs {
            host: host.to_string(),
            ssh: cfg.ssh.clone(),
            container: c.name.clone(),
            label: format!("{} {}@{host}", c.service, c.role.as_deref().unwrap_or("")),
            project: cx.project.to_string(),
        }));
    };

    for (host, c) in &live.running {
        let sha = c.version.split('_').next().unwrap_or(&c.version);
        let click = container_row(
            ui,
            p,
            stripes,
            ContainerLine {
                dot: p.ok,
                name: c.role.as_deref().unwrap_or("app"),
                hover: c.name.clone(),
                version: Some(&c.version),
                version_url: cx.repo.as_ref().map(|r| format!("{r}/commit/{sha}")),
                note: status.versions.get(&c.version).and_then(|i| i.subject.clone()).unwrap_or_default(),
                host,
                state: c.status.clone(),
                logs: true,
                menu: RowMenu::App { busy: cx.busy },
            },
        );
        if click.logs {
            logs(requests, host, c);
        }
        if click.shell {
            let role = c.role.as_deref();
            requests.push(Request::Do(Intent::Terminal {
                project: cx.project.to_string(),
                unit_id: unit.id.clone(),
                args: container_shell_args(host, role),
                title: format!("{}@{host} shell", role.unwrap_or("app")),
            }));
        }
    }
    for (name, host, c) in &live.accessories {
        let running = c.is_some_and(|c| c.state == "running");
        // No container anywhere: one line for all its hosts.
        let only = c.map(|_| *host);
        let unknown = live.all_unreachable;
        let line = ContainerLine {
            dot: match c {
                Some(_) if running => p.ok,
                Some(_) => p.bad,
                None => p.border,
            },
            name,
            hover: c.map(|c| c.name.clone()).unwrap_or_default(),
            version: None,
            version_url: None,
            note: "accessory".into(),
            host,
            state: match c {
                Some(c) => c.status.clone(),
                None if unknown => "status unknown".into(),
                None => "not running".into(),
            },
            logs: c.is_some(),
            menu: RowMenu::Accessory {
                busy: cx.busy,
                scope: only.map_or_else(|| accessory_scope(unit, name), String::from),
                shell: accessory_shell_label(unit, name, host),
                menu: AccessoryMenu { missing: c.is_none(), running, stopped: c.is_some() && !running, unknown },
            },
        };
        let click = container_row(ui, p, stripes, line);
        if click.logs
            && let Some(c) = c
        {
            logs(requests, host, c);
        }
        if let Some(verb) = click.accessory {
            requests.push(accessory_request(unit, cx, name, only, verb));
        }
        if click.shell {
            requests.push(Request::Do(Intent::Terminal {
                project: cx.project.to_string(),
                unit_id: unit.id.clone(),
                args: ["accessory", "exec", "-i", "--reuse", name, SHELL].map(String::from).to_vec(),
                title: format!("{name} shell"),
            }));
        }
    }
}

/// A row with only a grey message ("Not running", "Checking…").
fn message_row(ui: &mut Ui, p: &Palette, stripes: &mut Stripes, text: String) {
    striped(ui, stripes, |ui| {
        ui.add(egui::Label::new(muted(p, text)).truncate());
    });
}

/// What an accessory menu may offer, from the state of its containers. More
/// than one can apply when it runs on several hosts.
struct AccessoryMenu {
    missing: bool,
    running: bool,
    stopped: bool,
    /// Servers unreachable: offer everything, kamal will tell.
    unknown: bool,
}

#[derive(Default)]
struct BlockClick {
    logs: bool,
    accessory: Option<AccessoryVerb>,
    /// Open a shell in this row's container.
    shell: bool,
}

impl AccessoryMenu {
    /// The state of one accessory across all its hosts.
    fn across_hosts(unit: &Unit, live: Option<&Live>, name: &str) -> Self {
        let Some(live) = live.filter(|l| !l.all_unreachable) else {
            return AccessoryMenu { missing: false, running: false, stopped: false, unknown: true };
        };
        let found: Vec<(&str, Option<&Container>)> =
            live.accessories.iter().filter(|(n, _, _)| *n == name).map(|(_, host, c)| (*host, *c)).collect();
        let is_running = |c: &Container| c.state == "running";
        let mut hosts = unit.config.accessories.iter().filter(|a| a.name == name).flat_map(|a| &a.hosts);
        AccessoryMenu {
            missing: found.iter().any(|(_, c)| c.is_none()) || hosts.any(|h| !found.iter().any(|(f, _)| f == h)),
            running: found.iter().filter_map(|(_, c)| *c).any(is_running),
            stopped: found.iter().filter_map(|(_, c)| *c).any(|c| !is_running(c)),
            unknown: false,
        }
    }

    /// The verbs that make sense now, up to Details and Remove.
    fn lifecycle(&self, ui: &mut Ui) -> Option<AccessoryVerb> {
        let AccessoryMenu { missing, running, stopped, unknown } = *self;
        let items = [
            ("Boot", AccessoryVerb::Boot, missing || unknown),
            ("Start", AccessoryVerb::Start, stopped || unknown),
            ("Restart", AccessoryVerb::Restart, running || unknown),
            ("Reboot (recreate container)", AccessoryVerb::Reboot, running || stopped || unknown),
            ("Stop", AccessoryVerb::Stop, running || unknown),
        ];
        pick_verb(ui, items.into_iter().filter(|(_, _, show)| *show).map(|(text, verb, _)| (text, verb)))
    }

    fn can_remove(&self) -> bool {
        self.running || self.stopped || self.unknown
    }
}

/// One button per verb; the one that was clicked.
fn pick_verb(ui: &mut Ui, items: impl IntoIterator<Item = (&'static str, AccessoryVerb)>) -> Option<AccessoryVerb> {
    let mut picked = None;
    for (text, verb) in items {
        if ui.button(text).clicked() {
            picked = Some(verb);
            ui.close();
        }
    }
    picked
}

/// Where a command for this accessory runs when it isn't limited to one host.
fn accessory_scope(unit: &Unit, name: &str) -> String {
    let accessories = unit.config.accessories.iter().filter(|a| name == ALL_ACCESSORIES || a.name == name);
    let hosts: BTreeSet<&str> = accessories.flat_map(|a| &a.hosts).map(String::as_str).collect();
    match hosts.len() {
        // Configured by role or tag.
        0 => "every host it's configured for".into(),
        1 => hosts.into_iter().collect(),
        2 => "both hosts".into(),
        n => format!("all {n} hosts"),
    }
}

/// `kamal accessory exec -i --reuse` always goes to the accessory's first host
/// and ignores `--hosts`, so on another host's line the button says so.
fn accessory_shell_label(unit: &Unit, name: &str, host: &str) -> String {
    match unit.config.accessories.iter().find(|a| a.name == name).and_then(|a| a.hosts.first()) {
        Some(first) if first == host => "Open shell".into(),
        Some(first) => format!("Open shell on {first}"),
        None => "Open shell on its first host".into(),
    }
}

/// The service menu's accessories: everything at once, then each by name.
fn accessories_menu(ui: &mut Ui, unit: &Unit, cx: &UnitCtx, requests: &mut Vec<Request>) {
    let accessories = &unit.config.accessories;
    if accessories.is_empty() {
        return;
    }
    let live = cx.status.map(|s| live(unit, s));
    ui.menu_button("Accessories", |ui| {
        if accessories.len() > 1 {
            let items = [
                ("Reboot all (recreate containers)", AccessoryVerb::Reboot),
                ("Boot all that aren't there", AccessoryVerb::Boot),
                ("Details for all", AccessoryVerb::Details),
            ];
            if let Some(verb) = pick_verb(ui, items) {
                requests.push(accessory_request(unit, cx, ALL_ACCESSORIES, None, verb));
            }
            ui.separator();
        }
        for a in accessories {
            ui.menu_button(&a.name, |ui| {
                ui.label(theme::caption(format!("On {}", accessory_scope(unit, &a.name))));
                ui.separator();
                let menu = AccessoryMenu::across_hosts(unit, live.as_ref(), &a.name);
                let mut verb = menu.lifecycle(ui);
                ui.separator();
                verb = verb.or(pick_verb(ui, [("Details", AccessoryVerb::Details)]));
                if menu.can_remove() && ui.add(theme::danger(ui, "Remove…")).clicked() {
                    verb = Some(AccessoryVerb::Remove);
                    ui.close();
                }
                if let Some(verb) = verb {
                    requests.push(accessory_request(unit, cx, &a.name, None, verb));
                }
            });
        }
    });
}

/// Names the accessories and hosts a command is about to touch.
fn accessory_reach(unit: &Unit, name: &str) -> String {
    let accessories = unit.config.accessories.iter().filter(|a| name == ALL_ACCESSORIES || a.name == name);
    let lines: Vec<String> = accessories
        .map(|a| {
            let hosts = if a.hosts.is_empty() { accessory_scope(unit, &a.name) } else { a.hosts.join(", ") };
            format!("{} on {hosts}", a.name)
        })
        .collect();
    lines.join("\n")
}

/// `host` limits it to that one; otherwise it runs on all the accessory's hosts.
fn accessory_request(unit: &Unit, cx: &UnitCtx, name: &str, host: Option<&str>, verb: AccessoryVerb) -> Request {
    let args = unit.kamal_args().join(" ");
    let action = Action::Accessory { name: name.to_string(), verb, host: host.map(String::from) };
    let reach = host.map_or_else(|| accessory_reach(unit, name), |h| format!("Only on {h}."));
    let intent = Intent::Run {
        project: cx.project.to_string(),
        units: vec![unit.id.clone()],
        action: action.clone(),
        git_ref: None,
        label: if name == ALL_ACCESSORIES {
            format!("accessories {}", verb.as_str())
        } else {
            format!("{name} {}", verb.as_str())
        },
    };
    let what = if name == ALL_ACCESSORIES { "all accessories" } else { name };
    let (title, body, button, danger) = match verb {
        AccessoryVerb::Details => return Request::Do(intent),
        AccessoryVerb::Boot => (
            format!("Boot {what}?"),
            "Creates and starts the container from the deploy config, with its secrets. Hosts that already have one are skipped.",
            "Boot",
            false,
        ),
        AccessoryVerb::Reboot => (
            format!("Reboot {what}?"),
            "Removes and recreates the container with the current config. Data in its volumes is kept, but it is briefly unavailable.",
            "Reboot",
            true,
        ),
        AccessoryVerb::Restart => {
            (format!("Restart {what}?"), "Restarts the existing container; briefly unavailable.", "Restart", false)
        }
        AccessoryVerb::Start => (format!("Start {what}?"), "Starts the stopped container.", "Start", false),
        AccessoryVerb::Stop => (format!("Stop {what}?"), "The app may fail while it's stopped.", "Stop", true),
        AccessoryVerb::Remove => (
            format!("Remove {what}?"),
            "Deletes the container, its image AND its data directory. This can't be undone.",
            "Remove",
            true,
        ),
    };
    let cmd = action.kamal_args().join(" ");
    Request::Confirm(Confirm {
        title,
        body: Some(format!("{body}\n\n{reach}")),
        details: vec![format!("kamal {cmd} {args}")],
        button: button.into(),
        danger,
        intent,
    })
}

struct ContainerLine<'a> {
    dot: egui::Color32,
    /// Role (web, job…) or accessory name.
    name: &'a str,
    hover: String,
    version: Option<&'a str>,
    version_url: Option<String>,
    /// Commit subject, or "accessory".
    note: String,
    /// Where it runs.
    host: &'a str,
    /// Docker's state, e.g. "Up 2 hours (healthy)".
    state: String,
    logs: bool,
    menu: RowMenu,
}

/// The ⋯ menu at the end of a container line.
enum RowMenu {
    /// A running app container: a shell in it.
    App { busy: bool },
    Accessory {
        busy: bool,
        /// The host its commands run on, or which ones.
        scope: String,
        /// Text of its shell button, see [`accessory_shell_label`].
        shell: String,
        menu: AccessoryMenu,
    },
}

/// One container in a service's block: role or accessory, version and
/// commit, host and state in fixed columns, then Logs and actions.
fn container_row(ui: &mut Ui, p: &Palette, stripes: &mut Stripes, line: ContainerLine) -> BlockClick {
    let mut click = BlockClick::default();
    striped(ui, stripes, |ui| {
        // Right side first so the commit subject can truncate to what's left.
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            match &line.menu {
                RowMenu::App { busy } => {
                    theme::more_menu(ui, &format!("Actions for {} on {}", line.name, line.host), |ui| {
                        if *busy {
                            ui.label(theme::caption("A run is in progress. Actions are available when it finishes."));
                            ui.separator();
                        }
                        ui.add_enabled_ui(!busy, |ui| {
                            if ui
                                .button("Open shell")
                                .on_hover_text(format!("bash (or sh) in {}", line.hover))
                                .clicked()
                            {
                                click.shell = true;
                                ui.close();
                            }
                        });
                    })
                }
                RowMenu::Accessory { busy, scope, shell, menu } => {
                    theme::more_menu(ui, &format!("Actions for {}", line.name), |ui| {
                        if *busy {
                            ui.label(theme::caption("A run is in progress. Actions are available when it finishes."));
                        } else {
                            ui.label(theme::caption(format!("{} on {scope}", line.name)));
                        }
                        ui.separator();
                        ui.add_enabled_ui(!busy, |ui| {
                            click.accessory = menu.lifecycle(ui);
                            ui.separator();
                            if (menu.running || menu.unknown) && ui.button(shell).clicked() {
                                click.shell = true;
                                ui.close();
                            }
                            if let Some(verb) = pick_verb(ui, [("Details", AccessoryVerb::Details)]) {
                                click.accessory = Some(verb);
                            }
                            if menu.can_remove() && ui.add(theme::danger(ui, "Remove…")).clicked() {
                                click.accessory = Some(AccessoryVerb::Remove);
                                ui.close();
                            }
                        });
                    })
                }
            }
            ui.allocate_ui_with_layout(vec2(36.0, 22.0), Layout::right_to_left(Align::Center), |ui| {
                ui.set_width(36.0);
                if line.logs && theme::row_link(ui, "Logs").clicked() {
                    click.logs = true;
                }
            });
            let muted = |s: &str| muted(p, s);
            ui.allocate_ui_with_layout(vec2(STATE_COL, 22.0), Layout::left_to_right(Align::Center), |ui| {
                ui.set_width(STATE_COL);
                ui.add(egui::Label::new(muted(&line.state)).truncate());
            });
            ui.allocate_ui_with_layout(vec2(HOST_COL, 22.0), Layout::left_to_right(Align::Center), |ui| {
                ui.set_width(HOST_COL);
                ui.add(egui::Label::new(muted(line.host)).truncate());
            });
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                cell(ui, ROLE_COL, |ui| {
                    theme::dot(ui, line.dot);
                    let name = ui.add(egui::Label::new(RichText::new(line.name).size(T)).truncate());
                    if !line.hover.is_empty() {
                        name.on_hover_text(&line.hover);
                    }
                });
                cell(ui, VERSION_COL, |ui| match line.version {
                    Some(v) => {
                        theme::subtle_link(
                            ui,
                            RichText::new(theme::short_version(v)).size(T),
                            line.version_url.as_deref(),
                        );
                    }
                    None => {
                        ui.label(muted(&line.note));
                    }
                });
                if line.version.is_some() {
                    ui.add(egui::Label::new(muted(&line.note)).truncate());
                }
            });
        });
    });
    click
}

fn unit_menu(ui: &mut Ui, unit: &Unit, cx: &UnitCtx, service: &str, requests: &mut Vec<Request>) {
    // Versions that exist as stopped containers can be rolled back to.
    let mut rollback: Vec<(String, String)> = Vec::new();
    if let Some(status) = cx.status {
        let live: BTreeSet<&str> = status
            .hosts
            .iter()
            .flat_map(|h| &h.containers)
            .filter(|c| own_container(unit, c) && c.state == "running")
            .map(|c| c.version.as_str())
            .collect();
        for c in
            status.hosts.iter().flat_map(|h| &h.containers).filter(|c| own_container(unit, c) && c.state != "running")
        {
            if !live.contains(c.version.as_str()) && !rollback.iter().any(|(v, _)| v == &c.version) {
                let subject = status.versions.get(&c.version).and_then(|v| v.subject.clone()).unwrap_or_default();
                rollback.push((c.version.clone(), subject));
            }
        }
    }

    theme::more_menu(ui, &format!("Actions for {service}"), |ui| {
        if cx.busy {
            ui.label(theme::caption("A run is in progress. Actions are available when it finishes."));
            ui.separator();
        }
        ui.add_enabled_ui(!cx.busy, |ui| unit_menu_items(ui, unit, cx, service, &rollback, requests));
    });
}

#[allow(clippy::too_many_arguments)]
fn unit_menu_items(
    ui: &mut Ui,
    unit: &Unit,
    cx: &UnitCtx,
    service: &str,
    rollback: &[(String, String)],
    requests: &mut Vec<Request>,
) {
    let cfg = &unit.config;
    let args = unit.kamal_args().join(" ");
    let run = |action: Action, label: &str| Intent::Run {
        project: cx.project.to_string(),
        units: vec![unit.id.clone()],
        git_ref: if action.uses_ref() { cx.git_ref.clone() } else { None },
        action,
        label: format!("{} {label}", unit.kind),
    };
    let confirm = |title: String, body: String, button: &str, danger: bool, action: Action, label: &str| {
        Request::Confirm(Confirm {
            title,
            body: (!body.is_empty()).then_some(body),
            details: vec![format!("kamal {} {args}", action.kamal_args().join(" "))],
            button: button.into(),
            danger,
            intent: run(action, label),
        })
    };
    {
        if let Some(url) = config_url(unit, cx) {
            if ui.button("Open config on GitHub").clicked() {
                ui.ctx().open_url(egui::OpenUrl::new_tab(url));
                ui.close();
            }
            ui.separator();
        }
        if ui.add_enabled(cx.can_deploy, egui::Button::new(format!("Deploy {service} only"))).clicked() {
            requests.push(confirm(
                format!("Deploy {service}?"),
                format!("From {}.", cx.ref_label),
                "Deploy",
                false,
                Action::Deploy,
                "deploy",
            ));
            ui.close();
        }
        if ui.add_enabled(cx.can_deploy, egui::Button::new("Redeploy (skip bootstrap)")).clicked() {
            requests.push(confirm(
                format!("Redeploy {service}?"),
                format!("From {}.", cx.ref_label),
                "Redeploy",
                false,
                Action::Redeploy,
                "redeploy",
            ));
            ui.close();
        }
        if rollback.is_empty() {
            ui.add_enabled(false, egui::Button::new("Roll back to…"))
                .on_disabled_hover_text("No previous versions on the servers");
        } else {
            ui.menu_button("Roll back to", |ui| {
                for (version, subject) in rollback {
                    let label = format!("{}  {}", theme::short_version(version), truncate(subject, 50));
                    if ui.button(label).clicked() {
                        let mut req = confirm(
                            format!("Roll {service} back to {}?", theme::short_version(version)),
                            subject.clone(),
                            "Roll back",
                            true,
                            Action::Rollback { version: version.clone() },
                            "rollback",
                        );
                        if let Request::Confirm(c) = &mut req {
                            c.details = vec![format!("kamal rollback {version} {args}")];
                        }
                        requests.push(req);
                        ui.close();
                    }
                }
            });
        }
        if ui.button("Reboot (app boot)").clicked() {
            requests.push(confirm(
                format!("Reboot {service}?"),
                "Boots the current version again.".into(),
                "Reboot",
                false,
                Action::AppBoot,
                "app boot",
            ));
            ui.close();
        }
        accessories_menu(ui, unit, cx, requests);
        ui.separator();
        if ui.button("App details").clicked() {
            requests.push(Request::Do(run(Action::AppDetails, "app details")));
            ui.close();
        }
        if ui.button("Lock status").clicked() {
            requests.push(Request::Do(run(Action::LockStatus, "lock status")));
            ui.close();
        }
        if ui.add(theme::danger(ui, "Release lock…")).clicked() {
            requests.push(confirm(
                "Release the deploy lock?".into(),
                "Only do this when no deploy is running.".into(),
                "Release",
                true,
                Action::LockRelease,
                "lock release",
            ));
            ui.close();
        }
        ui.separator();
        if ui.button("Open shell").on_hover_text("bash (or sh) in the running container on the primary host").clicked()
        {
            requests.push(Request::Do(Intent::Terminal {
                project: cx.project.to_string(),
                unit_id: unit.id.clone(),
                args: ["app", "exec", "-i", "--reuse", SHELL].map(String::from).to_vec(),
                title: format!("{} shell", unit.kind),
            }));
            ui.close();
        }
        if !cfg.aliases.is_empty() {
            ui.menu_button("Aliases", |ui| {
                for a in &cfg.aliases {
                    let is_interactive = interactive(&a.command);
                    let label = if is_interactive { format!("{}  ›_", a.name) } else { a.name.clone() };
                    let hover =
                        if is_interactive { format!("{}\nOpens in a terminal.", a.command) } else { a.command.clone() };
                    if ui.button(label).on_hover_text(hover).clicked() {
                        if is_interactive {
                            requests.push(Request::Do(Intent::Terminal {
                                project: cx.project.to_string(),
                                unit_id: unit.id.clone(),
                                args: vec![a.name.clone()],
                                title: format!("{} {}", unit.kind, a.name),
                            }));
                        } else {
                            requests.push(Request::Confirm(Confirm {
                                title: format!("Run alias {}?", a.name),
                                body: Some(a.command.clone()),
                                details: vec![format!("kamal {} {args}", a.name)],
                                button: "Run".into(),
                                danger: false,
                                intent: run(Action::Custom { args: vec![a.name.clone()] }, &a.name),
                            }));
                        }
                        ui.close();
                    }
                }
            });
        }
        if ui.button("Run kamal command…").clicked() {
            requests.push(Request::Prompt(Prompt {
                title: "Run a kamal command".into(),
                body: format!(
                    "Runs in the deploy worktree with {args}. Interactive commands (exec -i) open in a terminal."
                ),
                hint: "app exec \"php artisan about\"".into(),
                value: String::new(),
                project: cx.project.to_string(),
                unit_id: unit.id.clone(),
                unit_kind: unit.kind.clone(),
            }));
            ui.close();
        }
    }
}

/// The service's base image and how the running version compares with the
/// newest upstream release.
fn image_line(ui: &mut Ui, p: &Palette, stripes: &mut Stripes, unit: &Unit, status: Option<&ProjectStatus>) {
    let Some(base) = &unit.base_image else { return };
    let mut running: Vec<(String, Option<String>)> = Vec::new();
    // Without a version label: whether the tag still points to what runs.
    let mut current: Vec<bool> = Vec::new();
    let containers = status.into_iter().flat_map(|s| &s.hosts).flat_map(|h| &h.containers);
    for c in containers.filter(|c| own_container(unit, c) && c.state == "running") {
        if let Some(v) = &c.image_version {
            let entry = (images::release_of(v).to_string(), c.image_source.clone());
            if !running.contains(&entry) {
                running.push(entry);
            }
        } else if let Some(&up_to_date) = status.and_then(|s| s.base_current.get(&c.image))
            && !current.contains(&up_to_date)
        {
            current.push(up_to_date);
        }
    }
    striped(ui, stripes, |ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        let kind = if images::is_pinned(base) {
            "Pinned to this version."
        } else {
            "Floating tag: each deploy builds on whatever was last published under it."
        };
        ui.label(muted(p, "Image")).on_hover_text(kind);
        ui.label(RichText::new(base).size(T)).on_hover_text(kind);
        for (version, source) in &running {
            let latest = source.as_ref().and_then(|s| status.and_then(|st| st.releases.get(s)));
            match latest {
                Some(r) if r.tag == *version => {
                    ui.label(muted(p, version));
                    ui.label(RichText::new("latest").size(T).color(p.ok));
                }
                Some(r) => {
                    let date = r.published_at.get(..10).unwrap_or(&r.published_at);
                    ui.label(muted(p, format!("{version} →")));
                    ui.label(RichText::new(format!("{} available", r.tag)).size(T).color(p.warn))
                        .on_hover_text(format!("Released {date}. Deploy to pick it up."));
                    ui.hyperlink_to(RichText::new("Release notes").size(T).color(theme::ACCENT), &r.url);
                }
                None => {
                    ui.label(muted(p, version));
                }
            }
        }
        let tag = base.rsplit_once(':').map(|(_, t)| t).unwrap_or("latest");
        if current.contains(&false) {
            ui.label(RichText::new("newer image available").size(T).color(p.warn)).on_hover_text(format!(
                "{tag} has been republished since this was deployed. The image has no version label, so the \
                 version isn't known. Deploy to pick it up."
            ));
        } else if current.contains(&true) {
            ui.label(RichText::new("latest").size(T).color(p.ok)).on_hover_text(format!(
                "Built on what {tag} points to now. The image has no version label, so the version isn't known."
            ));
        }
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

#[cfg(test)]
mod branch_menu_tests {
    use super::*;
    use egui::{Event, PointerButton, Pos2, RawInput, Rect};
    use kgui_core::git::GitRef;

    fn detail(branch: Option<&str>) -> ProjectDetail {
        ProjectDetail {
            project: project::Project {
                name: "app".into(),
                url: "git@github.com:org/app.git".into(),
                added_at: 0,
                branch: branch.map(String::from),
            },
            branch: format!("origin/{}", branch.unwrap_or("develop")),
            default_branch: "origin/develop".into(),
            commit: None,
            targets: vec![],
            errors: vec![],
        }
    }

    fn refs() -> RefList {
        let r = |name: &str| GitRef {
            name: name.into(),
            kind: "branch".into(),
            sha: "0".repeat(40),
            time: 0,
            subject: String::new(),
        };
        RefList {
            branch: "origin/develop".into(),
            refs: vec![r("origin/develop"), r("origin/master")],
            commits: vec![],
            worktree_head: None,
        }
    }

    /// Run frames with `events`, returning the menu's pick and where each
    /// piece of text was drawn.
    fn frame(
        ctx: &egui::Context,
        d: &ProjectDetail,
        events: Vec<Event>,
    ) -> (Option<Option<String>>, Vec<(String, Rect)>) {
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(900.0, 700.0))),
            events,
            ..Default::default()
        };
        let mut pick = None;
        let mut out = ctx.run_ui(input, |ui| {
            egui::CentralPanel::default().show(ui, |ui| {
                ui.horizontal(|ui| {
                    let r = refs();
                    pick = branch_menu(ui, d, Some(&r), false, RichText::new);
                });
            });
        });
        out.textures_delta.clear();
        let texts = out
            .shapes
            .iter()
            .filter_map(|cs| match &cs.shape {
                egui::Shape::Text(t) => Some((t.galley.text().to_string(), t.visual_bounding_rect())),
                _ => None,
            })
            .collect();
        (pick, texts)
    }

    fn click(ctx: &egui::Context, d: &ProjectDetail, at: Pos2) -> (Option<Option<String>>, Vec<(String, Rect)>) {
        frame(ctx, d, vec![Event::PointerMoved(at)]);
        let press = Event::PointerButton {
            pos: at,
            button: PointerButton::Primary,
            pressed: true,
            modifiers: Default::default(),
        };
        frame(ctx, d, vec![press]);
        let release = Event::PointerButton {
            pos: at,
            button: PointerButton::Primary,
            pressed: false,
            modifiers: Default::default(),
        };
        frame(ctx, d, vec![release])
    }

    fn find(texts: &[(String, Rect)], text: &str) -> Rect {
        texts.iter().find(|(t, _)| t == text).map(|(_, r)| *r).unwrap_or_else(|| panic!("no {text:?} drawn"))
    }

    #[test]
    fn picks_another_branch_to_follow() {
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        let d = detail(None);
        let (_, texts) = frame(&ctx, &d, vec![]);
        let (pick, _) = click(&ctx, &d, find(&texts, "develop").center());
        assert_eq!(pick, None);
        let (_, texts) = frame(&ctx, &d, vec![]);
        assert!(texts.iter().any(|(t, _)| t == "develop (default)"), "menu didn't open");
        let (pick, _) = click(&ctx, &d, find(&texts, "master").center());
        assert_eq!(pick, Some(Some("master".into())));
    }

    #[test]
    fn goes_back_to_the_default_branch() {
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        let d = detail(Some("master"));
        let (_, texts) = frame(&ctx, &d, vec![]);
        click(&ctx, &d, find(&texts, "master").center());
        let (_, texts) = frame(&ctx, &d, vec![]);
        let (pick, _) = click(&ctx, &d, find(&texts, "develop (default)").center());
        assert_eq!(pick, Some(None));
    }
}

#[cfg(test)]
mod shell_tests {
    use super::*;

    #[test]
    fn container_shell_targets_host_and_role() {
        assert_eq!(
            container_shell_args("10.0.0.24", Some("horizon")),
            ["app", "exec", "-i", "--reuse", "--hosts", "10.0.0.24", "--roles", "horizon", SHELL]
        );
        assert_eq!(
            container_shell_args("10.0.0.24", None),
            ["app", "exec", "-i", "--reuse", "--hosts", "10.0.0.24", SHELL]
        );
    }
}

#[cfg(test)]
mod accessory_tests {
    use super::*;
    use egui::{Event, PointerButton, Pos2, RawInput, Rect};
    use kgui_core::status::HostStatus;

    /// `redis` on one host and `vector` on two, read from a real config file.
    fn unit() -> Unit {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("kgui-accessory-menu-{}-{n}", std::process::id()));
        std::fs::create_dir_all(dir.join("config")).unwrap();
        let yml = "service: app\nimage: i\nservers:\n  web:\n    - 10.0.0.1\n    - 10.0.0.2\nregistry:\n  username: u\n\
                   builder:\n  arch: amd64\naccessories:\n  redis:\n    image: redis\n    host: 10.0.0.1\n  vector:\n    \
                   image: vector\n    hosts:\n      - 10.0.0.1\n      - 10.0.0.2\n";
        std::fs::write(dir.join("config/deploy.yml"), yml).unwrap();
        let (targets, errors) = project::targets_in_dir(&dir);
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(errors.is_empty(), "{errors:?}");
        targets[0].units[0].clone()
    }

    fn container(service: &str, state: &str) -> Container {
        Container {
            id: "0".into(),
            name: service.into(),
            image: service.into(),
            version: String::new(),
            service: service.into(),
            role: None,
            destination: None,
            state: state.into(),
            status: "Up 8 minutes (healthy)".into(),
            created: String::new(),
            image_version: None,
            image_source: None,
            image_arch: String::new(),
            image_layers: vec![],
        }
    }

    fn status(hosts: &[(&str, &[(&str, &str)])]) -> ProjectStatus {
        let hosts = hosts.iter().map(|(host, containers)| HostStatus {
            host: host.to_string(),
            ok: true,
            error: None,
            containers: containers.iter().map(|(service, state)| container(service, state)).collect(),
        });
        ProjectStatus {
            hosts: hosts.collect(),
            versions: Default::default(),
            releases: Default::default(),
            checked_at: 0,
            last_deploy: None,
            base_current: Default::default(),
        }
    }

    fn healthy() -> ProjectStatus {
        status(&[
            ("10.0.0.1", &[("app-redis", "running"), ("app-vector", "running")]),
            ("10.0.0.2", &[("app-vector", "running")]),
        ])
    }

    fn ctx_for(status: &ProjectStatus) -> UnitCtx<'_> {
        UnitCtx {
            project: "app",
            status: Some(status),
            checking: false,
            git_ref: None,
            ref_label: "master".into(),
            can_deploy: true,
            busy: false,
            deploying: false,
            queued: false,
            repo: None,
            branch: "master".into(),
            sha: None,
        }
    }

    /// Click each text in turn in the service's block; the requests it made
    /// and the texts on screen after the last click.
    fn click_through(
        unit: &Unit,
        cx: &UnitCtx,
        start: impl Fn(&[(String, Rect)]) -> Pos2,
        path: &[&str],
    ) -> (Vec<Request>, Vec<(String, Rect)>) {
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        let mut requests = Vec::new();
        let mut frame = |events: Vec<Event>| -> Vec<(String, Rect)> {
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1100.0, 800.0))),
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    let p = theme::palette(ui);
                    unit_rows(ui, &p, unit, cx, &mut requests)
                });
            });
            out.textures_delta.clear();
            let text = |s: &egui::Shape| match s {
                egui::Shape::Text(t) => Some((t.galley.text().to_string(), t.visual_bounding_rect())),
                _ => None,
            };
            out.shapes.iter().filter_map(|cs| text(&cs.shape)).collect()
        };
        let mut click = |at: Pos2| {
            let button = |pressed| Event::PointerButton {
                pos: at,
                button: PointerButton::Primary,
                pressed,
                modifiers: Default::default(),
            };
            frame(vec![Event::PointerMoved(at)]);
            frame(vec![button(true)]);
            frame(vec![button(false)]);
            frame(vec![]);
            frame(vec![])
        };
        let mut texts = click(Pos2::ZERO);
        texts = click(start(&texts));
        for label in path {
            let at =
                texts.iter().rev().find(|(t, _)| t == label).unwrap_or_else(|| panic!("no {label:?} in {texts:?}"));
            texts = click(at.1.center());
        }
        (requests, texts)
    }

    /// The service's own ⋯, at the right of its header.
    fn service_menu(texts: &[(String, Rect)]) -> Pos2 {
        let header = texts.iter().find(|(t, _)| t == "app").expect("service name").1;
        egui::pos2(1100.0 - 32.0, header.center().y)
    }

    fn confirm(mut requests: Vec<Request>) -> Confirm {
        assert_eq!(requests.len(), 1);
        match requests.remove(0) {
            Request::Confirm(c) => c,
            _ => panic!("not a confirmation"),
        }
    }

    #[test]
    fn reboots_all_accessories_from_the_service_menu() {
        let (unit, status) = (unit(), healthy());
        let path = ["Accessories", "Reboot all (recreate containers)"];
        let c = confirm(click_through(&unit, &ctx_for(&status), service_menu, &path).0);
        assert_eq!(c.title, "Reboot all accessories?");
        assert_eq!(c.details, ["kamal accessory reboot all -c config/deploy.yml"]);
        assert!(c.body.unwrap().ends_with("redis on 10.0.0.1\nvector on 10.0.0.1, 10.0.0.2"));
        assert!(c.danger);
    }

    #[test]
    fn reboots_one_accessory_on_all_its_hosts() {
        let (unit, status) = (unit(), healthy());
        let path = ["Accessories", "vector", "Reboot (recreate container)"];
        let c = confirm(click_through(&unit, &ctx_for(&status), service_menu, &path).0);
        assert_eq!(c.details, ["kamal accessory reboot vector -c config/deploy.yml"]);
        assert!(c.body.unwrap().ends_with("\nvector on 10.0.0.1, 10.0.0.2"));
    }

    #[test]
    fn a_host_line_only_touches_its_own_host() {
        let (unit, status) = (unit(), healthy());
        let row = |texts: &[(String, Rect)]| {
            let last = texts.iter().rfind(|(t, _)| t == "vector").expect("vector line").1;
            egui::pos2(1100.0 - 32.0, last.center().y)
        };
        let (_, texts) = click_through(&unit, &ctx_for(&status), row, &[]);
        assert!(texts.iter().any(|(t, _)| t == "vector on 10.0.0.2"), "{texts:?}");
        // Kamal can't open a shell on this one.
        assert!(texts.iter().any(|(t, _)| t == "Open shell on 10.0.0.1"), "{texts:?}");
        assert_eq!(accessory_shell_label(&unit, "vector", "10.0.0.1"), "Open shell");
        let c = confirm(click_through(&unit, &ctx_for(&status), row, &["Reboot (recreate container)"]).0);
        assert_eq!(c.details, ["kamal accessory reboot vector --hosts 10.0.0.2 -c config/deploy.yml"]);
        assert!(c.body.unwrap().ends_with("Only on 10.0.0.2."));
    }

    #[test]
    fn menu_follows_the_state_on_all_hosts() {
        let unit = unit();
        let state = |s: &ProjectStatus, name: &str| {
            let m = AccessoryMenu::across_hosts(&unit, Some(&live(&unit, s)), name);
            (m.missing, m.running, m.stopped, m.unknown)
        };
        assert_eq!(state(&healthy(), "vector"), (false, true, false, false));
        let mixed = status(&[("10.0.0.1", &[("app-vector", "exited")]), ("10.0.0.2", &[("app-vector", "running")])]);
        assert_eq!(state(&mixed, "vector"), (false, true, true, false));
        assert_eq!(state(&mixed, "redis"), (true, false, false, false));
        let partly = status(&[("10.0.0.1", &[("app-vector", "running")]), ("10.0.0.2", &[])]);
        assert_eq!(state(&partly, "vector"), (true, true, false, false));
        assert!(AccessoryMenu::across_hosts(&unit, None, "vector").unknown);
    }
}
