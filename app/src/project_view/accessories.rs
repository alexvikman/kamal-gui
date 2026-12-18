use super::unit_card::{Live, UnitCtx, live};
use crate::app::{Confirm, Intent, Request};
use crate::theme;
use egui::Ui;
use kgui_core::kamal::{ALL_ACCESSORIES, AccessoryVerb, Action};
use kgui_core::project::Unit;
use kgui_core::status::Container;
use std::collections::BTreeSet;

/// What an accessory menu may offer, from the state of its containers. More
/// than one can apply when it runs on several hosts.
pub(super) struct AccessoryMenu {
    pub missing: bool,
    pub running: bool,
    pub stopped: bool,
    /// Servers unreachable: offer everything, kamal will tell.
    pub unknown: bool,
}

impl AccessoryMenu {
    /// The state of one accessory across all its hosts.
    pub(super) fn across_hosts(unit: &Unit, live: Option<&Live>, name: &str) -> Self {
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
    pub(super) fn lifecycle(&self, ui: &mut Ui) -> Option<AccessoryVerb> {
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

    pub(super) fn can_remove(&self) -> bool {
        self.running || self.stopped || self.unknown
    }
}

/// One button per verb; the one that was clicked.
pub(super) fn pick_verb(
    ui: &mut Ui,
    items: impl IntoIterator<Item = (&'static str, AccessoryVerb)>,
) -> Option<AccessoryVerb> {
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
pub(super) fn accessory_scope(unit: &Unit, name: &str) -> String {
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
pub(super) fn accessory_shell_label(unit: &Unit, name: &str, host: &str) -> String {
    match unit.config.accessories.iter().find(|a| a.name == name).and_then(|a| a.hosts.first()) {
        Some(first) if first == host => "Open shell".into(),
        Some(first) => format!("Open shell on {first}"),
        None => "Open shell on its first host".into(),
    }
}

/// The service menu's accessories: everything at once, then each by name.
pub(super) fn accessories_menu(ui: &mut Ui, unit: &Unit, cx: &UnitCtx, requests: &mut Vec<Request>) {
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
pub(super) fn accessory_request(
    unit: &Unit,
    cx: &UnitCtx,
    name: &str,
    host: Option<&str>,
    verb: AccessoryVerb,
) -> Request {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project_view::unit_card::unit_rows;
    use egui::{Event, PointerButton, Pos2, RawInput, Rect, vec2};
    use kgui_core::project;
    use kgui_core::status::{HostStatus, ProjectStatus};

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
            created_ms: None,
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
