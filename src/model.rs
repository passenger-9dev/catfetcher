use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Speeds from the original's connection-type table (bytes per second) and the
/// smallest piece, in KB, each extra thread is allowed to take.
pub const CONNECTION_TYPES: [(&str, u64, u64); 7] = [
    ("256k Cable/DSL", 32_000, 50),
    ("512k Cable/DSL", 64_000, 50),
    ("1024k Cable/DSL", 128_000, 100),
    ("2048k Cable/DSL", 256_000, 200),
    ("10 Mb Cable/DSL/Other", 1_250_000, 500),
    ("100 Mb Cable/DSL/Other", 12_500_000, 500),
    ("Other", 100_000_000, 500),
];

/// Per-task speed choices in KB/s (0 = unlimited).
pub const TASK_SPEED_MENU: [u64; 19] = [
    0, 5, 10, 20, 30, 40, 50, 75, 100, 150, 200, 250, 500, 750, 1000, 1250, 1500, 1750, 2000,
];

pub const MAX_THREADS: u32 = 20;
pub const DEFAULT_THREADS: u32 = 4;

pub const USER_AGENTS: [(&str, &str); 9] = [
    ("CatFetcher (default)", "CatFetcher/1.0"),
    ("Firefox Mac OS X", "Mozilla/5.0 (Macintosh; Intel Mac OS X 14.5; rv:128.0) Gecko/20100101 Firefox/128.0"),
    ("Firefox Windows", "Mozilla/5.0 (Windows NT 10.0; Win64; x64; rv:128.0) Gecko/20100101 Firefox/128.0"),
    ("Google Chrome", "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0 Safari/537.36"),
    ("Internet Explorer", "Mozilla/5.0 (Windows NT 10.0; Trident/7.0; rv:11.0) like Gecko"),
    ("Opera Mac OS X", "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0 Safari/537.36 OPR/112.0"),
    ("Opera Windows", "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0 Safari/537.36 OPR/112.0"),
    ("Safari Mac OS X", "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.5 Safari/605.1.15"),
    ("Safari Windows", "Mozilla/5.0 (Windows NT 6.1) AppleWebKit/534.57.2 (KHTML, like Gecko) Version/5.1.7 Safari/534.57.2"),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Status {
    Queued,
    Active,
    Paused,
    Scheduled,
    Finished,
    Failed,
    /// A complete torrent that is still being shared.
    Seeding,
}

impl Status {
    pub fn label(self) -> &'static str {
        match self {
            Status::Queued => "Queued",
            Status::Active => "Active",
            Status::Paused => "Paused",
            Status::Scheduled => "Scheduled",
            Status::Finished => "Finished",
            Status::Failed => "Failed",
            Status::Seeding => "Seeding",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum StartMode {
    Immediately,
    Manually,
    Scheduled,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Segment {
    pub start: u64,
    /// Exclusive end; `u64::MAX` when the size is unknown.
    pub end: u64,
    pub done: u64,
}

impl Segment {
    pub fn remaining(&self) -> u64 {
        if self.end == u64::MAX {
            u64::MAX
        } else {
            self.end.saturating_sub(self.start + self.done)
        }
    }
    pub fn finished(&self) -> bool {
        self.end != u64::MAX && self.start + self.done >= self.end
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum HashKind {
    None,
    Sha256,
    Md5,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Task {
    pub id: u64,
    pub url: String,
    /// File name (may be empty until the server tells us).
    pub name: String,
    pub folder: String,
    pub status: Status,
    pub total: u64,
    pub downloaded: u64,
    pub threads: u32,
    pub segments: Vec<Segment>,
    pub ranges: bool,
    pub tags: Vec<String>,
    pub description: String,
    pub referer: String,
    pub username: String,
    /// Only until it is in the Keychain (see `vault`); elsewhere than macOS it stays here.
    pub password: String,
    /// Names this download's entry in the Keychain.
    #[serde(default)]
    pub password_key: String,
    /// The password was read from an older, plain-text list.
    #[serde(skip)]
    pub plain_before: bool,
    /// KB/s, 0 = unlimited.
    pub speed_limit: u64,
    pub created: i64,
    pub completed: Option<i64>,
    pub elapsed_secs: f64,
    pub error: String,
    pub retries: u32,
    #[serde(default)]
    pub retry_at: Option<i64>,
    pub from_scheduler: bool,
    pub hash_kind: HashKind,
    pub hash_expected: String,
    #[serde(default)]
    pub hash_result: String,
    #[serde(default)]
    pub avg_speed: f64,
    #[serde(default)]
    pub favorite: bool,
    /// Set for torrents.
    #[serde(default)]
    pub torrent: Option<TorrentInfo>,
    #[serde(default)]
    pub open_when_done: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TorrentFile {
    pub path: String,
    pub len: u64,
    pub wanted: bool,
}

/// What the list remembers about a torrent. Its .torrent contents are kept beside the list.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct TorrentInfo {
    pub hash: String,
    pub out_folder: String,
    pub multi: bool,
    pub files: Vec<TorrentFile>,
    pub uploaded: u64,
}

impl Task {
    pub fn new(id: u64, url: String, folder: String) -> Self {
        Task {
            id,
            url,
            name: String::new(),
            folder,
            status: Status::Queued,
            total: 0,
            downloaded: 0,
            threads: DEFAULT_THREADS,
            segments: Vec::new(),
            ranges: false,
            tags: Vec::new(),
            description: String::new(),
            referer: String::new(),
            username: String::new(),
            password: String::new(),
            password_key: String::new(),
            plain_before: false,
            speed_limit: 0,
            created: chrono::Local::now().timestamp(),
            completed: None,
            elapsed_secs: 0.0,
            error: String::new(),
            retries: 0,
            retry_at: None,
            from_scheduler: false,
            hash_kind: HashKind::None,
            hash_expected: String::new(),
            hash_result: String::new(),
            avg_speed: 0.0,
            favorite: false,
            torrent: None,
            open_when_done: false,
        }
    }

    pub fn display_name(&self) -> String {
        if !self.name.is_empty() {
            self.name.clone()
        } else {
            name_from_url(&self.url)
        }
    }

    pub fn extension(&self) -> String {
        if self.torrent.as_ref().map(|t| t.multi || t.files.is_empty()).unwrap_or(false) {
            return "bt".into();
        }
        let n = self.display_name();
        match n.rsplit_once('.') {
            Some((_, e)) if e.len() <= 5 && !e.is_empty() => e.to_lowercase(),
            _ => String::new(),
        }
    }

    /// Everything asked for is on disk (a seeding torrent counts).
    pub fn is_done(&self) -> bool {
        matches!(self.status, Status::Finished | Status::Seeding)
    }

    pub fn final_path(&self) -> PathBuf {
        if let Some(t) = self.torrent.as_ref().filter(|t| !t.out_folder.is_empty()) {
            let out = expand_home(&t.out_folder);
            return match t.files.first() {
                Some(f) if !t.multi => out.join(&f.path),
                _ => out,
            };
        }
        expand_home(&self.folder).join(self.display_name())
    }

    pub fn progress(&self) -> f32 {
        if self.is_done() {
            1.0
        } else if self.total > 0 {
            (self.downloaded as f64 / self.total as f64).min(1.0) as f32
        } else {
            0.0
        }
    }
}

pub fn expand_home(p: &str) -> PathBuf {
    if let Some(rest) = p.strip_prefix("~/") {
        if let Some(h) = dirs::home_dir() {
            return h.join(rest);
        }
    } else if p == "~" {
        if let Some(h) = dirs::home_dir() {
            return h;
        }
    }
    PathBuf::from(p)
}

pub fn name_from_url(url: &str) -> String {
    if url.to_ascii_lowercase().starts_with("magnet:?") {
        let name = url.split(['?', '&']).find_map(|p| p.strip_prefix("dn=")).map(percent_decode).unwrap_or_default();
        return if name.trim().is_empty() { "Torrent".into() } else { sanitize(&name) };
    }
    let no_query = url.split(['?', '#']).next().unwrap_or(url);
    let after_scheme = no_query.split_once("://").map(|x| x.1).unwrap_or(no_query);
    let last = after_scheme
        .split('/')
        .skip(1)
        .filter(|s| !s.is_empty())
        .last()
        .unwrap_or("");
    let decoded = percent_decode(last);
    if decoded.is_empty() {
        let host = after_scheme.split('/').next().unwrap_or("download");
        format!("{}.html", host)
    } else {
        sanitize(&decoded)
    }
}

pub fn sanitize(name: &str) -> String {
    let s: String = name
        .chars()
        .map(|c| if c == '/' || c == '\\' || c == ':' || c.is_control() { '_' } else { c })
        .collect();
    let s = s.trim().trim_start_matches('.').to_string();
    if s.is_empty() {
        "download".into()
    } else {
        s
    }
}

pub fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Some(v) = std::str::from_utf8(&bytes[i + 1..i + 3])
                .ok()
                .and_then(|h| u8::from_str_radix(h, 16).ok())
            {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(if bytes[i] == b'+' { b' ' } else { bytes[i] });
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SpeedMode {
    None,
    Manual,
    Smart,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum AllDoneAction {
    Nothing,
    Sound,
    Quit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum Appearance {
    Light,
    Dark,
    /// Follow the computer's light/dark setting.
    #[default]
    System,
}

/// A named combination of list filters, shown in the sidebar.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct SavedView {
    pub name: String,
    /// Filter label ("All", "Downloading", …).
    pub filter: String,
    pub tag: Option<String>,
    pub query: String,
    pub favorites: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ActivityKind {
    Added,
    Finished,
    Failed,
    Info,
}

/// One entry of the recent-activity history (the bell in the top bar).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ActivityItem {
    pub time: i64,
    pub kind: ActivityKind,
    pub text: String,
    pub task: Option<u64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TagDef {
    pub name: String,
    /// Extensions that give a new task this tag automatically.
    pub extensions: Vec<String>,
    /// Optional folder that tasks with this tag are saved into.
    pub folder: String,
    pub color: [u8; 3],
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Settings {
    pub download_folder: String,
    pub show_new_task_window: bool,
    pub switch_to_all: bool,
    pub max_active: u32,
    pub retry_limit: u32,
    pub min_thread_kb: u64,
    pub default_threads: u32,
    pub connection_type: usize,
    pub sound_each: bool,
    pub all_done: AllDoneAction,
    pub speed_mode: SpeedMode,
    pub manual_kbps: u64,
    pub smart_kbps: u64,
    pub smart_days: [bool; 7],
    pub smart_from: (u32, u32),
    pub smart_to: (u32, u32),
    pub sched_enabled: bool,
    pub sched_days: [bool; 7],
    pub sched_from: (u32, u32),
    pub sched_to: (u32, u32),
    pub sched_stop_enabled: bool,
    pub user_agent: usize,
    pub http_proxy_enabled: bool,
    pub http_proxy: String,
    pub watch_clipboard: bool,
    pub dark_mode: bool,
    pub show_tags_panel: bool,
    pub tags: Vec<TagDef>,
    #[serde(default)]
    pub total_downloaded_ever: u64,
    #[serde(default)]
    pub files_finished_ever: u64,
    #[serde(default = "yes")]
    pub notify: bool,
    #[serde(default = "yes")]
    pub keep_awake: bool,
    /// Light, Dark or System. Older saves only had `dark_mode`; see `load_state`.
    #[serde(default)]
    pub appearance: Option<Appearance>,
    #[serde(default = "yes")]
    pub sidebar_open: bool,
    #[serde(default)]
    pub compact: bool,
    #[serde(default)]
    pub reduce_motion: bool,
    #[serde(default)]
    pub onboarded: bool,
    #[serde(default)]
    pub saved_views: Vec<SavedView>,
    /// Torrents. Port, peers per torrent and torrents shared at once are the original's defaults.
    #[serde(default = "yes")]
    pub bt_seed: bool,
    #[serde(default = "default_ratio")]
    pub bt_ratio: f32,
    #[serde(default = "default_seeds")]
    pub bt_max_seeds: u32,
    #[serde(default = "default_port")]
    pub bt_port: u16,
    #[serde(default = "default_peers")]
    pub bt_peers: usize,
    #[serde(default = "yes")]
    pub bt_dht: bool,
    #[serde(default = "yes")]
    pub bt_lsd: bool,
    #[serde(default)]
    pub bt_upnp: bool,
    /// KB/s for all torrents together, 0 = unlimited.
    #[serde(default)]
    pub bt_up_kbps: u64,
    #[serde(default)]
    pub auto_extract: bool,
    /// Watched folder for .torrent files, and which files in it were already handled.
    #[serde(default)]
    pub bt_watch: bool,
    #[serde(default)]
    pub bt_watch_folder: String,
    #[serde(default)]
    pub bt_watch_for: String,
    #[serde(default)]
    pub bt_watch_seen: Vec<String>,
}

impl Settings {
    pub fn appearance(&self) -> Appearance {
        self.appearance.unwrap_or(if self.dark_mode { Appearance::Dark } else { Appearance::System })
    }
}

fn default_ratio() -> f32 {
    1.0
}
fn default_port() -> u16 {
    14_082
}
fn default_seeds() -> u32 {
    5
}
fn default_peers() -> usize {
    50
}

fn yes() -> bool {
    true
}

fn exts(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| s.to_string()).collect()
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            download_folder: "~/Downloads".into(),
            show_new_task_window: true,
            switch_to_all: true,
            max_active: 5,
            retry_limit: 100,
            min_thread_kb: 400,
            default_threads: DEFAULT_THREADS,
            connection_type: 4,
            sound_each: true,
            all_done: AllDoneAction::Sound,
            speed_mode: SpeedMode::None,
            manual_kbps: 156,
            smart_kbps: 156,
            smart_days: [true, true, true, true, true, false, false],
            smart_from: (9, 0),
            smart_to: (18, 0),
            sched_enabled: false,
            sched_days: [true; 7],
            sched_from: (1, 0),
            sched_to: (7, 0),
            sched_stop_enabled: false,
            user_agent: 0,
            http_proxy_enabled: false,
            http_proxy: String::new(),
            watch_clipboard: false,
            dark_mode: false,
            show_tags_panel: true,
            tags: vec![
                TagDef { name: "music".into(), extensions: exts(&["flac", "m4a", "mp3", "aac", "wma", "wav", "ape"]), folder: String::new(), color: [233, 84, 128] },
                TagDef { name: "movie".into(), extensions: exts(&["mp4", "flv", "m4v", "asf", "mpeg", "mkv", "mpg", "divx", "div", "3gp", "wmv", "avi", "mov", "vob", "ogg", "ogv", "webm"]), folder: String::new(), color: [155, 89, 214] },
                TagDef { name: "application".into(), extensions: exts(&["exe", "app", "pkg", "zip", "rar", "dmg"]), folder: String::new(), color: [52, 152, 219] },
                TagDef { name: "picture".into(), extensions: exts(&["jpg", "jpeg", "png", "tiff", "gif", "bmp", "webp"]), folder: String::new(), color: [46, 184, 114] },
                TagDef { name: "other".into(), extensions: Vec::new(), folder: String::new(), color: [140, 148, 160] },
            ],
            total_downloaded_ever: 0,
            files_finished_ever: 0,
            notify: true,
            keep_awake: true,
            appearance: Some(Appearance::System),
            sidebar_open: true,
            compact: false,
            reduce_motion: false,
            onboarded: false,
            saved_views: Vec::new(),
            bt_seed: true,
            bt_ratio: default_ratio(),
            bt_max_seeds: default_seeds(),
            bt_port: default_port(),
            bt_peers: default_peers(),
            bt_dht: true,
            bt_lsd: true,
            bt_upnp: false,
            bt_up_kbps: 0,
            auto_extract: false,
            bt_watch: false,
            bt_watch_folder: String::new(),
            bt_watch_for: String::new(),
            bt_watch_seen: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct SavedState {
    pub settings: Settings,
    pub tasks: Vec<Task>,
    pub next_id: u64,
    #[serde(default)]
    pub activity: Vec<ActivityItem>,
    /// Set when the saved file couldn't be read; it was kept aside under this name.
    #[serde(skip)]
    pub load_problem: Option<String>,
}

pub fn data_dir() -> PathBuf {
    if cfg!(test) {
        // Tests never touch the person's own list.
        return std::env::temp_dir().join(format!("catfetcher-test-data-{}", std::process::id()));
    }
    let base = dirs::data_dir().unwrap_or_else(|| PathBuf::from("."));
    base.join("CatFetcher")
}

pub fn load_state() -> SavedState {
    let mut p = data_dir().join("state.json");
    if !p.exists() && !cfg!(test) {
        // The app used to be called SwiftFetch: keep the list and settings saved under that name.
        let old = dirs::data_dir().unwrap_or_else(|| PathBuf::from(".")).join("SwiftFetch").join("state.json");
        if old.exists() {
            p = old;
        }
    }
    match std::fs::read_to_string(&p) {
        Ok(s) => match parse_state(&s) {
            Ok(st) => st,
            Err(e) => {
                // Never overwrite a list we couldn't read: keep a copy aside and say so.
                let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
                let keep = data_dir().join(format!("state-unreadable-{}.json", stamp));
                let _ = std::fs::create_dir_all(data_dir());
                let _ = std::fs::copy(&p, &keep);
                keep_private(&keep);
                SavedState {
                    load_problem: Some(format!("Your saved list couldn't be read ({}). A copy was kept as {}.", e, keep.display())),
                    ..SavedState::default()
                }
            }
        },
        Err(_) => SavedState::default(),
    }
}

pub fn parse_state(s: &str) -> Result<SavedState, String> {
    let mut st: SavedState = serde_json::from_str(s).map_err(|e| e.to_string())?;
    if st.settings.appearance.is_none() {
        st.settings.appearance = Some(st.settings.appearance());
    }
    for t in st.tasks.iter_mut() {
        t.plain_before = !t.password.is_empty();
    }
    Ok(st)
}

/// What is written to disk. Passwords are left out, except ones an older version already
/// wrote there that couldn't be moved to the Keychain yet.
pub fn disk_json(state: &SavedState) -> Result<String, String> {
    let hide = |t: &Task| !t.password.is_empty() && !t.plain_before;
    if crate::vault::SUPPORTED && state.tasks.iter().any(hide) {
        let mut copy = state.clone();
        for t in copy.tasks.iter_mut().filter(|t| hide(t)) {
            t.password.clear();
        }
        return serde_json::to_string_pretty(&copy).map_err(|e| e.to_string());
    }
    serde_json::to_string_pretty(state).map_err(|e| e.to_string())
}

/// Only this account can read the list: it holds links and, off macOS, passwords.
fn keep_private(_p: &std::path::Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(_p, std::fs::Permissions::from_mode(0o600));
    }
}

/// Writes the list atomically (temporary file, then rename). Returns an error text on failure.
pub fn save_state(state: &SavedState) -> Result<(), String> {
    let dir = data_dir();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let s = disk_json(state)?;
    let tmp = dir.join("state.json.tmp");
    {
        use std::io::Write;
        let mut o = std::fs::OpenOptions::new();
        o.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
        o.open(&tmp).and_then(|mut f| f.write_all(s.as_bytes())).map_err(|e| e.to_string())?;
    }
    keep_private(&tmp);
    std::fs::rename(&tmp, dir.join("state.json")).map_err(|e| e.to_string())
}

#[cfg(test)]
mod state_tests {
    use super::*;

    #[test]
    fn old_saves_still_load_with_new_fields_defaulted() {
        // A save written before favourites, appearance and saved views existed.
        let mut old = serde_json::to_value(SavedState { next_id: 3, ..Default::default() }).unwrap();
        let s = old["settings"].as_object_mut().unwrap();
        for k in ["appearance", "sidebar_open", "compact", "reduce_motion", "onboarded", "saved_views"] {
            s.remove(k);
        }
        s.insert("dark_mode".into(), serde_json::Value::Bool(true));
        old.as_object_mut().unwrap().remove("activity");
        let st = parse_state(&old.to_string()).unwrap();
        assert_eq!(st.next_id, 3);
        assert_eq!(st.settings.appearance, Some(Appearance::Dark));
        assert!(st.settings.sidebar_open);
        assert!(st.activity.is_empty());
    }

    #[test]
    fn broken_save_is_an_error_not_an_empty_list() {
        assert!(parse_state("{ not json").is_err());
    }
}

pub fn fmt_bytes(b: u64) -> String {
    let b = b as f64;
    if b < 1024.0 {
        format!("{} B", b as u64)
    } else if b < 1024.0 * 1024.0 {
        format!("{:.1} KB", b / 1024.0)
    } else if b < 1024.0 * 1024.0 * 1024.0 {
        format!("{:.2} MB", b / 1024.0 / 1024.0)
    } else {
        format!("{:.2} GB", b / 1024.0 / 1024.0 / 1024.0)
    }
}

pub fn fmt_speed(bps: f64) -> String {
    if bps < 1.0 {
        "0 KB/s".into()
    } else if bps < 1024.0 * 1024.0 {
        format!("{:.0} KB/s", bps / 1024.0)
    } else {
        format!("{:.1} MB/s", bps / 1024.0 / 1024.0)
    }
}

pub fn fmt_duration(secs: f64) -> String {
    if !secs.is_finite() || secs < 0.0 {
        return "—".into();
    }
    let s = secs as u64;
    if s < 60 {
        format!("{} s", s)
    } else if s < 3600 {
        format!("{} min {} s", s / 60, s % 60)
    } else {
        format!("{} h {} min", s / 3600, (s % 3600) / 60)
    }
}

/// Monday = 0.
pub fn weekday_index(dt: &chrono::DateTime<chrono::Local>) -> usize {
    use chrono::Datelike;
    dt.weekday().num_days_from_monday() as usize
}

/// Whether `now` falls inside a daily window on an enabled day. A window whose end is
/// before its start runs past midnight.
pub fn in_window(days: &[bool; 7], from: (u32, u32), to: (u32, u32), now: &chrono::DateTime<chrono::Local>) -> bool {
    use chrono::Timelike;
    let m = now.hour() * 60 + now.minute();
    let f = from.0 * 60 + from.1;
    let t = to.0 * 60 + to.1;
    let day = weekday_index(now);
    if f == t {
        return days[day];
    }
    if f < t {
        days[day] && m >= f && m < t
    } else if m >= f {
        days[day]
    } else {
        days[(day + 6) % 7] && m < t
    }
}
