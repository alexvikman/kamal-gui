use crate::history_view::truncate;
use crate::theme;
use egui::{RichText, ScrollArea, Ui};
use kgui_core::git::{self, RefList};
use kgui_core::project::ProjectDetail;

/// The commit a selected ref (commit, branch or tag) points at.
pub(super) fn selected_sha(refs: Option<&RefList>, r: Option<&str>) -> Option<String> {
    let (refs, r) = (refs?, r?);
    if refs.commits.iter().any(|c| c.sha == r) {
        return Some(r.to_string());
    }
    let full = git::full_rev(r);
    refs.refs.iter().find(|g| g.rev() == full).map(|g| g.sha.clone())
}

pub(super) fn ref_label(refs: Option<&RefList>, r: Option<&str>) -> String {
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

/// The followed branch in the header, as a menu to follow another one.
/// Returns the new choice: `Some(None)` for origin's default branch.
pub(super) fn branch_menu(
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

pub(super) fn ref_picker(ui: &mut Ui, target: &str, refs: &RefList, current: &str, new_selection: &mut Option<String>) {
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

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, PointerButton, Pos2, RawInput, Rect};
    use kgui_core::git::GitRef;
    use kgui_core::project;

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
