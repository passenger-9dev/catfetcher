//! Secondary windows: New/Edit Task, Preferences, Message Log, Bandwidth, Statistics, confirmations.

use crate::app::*;
use crate::model::*;
use crate::ui::Pal;
use egui::{pos2, vec2, Align, Align2, Color32, FontId, Frame, Id, Layout, Margin, RichText, Sense, Stroke, StrokeKind, Ui};
use std::time::Duration;

impl App {
    pub fn windows(&mut self, ctx: &egui::Context, p: &Pal) {
        self.task_form_window(ctx);
        self.prefs_window(ctx);
        self.log_window(ctx);
        self.bandwidth_window(ctx, p);
        self.info_window(ctx, p);
        self.grab_window(ctx, p);
        self.add_torrent_window(ctx, p);
        self.create_torrent_window(ctx, p);
        self.delete_window(ctx);
        self.toast_area(ctx, p);
    }

    fn task_form_window(&mut self, ctx: &egui::Context) {
        let Some(mut f) = self.form.take() else { return };
        let mut open = true;
        let mut submit = false;
        let mut cancel = false;
        let title = if f.edit.is_some() { "Edit Task" } else { "New Task" };
        let danger = crate::ui::pal(self.is_dark(ctx)).danger;
        let edited = f.edit.and_then(|id| self.task(id));
        let original_link = edited.map(|t| t.url.clone());
        let can_continue = edited.map(|t| t.ranges && t.downloaded > 0 && t.torrent.is_none() && !t.is_done()).unwrap_or(false);
        let tag_names: Vec<String> = self.st.settings.tags.iter().map(|t| t.name.clone()).collect();
        egui::Window::new(title)
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .default_width(480.0)
            .vscroll(true)
            .max_height(ctx.content_rect().height() - 46.0)
            .anchor(Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .show(ctx, |ui| {
                egui::Grid::new("taskform").num_columns(2).spacing(vec2(10.0, 8.0)).show(ui, |ui| {
                    ui.with_layout(Layout::top_down(Align::Min), |ui| {
                        ui.add_space(4.0);
                        ui.label(if f.edit.is_some() { "URL:" } else { "Links:" });
                    });
                    ui.vertical(|ui| {
                        egui::ScrollArea::vertical().id_salt("form_links").max_height(130.0).show(ui, |ui| {
                            ui.add(
                                egui::TextEdit::multiline(&mut f.urls)
                                    .desired_rows(if f.edit.is_some() { 1 } else { 5 })
                                    .desired_width(360.0)
                                    .hint_text("Paste one link, or many — one per line.\nNumbered files: https://site.com/photo[01-20].jpg"),
                            );
                        });
                        if f.edit.is_none() {
                            ui.horizontal(|ui| {
                                let counted = crate::extras::expand_links(&f.urls);
                                let n = counted.as_ref().map(|l| l.len()).unwrap_or(0);
                                ui.label(
                                    RichText::new(match n {
                                        0 if counted.is_err() => counted.clone().unwrap_err(),
                                        0 => "No links yet".to_string(),
                                        1 => "1 link".to_string(),
                                        n => format!("{} links — each becomes its own download", n),
                                    })
                                    .small()
                                    .weak(),
                                );
                                if ui.small_button("Paste from Clipboard").clicked() {
                                    if let Some(t) = clipboard_text() {
                                        if !f.urls.trim().is_empty() && !f.urls.ends_with('\n') {
                                            f.urls.push('\n');
                                        }
                                        f.urls.push_str(&t);
                                    }
                                }
                                if n > 0 && ui.small_button("Tidy").on_hover_text("Keep only the links, one per line").clicked() {
                                    f.urls = extract_links(&f.urls).join("\n");
                                }
                            });
                        }
                    });
                    ui.end_row();
                    let many = f.edit.is_none() && crate::extras::expand_links(&f.urls).map(|l| l.len() > 1).unwrap_or(true);
                    ui.label("Save to:");
                    ui.horizontal(|ui| {
                        ui.add(egui::TextEdit::singleline(&mut f.folder).desired_width(270.0));
                        if ui.button("Choose…").clicked() {
                            if let Some(d) = rfd::FileDialog::new().set_directory(expand_home(&f.folder)).pick_folder() {
                                f.folder = d.display().to_string();
                            }
                        }
                    });
                    ui.end_row();
                    ui.label("Rename:");
                    ui.add_enabled(!many, egui::TextEdit::singleline(&mut f.rename).desired_width(360.0).hint_text("Keep the server's file name"));
                    ui.end_row();
                    ui.label("Start:");
                    egui::ComboBox::from_id_salt("start_mode")
                        .selected_text(match f.start {
                            StartMode::Immediately => "Immediately",
                            StartMode::Manually => "Manually",
                            StartMode::Scheduled => "Scheduled",
                        })
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut f.start, StartMode::Immediately, "Immediately");
                            ui.selectable_value(&mut f.start, StartMode::Manually, "Manually");
                            ui.selectable_value(&mut f.start, StartMode::Scheduled, "Scheduled");
                        });
                    ui.end_row();
                    if extract_links(&f.urls).iter().any(|l| crate::torrent::is_source(l)) {
                        ui.label("");
                        ui.label(RichText::new("Torrents use peers instead of threads; choose their files in Get Info.").small().weak());
                        ui.end_row();
                    }
                    ui.label("Split into:");
                    ui.horizontal(|ui| {
                        ui.add(egui::Slider::new(&mut f.threads, 1..=MAX_THREADS));
                        ui.label("threads");
                    });
                    ui.end_row();
                    ui.label("Speed limit:");
                    egui::ComboBox::from_id_salt("task_speed")
                        .selected_text(if f.speed_limit == 0 { "Unlimited".to_string() } else { format!("{} KB/s", f.speed_limit) })
                        .show_ui(ui, |ui| {
                            for v in TASK_SPEED_MENU {
                                let l = if v == 0 { "Unlimited".to_string() } else { format!("{} KB/s", v) };
                                ui.selectable_value(&mut f.speed_limit, v, l);
                            }
                        });
                    ui.end_row();
                    ui.label("Tags:");
                    ui.horizontal_wrapped(|ui| {
                        ui.set_max_width(360.0);
                        for n in &tag_names {
                            let mut on = f.tags.contains(n);
                            if ui.checkbox(&mut on, n.as_str()).changed() {
                                if on {
                                    f.tags.push(n.clone());
                                } else {
                                    f.tags.retain(|x| x != n);
                                }
                            }
                        }
                        if f.tags.is_empty() {
                            ui.label(RichText::new("(automatic)").small().weak());
                        }
                    });
                    ui.end_row();
                });
                egui::CollapsingHeader::new("More options").default_open(false).show(ui, |ui| {
                    egui::Grid::new("taskform2").num_columns(2).spacing(vec2(10.0, 8.0)).show(ui, |ui| {
                        ui.label("Description:");
                        ui.add(egui::TextEdit::singleline(&mut f.description).desired_width(330.0));
                        ui.end_row();
                        ui.label("Referer:");
                        ui.add(egui::TextEdit::singleline(&mut f.referer).desired_width(330.0));
                        ui.end_row();
                        ui.label("User:");
                        ui.add(egui::TextEdit::singleline(&mut f.username).desired_width(330.0));
                        ui.end_row();
                        ui.label("Password:");
                        ui.add(egui::TextEdit::singleline(&mut f.password).password(true).desired_width(330.0).hint_text(if f.saved_password { "Saved in the Keychain" } else { "" }));
                        ui.end_row();
                        ui.label("Checksum:");
                        ui.horizontal(|ui| {
                            egui::ComboBox::from_id_salt("hash_kind")
                                .width(80.0)
                                .selected_text(match f.hash_kind {
                                    HashKind::None => "None",
                                    HashKind::Sha256 => "SHA-256",
                                    HashKind::Md5 => "MD5",
                                })
                                .show_ui(ui, |ui| {
                                    ui.selectable_value(&mut f.hash_kind, HashKind::None, "None");
                                    ui.selectable_value(&mut f.hash_kind, HashKind::Sha256, "SHA-256");
                                    ui.selectable_value(&mut f.hash_kind, HashKind::Md5, "MD5");
                                });
                            ui.add_enabled(
                                f.hash_kind != HashKind::None,
                                egui::TextEdit::singleline(&mut f.hash).desired_width(236.0).hint_text("expected value (optional)"),
                            );
                        });
                        ui.end_row();
                    });
                });
                if can_continue && extract_links(&f.urls).first() != original_link.as_ref() {
                    ui.checkbox(&mut f.keep_progress, "Continue from what's already downloaded")
                        .on_hover_text("For a link that expired. It stops if the new file has a different size; another file of exactly the same size can't be told apart.");
                }
                if !f.error.is_empty() {
                    ui.colored_label(danger, &f.error);
                }
                ui.add_space(4.0);
                ui.allocate_ui_with_layout(vec2(ui.available_width(), 28.0), Layout::right_to_left(Align::Center), |ui| {
                    let n = if f.edit.is_some() { extract_links(&f.urls).len() } else { crate::extras::expand_links(&f.urls).map(|l| l.len()).unwrap_or(0) };
                    let ok_label = if f.edit.is_some() {
                        "Apply".to_string()
                    } else if n > 1 {
                        format!("Add {} Downloads", n)
                    } else {
                        "Add Download".to_string()
                    };
                    let ok = egui::Button::new(RichText::new(ok_label).color(Color32::WHITE))
                        .fill(Color32::from_rgb(10, 108, 236))
                        .min_size(vec2(120.0, 26.0));
                    if ui.add_enabled(n > 0, ok).clicked() {
                        submit = true;
                    }
                    if ui.add(egui::Button::new("Cancel").min_size(vec2(80.0, 24.0))).clicked() {
                        cancel = true;
                    }
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        ui.checkbox(&mut f.open_when_done, "Open when finished");
                    });
                });
            });
        if submit {
            f.error.clear();
            self.apply_form(f);
        } else if open && !cancel {
            self.form = Some(f);
        }
    }

    fn prefs_window(&mut self, ctx: &egui::Context) {
        if !self.show_prefs {
            return;
        }
        let mut open = true;
        // Only save when something actually changed (it used to re-save while the window was open).
        let before = serde_json::to_string(&self.st.settings).unwrap_or_default();
        let mut tab = self.prefs_tab;
        let mut confirm_reset = ctx.data(|d| d.get_temp::<bool>(Id::NULL.with("confirm_reset")).unwrap_or(false));
        egui::Window::new("Preferences")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .default_width(520.0)
            .anchor(Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    for (i, l) in ["General", "Speed", "Scheduler", "Tags", "Network", "Appearance", "Torrents"].iter().enumerate() {
                        ui.selectable_value(&mut tab, i, *l);
                    }
                });
                ui.separator();
                let s = &mut self.st.settings;
                match tab {
                    0 => general_tab(ui, s),
                    6 => crate::torrentui::prefs_tab(ui, s),
                    5 => {
                        ui.label(RichText::new("Theme").strong());
                        let mut a = s.appearance();
                        ui.horizontal(|ui| {
                            ui.radio_value(&mut a, Appearance::System, "Match system");
                            ui.radio_value(&mut a, Appearance::Light, "Light");
                            ui.radio_value(&mut a, Appearance::Dark, "Dark");
                        });
                        s.appearance = Some(a);
                        ui.add_space(8.0);
                        ui.label(RichText::new("Layout").strong());
                        ui.checkbox(&mut s.sidebar_open, "Show the sidebar");
                        ui.checkbox(&mut s.compact, "Compact rows (fit more downloads on screen)");
                        ui.add_space(8.0);
                        ui.label(RichText::new("Accessibility").strong());
                        ui.checkbox(&mut s.reduce_motion, "Reduce motion (no animations)");
                    }
                    1 => {
                        ui.radio_value(&mut s.speed_mode, SpeedMode::None, "No limitations");
                        ui.horizontal(|ui| {
                            ui.radio_value(&mut s.speed_mode, SpeedMode::Manual, "Limit download speed to:");
                            ui.add(egui::DragValue::new(&mut s.manual_kbps).range(1..=1_000_000));
                            ui.label("KB/s");
                        });
                        ui.radio_value(&mut s.speed_mode, SpeedMode::Smart, "Smart speed control — limit only at these times:");
                        ui.indent("smart", |ui| {
                            ui.horizontal(|ui| {
                                ui.label("Limit to:");
                                ui.add(egui::DragValue::new(&mut s.smart_kbps).range(1..=1_000_000));
                                ui.label("KB/s");
                            });
                            days_editor(ui, &mut s.smart_days, "smartdays");
                            time_editor(ui, "From:", &mut s.smart_from);
                            time_editor(ui, "To:", &mut s.smart_to);
                        });
                    }
                    2 => {
                        ui.checkbox(&mut s.sched_enabled, "Enable scheduler");
                        ui.label(RichText::new("Tasks added with Start: Scheduled begin inside this time window.").small().weak());
                        days_editor(ui, &mut s.sched_days, "scheddays");
                        time_editor(ui, "Start at:", &mut s.sched_from);
                        time_editor(ui, "Stop at:", &mut s.sched_to);
                        ui.checkbox(&mut s.sched_stop_enabled, "On scheduler stop: pause the tasks it started");
                    }
                    3 => tags_tab(ui, s),
                    _ => {
                        egui::Grid::new("net").num_columns(2).spacing(vec2(10.0, 8.0)).show(ui, |ui| {
                            ui.label("User Agent:");
                            egui::ComboBox::from_id_salt("ua")
                                .selected_text(USER_AGENTS[s.user_agent.min(USER_AGENTS.len() - 1)].0)
                                .show_ui(ui, |ui| {
                                    for (i, (n, _)) in USER_AGENTS.iter().enumerate() {
                                        ui.selectable_value(&mut s.user_agent, i, *n);
                                    }
                                });
                            ui.end_row();
                            ui.label("Proxy:");
                            ui.vertical(|ui| {
                                ui.checkbox(&mut s.http_proxy_enabled, "Use HTTP proxy");
                                ui.add_enabled(
                                    s.http_proxy_enabled,
                                    egui::TextEdit::singleline(&mut s.http_proxy).hint_text("e.g. example.com:8080").desired_width(240.0),
                                );
                                ui.label(RichText::new("Torrents don't use this proxy: they always connect directly.").small().weak());
                                if s.http_proxy_enabled {
                                    if let Some(problem) = proxy_problem(&s.http_proxy) {
                                        ui.colored_label(Color32::from_rgb(176, 104, 0), problem);
                                    }
                                }
                            });
                            ui.end_row();
                        });
                    }
                }
                ui.add_space(6.0);
                ui.separator();
                if confirm_reset {
                    ui.horizontal(|ui| {
                        ui.label("Reset all settings? Your downloads, tags and saved views are kept.");
                        if ui.add(egui::Button::new(RichText::new("Reset").color(Color32::WHITE)).fill(Color32::from_rgb(200, 44, 36))).clicked() {
                            let keep = s.clone();
                            *s = Settings::default();
                            s.total_downloaded_ever = keep.total_downloaded_ever;
                            s.files_finished_ever = keep.files_finished_ever;
                            s.tags = keep.tags;
                            s.saved_views = keep.saved_views;
                            s.onboarded = keep.onboarded;
                            confirm_reset = false;
                        }
                        if ui.button("Cancel").clicked() {
                            confirm_reset = false;
                        }
                    });
                } else if ui.button("Restore defaults…").clicked() {
                    confirm_reset = true;
                }
            });
        ctx.data_mut(|d| d.insert_temp(Id::NULL.with("confirm_reset"), confirm_reset));
        self.prefs_tab = tab;
        if serde_json::to_string(&self.st.settings).unwrap_or_default() != before {
            self.mark_dirty();
        }
        if !open {
            self.show_prefs = false;
            self.save_now();
        }
    }

    fn log_window(&mut self, ctx: &egui::Context) {
        if !self.show_log {
            return;
        }
        let mut open = true;
        let text: String = self
            .log
            .iter()
            .map(|l| {
                let name = self.task(l.task).map(|t| t.display_name()).unwrap_or_else(|| "CatFetcher".into());
                format!("{}  {}: {}\n", l.time, name, l.text)
            })
            .collect();
        let mut clear = false;
        egui::Window::new("Message Log").open(&mut open).default_size(vec2(560.0, 300.0)).show(ctx, |ui| {
            ui.horizontal(|ui| {
                if ui.button("Copy").clicked() {
                    ui.ctx().copy_text(text.clone());
                }
                if ui.button("Save Log to File").clicked() {
                    let path = dirs::download_dir().unwrap_or_default().join("catfetcher-log.txt");
                    if std::fs::write(&path, &text).is_ok() {
                        self.note(format!("Saved {}", path.display()));
                    }
                }
                if ui.button("Clear").clicked() {
                    clear = true;
                }
            });
            ui.separator();
            egui::ScrollArea::vertical().stick_to_bottom(true).auto_shrink([false, false]).show(ui, |ui| {
                for line in text.lines() {
                    ui.label(RichText::new(line).monospace().size(11.5));
                }
            });
        });
        if clear {
            self.log.clear();
        }
        self.show_log = open;
    }

    fn bandwidth_window(&mut self, ctx: &egui::Context, p: &Pal) {
        if !self.show_bandwidth {
            return;
        }
        let mut open = true;
        egui::Window::new("Bandwidth Activity").open(&mut open).default_size(vec2(460.0, 230.0)).show(ctx, |ui| {
            let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width().max(300.0), 160.0), Sense::hover());
            let painter = ui.painter();
            painter.rect(rect, 4.0, p.card, Stroke::new(1.0, p.border), StrokeKind::Inside);
            let peak = self.history.iter().cloned().fold(0.0, f64::max).max(10.0 * 1024.0);
            for i in 1..4 {
                let y = rect.top() + rect.height() * i as f32 / 4.0;
                painter.line_segment([pos2(rect.left(), y), pos2(rect.right(), y)], Stroke::new(0.5, p.border));
            }
            let n = self.history.len();
            if n > 1 {
                let pts: Vec<_> = self
                    .history
                    .iter()
                    .enumerate()
                    .map(|(i, v)| {
                        let x = rect.right() - (n - 1 - i) as f32 * rect.width() / 299.0;
                        let y = rect.bottom() - (*v / peak) as f32 * (rect.height() - 8.0);
                        pos2(x.max(rect.left()), y)
                    })
                    .collect();
                painter.add(egui::Shape::line(pts, Stroke::new(1.8, p.accent)));
            }
            painter.text(rect.left_top() + vec2(6.0, 4.0), Align2::LEFT_TOP, fmt_speed(peak), FontId::proportional(10.5), p.sub);
            painter.text(rect.left_bottom() + vec2(6.0, -4.0), Align2::LEFT_BOTTOM, "last 5 minutes", FontId::proportional(10.5), p.sub);
            let avg = if n > 0 { self.history.iter().sum::<f64>() / n as f64 } else { 0.0 };
            let max = self.history.iter().cloned().fold(0.0, f64::max);
            ui.label(format!(
                "Now {}   ·   Average {}   ·   Peak {}   ·   Limit {}",
                fmt_speed(self.total_speed()),
                fmt_speed(avg),
                fmt_speed(max),
                if self.limit_bps == 0 { "none".to_string() } else { fmt_speed(self.limit_bps as f64) }
            ));
        });
        self.show_bandwidth = open;
    }


    fn delete_window(&mut self, ctx: &egui::Context) {
        let Some((ids, files)) = self.confirm_delete.clone() else { return };
        let what = if ids.len() == 1 {
            format!("\"{}\"", self.task(ids[0]).map(|t| t.display_name()).unwrap_or_default())
        } else {
            format!("{} downloads", ids.len())
        };
        let mut result = None;
        let (enter, esc) = ctx.input(|i| (i.key_pressed(egui::Key::Enter), i.key_pressed(egui::Key::Escape)));
        egui::Window::new(if files { "Delete with files?" } else { "Remove from list?" })
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .show(ctx, |ui| {
                ui.label(if files {
                    format!("{} and the downloaded file(s) will be deleted permanently.", what)
                } else {
                    format!("{} will be removed from the list. Finished files stay on your Mac.", what)
                });
                ui.add_space(4.0);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let del = egui::Button::new(RichText::new(if files { "Delete" } else { "Remove" }).color(Color32::WHITE))
                        .fill(Color32::from_rgb(214, 60, 52))
                        .min_size(vec2(80.0, 24.0));
                    if ui.add(del).clicked() {
                        result = Some(true);
                    }
                    if ui.add(egui::Button::new("Cancel").min_size(vec2(80.0, 24.0))).clicked() {
                        result = Some(false);
                    }
                });
            });
        if esc {
            result = Some(false);
        } else if enter && result.is_none() {
            result = Some(true);
        }
        match result {
            Some(true) => {
                for id in ids {
                    self.delete_task(id, files);
                }
                self.confirm_delete = None;
            }
            Some(false) => self.confirm_delete = None,
            None => {}
        }
    }

    /// Notice at the bottom: kind (as a word and a colour), message, optional Undo, close.
    fn toast_area(&mut self, ctx: &egui::Context, p: &Pal) {
        let Some(t) = self.toast.clone() else { return };
        if t.expired() {
            self.toast = None;
            return;
        }
        let mut undo = false;
        let mut close = false;
        let col = p.kind_color(t.kind);
        egui::Area::new(Id::NULL.with("toast"))
            .order(egui::Order::Foreground)
            .anchor(Align2::CENTER_BOTTOM, vec2(0.0, -46.0))
            .show(ctx, |ui| {
                Frame::new()
                    .fill(p.card)
                    .stroke(Stroke::new(1.0, p.border))
                    .corner_radius(crate::ui::tokens::RADIUS_LG)
                    .shadow(egui::epaint::Shadow { offset: [0, 6], blur: 20, spread: 0, color: Color32::from_black_alpha(if p.dark { 120 } else { 40 }) })
                    .inner_margin(Margin { left: 12, right: 8, top: 8, bottom: 8 })
                    .show(ui, |ui| {
                        ui.set_max_width((ctx.content_rect().width() - 60.0).min(560.0));
                        ui.horizontal(|ui| {
                            let (dot, _) = ui.allocate_exact_size(vec2(8.0, 18.0), Sense::hover());
                            ui.painter().circle_filled(dot.center(), 4.0, col);
                            ui.label(RichText::new(t.kind.word()).strong().color(p.text));
                            ui.add(egui::Label::new(RichText::new(&t.text).color(p.text)).wrap());
                            if t.undo && ui.add(egui::Button::new(RichText::new("Undo").strong().color(p.accent_text))).on_hover_text("⌘Z").clicked() {
                                undo = true;
                            }
                            let (r, _) = ui.allocate_exact_size(vec2(22.0, 22.0), Sense::hover());
                            if crate::ui::icon_button(ui, r, Id::NULL.with("toast_close"), crate::ui::Glyph::Close, p, false, "Dismiss").clicked() {
                                close = true;
                            }
                        });
                    });
            });
        if undo {
            self.undo_remove();
        } else if close {
            self.toast = None;
        }
        ctx.request_repaint_after(Duration::from_millis(400));
    }
}

fn general_tab(ui: &mut Ui, s: &mut Settings) {
    egui::Grid::new("pg").num_columns(2).spacing(vec2(10.0, 8.0)).show(ui, |ui| {
        ui.label("Save downloads to:");
        ui.horizontal(|ui| {
            ui.add(egui::TextEdit::singleline(&mut s.download_folder).desired_width(240.0));
            if ui.button("Choose…").clicked() {
                if let Some(d) = rfd::FileDialog::new().pick_folder() {
                    s.download_folder = d.display().to_string();
                }
            }
        });
        ui.end_row();
        ui.label("When adding new download:");
        ui.vertical(|ui| {
            ui.checkbox(&mut s.show_new_task_window, "Show \"New task\" window");
            ui.checkbox(&mut s.switch_to_all, "Show all current tasks");
        });
        ui.end_row();
        ui.label("Maximum active tasks:");
        ui.add(egui::DragValue::new(&mut s.max_active).range(1..=20));
        ui.end_row();
        ui.label("Threads for new tasks:");
        ui.add(egui::Slider::new(&mut s.default_threads, 1..=MAX_THREADS));
        ui.end_row();
        ui.label("Connection type:");
        egui::ComboBox::from_id_salt("conn").selected_text(CONNECTION_TYPES[s.connection_type.min(6)].0).show_ui(ui, |ui| {
            for (i, (n, bps, min_kb)) in CONNECTION_TYPES.iter().enumerate() {
                if ui.selectable_label(s.connection_type == i, *n).clicked() {
                    s.connection_type = i;
                    s.min_thread_kb = *min_kb;
                    s.manual_kbps = (*bps / 1024).max(5);
                }
            }
        });
        ui.end_row();
        ui.label("Min size per thread:");
        ui.horizontal(|ui| {
            ui.add(egui::DragValue::new(&mut s.min_thread_kb).range(16..=100_000));
            ui.label("KB");
        });
        ui.end_row();
        ui.label("Retry failed downloads:");
        ui.horizontal(|ui| {
            ui.add(egui::DragValue::new(&mut s.retry_limit).range(0..=1000));
            ui.label("times");
        });
        ui.end_row();
        ui.label("Sound:");
        ui.vertical(|ui| {
            ui.checkbox(&mut s.sound_each, "Play a sound when a download finishes");
            ui.checkbox(&mut s.notify, "Show a notification when a download finishes");
        });
        ui.end_row();
        ui.label("Sleep:");
        ui.checkbox(&mut s.keep_awake, "Keep the Mac awake while downloading");
        ui.end_row();
        ui.label("Zip files:");
        ui.checkbox(&mut s.auto_extract, "Extract them when they finish (the zip is kept)");
        ui.end_row();
        ui.label("On completing all downloads:");
        egui::ComboBox::from_id_salt("alldone")
            .selected_text(match s.all_done {
                AllDoneAction::Nothing => "Do nothing",
                AllDoneAction::Sound => "Play sound",
                AllDoneAction::Quit => "Quit",
            })
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut s.all_done, AllDoneAction::Nothing, "Do nothing");
                ui.selectable_value(&mut s.all_done, AllDoneAction::Sound, "Play sound");
                ui.selectable_value(&mut s.all_done, AllDoneAction::Quit, "Quit");
            });
        ui.end_row();
        ui.label("Clipboard:");
        ui.checkbox(&mut s.watch_clipboard, "Offer to download links I copy");
        ui.end_row();
    });
}

fn tags_tab(ui: &mut Ui, s: &mut Settings) {
    ui.label(RichText::new("Automatically set this tag for files with these extensions:").small());
    let mut remove = None;
    egui::ScrollArea::vertical().max_height(260.0).show(ui, |ui| {
        egui::Grid::new("tagsgrid").num_columns(4).spacing(vec2(8.0, 6.0)).show(ui, |ui| {
            ui.strong("Tag");
            ui.strong("Extensions");
            ui.strong("Folder");
            ui.label("");
            ui.end_row();
            for (i, t) in s.tags.iter_mut().enumerate() {
                ui.label(&t.name);
                let mut ex = t.extensions.join(", ");
                if ui.add(egui::TextEdit::singleline(&mut ex).desired_width(170.0)).changed() {
                    t.extensions = ex
                        .split([',', ' '])
                        .map(|x| x.trim().trim_start_matches('.').to_lowercase())
                        .filter(|x| !x.is_empty())
                        .collect();
                }
                ui.horizontal(|ui| {
                    ui.add(egui::TextEdit::singleline(&mut t.folder).desired_width(110.0).hint_text("default"));
                    if ui.small_button("…").clicked() {
                        if let Some(d) = rfd::FileDialog::new().pick_folder() {
                            t.folder = d.display().to_string();
                        }
                    }
                });
                if ui.small_button("Delete").clicked() {
                    remove = Some(i);
                }
                ui.end_row();
            }
        });
    });
    if let Some(i) = remove {
        s.tags.remove(i);
    }
}

fn days_editor(ui: &mut Ui, days: &mut [bool; 7], id: &str) {
    ui.push_id(id, |ui| {
        ui.horizontal(|ui| {
            for (i, d) in ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"].iter().enumerate() {
                ui.checkbox(&mut days[i], *d);
            }
        });
        ui.horizontal(|ui| {
            if ui.small_button("Every day").clicked() {
                *days = [true; 7];
            }
            if ui.small_button("Weekdays").clicked() {
                *days = [true, true, true, true, true, false, false];
            }
            if ui.small_button("Weekends").clicked() {
                *days = [false, false, false, false, false, true, true];
            }
        });
    });
}

fn time_editor(ui: &mut Ui, label: &str, t: &mut (u32, u32)) {
    ui.horizontal(|ui| {
        ui.label(label);
        ui.add(egui::DragValue::new(&mut t.0).range(0..=23).custom_formatter(|v, _| format!("{:02}", v as u32)));
        ui.label(":");
        ui.add(egui::DragValue::new(&mut t.1).range(0..=59).custom_formatter(|v, _| format!("{:02}", v as u32)));
    });
}

/// Inline check for the proxy field; None when it looks usable.
pub fn proxy_problem(v: &str) -> Option<&'static str> {
    let v = v.trim();
    if v.is_empty() {
        return Some("Type the proxy's address, e.g. example.com:8080");
    }
    if v.contains(char::is_whitespace) {
        return Some("The address can't contain spaces");
    }
    let host = v.split("://").last().unwrap_or(v);
    match host.rsplit_once(':') {
        Some((h, port)) if !h.is_empty() => match port.trim_end_matches('/').parse::<u16>() {
            Ok(p) if p > 0 => None,
            _ => Some("The port after ':' must be a number from 1 to 65535"),
        },
        _ => Some("Add the port, e.g. :8080"),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn proxy_checks() {
        assert!(super::proxy_problem("example.com:8080").is_none());
        assert!(super::proxy_problem("http://10.0.0.1:3128").is_none());
        assert!(super::proxy_problem("").is_some());
        assert!(super::proxy_problem("example.com").is_some());
        assert!(super::proxy_problem("example.com:99999").is_some());
        assert!(super::proxy_problem("a b:80").is_some());
    }
}
