use super::accessories::{
    AccessoryMenu, accessories_menu, accessory_request, accessory_scope, accessory_shell_label, pick_verb,
};
use crate::app::{Confirm, Intent, Prompt, Request};
use crate::history_view::truncate;
use crate::theme::{self, Palette};
use egui::{Align, Layout, RichText, Ui, vec2};
use kgui_core::images;
use kgui_core::kamal::{AccessoryVerb, Action};
use kgui_core::project::Unit;
use kgui_core::status::{Container, ProjectStatus};
use std::collections::BTreeSet;

pub(super) struct UnitCtx<'a> {
    pub project: &'a str,
    pub status: Option<&'a ProjectStatus>,
    /// A status check is under way (or waiting on the fetch).
    pub checking: bool,
    pub git_ref: Option<String>,
    pub ref_label: String,
    pub can_deploy: bool,
    /// Some run is in progress in this project.
    pub busy: bool,
    /// This unit is part of the run in progress.
    pub deploying: bool,
    /// That run is waiting for a free deploy slot.
    pub queued: bool,
    /// `https://github.com/org/app`, for links.
    pub repo: Option<String>,
    /// Default branch (`master`), for compare links.
    pub branch: String,
    /// Commit the selected ref points at: what a deploy would check out.
    pub sha: Option<String>,
}

/// Kamal labels app containers with `service` and, when deployed with -d,
/// `destination`. Match both, so destinations that keep the base service name
/// don't show each other's containers.
pub(super) fn own_container(unit: &Unit, c: &Container) -> bool {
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
pub(super) struct Live<'a> {
    pub status: &'a ProjectStatus,
    /// Running app containers and the host each runs on.
    pub running: Vec<(&'a str, &'a Container)>,
    /// Accessory name, host, and its container if there is one.
    pub accessories: Vec<(&'a str, &'a str, Option<&'a Container>)>,
    /// None of the service's hosts answered.
    pub all_unreachable: bool,
}

pub(super) fn live<'a>(unit: &'a Unit, status: &'a ProjectStatus) -> Live<'a> {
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
pub(super) fn unit_rows(ui: &mut Ui, p: &Palette, unit: &Unit, cx: &UnitCtx, requests: &mut Vec<Request>) {
    let service = unit.config.service.as_deref().unwrap_or("(no service)");
    let live = cx.status.map(|s| live(unit, s));
    egui::Frame::new().fill(p.card).stroke(egui::Stroke::new(1.0, p.border)).corner_radius(8).inner_margin(1).show(
        ui,
        |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 0.0;
            egui::Frame::new().inner_margin(egui::Margin { left: 14, right: 8, top: 9, bottom: 9 }).show(ui, |ui| {
                unit_header(ui, p, unit, cx, service, live.as_ref(), requests);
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
                    ui.label(muted(p, format!("deployed {}", theme::ago(t)))).on_hover_ui(|ui| {
                        ui.label(theme::date_time(t));
                    });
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

#[derive(Default)]
struct BlockClick {
    logs: bool,
    accessory: Option<AccessoryVerb>,
    /// Open a shell in this row's container.
    shell: bool,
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
                hover: &c.name,
                version: Some(&c.version),
                version_url: cx.repo.as_ref().map(|r| format!("{r}/commit/{sha}")),
                note: status.versions.get(&c.version).and_then(|i| i.subject.as_deref()).unwrap_or(""),
                host,
                state: &c.status,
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
            hover: c.map(|c| c.name.as_str()).unwrap_or(""),
            version: None,
            version_url: None,
            note: "accessory",
            host,
            state: match c {
                Some(c) => &c.status,
                None if unknown => "status unknown",
                None => "not running",
            },
            logs: c.is_some(),
            menu: RowMenu::Accessory {
                busy: cx.busy,
                unit,
                only,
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

struct ContainerLine<'a> {
    dot: egui::Color32,
    /// Role (web, job…) or accessory name.
    name: &'a str,
    hover: &'a str,
    version: Option<&'a str>,
    version_url: Option<String>,
    /// Commit subject, or "accessory".
    note: &'a str,
    /// Where it runs.
    host: &'a str,
    /// Docker's state, e.g. "Up 2 hours (healthy)".
    state: &'a str,
    logs: bool,
    menu: RowMenu<'a>,
}

/// The ⋯ menu at the end of a container line.
enum RowMenu<'a> {
    /// A running app container: a shell in it.
    App { busy: bool },
    Accessory {
        busy: bool,
        unit: &'a Unit,
        /// The single host when a container is present, else all configured hosts.
        only: Option<&'a str>,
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
                RowMenu::Accessory { busy, unit, only, menu } => {
                    theme::more_menu(ui, &format!("Actions for {}", line.name), |ui| {
                        if *busy {
                            ui.label(theme::caption("A run is in progress. Actions are available when it finishes."));
                        } else {
                            let scope = only.map_or_else(|| accessory_scope(unit, line.name), String::from);
                            ui.label(theme::caption(format!("{} on {scope}", line.name)));
                        }
                        ui.separator();
                        ui.add_enabled_ui(!busy, |ui| {
                            click.accessory = menu.lifecycle(ui);
                            ui.separator();
                            if (menu.running || menu.unknown)
                                && ui.button(accessory_shell_label(unit, line.name, line.host)).clicked()
                            {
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
                ui.add(egui::Label::new(muted(line.state)).truncate());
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
                        name.on_hover_text(line.hover);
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
                        ui.label(muted(line.note));
                    }
                });
                if line.version.is_some() {
                    ui.add(egui::Label::new(muted(line.note)).truncate());
                }
            });
        });
    });
    click
}

fn rollback_versions(unit: &Unit, status: Option<&ProjectStatus>) -> Vec<(String, String)> {
    let Some(status) = status else { return Vec::new() };
    let live: BTreeSet<&str> = status
        .hosts
        .iter()
        .flat_map(|h| &h.containers)
        .filter(|c| own_container(unit, c) && c.state == "running")
        .map(|c| c.version.as_str())
        .collect();
    let mut rollback: Vec<(String, String)> = Vec::new();
    for c in status.hosts.iter().flat_map(|h| &h.containers).filter(|c| own_container(unit, c) && c.state != "running")
    {
        if !live.contains(c.version.as_str()) && !rollback.iter().any(|(v, _)| v == &c.version) {
            let subject = status.versions.get(&c.version).and_then(|v| v.subject.clone()).unwrap_or_default();
            rollback.push((c.version.clone(), subject));
        }
    }
    rollback
}

fn unit_menu(ui: &mut Ui, unit: &Unit, cx: &UnitCtx, service: &str, requests: &mut Vec<Request>) {
    theme::more_menu(ui, &format!("Actions for {service}"), |ui| {
        if cx.busy {
            ui.label(theme::caption("A run is in progress. Actions are available when it finishes."));
            ui.separator();
        }
        // Only scan rollback candidates while the popup is actually open.
        let rollback = rollback_versions(unit, cx.status);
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
    let mut running: Vec<(&str, Option<&str>)> = Vec::new();
    // Without a version label: whether the tag still points to what runs.
    let mut current: Vec<bool> = Vec::new();
    let containers = status.into_iter().flat_map(|s| &s.hosts).flat_map(|h| &h.containers);
    for c in containers.filter(|c| own_container(unit, c) && c.state == "running") {
        if let Some(v) = &c.image_version {
            let entry = (images::release_of(v), c.image_source.as_deref());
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
        for &(version, source) in &running {
            let latest = source.and_then(|s| status.and_then(|st| st.releases.get(s)));
            match latest {
                Some(r) if r.tag == version => {
                    ui.label(muted(p, version));
                    ui.label(RichText::new("latest").size(T).color(p.ok));
                }
                Some(r) => {
                    let date = r.published_at.get(..10).unwrap_or(&r.published_at);
                    ui.label(muted(p, format!("{version} →")));
                    ui.label(RichText::new(format!("{} available", r.tag)).size(T).color(p.warn)).on_hover_ui(|ui| {
                        ui.label(format!("Released {date}. Deploy to pick it up."));
                    });
                    ui.hyperlink_to(RichText::new("Release notes").size(T).color(theme::ACCENT), &r.url);
                }
                None => {
                    ui.label(muted(p, version));
                }
            }
        }
        let tag = base.rsplit_once(':').map(|(_, t)| t).unwrap_or("latest");
        if current.contains(&false) {
            ui.label(RichText::new("newer image available").size(T).color(p.warn)).on_hover_ui(|ui| {
                ui.label(format!(
                    "{tag} has been republished since this was deployed. The image has no version label, so the \
                     version isn't known. Deploy to pick it up."
                ));
            });
        } else if current.contains(&true) {
            ui.label(RichText::new("latest").size(T).color(p.ok)).on_hover_ui(|ui| {
                ui.label(format!(
                    "Built on what {tag} points to now. The image has no version label, so the version isn't known."
                ));
            });
        }
    });
}

#[cfg(test)]
mod tests {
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
