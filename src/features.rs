//! Product features on top of the download engine: toasts with undo, favourites, saved views,
//! recent activity, import, and the numbers behind the Insights view.

use crate::app::*;
use crate::model::*;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum View {
    List,
    Insights,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ToastKind {
    Info,
    Success,
    Warning,
    Error,
}

impl ToastKind {
    /// Shown as a word too, so the meaning never depends on colour alone.
    pub fn word(self) -> &'static str {
        match self {
            ToastKind::Info => "Note",
            ToastKind::Success => "Done",
            ToastKind::Warning => "Heads up",
            ToastKind::Error => "Problem",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Toast {
    pub kind: ToastKind,
    pub text: String,
    pub at: Instant,
    pub undo: bool,
    pub sticky: bool,
}

impl Toast {
    pub fn new(kind: ToastKind, text: impl Into<String>) -> Self {
        Toast { kind, text: text.into(), at: Instant::now(), undo: false, sticky: false }
    }
    pub fn with_undo(mut self) -> Self {
        self.undo = true;
        self
    }
    pub fn sticky(mut self) -> Self {
        self.sticky = true;
        self
    }
    pub fn lifetime(&self) -> Duration {
        if self.undo {
            Duration::from_secs(8)
        } else if self.kind == ToastKind::Error {
            Duration::from_secs(7)
        } else {
            Duration::from_secs(4)
        }
    }
    pub fn expired(&self) -> bool {
        !self.sticky && self.at.elapsed() > self.lifetime()
    }
}

pub const ACTIVITY_LIMIT: usize = 200;

impl App {
    pub fn toast(&mut self, kind: ToastKind, text: impl Into<String>) {
        self.toast = Some(Toast::new(kind, text));
    }

    pub fn push_activity(&mut self, kind: ActivityKind, text: String, task: Option<u64>) {
        self.st.activity.push(ActivityItem { time: chrono::Local::now().timestamp(), kind, text, task });
        let extra = self.st.activity.len().saturating_sub(ACTIVITY_LIMIT);
        if extra > 0 {
            self.st.activity.drain(..extra);
        }
        self.unread += 1;
        self.mark_dirty();
    }

    /// Take tasks off the list, keeping them (and where they were) so Undo can put them back.
    /// Files are not touched: finished files stay, partial files stay until Undo times out.
    pub fn remove_with_undo(&mut self, ids: &[u64]) {
        let mut kept = Vec::new();
        for id in ids {
            if let Some(j) = self.jobs.remove(id) {
                j.stop.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            if let Some(pos) = self.st.tasks.iter().position(|t| t.id == *id) {
                let mut t = self.st.tasks.remove(pos);
                if t.status == Status::Seeding {
                    t.status = Status::Finished;
                } else if matches!(t.status, Status::Active | Status::Queued) {
                    t.status = Status::Paused;
                }
                kept.push((pos, t));
            }
            self.picked.remove(id);
            self.meters.remove(id);
            if self.selected == Some(*id) {
                self.selected = None;
            }
            if self.info_task == Some(*id) {
                self.info_task = None;
            }
        }
        if kept.is_empty() {
            return;
        }
        let n = kept.len();
        let text = if n == 1 { format!("Removed {}", kept[0].1.display_name()) } else { format!("Removed {} downloads", n) };
        self.expire_undo_now();
        self.undo_at = Instant::now();
        // Positions were taken one by one from a shrinking list; restoring in reverse order is exact.
        self.undo_buf = Some(kept);
        self.toast = Some(Toast::new(ToastKind::Info, text).with_undo());
        self.mark_dirty();
    }

    pub fn undo_remove(&mut self) {
        let Some(kept) = self.undo_buf.take() else { return };
        let n = kept.len();
        for (pos, t) in kept.into_iter().rev() {
            let at = pos.min(self.st.tasks.len());
            self.st.tasks.insert(at, t);
        }
        self.toast(ToastKind::Success, if n == 1 { "Put back".to_string() } else { format!("Put back {} downloads", n) });
        self.mark_dirty();
    }

    /// When the undo window has passed, clean up partial files of removed unfinished downloads.
    pub fn expire_undo(&mut self) {
        if self.undo_at.elapsed() > Duration::from_secs(8) {
            self.expire_undo_now();
        }
    }

    pub fn undo_keys(&self) -> Vec<String> {
        self.undo_buf.iter().flatten().map(|(_, t)| t.password_key.clone()).filter(|k| !k.is_empty()).collect()
    }

    pub fn expire_undo_now(&mut self) {
        let keys = self.undo_keys();
        if let Some(kept) = self.undo_buf.take() {
            self.secure_passwords(&keys);
            for (_, t) in kept {
                if !t.is_done() && t.torrent.is_none() {
                    let _ = std::fs::remove_file(expand_home(&t.folder).join(format!("{}.sfpart", t.display_name())));
                }
            }
        }
    }

    pub fn toggle_favorite(&mut self, ids: &[u64]) {
        let make = ids.iter().any(|id| self.task(*id).map(|t| !t.favorite).unwrap_or(false));
        for id in ids {
            if let Some(t) = self.task_mut(*id) {
                t.favorite = make;
            }
        }
        self.mark_dirty();
    }

    pub fn current_view(&self, name: String) -> SavedView {
        SavedView {
            name,
            filter: self.filter.label().to_string(),
            tag: self.tag_filter.clone(),
            query: self.search.trim().to_string(),
            favorites: self.only_fav,
        }
    }

    /// True when the list shows anything other than plain "All".
    pub fn view_is_custom(&self) -> bool {
        self.filter != Filter::All || self.tag_filter.is_some() || !self.search.trim().is_empty() || self.only_fav
    }

    pub fn apply_saved_view(&mut self, v: &SavedView) {
        self.filter = Filter::ALL.iter().copied().find(|f| f.label() == v.filter).unwrap_or(Filter::All);
        self.tag_filter = v.tag.clone().filter(|t| self.st.settings.tags.iter().any(|d| &d.name == t));
        self.search = v.query.clone();
        self.only_fav = v.favorites;
        self.view = View::List;
    }

    pub fn save_view(&mut self, name: &str) -> Result<(), String> {
        let name = name.trim();
        if name.is_empty() {
            return Err("Give the view a name.".into());
        }
        if name.chars().count() > 40 {
            return Err("Keep the name under 40 characters.".into());
        }
        if self.st.settings.saved_views.iter().any(|v| v.name.eq_ignore_ascii_case(name)) {
            return Err(format!("There's already a view called \"{}\".", name));
        }
        let v = self.current_view(name.to_string());
        self.st.settings.saved_views.push(v);
        self.mark_dirty();
        Ok(())
    }

    pub fn import_links_file(&mut self) {
        let Some(path) = rfd::FileDialog::new().add_filter("Text or web page", &["txt", "html", "htm", "csv", "md"]).pick_file() else { return };
        match std::fs::metadata(&path) {
            Ok(m) if m.len() > 20_000_000 => {
                self.toast(ToastKind::Warning, "That file is larger than 20 MB, so it wasn't read.");
                return;
            }
            Err(e) => {
                self.toast(ToastKind::Error, format!("Couldn't open the file: {}", e));
                return;
            }
            _ => {}
        }
        match std::fs::read(&path) {
            Ok(bytes) => {
                let text = String::from_utf8_lossy(&bytes);
                let links = extract_links(&text);
                if links.is_empty() {
                    self.toast(ToastKind::Warning, "No links found in that file.");
                } else {
                    self.form = Some(self.blank_form(links.join("\n")));
                }
            }
            Err(e) => self.toast(ToastKind::Error, format!("Couldn't read the file: {}", e)),
        }
    }
}

/// Fuzzy match for the command palette: every query letter appears in order.
/// Returns a score (higher is better) or None.
pub fn fuzzy_score(query: &str, text: &str) -> Option<i32> {
    let q: Vec<char> = query.to_lowercase().chars().filter(|c| !c.is_whitespace()).collect();
    if q.is_empty() {
        return Some(0);
    }
    let t: Vec<char> = text.to_lowercase().chars().collect();
    let mut score = 0;
    let mut qi = 0;
    let mut last: Option<usize> = None;
    for (i, c) in t.iter().enumerate() {
        if qi < q.len() && *c == q[qi] {
            score += 10;
            if let Some(l) = last {
                if l + 1 == i {
                    score += 8; // letters next to each other
                }
            }
            if i == 0 || t[i - 1] == ' ' {
                score += 12; // start of a word
            }
            last = Some(i);
            qi += 1;
        }
    }
    if qi == q.len() {
        Some(score - t.len() as i32 / 8)
    } else {
        None
    }
}

/// Files finished per day for the last `days` days (oldest first): (day label, files, bytes).
pub fn finished_per_day(tasks: &[Task], days: usize, now: chrono::DateTime<chrono::Local>) -> Vec<(String, usize, u64)> {
    use chrono::TimeZone;
    let today = now.date_naive();
    (0..days)
        .rev()
        .map(|back| {
            let day = today - chrono::Duration::days(back as i64);
            let mut files = 0;
            let mut bytes = 0;
            for t in tasks.iter().filter(|t| t.is_done()) {
                if let Some(c) = t.completed.and_then(|c| chrono::Local.timestamp_opt(c, 0).single()) {
                    if c.date_naive() == day {
                        files += 1;
                        bytes += t.total;
                    }
                }
            }
            (day.format("%d %b").to_string(), files, bytes)
        })
        .collect()
}

/// Finished bytes grouped by file type, largest first.
pub fn bytes_by_type(tasks: &[Task]) -> Vec<(crate::grab::Kind, u64, usize)> {
    let mut out: Vec<(crate::grab::Kind, u64, usize)> = Vec::new();
    for t in tasks.iter().filter(|t| t.is_done()) {
        let k = crate::grab::kind_of(&t.extension());
        match out.iter_mut().find(|x| x.0 == k) {
            Some(x) => {
                x.1 += t.total;
                x.2 += 1;
            }
            None => out.push((k, t.total, 1)),
        }
    }
    out.sort_by_key(|x| std::cmp::Reverse(x.1));
    out
}

/// Websites that files came from most often: (host, files).
pub fn top_hosts(tasks: &[Task], n: usize) -> Vec<(String, usize)> {
    let mut out: Vec<(String, usize)> = Vec::new();
    for t in tasks {
        let h = crate::grab::host_of(&t.url);
        if h.is_empty() {
            continue;
        }
        match out.iter_mut().find(|x| x.0 == h) {
            Some(x) => x.1 += 1,
            None => out.push((h, 1)),
        }
    }
    out.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    out.truncate(n);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn task(id: u64, name: &str, status: Status, total: u64, completed: Option<i64>) -> Task {
        let mut t = Task::new(id, format!("https://site{}.com/{}", id % 2, name), "~/Downloads".into());
        t.name = name.into();
        t.status = status;
        t.total = total;
        t.completed = completed;
        t
    }

    #[test]
    fn fuzzy_prefers_word_starts() {
        assert!(fuzzy_score("pa", "Pause All").is_some());
        assert!(fuzzy_score("xyz", "Pause All").is_none());
        assert!(fuzzy_score("lg", "Grab Links").is_none()); // letters must appear in order
        assert!(fuzzy_score("gl", "Grab Links").unwrap() > fuzzy_score("gl", "Large file").unwrap_or(-1));
        assert_eq!(fuzzy_score("", "anything"), Some(0));
    }

    #[test]
    fn per_day_counts_finished_files() {
        let now = chrono::Local::now();
        let today = now.timestamp();
        let yesterday = today - 86_400;
        let tasks = vec![
            task(1, "a.zip", Status::Finished, 100, Some(today)),
            task(2, "b.mp3", Status::Finished, 50, Some(today)),
            task(3, "c.pdf", Status::Finished, 10, Some(yesterday)),
            task(4, "d.pdf", Status::Paused, 10, None),
        ];
        let days = finished_per_day(&tasks, 7, now);
        assert_eq!(days.len(), 7);
        assert_eq!(days[6].1, 2);
        assert_eq!(days[6].2, 150);
        assert_eq!(days[5].1, 1);
        let types = bytes_by_type(&tasks);
        assert_eq!(types[0].1, 100);
        let hosts = top_hosts(&tasks, 5);
        assert_eq!(hosts[0].1, 2);
    }

    #[test]
    fn undo_puts_tasks_back_in_place() {
        let mut app = App::new(Some(std::path::PathBuf::from("/nonexistent/never-written.png")));
        app.st.tasks = vec![
            task(10, "one.zip", Status::Finished, 1, None),
            task(11, "two.zip", Status::Paused, 1, None),
            task(12, "three.zip", Status::Finished, 1, None),
        ];
        app.remove_with_undo(&[10, 12]);
        assert_eq!(app.st.tasks.len(), 1);
        assert!(app.toast.as_ref().unwrap().undo);
        app.undo_remove();
        let order: Vec<u64> = app.st.tasks.iter().map(|t| t.id).collect();
        assert_eq!(order, vec![10, 11, 12]);
    }

    #[test]
    fn saved_views_round_trip() {
        let mut app = App::new(Some(std::path::PathBuf::from("/nonexistent/never-written.png")));
        app.st.settings.saved_views.clear();
        app.filter = Filter::Finished;
        app.search = "zip".into();
        app.only_fav = true;
        assert!(app.save_view("  ").is_err());
        app.save_view("Done zips").unwrap();
        assert!(app.save_view("done ZIPS").is_err());
        app.filter = Filter::All;
        app.search.clear();
        app.only_fav = false;
        let v = app.st.settings.saved_views[0].clone();
        app.apply_saved_view(&v);
        assert!(app.filter == Filter::Finished && app.search == "zip" && app.only_fav);
    }
}
