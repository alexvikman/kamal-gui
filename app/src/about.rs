//! The About tab of the Settings page: version, build and updates.

use crate::task::{self, Task};
use crate::theme;
use crate::update::{self, CheckResult};
use egui::{RichText, Ui};
use kgui_core::build_info;
use kgui_core::settings::{Settings, UpdateChannel};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

pub struct About {
    icon: Option<egui::TextureHandle>,
    is_bundle: bool,
    channel: UpdateChannel,
    check: Option<Task<CheckResult>>,
    result: Option<CheckResult>,
    /// Set when `result` was updated or cleared (e.g. after a check or channel switch).
    result_dirty: bool,
    install: Option<Task<PathBuf>>,
    step: Arc<Mutex<String>>,
    error: Option<String>,
}

impl About {
    /// Checks for an update on the configured channel right away.
    pub fn new(ctx: &egui::Context, known: Option<CheckResult>) -> Self {
        let icon = eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon.png")).ok().map(|icon| {
            let image =
                egui::ColorImage::from_rgba_unmultiplied([icon.width as usize, icon.height as usize], &icon.rgba);
            ctx.load_texture("about-icon", image, egui::TextureOptions::LINEAR)
        });
        let channel = Settings::load().effective_update_channel();
        let mut about = Self {
            icon,
            is_bundle: update::current_bundle().is_some(),
            channel,
            check: None,
            result: known.filter(|r| r.channel == channel),
            result_dirty: false,
            install: None,
            step: Arc::default(),
            error: None,
        };
        about.start_check(ctx);
        about
    }

    fn start_check(&mut self, ctx: &egui::Context) {
        self.error = None;
        let channel = self.channel;
        self.check = Some(Task::spawn(ctx, move || update::check(channel)));
    }

    /// Propagate any newly checked or invalidated update state back to the app shell.
    pub fn take_result_update(&mut self) -> Option<Option<CheckResult>> {
        if self.result_dirty {
            self.result_dirty = false;
            Some(self.result.clone())
        } else {
            None
        }
    }

    /// Returns the app bundle to relaunch once an update is installed.
    pub fn ui(&mut self, ui: &mut Ui, runs_active: bool) -> Option<PathBuf> {
        match task::poll(&mut self.check) {
            Some(Ok(r)) if r.channel == self.channel => {
                self.result = Some(r);
                self.result_dirty = true;
            }
            Some(Ok(_)) => {}
            Some(Err(e)) => self.error = Some(format!("Couldn't check for updates: {e}")),
            None => {}
        }
        match task::poll(&mut self.install) {
            Some(Ok(bundle)) => return Some(bundle),
            Some(Err(e)) => self.error = Some(format!("Update failed: {e}")),
            None => {}
        }

        let p = theme::palette(ui);
        ui.horizontal(|ui| {
            if let Some(icon) = &self.icon {
                ui.add(egui::Image::new(icon).fit_to_exact_size(egui::vec2(72.0, 72.0)));
            }
            ui.add_space(8.0);
            ui.vertical(|ui| {
                ui.label(theme::title("Kamal GUI", 20.0));
                ui.label(theme::caption(format!("Version {}", build_info::VERSION)));
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    ui.label(theme::caption("Build"));
                    let commit = format!("{}/commit/{}", build_info::repo_url(), build_info::SHA);
                    ui.hyperlink_to(
                        RichText::new(build_info::short_sha()).monospace().size(12.0).color(theme::ACCENT),
                        commit,
                    );
                    ui.label(theme::caption(format!("· {}", build_info::DATE)));
                });
                ui.label(theme::caption("Deploy, watch and debug Kamal projects."));
            });
        });

        ui.add_space(20.0);
        ui.label(theme::title("Updates", 15.0));
        ui.add_space(4.0);
        theme::card(ui, |ui| self.updates(ui, &p, runs_active));

        ui.add_space(20.0);
        ui.label(theme::title("Links", 15.0));
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.hyperlink_to(RichText::new("GitHub").color(theme::ACCENT), build_info::repo_url());
            ui.label(theme::caption("·"));
            ui.hyperlink_to(
                RichText::new("Releases").color(theme::ACCENT),
                format!("{}/releases", build_info::repo_url()),
            );
            ui.label(theme::caption("·"));
            ui.hyperlink_to(
                RichText::new("MIT License").color(theme::ACCENT),
                format!("{}/blob/main/LICENSE", build_info::repo_url()),
            );
            ui.label(theme::caption("·"));
            ui.hyperlink_to(
                RichText::new("Kamal documentation").color(theme::ACCENT),
                "https://kamal-deploy.org/docs/",
            );
        });
        None
    }

    fn switch_channel(&mut self, ctx: &egui::Context, next: UpdateChannel) {
        if next == self.channel || self.install.is_some() {
            return;
        }
        let mut settings = Settings::load();
        settings.update_channel = Some(next);
        if let Err(e) = settings.save() {
            self.error = Some(format!("Couldn't save update channel: {e:#}"));
            return;
        }
        self.channel = next;
        self.result = None;
        self.result_dirty = true;
        self.start_check(ctx);
    }

    fn updates(&mut self, ui: &mut Ui, p: &theme::Palette, runs_active: bool) {
        let ctx = ui.ctx().clone();

        ui.horizontal(|ui| {
            ui.label(RichText::new("Channel").family(theme::medium()));
            ui.add_space(4.0);
            let mut selected = self.channel;
            ui.add_enabled_ui(self.install.is_none(), |ui| {
                ui.selectable_value(&mut selected, UpdateChannel::Stable, UpdateChannel::Stable.label());
                ui.selectable_value(&mut selected, UpdateChannel::Nightly, UpdateChannel::Nightly.label());
            });
            if selected != self.channel {
                self.switch_channel(&ctx, selected);
            }
        });
        ui.label(theme::caption(match self.channel {
            UpdateChannel::Stable => "Tagged releases (vX.Y.Z).",
            UpdateChannel::Nightly => "Immutable pre-releases from every green push to main.",
        }));
        ui.add_space(10.0);

        if self.install.is_some() {
            let step = self.step.lock().unwrap().clone();
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(if step.is_empty() { "Starting…".to_string() } else { step });
            });
            return;
        }
        if let Some(e) = &self.error {
            ui.add(egui::Label::new(RichText::new(e).color(p.bad)).wrap());
        }
        if self.check.is_some() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(theme::caption("Checking for updates…"));
            });
            return;
        }
        let Some(result) = self.result.clone() else {
            if theme::quiet(ui, "Check for updates").clicked() {
                self.start_check(&ctx);
            }
            return;
        };

        let Some(release) = result.available_update().cloned() else {
            match (self.channel, result.candidate.is_some()) {
                (UpdateChannel::Stable, false) => {
                    ui.label(theme::caption("No stable release has been published yet."));
                }
                (UpdateChannel::Nightly, false) => {
                    ui.label(theme::caption("No release has been published yet."));
                }
                (UpdateChannel::Stable, true) => {
                    ui.label(RichText::new("You're on the latest stable release.").color(p.ok));
                }
                (UpdateChannel::Nightly, true) => {
                    ui.label(RichText::new("You're on the latest nightly.").color(p.ok));
                }
            }
            if theme::quiet_rich(ui, RichText::new("Check again").color(p.muted)).clicked() {
                self.start_check(&ctx);
            }
            return;
        };

        ui.label(format!("{} is available.", release.display_title()));
        ui.horizontal(|ui| {
            let meta = if release.is_nightly() {
                match release.nightly_short_sha() {
                    Some(short) => format!("Nightly · commit {short}"),
                    None => "Nightly".into(),
                }
            } else {
                let date = release.published_at.get(..10).unwrap_or(&release.published_at);
                if date.is_empty() {
                    format!("Stable · {}", release.tag_name)
                } else {
                    format!("Published {date} · {}", release.tag_name)
                }
            };
            ui.label(theme::caption(meta));
            if let Some(compare) = release.compare_url() {
                ui.hyperlink_to(RichText::new("What's changed").size(12.5).color(theme::ACCENT), compare);
            }
        });
        ui.add_space(6.0);
        if let Some(notes) = &release.notes {
            render_notes(ui, notes, p);
            ui.add_space(8.0);
        }
        if !self.is_bundle {
            ui.label(theme::caption(
                "This is a development build. Download the app from the releases page to get automatic updates.",
            ));
            ui.hyperlink_to(RichText::new("Open releases").color(theme::ACCENT), &release.url);
            return;
        }
        let action_label = if release.is_channel_switch() {
            format!("Switch to {} and relaunch", if release.is_nightly() { "Nightly" } else { "Stable" })
        } else {
            "Update and relaunch".into()
        };
        let button = ui
            .add_enabled(!runs_active, theme::primary(&action_label))
            .on_disabled_hover_text("Wait for the running deploy to finish");
        if button.clicked() {
            self.error = None;
            let step = self.step.clone();
            let ctx2 = ctx.clone();
            self.install = Some(Task::spawn(&ctx, move || {
                update::install(&release, &|s| {
                    *step.lock().unwrap() = s.to_string();
                    ctx2.request_repaint();
                })
            }));
        }
        ui.label(theme::caption(
            "Downloads the release, verifies its Ed25519 signature and SHA-256 checksum, replaces this app and restarts it.",
        ));
    }
}

/// Render verified Markdown release notes (the section above `---` in
/// `RELEASE_NOTES.md`) in a scrollable box.
fn render_notes(ui: &mut Ui, notes: &str, p: &theme::Palette) {
    egui::Frame::new()
        .fill(p.subtle)
        .corner_radius(egui::CornerRadius::same(7))
        .inner_margin(egui::Margin::symmetric(12, 10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            egui::ScrollArea::vertical().id_salt("release-notes").max_height(200.0).show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 4.0;
                let mut first = true;
                for raw in notes.lines() {
                    let line = raw.trim();
                    if line.is_empty() {
                        continue;
                    }
                    if let Some(heading) = line.strip_prefix("## ").or_else(|| line.strip_prefix("### ")) {
                        if !first {
                            ui.add_space(6.0);
                        }
                        ui.label(RichText::new(heading.trim()).family(theme::medium()).size(13.5));
                    } else if let Some(item) = line.strip_prefix("- ").or_else(|| line.strip_prefix("* ")) {
                        let job = inline_markdown(&format!("•  {item}"), p);
                        ui.add(egui::Label::new(job).wrap());
                    } else {
                        let job = inline_markdown(line, p);
                        ui.add(egui::Label::new(job).wrap());
                    }
                    first = false;
                }
            });
        });
}

/// Format inline `**bold**` and `` `code` `` spans for release notes text.
fn inline_markdown(text: &str, p: &theme::Palette) -> egui::text::LayoutJob {
    let mut job = egui::text::LayoutJob::default();
    let base = egui::TextFormat { font_id: egui::FontId::proportional(13.0), color: theme::TEXT, ..Default::default() };
    let bold = egui::TextFormat {
        font_id: egui::FontId::new(13.0, theme::medium()),
        color: theme::TEXT,
        ..Default::default()
    };
    let code = egui::TextFormat {
        font_id: egui::FontId::monospace(12.0),
        color: theme::TEXT,
        background: p.border,
        ..Default::default()
    };

    let mut rest = text;
    while !rest.is_empty() {
        let next_bold = rest.find("**");
        let next_code = rest.find('`');
        let take_bold = match (next_bold, next_code) {
            (Some(b), Some(c)) => Some(b < c),
            (Some(_), None) => Some(true),
            (None, Some(_)) => Some(false),
            (None, None) => None,
        };
        match take_bold {
            Some(true) => {
                let b = next_bold.unwrap();
                if b > 0 {
                    job.append(&rest[..b], 0.0, base.clone());
                }
                let after = &rest[b + 2..];
                if let Some(end) = after.find("**") {
                    job.append(&after[..end], 0.0, bold.clone());
                    rest = &after[end + 2..];
                } else {
                    job.append("**", 0.0, base.clone());
                    rest = after;
                }
            }
            Some(false) => {
                let c = next_code.unwrap();
                if c > 0 {
                    job.append(&rest[..c], 0.0, base.clone());
                }
                let after = &rest[c + 1..];
                if let Some(end) = after.find('`') {
                    job.append(&after[..end], 0.0, code.clone());
                    rest = &after[end + 1..];
                } else {
                    job.append("`", 0.0, base.clone());
                    rest = after;
                }
            }
            None => {
                job.append(rest, 0.0, base.clone());
                break;
            }
        }
    }
    job
}
