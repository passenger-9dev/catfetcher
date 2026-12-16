//! App state and the per-frame rules: queue, retries, scheduler, speed control.

use crate::engine::{self, Job, JobSpec, Limiter, Outcome};
use crate::model::*;
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Filter {
    All,
    Downloading,
    Paused,
    Scheduled,
    Finished,
    Failed,
    Seeding,
}

impl Filter {
    pub const ALL: [Filter; 7] = [
        Filter::All,
        Filter::Downloading,
        Filter::Paused,
        Filter::Scheduled,
        Filter::Finished,
        Filter::Seeding,
        Filter::Failed,
    ];
    pub fn label(self) -> &'static str {
        match self {
            Filter::All => "All",
            Filter::Downloading => "Downloading",
            Filter::Paused => "Paused",
            Filter::Scheduled => "Scheduled",
            Filter::Finished => "Finished",
            Filter::Failed => "Failed",
            Filter::Seeding => "Seeding",
        }
    }
    pub fn matches(self, s: Status) -> bool {
        match self {
            Filter::All => true,
            Filter::Downloading => matches!(s, Status::Active | Status::Queued),
            Filter::Paused => s == Status::Paused,
            Filter::Scheduled => s == Status::Scheduled,
            Filter::Finished => matches!(s, Status::Finished | Status::Seeding),
            Filter::Seeding => s == Status::Seeding,
            Filter::Failed => s == Status::Failed,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Sort {
    Priority,
    Name,
    Size,
    Date,
}

pub struct LogLine {
    pub time: String,
    pub task: u64,
    pub text: String,
}

#[derive(Clone)]
pub struct TaskForm {
    pub edit: Option<u64>,
    pub urls: String,
    pub folder: String,
    pub rename: String,
    pub start: StartMode,
    pub threads: u32,
    pub tags: Vec<String>,
    pub description: String,
    pub referer: String,
    pub username: String,
    pub password: String,
    /// Editing only: a password is already in the Keychain.
    pub saved_password: bool,
    pub speed_limit: u64,
    pub hash_kind: HashKind,
    pub hash: String,
    pub open_when_done: bool,
    /// Editing only: continue from what's here when the link changes.
    pub keep_progress: bool,
    pub error: String,
}

#[derive(Default)]
pub struct Meter {
    pub last_bytes: u64,
    pub last_time: Option<Instant>,
    pub speed: f64,
    /// Torrents: what had been uploaded before this run.
    pub base_up: u64,
}

pub struct App {
    pub st: SavedState,
    pub jobs: HashMap<u64, Arc<Job>>,
    pub meters: HashMap<u64, Meter>,
    pub global: Arc<Limiter>,
    log_tx: Sender<(u64, String)>,
    log_rx: Receiver<(u64, String)>,
    pub log: VecDeque<LogLine>,
    pub url_input: String,
    pub filter: Filter,
    pub tag_filter: Option<String>,
    pub search: String,
    pub sort: Sort,
    pub selected: Option<u64>,
    pub form: Option<TaskForm>,
    pub show_prefs: bool,
    pub prefs_tab: usize,
    pub show_log: bool,
    pub show_bandwidth: bool,
    pub new_tag: String,
    pub bulk_input: String,
    pub history: VecDeque<f64>,
    last_sample: Instant,
    dirty: bool,
    last_save: Instant,
    pub screenshot: Option<PathBuf>,
    pub frames: u32,
    pub shot_done: Arc<AtomicBool>,
    pub shot_requested: bool,
    sched_was_active: bool,
    had_work: bool,
    clipboard: Option<arboard::Clipboard>,
    last_clip: String,
    last_clip_check: Instant,
    pub toast: Option<crate::features::Toast>,
    pub view: crate::features::View,
    pub only_fav: bool,
    pub palette: Option<crate::palette::PaletteState>,
    pub show_activity: bool,
    pub unread: usize,
    pub undo_buf: Option<Vec<(usize, Task)>>,
    pub kbd_scroll: bool,
    pub focus_search: bool,
    pub naming_view: Option<String>,
    pub style_key: Option<(bool, bool)>,
    pub extras: crate::extras::Extras,
    pub hub: Option<Arc<crate::torrent::Hub>>,
    pub add_torrent: Option<crate::torrentui::AddTorrent>,
    /// The download limit in force, in bytes per second (0 = none).
    pub limit_bps: u64,
    pub undo_at: Instant,
    pub cat_phase: f32,
    /// Check pictures only: pretend this download speed so the running cat can be seen.
    pub preview_speed: Option<f64>,
    pub confirm_delete: Option<(Vec<u64>, bool)>,
    pub picked: std::collections::HashSet<u64>,
    pub info_task: Option<u64>,
    pub grab: Option<crate::grab::GrabState>,
    awake: Option<std::process::Child>,
    pub vault: crate::vault::Vault,
    pub fonts_ready: bool,
    pub logo: Option<egui::TextureHandle>,
}

impl App {
    pub fn new(screenshot: Option<PathBuf>) -> Self {
        let mut st = load_state();
        if st.next_id == 0 {
            st.next_id = 1;
        }
        // Sample rows, only when a developer asks for them: a plain check picture shows the real list.
        if screenshot.is_some() && st.tasks.is_empty() && std::env::var_os("CATFETCHER_DEMO_MANY").is_some() {
            st.tasks.push(demo_task(st.next_id));
            st.next_id += 1;
            {
                // Extra sample rows (never saved) for checking how each state looks.
                let samples = [
                    ("Holiday-Video-4K.mp4", Status::Paused, 1_400_000_000u64, 0.46f64, ""),
                    ("Album-Collection.flac", Status::Queued, 380_000_000, 0.0, ""),
                    ("Annual-Report.pdf", Status::Failed, 0, 0.0, "HTTP 404 — file not found on the server"),
                    ("Wallpapers.png", Status::Scheduled, 0, 0.0, ""),
                ];
                for (name, status, total, frac, err) in samples {
                    let mut t = Task::new(st.next_id, format!("https://example.com/{}", name), "~/Downloads".into());
                    st.next_id += 1;
                    t.name = name.into();
                    t.status = status;
                    t.total = total;
                    t.error = err.into();
                    if total > 0 && frac > 0.0 {
                        let q = total / 4;
                        t.segments = (0..4).map(|i| Segment { start: i * q, end: (i + 1) * q, done: (q as f64 * frac) as u64 }).collect();
                        t.downloaded = t.segments.iter().map(|s| s.done).sum();
                    }
                    st.tasks.push(t);
                }
            }
        }
        // Tasks that were running when the app closed go back into the queue.
        for t in st.tasks.iter_mut() {
            if t.status == Status::Active {
                t.status = Status::Queued;
            }
        }
        let preview = if screenshot.is_some() { std::env::var("CATFETCHER_SHOW").unwrap_or_default() } else { String::new() };
        let (log_tx, log_rx) = channel();
        let sched_was_active = false;
        let mut app = App {
            st,
            jobs: HashMap::new(),
            meters: HashMap::new(),
            global: Arc::new(Limiter::new()),
            log_tx,
            log_rx,
            log: VecDeque::new(),
            url_input: String::new(),
            filter: Filter::All,
            tag_filter: None,
            search: String::new(),
            sort: Sort::Priority,
            selected: None,
            form: None,
            show_prefs: false,
            prefs_tab: 0,
            show_log: false,
            show_bandwidth: false,
            new_tag: String::new(),
            bulk_input: String::new(),
            history: VecDeque::new(),
            last_sample: Instant::now(),
            dirty: false,
            last_save: Instant::now(),
            screenshot,
            frames: 0,
            shot_done: Arc::new(AtomicBool::new(false)),
            shot_requested: false,
            sched_was_active,
            had_work: false,
            clipboard: None,
            last_clip: String::new(),
            last_clip_check: Instant::now(),
            toast: None,
            view: crate::features::View::List,
            only_fav: false,
            palette: None,
            show_activity: false,
            unread: 0,
            undo_buf: None,
            kbd_scroll: false,
            focus_search: false,
            naming_view: None,
            style_key: None,
            extras: Default::default(),
            hub: None,
            add_torrent: None,
            limit_bps: 0,
            undo_at: Instant::now(),
            cat_phase: 0.0,
            preview_speed: None,
            confirm_delete: None,
            picked: std::collections::HashSet::new(),
            info_task: None,
            grab: None,
            awake: None,
            vault: Default::default(),
            fonts_ready: false,
            logo: None,
        };
        // Check pictures of single windows (screenshot mode only, nothing is fetched or saved).
        match preview.as_str() {
            "grab" => {
                let page = "https://example.com/media/";
                let html = "<a href='trailer.mp4'>Trailer</a><a href='episode-01.mkv'>Episode 1</a>\
                    <a href='theme.mp3'>Theme song</a><a href='soundtrack.flac'>Soundtrack</a>\
                    <img src='cover.jpg' alt='Cover'><img src='poster.png' alt='Poster'>\
                    <a href='/files/extras.zip'>Extras pack</a><a href='guide.pdf'>Viewing guide</a>\
                    <a href='about.html'>About</a><a href='https://other.org/'>Partner</a>";
                let mut g = crate::grab::GrabState::new(page.to_string());
                g.loaded_url = page.to_string();
                g.items = crate::grab::parse_links(page, html);
                if let Some(i) = g.items.iter_mut().find(|i| i.ext == "png") {
                    i.checked = false;
                }
                app.grab = Some(g);
            }
            "newtask" => {
                app.form = Some(app.blank_form("https://example.com/files/report.pdf\nhttps://example.com/files/photos.zip".into()));
            }
            "add-torrent" | "torrent" => {
                let f = |p: &str, l: u64| crate::torrent::MetaFile { path: p.into(), len: l };
                let meta = crate::torrent::Meta {
                    hash: "cab507494d02ebb1178b38f2e9d7be299c86b862".into(),
                    name: "Field Recordings".into(),
                    files: vec![f("Disc 1/forest.flac", 210_000_000), f("Disc 1/river.flac", 184_000_000), f("notes.pdf", 900_000)],
                    multi: true,
                };
                let a = crate::torrentui::AddTorrent { wanted: vec![true, true, false], meta, bytes: vec![], folder: "~/Downloads".into(), start: true, error: String::new() };
                if preview == "torrent" {
                    if let Ok(id) = app.add_torrent_task(&a) {
                        if let Some(t) = app.task_mut(id) {
                            t.status = Status::Seeding;
                            t.downloaded = t.total;
                            if let Some(i) = t.torrent.as_mut() {
                                i.uploaded = 126_000_000;
                            }
                        }
                        app.info_task = Some(id);
                    }
                } else {
                    app.add_torrent = Some(a);
                }
            }
            "create-torrent" => app.extras.create = Some(crate::extras::CreateTorrent::new(PathBuf::from("/Example/Field Recordings"))),
            "pattern" => app.form = Some(app.blank_form("https://example.com/photos/IMG_[001-024].jpg".into())),
            "torrent-prefs" => {
                app.show_prefs = true;
                app.prefs_tab = 6;
            }
            "palette" => app.palette = Some(crate::palette::PaletteState::default()),
            "insights" => app.view = crate::features::View::Insights,
            "dark" => app.st.settings.appearance = Some(Appearance::Dark),
            "compact" => app.st.settings.compact = true,
            "cat-slow" => app.preview_speed = Some(60_000.0),
            "cat-fast" => app.preview_speed = Some(8_000_000.0),
            "nosidebar" => app.st.settings.sidebar_open = false,
            "grab-loading" => {
                let mut g = crate::grab::GrabState::new("https://example.com/media/".into());
                g.loading = true;
                app.grab = Some(g);
            }
            "undo" => {
                let ids: Vec<u64> = app.st.tasks.iter().skip(1).take(1).map(|t| t.id).collect();
                app.remove_with_undo(&ids);
            }
            "activity" => {
                let id = app.st.tasks.first().map(|t| t.id);
                app.push_activity(ActivityKind::Added, "Added 3 downloads".into(), None);
                app.push_activity(ActivityKind::Failed, "Annual-Report.pdf failed — HTTP 404 — file not found on the server".into(), None);
                app.push_activity(ActivityKind::Finished, "Sample-Builder-3.2.0-macOS-AppleSilicon.zip finished · 288.08 MB".into(), id);
                app.show_activity = true;
            }
            _ => {}
        }
        if let Some(msg) = app.st.load_problem.take() {
            app.toast = Some(crate::features::Toast::new(crate::features::ToastKind::Error, msg).sticky());
        }
        // Passwords an older version kept as plain text.
        app.secure_passwords(&[]);
        app
    }

    pub fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    pub fn note(&mut self, text: impl Into<String>) {
        self.toast = Some(crate::features::Toast::new(crate::features::ToastKind::Info, text));
    }

    pub fn log_msg(&mut self, task: u64, text: impl Into<String>) {
        self.log.push_back(LogLine { time: chrono::Local::now().format("%H:%M:%S").to_string(), task, text: text.into() });
        while self.log.len() > 3000 {
            self.log.pop_front();
        }
    }

    pub fn save_now(&mut self) {
        if self.screenshot.is_none() {
            if let Err(e) = save_state(&self.st) {
                // Say it once per problem rather than every two seconds.
                let msg = format!("Couldn't save your list: {}", e);
                if self.toast.as_ref().map(|t| t.text != msg).unwrap_or(true) {
                    self.toast = Some(crate::features::Toast::new(crate::features::ToastKind::Error, msg));
                }
            }
        }
        self.dirty = false;
        self.last_save = Instant::now();
    }

    pub fn task(&self, id: u64) -> Option<&Task> {
        self.st.tasks.iter().find(|t| t.id == id)
    }
    pub fn task_mut(&mut self, id: u64) -> Option<&mut Task> {
        self.st.tasks.iter_mut().find(|t| t.id == id)
    }

    pub fn speed_of(&self, id: u64) -> f64 {
        self.meters.get(&id).map(|m| m.speed).unwrap_or(0.0)
    }

    pub fn total_speed(&self) -> f64 {
        self.jobs.keys().map(|id| self.speed_of(*id)).sum()
    }

    // ----- adding tasks -------------------------------------------------------------

    pub fn blank_form(&self, urls: String) -> TaskForm {
        TaskForm {
            edit: None,
            urls,
            folder: self.st.settings.download_folder.clone(),
            rename: String::new(),
            start: StartMode::Immediately,
            threads: self.st.settings.default_threads,
            tags: Vec::new(),
            description: String::new(),
            referer: String::new(),
            username: String::new(),
            password: String::new(),
            saved_password: false,
            speed_limit: 0,
            hash_kind: HashKind::None,
            hash: String::new(),
            open_when_done: false,
            keep_progress: true,
            error: String::new(),
        }
    }

    pub fn form_for_task(&self, id: u64) -> Option<TaskForm> {
        let t = self.task(id)?;
        Some(TaskForm {
            edit: Some(id),
            urls: t.url.clone(),
            folder: t.folder.clone(),
            rename: t.name.clone(),
            start: match t.status {
                Status::Scheduled => StartMode::Scheduled,
                Status::Paused => StartMode::Manually,
                _ => StartMode::Immediately,
            },
            threads: t.threads,
            tags: t.tags.clone(),
            description: t.description.clone(),
            referer: t.referer.clone(),
            username: t.username.clone(),
            password: t.password.clone(),
            saved_password: !t.password_key.is_empty(),
            speed_limit: t.speed_limit,
            hash_kind: t.hash_kind,
            hash: t.hash_expected.clone(),
            open_when_done: t.open_when_done,
            keep_progress: true,
            error: String::new(),
        })
    }

    /// Links typed in the bar: open the New Task window or add straight away.
    pub fn submit_url_bar(&mut self) {
        let text = std::mem::take(&mut self.url_input);
        let links = extract_links(&text);
        if links.is_empty() {
            if !text.trim().is_empty() {
                self.note("You have entered an invalid or empty link.");
                self.url_input = text;
            }
            return;
        }
        // One web page address (not a file): list the files it links to instead.
        if links.len() == 1 && !crate::extras::is_pattern(&links[0]) && crate::grab::looks_like_page(&links[0]) {
            self.open_grab(&links[0]);
            return;
        }
        if self.st.settings.show_new_task_window {
            self.form = Some(self.blank_form(links.join("\n")));
        } else {
            let f = self.blank_form(links.join("\n"));
            self.apply_form(f);
        }
    }

    /// Links found in any text (clipboard, a dropped file, the big paste box): open the
    /// New Task window with all of them, or add them straight away. Returns how many were found.
    pub fn add_links_from_text(&mut self, text: &str) -> usize {
        let links = extract_links(text);
        if links.is_empty() {
            self.note("No links found. Links start with http://, https:// or magnet:");
            return 0;
        }
        if links.len() == 1 && !crate::extras::is_pattern(&links[0]) && crate::grab::looks_like_page(&links[0]) {
            self.open_grab(&links[0]);
            return 1;
        }
        let n = links.len();
        let f = self.blank_form(links.join("\n"));
        if self.st.settings.show_new_task_window {
            self.form = Some(f);
        } else {
            self.apply_form(f);
            self.note(format!("{} download{} added", n, if n == 1 { "" } else { "s" }));
        }
        n
    }

    pub fn paste_from_clipboard(&mut self) {
        match clipboard_text() {
            Some(t) if !t.trim().is_empty() => {
                self.add_links_from_text(&t);
            }
            _ => self.note("The clipboard is empty. Copy a link first."),
        }
    }

    pub fn auto_tags(&self, name: &str) -> Vec<String> {
        let ext = name.rsplit_once('.').map(|x| x.1.to_lowercase()).unwrap_or_default();
        let mut out: Vec<String> = self
            .st
            .settings
            .tags
            .iter()
            .filter(|t| !ext.is_empty() && t.extensions.contains(&ext))
            .map(|t| t.name.clone())
            .collect();
        if out.is_empty() && self.st.settings.tags.iter().any(|t| t.name == "other") {
            out.push("other".into());
        }
        out
    }

    /// Returns false (and sets the form error) when the form can't be applied.
    pub fn apply_form(&mut self, mut f: TaskForm) -> bool {
        // Patterns are written out for new downloads; an edited link is taken literally.
        let found = if f.edit.is_some() { Ok(extract_links(&f.urls)) } else { crate::extras::expand_links(&f.urls) };
        let links = match found {
            Ok(l) => l,
            Err(e) => {
                f.error = e;
                self.form = Some(f);
                return false;
            }
        };
        if links.is_empty() {
            f.error = "You have entered an invalid or empty link. Please correct and try again.".into();
            self.form = Some(f);
            return false;
        }
        if f.folder.trim().is_empty() {
            f.error = "Folder name was not entered".into();
            self.form = Some(f);
            return false;
        }
        let status = match f.start {
            StartMode::Immediately => Status::Queued,
            StartMode::Manually => Status::Paused,
            StartMode::Scheduled => Status::Scheduled,
        };
        if let Some(id) = f.edit {
            let was_running = self.jobs.contains_key(&id);
            let mut old_keys = Vec::new();
            if was_running && self.task(id).map(|t| t.url != links[0]).unwrap_or(false) {
                f.error = "Stop this download before changing its link.".into();
                self.form = Some(f);
                return false;
            }
            if let Some(t) = self.task_mut(id) {
                if t.url != links[0] {
                    t.torrent = crate::torrent::is_source(&links[0])
                        .then(|| TorrentInfo { hash: crate::torrent::magnet_hash(&links[0]).unwrap_or_default(), ..Default::default() });
                    let keep = f.keep_progress && t.ranges && t.downloaded > 0 && t.torrent.is_none();
                    t.url = links[0].clone();
                    if !keep {
                        t.segments.clear();
                        t.downloaded = 0;
                        t.total = 0;
                    }
                }
                if !f.rename.trim().is_empty() && t.segments.is_empty() && t.torrent.is_none() {
                    t.name = sanitize(f.rename.trim());
                }
                t.folder = f.folder.clone();
                t.threads = f.threads.clamp(1, MAX_THREADS);
                t.tags = f.tags.clone();
                t.description = f.description.clone();
                t.referer = f.referer.clone();
                t.username = f.username.clone();
                // An empty field keeps the saved password, unless the user name is gone too.
                let forget = f.username.is_empty() && f.password.is_empty();
                if !t.password_key.is_empty() && (forget || !f.password.is_empty() && f.password != t.password) {
                    old_keys.push(t.password_key.clone());
                }
                if forget {
                    t.password_key.clear();
                }
                t.password = f.password.clone();
                t.speed_limit = f.speed_limit;
                t.hash_kind = f.hash_kind;
                t.hash_expected = f.hash.trim().to_lowercase();
                t.open_when_done = f.open_when_done;
                if !t.is_done() && !was_running {
                    t.status = status;
                }
            }
            if let Some(j) = self.jobs.get(&id) {
                j.limiter.set_rate(f.speed_limit * 1024);
            }
            self.mark_dirty();
            self.secure_passwords(&old_keys);
            return true;
        }
        let batch = links.len() > 1;
        let before = self.st.tasks.len();
        for link in links {
            let bt = crate::torrent::is_source(&link);
            let hash = if bt { crate::torrent::magnet_hash(&link) } else { None };
            if let Some(dup) = self.st.tasks.iter().find(|t| t.url == link || (hash.is_some() && t.torrent.as_ref().map(|x| &x.hash) == hash.as_ref())) {
                let msg = format!("The link is already present in your downloads list: {}", dup.display_name());
                self.note(msg);
                continue;
            }
            let id = self.st.next_id;
            self.st.next_id += 1;
            let mut t = Task::new(id, link.clone(), f.folder.clone());
            if bt {
                t.torrent = Some(TorrentInfo { hash: hash.unwrap_or_default(), ..Default::default() });
            } else if !batch && !f.rename.trim().is_empty() {
                t.name = sanitize(f.rename.trim());
            }
            t.status = status;
            t.threads = f.threads.clamp(1, MAX_THREADS);
            t.tags = if f.tags.is_empty() { self.auto_tags(&t.display_name()) } else { f.tags.clone() };
            t.description = f.description.clone();
            t.referer = f.referer.clone();
            t.username = f.username.clone();
            t.password = f.password.clone();
            t.speed_limit = f.speed_limit;
            t.hash_kind = f.hash_kind;
            t.hash_expected = f.hash.trim().to_lowercase();
            t.open_when_done = f.open_when_done;
            self.log_msg(id, format!("task added: {}", link));
            self.st.tasks.push(t);
            self.selected = Some(id);
            self.picked.clear();
            self.picked.insert(id);
        }
        let added = self.st.tasks.len() - before;
        if added > 0 {
            let text = if added == 1 {
                format!("Added {}", self.st.tasks.last().map(|t| t.display_name()).unwrap_or_default())
            } else {
                format!("Added {} downloads", added)
            };
            let last = self.st.tasks.last().map(|t| t.id);
            self.push_activity(ActivityKind::Added, text, if added == 1 { last } else { None });
            self.st.settings.onboarded = true;
        }
        if self.st.settings.switch_to_all {
            self.filter = Filter::All;
            self.tag_filter = None;
            self.only_fav = false;
            self.view = crate::features::View::List;
        }
        self.mark_dirty();
        self.secure_passwords(&[]);
        true
    }

    // ----- task actions -------------------------------------------------------------

    pub fn start_task(&mut self, id: u64) {
        if let Some(t) = self.task_mut(id) {
            if matches!(t.status, Status::Paused | Status::Failed | Status::Scheduled) {
                if t.status == Status::Failed {
                    t.retries = 0;
                }
                t.status = Status::Queued;
                t.retry_at = None;
                t.error.clear();
            }
        }
        self.mark_dirty();
    }

    pub fn stop_task(&mut self, id: u64) {
        if let Some(j) = self.jobs.get(&id) {
            j.stop.store(true, Ordering::Relaxed);
        }
        if let Some(t) = self.task_mut(id) {
            if t.status == Status::Seeding {
                t.status = Status::Finished;
            } else if matches!(t.status, Status::Active | Status::Queued | Status::Scheduled) {
                t.status = Status::Paused;
            }
        }
        self.mark_dirty();
    }

    pub fn start_all(&mut self) {
        let ids: Vec<u64> = self.st.tasks.iter().filter(|t| !t.is_done()).map(|t| t.id).collect();
        for id in ids {
            self.start_task(id);
        }
    }

    pub fn stop_all(&mut self) {
        let ids: Vec<u64> = self.st.tasks.iter().map(|t| t.id).collect();
        for id in ids {
            self.stop_task(id);
        }
    }

    pub fn redownload(&mut self, id: u64) {
        if self.jobs.contains_key(&id) {
            return;
        }
        if let Some(t) = self.task_mut(id) {
            t.segments.clear();
            t.downloaded = 0;
            t.total = 0;
            t.retries = 0;
            t.error.clear();
            t.completed = None;
            t.hash_result.clear();
            t.status = Status::Queued;
        }
        self.mark_dirty();
    }

    pub fn delete_task(&mut self, id: u64, with_files: bool) {
        let is_torrent = self.task(id).and_then(|t| t.torrent.as_ref()).is_some();
        let mut deferred_files = false;
        if let Some(j) = self.jobs.remove(&id) {
            if with_files && is_torrent {
                let outcome = j.outcome.lock().unwrap();
                if outcome.is_none() {
                    // Wait for the torrent driver to leave the swarm before removing files.
                    j.delete_files.store(true, Ordering::Release);
                    deferred_files = true;
                }
            }
            j.stop.store(true, Ordering::Release);
        }
        if let Some(t) = self.task(id).cloned() {
            if let Some(info) = &t.torrent {
                if with_files && !deferred_files && !info.out_folder.is_empty() {
                    let names: Vec<String> = info.files.iter().map(|f| f.path.clone()).collect();
                    crate::torrent::remove_files(&expand_home(&info.out_folder), info.multi, &names);
                }
            } else if with_files {
                let folder = expand_home(&t.folder);
                let _ = std::fs::remove_file(folder.join(format!("{}.sfpart", t.display_name())));
                if t.status == Status::Finished {
                    let _ = std::fs::remove_file(t.final_path());
                }
            } else if t.status != Status::Finished {
                let folder = expand_home(&t.folder);
                let _ = std::fs::remove_file(folder.join(format!("{}.sfpart", t.display_name())));
            }
            self.log_msg(id, format!("task deleted: {}", t.display_name()));
        }
        let keys: Vec<String> = self.task(id).map(|t| t.password_key.clone()).filter(|k| !k.is_empty()).into_iter().collect();
        self.st.tasks.retain(|t| t.id != id);
        self.secure_passwords(&keys);
        self.meters.remove(&id);
        if self.selected == Some(id) {
            self.selected = None;
        }
        self.picked.remove(&id);
        if self.info_task == Some(id) {
            self.info_task = None;
        }
        self.mark_dirty();
    }

    pub fn retry_failed(&mut self) {
        let ids: Vec<u64> = self.st.tasks.iter().filter(|t| t.status == Status::Failed).map(|t| t.id).collect();
        let n = ids.len();
        for id in ids {
            self.start_task(id);
        }
        self.note(if n == 0 {
            "No failed downloads.".to_string()
        } else {
            format!("Retrying {} download{}", n, if n == 1 { "" } else { "s" })
        });
    }

    /// The tasks an action applies to: every picked task when `id` is one of them, else just `id`.
    pub fn targets(&self, id: u64) -> Vec<u64> {
        if self.picked.len() > 1 && self.picked.contains(&id) {
            self.st.tasks.iter().filter(|t| self.picked.contains(&t.id)).map(|t| t.id).collect()
        } else {
            vec![id]
        }
    }

    pub fn move_task(&mut self, id: u64, to: MoveTo) {
        let Some(i) = self.st.tasks.iter().position(|t| t.id == id) else { return };
        let t = self.st.tasks.remove(i);
        let n = self.st.tasks.len();
        let j = match to {
            MoveTo::Top => 0,
            MoveTo::Up => i.saturating_sub(1),
            MoveTo::Down => (i + 1).min(n),
            MoveTo::Bottom => n,
        };
        self.st.tasks.insert(j, t);
        self.mark_dirty();
    }

    pub fn verify_hash(&mut self, id: u64, kind: HashKind) {
        let Some(t) = self.task(id).cloned() else { return };
        let path = t.final_path();
        match engine::hash_file(&path, kind) {
            Some(h) => {
                let ok = t.hash_expected.is_empty() || t.hash_expected == h;
                if let Some(tm) = self.task_mut(id) {
                    tm.hash_result = h.clone();
                }
                let label = if kind == HashKind::Md5 { "MD5" } else { "SHA-256" };
                self.log_msg(id, format!("{} {}", label, h));
                self.note(if ok { format!("{}: {}", label, h) } else { format!("Checksum does not match: {}", h) });
            }
            None => self.note("The file could not be read."),
        }
        self.mark_dirty();
    }

    pub fn export_list(&mut self) -> Option<PathBuf> {
        let path = dirs::download_dir().unwrap_or_else(|| PathBuf::from(".")).join("catfetcher-links.txt");
        let text: String = self.st.tasks.iter().map(|t| format!("{}\n", t.url)).collect();
        std::fs::write(&path, text).ok()?;
        Some(path)
    }

    // ----- per frame --------------------------------------------------------------

    pub fn tick(&mut self, ctx: &egui::Context) {
        while let Ok((id, text)) = self.log_rx.try_recv() {
            self.log_msg(id, text);
        }
        self.sync_jobs();
        self.apply_speed_mode();
        self.run_scheduler();
        self.fill_queue();
        self.sample_history();
        self.watch_clipboard();
        self.check_all_done(ctx);
        self.keep_awake();
        self.extras_tick();
        if self.dirty && self.last_save.elapsed() > Duration::from_secs(2) {
            self.save_now();
        }
        if !self.jobs.is_empty() || self.st.tasks.iter().any(|t| t.status == Status::Queued) {
            ctx.request_repaint_after(Duration::from_millis(250));
        } else {
            ctx.request_repaint_after(Duration::from_secs(1));
        }
    }

    fn sync_jobs(&mut self) {
        let ids: Vec<u64> = self.jobs.keys().copied().collect();
        let now = Instant::now();
        for id in ids {
            let job = self.jobs[&id].clone();
            if self.task(id).map(|t| t.torrent.is_some()).unwrap_or(false) {
                self.sync_torrent(id, &job);
                let outcome = job.outcome.lock().unwrap().take();
                if let Some(out) = outcome {
                    self.jobs.remove(&id);
                    if let Some(m) = self.meters.get_mut(&id) {
                        m.speed = 0.0;
                        m.last_time = None;
                    }
                    self.finish_job(id, out, String::new());
                }
                continue;
            }
            let downloaded = job.downloaded.load(Ordering::Relaxed);
            let total = job.total.load(Ordering::Relaxed);
            let meter = self.meters.entry(id).or_default();
            if let Some(lt) = meter.last_time {
                let dt = now.duration_since(lt).as_secs_f64();
                if dt >= 0.25 {
                    let delta = downloaded.saturating_sub(meter.last_bytes);
                    let inst = delta as f64 / dt;
                    meter.speed = if meter.speed == 0.0 { inst } else { meter.speed * 0.6 + inst * 0.4 };
                    meter.last_bytes = downloaded;
                    meter.last_time = Some(now);
                    self.st.settings.total_downloaded_ever += delta;
                    if let Some(t) = self.st.tasks.iter_mut().find(|t| t.id == id) {
                        t.elapsed_secs += dt;
                    }
                }
            } else {
                meter.last_bytes = downloaded;
                meter.last_time = Some(now);
            }
            let name = job.name.lock().unwrap().clone();
            let segs = job.segments.lock().unwrap().clone();
            let ranges = job.ranges.load(Ordering::Relaxed);
            if let Some(t) = self.st.tasks.iter_mut().find(|t| t.id == id) {
                t.downloaded = downloaded;
                t.total = total;
                if !name.is_empty() {
                    t.name = name.clone();
                }
                t.segments = segs;
                t.ranges = ranges;
            }
            let outcome = job.outcome.lock().unwrap().take();
            if let Some(out) = outcome {
                self.jobs.remove(&id);
                if let Some(m) = self.meters.get_mut(&id) {
                    m.speed = 0.0;
                    m.last_time = None;
                }
                self.finish_job(id, out, name);
            }
        }
    }

    fn finish_job(&mut self, id: u64, out: Outcome, name: String) {
        let retry_limit = self.st.settings.retry_limit;
        let mut finished = false;
        let mut msg = None;
        if let Some(t) = self.st.tasks.iter_mut().find(|t| t.id == id) {
            match out {
                Outcome::Done { .. } if t.status == Status::Seeding => {
                    t.status = Status::Finished;
                    msg = Some("sharing goal reached".to_string());
                }
                Outcome::Done { hash, path } => {
                    t.status = Status::Finished;
                    t.completed = Some(chrono::Local::now().timestamp());
                    if !name.is_empty() {
                        t.name = name;
                    }
                    // Remember exactly where the file landed (a tag's folder, a "(1)" name...).
                    if let Some(n) = path.file_name().and_then(|n| n.to_str()) {
                        t.name = n.to_string();
                    }
                    if let Some(dir) = path.parent().filter(|_| t.torrent.is_none()) {
                        t.folder = dir.display().to_string();
                    }
                    if t.total == 0 {
                        t.total = t.downloaded;
                    }
                    t.downloaded = t.total;
                    t.error.clear();
                    t.hash_result = hash;
                    if t.elapsed_secs > 0.0 {
                        t.avg_speed = t.total as f64 / t.elapsed_secs;
                    }
                    finished = true;
                }
                Outcome::Failed { msg: m, retry } => {
                    if m.contains("resuming") && t.torrent.is_none() {
                        t.segments.clear();
                        t.downloaded = 0;
                    }
                    t.error = m.clone();
                    if retry && t.retries < retry_limit && t.status == Status::Active {
                        t.retries += 1;
                        let wait = (1u64 << t.retries.min(6)).min(60) as i64;
                        t.retry_at = Some(chrono::Local::now().timestamp() + wait);
                        t.status = Status::Queued;
                        msg = Some(format!("will retry in {} s (attempt {})", wait, t.retries));
                    } else if t.status == Status::Active {
                        t.status = Status::Failed;
                    } else if t.status == Status::Seeding {
                        // The files are complete; only the sharing ended.
                        t.status = Status::Finished;
                    }
                }
                Outcome::Stopped => {
                    if t.status == Status::Active {
                        t.status = Status::Paused;
                    } else if t.status == Status::Seeding {
                        t.status = Status::Finished;
                    }
                }
            }
        }
        if let Some(m) = msg {
            self.log_msg(id, m);
        }
        let (name_now, status_now, err_now) = self
            .task(id)
            .map(|t| (t.display_name(), t.status, t.error.clone()))
            .unwrap_or((String::new(), Status::Paused, String::new()));
        if status_now == Status::Failed && !finished {
            self.push_activity(ActivityKind::Failed, format!("{} failed — {}", name_now, err_now), Some(id));
        }
        if finished {
            self.announce_finished(id);
        }
        self.mark_dirty();
    }

    fn announce_finished(&mut self, id: u64) {
        let Some((name, total)) = self.task(id).map(|t| (t.display_name(), t.total)) else { return };
        self.push_activity(ActivityKind::Finished, format!("{} finished · {}", name, fmt_bytes(total)), Some(id));
        self.st.settings.files_finished_ever += 1;
        if self.st.settings.sound_each {
            play_sound("Glass");
        }
        if self.st.settings.notify && self.screenshot.is_none() {
            notify("Download finished", &format!("{} ({})", name, fmt_bytes(total)));
        }
        self.after_finish(id);
    }

    fn apply_speed_mode(&mut self) {
        let s = &self.st.settings;
        let rate = match s.speed_mode {
            SpeedMode::None => 0,
            SpeedMode::Manual => s.manual_kbps * 1024,
            SpeedMode::Smart => {
                if in_window(&s.smart_days, s.smart_from, s.smart_to, &chrono::Local::now()) {
                    s.smart_kbps * 1024
                } else {
                    0
                }
            }
        };
        self.limit_bps = rate;
        // Links and torrents share one limit: each kind gets its part of it.
        let (mut links, mut bt) = (0u64, 0u64);
        for (id, j) in &self.jobs {
            if j.seeding.load(Ordering::Relaxed) {
                continue;
            }
            if self.st.tasks.iter().any(|t| t.id == *id && t.torrent.is_some()) {
                bt += 1;
            } else {
                links += 1;
            }
        }
        let (for_links, for_bt) = split_limit(rate, links, bt);
        if self.global.rate() != for_links {
            self.global.set_rate(for_links);
        }
        if let Some(h) = &self.hub {
            h.set_limits(for_bt, self.st.settings.bt_up_kbps * 1024);
        }
    }

    pub fn smart_active(&self) -> bool {
        let s = &self.st.settings;
        s.speed_mode == SpeedMode::Smart && in_window(&s.smart_days, s.smart_from, s.smart_to, &chrono::Local::now())
    }

    pub fn scheduler_active(&self) -> bool {
        let s = &self.st.settings;
        s.sched_enabled && in_window(&s.sched_days, s.sched_from, s.sched_to, &chrono::Local::now())
    }

    fn run_scheduler(&mut self) {
        let active = self.scheduler_active();
        if active && !self.sched_was_active {
            let mut n = 0;
            for t in self.st.tasks.iter_mut() {
                if t.status == Status::Scheduled {
                    t.status = Status::Queued;
                    t.from_scheduler = true;
                    n += 1;
                }
            }
            if n > 0 {
                self.log_msg(0, format!("scheduler started {} task(s)", n));
                self.mark_dirty();
            }
        } else if !active && self.sched_was_active && self.st.settings.sched_stop_enabled {
            let ids: Vec<u64> = self
                .st
                .tasks
                .iter()
                .filter(|t| t.from_scheduler && matches!(t.status, Status::Active | Status::Queued))
                .map(|t| t.id)
                .collect();
            for id in &ids {
                if let Some(j) = self.jobs.get(id) {
                    j.stop.store(true, Ordering::Relaxed);
                }
                if let Some(t) = self.task_mut(*id) {
                    t.status = Status::Scheduled;
                }
            }
            if !ids.is_empty() {
                self.log_msg(0, format!("scheduler stopped {} task(s)", ids.len()));
                self.mark_dirty();
            }
        }
        self.sched_was_active = active;
    }

    fn fill_queue(&mut self) {
        if self.screenshot.is_some() {
            // A check picture only shows the list; it never starts downloads.
            return;
        }
        let now = chrono::Local::now().timestamp();
        let max = self.st.settings.max_active.max(1) as usize;
        let mut running = self.jobs.values().filter(|j| !j.seeding.load(Ordering::Relaxed)).count();
        let candidates: Vec<u64> = self
            .st
            .tasks
            .iter()
            .filter(|t| t.status == Status::Queued && t.retry_at.map(|r| r <= now).unwrap_or(true))
            .map(|t| t.id)
            .collect();
        for id in candidates {
            if running >= max {
                break;
            }
            if self.jobs.contains_key(&id) {
                continue;
            }
            self.launch(id);
            running += 1;
        }
        // Finished torrents that should still be shared (after a restart), a few at a time.
        let seeding = self.jobs.values().filter(|j| j.seeding.load(Ordering::Relaxed)).count();
        let room = (self.st.settings.bt_max_seeds as usize).saturating_sub(seeding);
        let seeds: Vec<u64> = self.st.tasks.iter().filter(|t| t.status == Status::Seeding && !self.jobs.contains_key(&t.id)).map(|t| t.id).collect();
        for id in seeds.into_iter().take(room) {
            self.launch(id);
        }
    }

    fn launch_torrent(&mut self, id: u64, folder: String) {
        let s = &self.st.settings;
        let Some(t) = self.st.tasks.iter().find(|t| t.id == id) else { return };
        let info = t.torrent.clone().unwrap_or_default();
        let seed_only = t.status == Status::Seeding;
        let spec = crate::torrent::Spec {
            id,
            source: t.url.clone(),
            saved: (!info.hash.is_empty()).then(|| crate::torrent::saved_path(&info.hash)),
            folder: expand_home(&folder),
            out_folder: (!info.out_folder.is_empty()).then(|| expand_home(&info.out_folder)),
            wanted: (!info.files.is_empty()).then(|| info.files.iter().enumerate().filter(|(_, f)| f.wanted).map(|(i, _)| i).collect()),
            uploaded_before: info.uploaded,
            seed: s.bt_seed,
            seed_ratio: s.bt_ratio,
            seed_only,
            down_limit: t.speed_limit * 1024,
            peers: Vec::new(),
        };
        if self.hub.is_none() {
            let o = crate::torrent::HubOptions { port: s.bt_port, dht: s.bt_dht, local_discovery: s.bt_lsd, upnp: s.bt_upnp, loopback: false, peer_limit: s.bt_peers.max(1) };
            match crate::torrent::Hub::new(o) {
                Ok(h) => self.hub = Some(h),
                Err(e) => {
                    if let Some(t) = self.task_mut(id) {
                        t.status = Status::Failed;
                        t.error = format!("torrents couldn't start: {}", e);
                    }
                    return;
                }
            }
        }
        let Some(hub) = self.hub.clone() else { return };
        let job = crate::torrent::spawn(spec, hub, self.log_tx.clone());
        self.jobs.insert(id, job);
        self.meters.insert(id, Meter { base_up: info.uploaded, ..Default::default() });
        if let Some(t) = self.task_mut(id) {
            t.folder = folder;
            t.retry_at = None;
            if !seed_only {
                t.status = Status::Active;
            }
        }
        if !seed_only {
            self.had_work = true;
        }
        self.mark_dirty();
    }

    /// Copy what a torrent's driver reports into the list, and notice when it completes.
    fn sync_torrent(&mut self, id: u64, job: &Arc<Job>) {
        let live = job.torrent.lock().unwrap().clone();
        let meter = self.meters.entry(id).or_default();
        meter.speed = if job.seeding.load(Ordering::Relaxed) { 0.0 } else { live.down_bps as f64 };
        let got = live.fetched.saturating_sub(meter.last_bytes);
        meter.last_bytes = live.fetched;
        let base_up = meter.base_up;
        let now = Instant::now();
        let dt = meter.last_time.map(|t| now.duration_since(t).as_secs_f64()).unwrap_or(0.0);
        meter.last_time = Some(now);
        self.st.settings.total_downloaded_ever += got;
        let total = job.total.load(Ordering::Relaxed);
        let downloaded = job.downloaded.load(Ordering::Relaxed);
        let seeding = job.seeding.load(Ordering::Relaxed);
        let mut completed = false;
        let mut retag: Option<String> = None;
        if let Some(t) = self.st.tasks.iter_mut().find(|t| t.id == id) {
            if total > 0 {
                t.total = total;
                t.downloaded = if t.is_done() { total } else { downloaded };
            }
            if t.status == Status::Active {
                t.elapsed_secs += dt;
            }
            if let Some(info) = t.torrent.as_mut() {
                info.uploaded = base_up + live.uploaded;
                if let Some(m) = live.meta.as_ref() {
                    if info.files.is_empty() {
                        info.hash = m.hash.clone();
                        info.multi = m.multi;
                        info.files = m.files.iter().map(|f| TorrentFile { path: f.path.clone(), len: f.len, wanted: true }).collect();
                        t.name = m.name.clone();
                        retag = m.files.iter().max_by_key(|f| f.len).map(|f| f.path.clone());
                    }
                    if info.out_folder.is_empty() {
                        info.out_folder = live.out_folder.as_ref().map(|p| p.display().to_string()).unwrap_or_default();
                    }
                }
            }
            if seeding && t.status == Status::Active {
                t.status = Status::Seeding;
                t.completed = Some(chrono::Local::now().timestamp());
                t.downloaded = t.total;
                t.error.clear();
                t.retries = 0;
                if t.elapsed_secs > 0.0 {
                    t.avg_speed = t.total as f64 / t.elapsed_secs;
                }
                completed = true;
            }
        }
        if let Some(biggest) = retag {
            let tags = self.auto_tags(&biggest);
            if let Some(t) = self.task_mut(id) {
                if t.tags.is_empty() || t.tags == ["other"] {
                    t.tags = tags;
                }
            }
            self.mark_dirty();
        }
        if completed {
            self.announce_finished(id);
        }
    }

    fn launch(&mut self, id: u64) {
        let password = match self.password_for(id) {
            Ok(p) => p,
            Err(e) => {
                self.log_msg(id, format!("error: {}", e));
                if let Some(t) = self.task_mut(id) {
                    t.status = Status::Failed;
                    t.error = e;
                    t.retry_at = None;
                }
                self.mark_dirty();
                return;
            }
        };
        let s = &self.st.settings;
        let Some(t) = self.st.tasks.iter().find(|t| t.id == id) else { return };
        let mut folder = t.folder.clone();
        for tag in &t.tags {
            if let Some(td) = s.tags.iter().find(|d| &d.name == tag) {
                if !td.folder.trim().is_empty() {
                    folder = td.folder.clone();
                    break;
                }
            }
        }
        if t.torrent.is_some() {
            self.launch_torrent(id, folder);
            return;
        }
        let proxy = if s.http_proxy_enabled && !s.http_proxy.trim().is_empty() {
            let p = s.http_proxy.trim();
            Some(if p.contains("://") { p.to_string() } else { format!("http://{}", p) })
        } else {
            None
        };
        let spec = JobSpec {
            id,
            url: t.url.clone(),
            folder: expand_home(&folder),
            name: t.name.clone(),
            threads: t.threads.clamp(1, MAX_THREADS),
            min_thread_bytes: s.min_thread_kb.max(16) * 1024,
            segments: t.segments.clone(),
            total: t.total,
            ranges: t.ranges,
            referer: t.referer.clone(),
            username: t.username.clone(),
            password,
            user_agent: USER_AGENTS[s.user_agent.min(USER_AGENTS.len() - 1)].1.to_string(),
            proxy,
            hash_kind: t.hash_kind,
            hash_expected: t.hash_expected.clone(),
            speed_limit_bps: t.speed_limit * 1024,
        };
        let job = engine::spawn(spec, self.global.clone(), self.log_tx.clone());
        self.jobs.insert(id, job);
        self.meters.insert(id, Meter::default());
        if let Some(t) = self.task_mut(id) {
            // The partial file lives in the tag's folder when the tag has one.
            t.folder = folder;
            t.status = Status::Active;
            t.retry_at = None;
        }
        self.had_work = true;
        self.mark_dirty();
    }

    fn sample_history(&mut self) {
        if self.last_sample.elapsed() >= Duration::from_secs(1) {
            self.last_sample = Instant::now();
            let s = self.total_speed();
            self.history.push_back(s);
            while self.history.len() > 300 {
                self.history.pop_front();
            }
        }
    }

    fn watch_clipboard(&mut self) {
        if !self.st.settings.watch_clipboard || self.screenshot.is_some() {
            return;
        }
        if self.last_clip_check.elapsed() < Duration::from_millis(1200) {
            return;
        }
        self.last_clip_check = Instant::now();
        if self.clipboard.is_none() {
            self.clipboard = arboard::Clipboard::new().ok();
        }
        let Some(cb) = self.clipboard.as_mut() else { return };
        let Ok(text) = cb.get_text() else { return };
        if text == self.last_clip {
            return;
        }
        let first = self.last_clip.is_empty();
        self.last_clip = text.clone();
        if first {
            return;
        }
        let links = extract_links(&text);
        if !links.is_empty() && self.form.is_none() {
            let fresh: Vec<String> =
                links.into_iter().filter(|l| !self.st.tasks.iter().any(|t| &t.url == l)).collect();
            if !fresh.is_empty() {
                self.form = Some(self.blank_form(fresh.join("\n")));
            }
        }
    }

    fn check_all_done(&mut self, ctx: &egui::Context) {
        let quit = self.st.settings.all_done == AllDoneAction::Quit;
        // Sharing doesn't count as work, except that the app won't quit in the middle of it.
        let working = self.jobs.values().any(|j| quit || !j.seeding.load(Ordering::Relaxed));
        let busy = working || self.st.tasks.iter().any(|t| t.status == Status::Queued);
        if self.had_work && !busy {
            self.had_work = false;
            if self.st.tasks.iter().any(|t| t.is_done()) {
                self.log_msg(0, "all downloads completed");
                match self.st.settings.all_done {
                    AllDoneAction::Nothing => {}
                    AllDoneAction::Sound => play_sound("Hero"),
                    AllDoneAction::Quit => {
                        self.save_now();
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                }
            }
        }
    }

    /// While anything downloads, ask the Mac not to idle-sleep. The request belongs to this app
    /// only and ends when the downloads stop or the app quits.
    fn keep_awake(&mut self) {
        let want = self.st.settings.keep_awake && self.jobs.values().any(|j| !j.seeding.load(Ordering::Relaxed)) && self.screenshot.is_none();
        if want && self.awake.is_none() {
            #[cfg(target_os = "macos")]
            {
                self.awake = std::process::Command::new("/usr/bin/caffeinate")
                    .args(["-i", "-w", &std::process::id().to_string()])
                    .spawn()
                    .ok();
            }
        } else if !want {
            if let Some(mut c) = self.awake.take() {
                let _ = c.kill();
                let _ = c.wait();
            }
        }
    }

    pub fn shutdown(&mut self) {
        // Undo ends here, so its passwords go too.
        let keys = self.undo_keys();
        self.secure_passwords(&keys);
        if let Some(mut c) = self.awake.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
        for j in self.jobs.values() {
            j.stop.store(true, Ordering::Relaxed);
        }
        // Give workers a moment to record where each part stopped.
        let deadline = Instant::now() + Duration::from_millis(800);
        while Instant::now() < deadline && self.jobs.values().any(|j| j.outcome.lock().unwrap().is_none()) {
            std::thread::sleep(Duration::from_millis(50));
        }
        let ids: Vec<u64> = self.jobs.keys().copied().collect();
        for id in ids {
            let job = self.jobs[&id].clone();
            let segs = job.segments.lock().unwrap().clone();
            let downloaded = job.downloaded.load(Ordering::Relaxed);
            if let Some(t) = self.task_mut(id) {
                if !t.is_done() {
                    t.segments = segs;
                    t.downloaded = downloaded;
                }
                if t.status == Status::Active {
                    t.status = Status::Queued;
                }
            }
        }
        self.save_now();
    }
}

#[derive(Clone, Copy)]
pub enum MoveTo {
    Top,
    Up,
    Down,
    Bottom,
}

pub fn extract_links(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for word in text.split(|c: char| c.is_whitespace() || c == '"' || c == '\'' || c == '<' || c == '>') {
        // Links pasted with nothing between them ("…a.ziphttps://…") are split apart too.
        let lower = word.to_ascii_lowercase();
        // A magnet link runs to the end of its word: the web addresses inside it are its trackers.
        let magnet_at = lower.find("magnet:?").unwrap_or(word.len());
        for m in lower[magnet_at..].match_indices("magnet:?").map(|x| x.0) {
            let rest = &word[magnet_at + m..];
            let rest_lower = &lower[magnet_at + m..];
            let end = rest_lower[8..].find("magnet:?").map(|e| e + 8).unwrap_or(rest.len());
            let mut w = rest[..end].trim_end_matches([',', ';', ')', '.']);
            while w.ends_with(']') && w.matches('[').count() < w.matches(']').count() {
                w = w[..w.len() - 1].trim_end_matches([',', ';', ')', '.']);
            }
            if w.len() > 20 && !out.iter().any(|x| x == w) {
                out.push(w.to_string());
            }
        }
        let (word, lower) = (&word[..magnet_at], &lower[..magnet_at]);
        let mut starts: Vec<usize> = Vec::new();
        for pat in ["http://", "https://"] {
            let mut from = 0;
            while let Some(i) = lower[from..].find(pat) {
                starts.push(from + i);
                from += i + pat.len();
            }
        }
        starts.sort_unstable();
        starts.dedup();
        for (k, &a) in starts.iter().enumerate() {
            let b = starts.get(k + 1).copied().unwrap_or(word.len());
            let mut w = word[a..b].trim_end_matches([',', ';', ')', '.']);
            // A closing bracket belongs to the link when it was opened in it ("…[1-9]").
            while w.ends_with(']') && w.matches('[').count() < w.matches(']').count() {
                w = w[..w.len() - 1].trim_end_matches([',', ';', ')', '.']);
            }
            if w.len() > 10 && !out.iter().any(|x| x == w) {
                out.push(w.to_string());
            }
        }
    }
    out
}

/// One download limit shared between link and torrent downloads (0 = unlimited).
pub fn split_limit(rate: u64, links: u64, torrents: u64) -> (u64, u64) {
    if rate == 0 || links == 0 || torrents == 0 {
        return (rate, rate);
    }
    let a = (rate * links / (links + torrents)).max(1);
    (a, (rate - a.min(rate)).max(1))
}

pub fn clipboard_text() -> Option<String> {
    arboard::Clipboard::new().ok()?.get_text().ok()
}

#[cfg(test)]
mod link_tests {
    use super::extract_links;
    #[test]
    fn finds_many_links() {
        let t = "https://a.com/x.zip\nhttp://b.org/y.mp4, see https://c.net/z.pdf.\nhttps://d.io/1.dmghttps://e.io/2.dmg junk";
        let m = "magnet:?xt=urn:btih:cab507494d02ebb1178b38f2e9d7be299c86b862&tr=http://t.org/announce";
        assert_eq!(extract_links(&format!("see https://a.com/x.zip {m}, ok")), vec!["https://a.com/x.zip", m]);
        assert_eq!(
            extract_links(t),
            vec!["https://a.com/x.zip", "http://b.org/y.mp4", "https://c.net/z.pdf", "https://d.io/1.dmg", "https://e.io/2.dmg"]
        );
    }

    #[test]
    fn finds_uppercase_and_concatenated_magnets() {
        let upper = "MAGNET:?xt=urn:btih:cab507494d02ebb1178b38f2e9d7be299c86b862&dn=Album";
        let mixed = "MaGnEt:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567&dn=Track[1-3]";
        assert_eq!(extract_links(&format!("grab {upper},")), vec![upper]);
        assert_eq!(extract_links(mixed), vec![mixed]);
        assert_eq!(extract_links(&format!("{upper}{mixed}")), vec![upper, mixed]);
        assert_eq!(extract_links(&format!("https://a.com/f.zip{upper}")), vec![upper, "https://a.com/f.zip"]);
        // Pattern expansion leaves uppercase/mixed-case magnet links untouched.
        assert_eq!(crate::extras::expand_pattern(mixed).unwrap(), vec![mixed]);
    }
}

/// A notification in the system's notification area (macOS).
pub fn notify(title: &str, text: &str) {
    #[cfg(target_os = "macos")]
    {
        let esc = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
        let script = format!("display notification \"{}\" with title \"{}\"", esc(text), esc(title));
        let _ = std::process::Command::new("/usr/bin/osascript").args(["-e", &script]).spawn();
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (title, text);
    }
}

pub fn play_sound(name: &str) {
    #[cfg(target_os = "macos")]
    {
        let path = format!("/System/Library/Sounds/{}.aiff", name);
        let _ = std::process::Command::new("afplay").arg(path).spawn();
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = name;
    }
}

pub fn reveal(path: &std::path::Path) {
    #[cfg(target_os = "macos")]
    {
        if path.exists() {
            let _ = std::process::Command::new("open").arg("-R").arg(path).spawn();
        } else if let Some(p) = path.parent() {
            let _ = std::process::Command::new("open").arg(p).spawn();
        }
    }
    #[cfg(target_os = "windows")]
    {
        let _ = std::process::Command::new("explorer").arg(format!("/select,{}", path.display())).spawn();
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if let Some(p) = path.parent() {
            let _ = std::process::Command::new("xdg-open").arg(p).spawn();
        }
    }
}

pub fn open_file(path: &std::path::Path) {
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("open").arg(path).spawn();
    #[cfg(target_os = "windows")]
    let _ = std::process::Command::new("cmd").args(["/C", "start", ""]).arg(path).spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    let _ = std::process::Command::new("xdg-open").arg(path).spawn();
}

fn demo_task(id: u64) -> Task {
    let mut t = Task::new(id, "https://example.com/files/Sample-Builder-3.2.0-macOS-AppleSilicon.zip".into(), "~/Downloads".into());
    t.name = "Sample-Builder-3.2.0-macOS-AppleSilicon.zip".into();
    t.status = Status::Finished;
    t.total = 302_072_136;
    t.downloaded = t.total;
    t.tags = vec!["application".into()];
    t.completed = Some(t.created);
    t
}

#[cfg(test)]
mod torrent_flow {
    use super::*;
    use crate::torrent::{self, tests as bt};

    /// The whole path through the app: paste a magnet, queue, download, seed, stop, delete.
    #[test]
    fn magnet_from_paste_to_seeding_to_delete() {
        let root = bt::temp("app");
        let src = root.join("seed").join("Album");
        std::fs::create_dir_all(&src).unwrap();
        let (a, b) = (bt::data(600_000, 3), bt::data(50_000, 8));
        std::fs::write(src.join("song.mp3"), &a).unwrap();
        std::fs::write(src.join("notes.txt"), &b).unwrap();
        let seeder = bt::local_hub();
        let bytes = bt::make_torrent(&seeder, &src);
        let meta = torrent::parse(&bytes).unwrap();
        let kept = root.join("s.torrent");
        std::fs::write(&kept, &bytes).unwrap();
        let mut s = bt::spec(1, &meta.magnet(), kept, &root);
        s.out_folder = Some(src);
        s.seed = true;
        s.seed_only = true;
        let sjob = torrent::spawn(s, seeder.clone(), channel().0);
        bt::wait("seeder", || sjob.seeding.load(Ordering::Relaxed).then_some(()));

        let mut app = App::new(Some(PathBuf::from("/nonexistent/never-written.png")));
        app.st.tasks.clear();
        app.st.settings.sound_each = false;
        app.hub = Some(bt::local_hub());
        let link = format!("{}&x.pe={}", meta.magnet(), seeder.addr().unwrap());
        let mut f = app.blank_form(format!("get this: {}", link));
        f.folder = root.join("dl").display().to_string();
        assert!(app.apply_form(f));
        let id = app.st.tasks[0].id;
        assert_eq!(app.task(id).unwrap().status, Status::Queued);
        app.launch(id);
        bt::wait("the app reaches seeding", || {
            app.sync_jobs();
            let t = app.task(id).unwrap();
            assert!(t.status != Status::Failed, "{}", t.error);
            (t.status == Status::Seeding).then_some(())
        });
        let t = app.task(id).unwrap().clone();
        assert_eq!(t.final_path(), root.join("dl").join("Album"));
        assert!(std::fs::read(t.final_path().join("song.mp3")).unwrap() == a);
        assert!(t.total == 650_000 && t.progress() == 1.0 && t.name == "Album" && t.tags == ["music"]);
        assert!(app.st.activity.iter().any(|x| x.kind == ActivityKind::Finished));
        assert!(app.st.settings.total_downloaded_ever >= 650_000);

        // Stop sharing, as after quitting; then share again without downloading again.
        app.stop_task(id);
        bt::wait("stops", || {
            app.sync_jobs();
            app.jobs.is_empty().then_some(())
        });
        assert_eq!(app.task(id).unwrap().status, Status::Finished);
        let before = app.st.settings.total_downloaded_ever;
        app.task_mut(id).unwrap().status = Status::Seeding;
        app.launch(id);
        bt::wait("shares again", || {
            app.sync_jobs();
            app.jobs.get(&id).map(|j| j.seeding.load(Ordering::Relaxed)).unwrap_or(false).then_some(())
        });
        assert_eq!(app.task(id).unwrap().status, Status::Seeding);
        assert_eq!(app.st.settings.total_downloaded_ever, before);
        assert_eq!(app.st.settings.files_finished_ever, 1);

        app.delete_task(id, true);
        assert!(app.st.tasks.is_empty());
        bt::wait("files deleted after leaving swarm", || (!root.join("dl").join("Album").exists()).then_some(()));
        sjob.stop.store(true, Ordering::Relaxed);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Deleting a torrent while it is actively downloading defers file removal until after it leaves the swarm.
    #[test]
    fn deleting_running_torrent_removes_files_cleanly_after_stop() {
        let root = bt::temp("app-del-running");
        let src = root.join("seed").join("BigPack");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("data.bin"), bt::data(1_800_000, 11)).unwrap();
        let seeder = bt::local_hub();
        let bytes = bt::make_torrent(&seeder, &src);
        let meta = torrent::parse(&bytes).unwrap();
        let kept = root.join("s.torrent");
        std::fs::write(&kept, &bytes).unwrap();
        let mut s = bt::spec(1, &meta.magnet(), kept, &root);
        s.out_folder = Some(src);
        s.seed = true;
        s.seed_only = true;
        let sjob = torrent::spawn(s, seeder.clone(), channel().0);
        bt::wait("seeder ready", || sjob.seeding.load(Ordering::Relaxed).then_some(()));

        let mut app = App::new(Some(PathBuf::from("/nonexistent/never-written.png")));
        app.st.tasks.clear();
        app.hub = Some(bt::local_hub());
        let link = format!("{}&x.pe={}", meta.magnet(), seeder.addr().unwrap());
        let mut f = app.blank_form(link);
        f.folder = root.join("dl").display().to_string();
        // Throttle so the torrent stays mid-download when deleted.
        f.speed_limit = 64;
        assert!(app.apply_form(f));
        let id = app.st.tasks[0].id;
        app.launch(id);
        let job = app.jobs[&id].clone();
        bt::wait("mid-download with file on disk", || {
            app.sync_jobs();
            let dir = root.join("dl").join("BigPack");
            (job.downloaded.load(Ordering::Relaxed) > 0 && dir.join("data.bin").exists()).then_some(())
        });

        app.delete_task(id, true);
        assert!(app.st.tasks.is_empty() && app.jobs.is_empty());
        assert!(job.delete_files.load(Ordering::Acquire));
        // Wait for the torrent driver to leave the swarm and finish removing the files.
        bt::wait("driver stops", || job.outcome.lock().unwrap().is_some().then_some(()));
        bt::wait("files deleted after leaving swarm", || (!root.join("dl").join("BigPack").exists()).then_some(()));

        sjob.stop.store(true, Ordering::Relaxed);
        bt::wait("seeder stop", || sjob.outcome.lock().unwrap().is_some().then_some(()));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Editing a running torrent's speed limit via apply_form updates the live torrent rate limit.
    #[test]
    fn editing_running_torrent_speed_limit_takes_effect_live() {
        let root = bt::temp("app-live-limit");
        let src = root.join("seed").join("ThrottlePack");
        std::fs::create_dir_all(&src).unwrap();
        let payload = bt::data(1_500_000, 17);
        std::fs::write(src.join("big.bin"), &payload).unwrap();
        let seeder = bt::local_hub();
        let bytes = bt::make_torrent(&seeder, &src);
        let meta = torrent::parse(&bytes).unwrap();
        let kept = root.join("s.torrent");
        std::fs::write(&kept, &bytes).unwrap();
        let mut s = bt::spec(1, &meta.magnet(), kept, &root);
        s.out_folder = Some(src);
        s.seed = true;
        s.seed_only = true;
        let sjob = torrent::spawn(s, seeder.clone(), channel().0);
        bt::wait("seeder ready", || sjob.seeding.load(Ordering::Relaxed).then_some(()));

        let mut app = App::new(Some(PathBuf::from("/nonexistent/never-written.png")));
        app.st.tasks.clear();
        app.st.settings.bt_seed = false;
        app.st.settings.sound_each = false;
        app.hub = Some(bt::local_hub());
        let link = format!("{}&x.pe={}", meta.magnet(), seeder.addr().unwrap());
        let mut f = app.blank_form(link);
        f.folder = root.join("dl").display().to_string();
        // Start tightly throttled (32 KB/s would take ~46s for 1.5 MB).
        f.speed_limit = 32;
        assert!(app.apply_form(f));
        let id = app.st.tasks[0].id;
        app.launch(id);
        let job = app.jobs[&id].clone();
        assert_eq!(job.limiter.rate(), 32 * 1024);
        bt::wait("started under initial limit", || {
            app.sync_jobs();
            (job.torrent.lock().unwrap().down_limit == 32 * 1024 && job.downloaded.load(Ordering::Relaxed) > 0).then_some(())
        });

        // Lift the per-torrent limit while running; the driver reloads with unlimited rate.
        let mut edit = app.form_for_task(id).unwrap();
        edit.speed_limit = 0;
        assert!(app.apply_form(edit));
        assert_eq!(job.limiter.rate(), 0);
        bt::wait("live limit applied", || {
            app.sync_jobs();
            (job.torrent.lock().unwrap().down_limit == 0).then_some(())
        });
        let after_lift = Instant::now();
        bt::wait("finishes promptly once unlimited", || {
            app.sync_jobs();
            let t = app.task(id).unwrap();
            assert!(t.status != Status::Failed, "{}", t.error);
            (t.status == Status::Finished).then_some(())
        });
        assert!(after_lift.elapsed() < Duration::from_secs(15), "limit lift took {:?}", after_lift.elapsed());
        assert!(std::fs::read(root.join("dl").join("ThrottlePack").join("big.bin")).unwrap() == payload);

        sjob.stop.store(true, Ordering::Relaxed);
        bt::wait("seeder stop", || sjob.outcome.lock().unwrap().is_some().then_some(()));
        let _ = std::fs::remove_dir_all(&root);
    }
}
