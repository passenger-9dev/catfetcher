//! Everyday helpers: numbered link patterns, disk-space check, zip extraction, creating
//! torrents, and a watched folder for .torrent files.

use crate::app::*;
use crate::features::ToastKind;
use crate::model::*;
use crate::torrent;
use crate::ui::{primary_button, Pal};
use egui::{vec2, Align, Align2, Layout, RichText};
use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::{Duration, Instant};

// ----- numbered links ----------------------------------------------------------------

pub const MAX_PATTERN_LINKS: usize = 1000;

/// The values of a pattern's inside: "01-20" or "a-f". None when it isn't a pattern.
fn pattern_values(inside: &str) -> Option<Vec<String>> {
    let (a, b) = inside.split_once('-')?;
    if !a.is_empty() && a.len() <= 9 && b.len() <= 9 && a.bytes().all(|c| c.is_ascii_digit()) && !b.is_empty() && b.bytes().all(|c| c.is_ascii_digit()) {
        let (x, y): (u64, u64) = (a.parse().ok()?, b.parse().ok()?);
        if x > y {
            return None;
        }
        let width = if a.len() > 1 && a.starts_with('0') { a.len() } else { 0 };
        // One more than allowed is enough for the caller to see it's too many.
        return Some((x..=y).take(MAX_PATTERN_LINKS + 1).map(|n| format!("{:0width$}", n)).collect());
    }
    let (x, y) = (a.as_bytes(), b.as_bytes());
    if x.len() == 1 && y.len() == 1 && x[0] <= y[0] && ((x[0].is_ascii_lowercase() && y[0].is_ascii_lowercase()) || (x[0].is_ascii_uppercase() && y[0].is_ascii_uppercase())) {
        return Some((x[0]..=y[0]).map(|c| (c as char).to_string()).collect());
    }
    None
}

/// "…/img[01-03].jpg" becomes three links. Err when it would make too many.
pub fn expand_pattern(link: &str) -> Result<Vec<String>, String> {
    if torrent::is_source(link) && link.trim().to_ascii_lowercase().starts_with("magnet:") {
        return Ok(vec![link.to_string()]);
    }
    let mut out = vec![String::new()];
    let mut rest = link;
    while let Some(open) = rest.find('[') {
        let values = rest[open..].find(']').and_then(|c| pattern_values(&rest[open + 1..open + c]).map(|v| (v, open + c + 1)));
        let (parts, next) = match values {
            Some((v, end)) => (v, end),
            None => (vec!["[".to_string()], open + 1),
        };
        if out.len() * parts.len() > MAX_PATTERN_LINKS {
            return Err(format!("That pattern makes more than {} links.", MAX_PATTERN_LINKS));
        }
        let before = &rest[..open];
        out = out.iter().flat_map(|o| parts.iter().map(move |v| format!("{}{}{}", o, before, v))).collect();
        rest = &rest[next..];
    }
    for o in &mut out {
        o.push_str(rest);
    }
    Ok(out)
}

pub fn is_pattern(link: &str) -> bool {
    expand_pattern(link).map(|v| v.len() > 1).unwrap_or(true)
}

/// Every link in a text, with patterns written out.
pub fn expand_links(text: &str) -> Result<Vec<String>, String> {
    let mut out: Vec<String> = Vec::new();
    let mut seen = HashSet::new();
    for l in extract_links(text) {
        for x in expand_pattern(&l)? {
            if seen.insert(x.clone()) {
                out.push(x);
            }
        }
    }
    Ok(out)
}

// ----- disk space --------------------------------------------------------------------

/// Room left over after a download, so the disk is never filled to the brim.
const SPARE: u64 = 50 * 1024 * 1024;

pub fn space_problem(need: u64, free: u64) -> Option<String> {
    (need > 0 && need.saturating_add(SPARE) > free)
        .then(|| format!("not enough disk space: {} needed, {} free", fmt_bytes(need), fmt_bytes(free)))
}

/// Checks the disk `folder` (which must exist) is on. Says nothing when it can't be read.
pub fn check_space(folder: &Path, need: u64) -> Result<(), String> {
    match fs4::available_space(folder) {
        Ok(free) => space_problem(need, free).map_or(Ok(()), Err),
        Err(_) => Ok(()),
    }
}

// ----- zip extraction ----------------------------------------------------------------

pub fn is_zip(path: &Path) -> bool {
    path.extension().map(|e| e.eq_ignore_ascii_case("zip")).unwrap_or(false)
}

/// Case-folded relative path for matching entries on case-insensitive filesystems (APFS, NTFS).
fn fold_path(p: &Path) -> PathBuf {
    p.components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s.to_string_lossy().to_lowercase()),
            _ => None,
        })
        .collect()
}

/// True when a symlink target is absolute, malformed, or walks above the extraction folder.
fn symlink_target_escapes(link: &Path, target: &str) -> bool {
    if target.is_empty() || target.contains('\0') || target.contains('\\') || target.starts_with('/') {
        return true;
    }
    let mut depth = link.parent().map(|d| d.components().count()).unwrap_or(0);
    for c in Path::new(target).components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                if depth == 0 {
                    return true;
                }
                depth -= 1;
            }
            Component::Normal(_) => depth += 1,
            Component::RootDir | Component::Prefix(_) => return true,
        }
    }
    false
}

/// Look through the zip before touching the disk: nothing may land outside its own folder,
/// not even through a link inside it. Returns the unpacked size.
pub fn inspect_zip(path: &Path) -> Result<u64, String> {
    use std::io::Read;
    const MAX_LINK_TARGET: usize = 4096;

    let f = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut z = zip::ZipArchive::new(f).map_err(|e| format!("this isn't a readable zip: {}", e))?;
    let mut size = 0u64;
    let mut entries: Vec<(PathBuf, PathBuf, bool)> = Vec::new();
    let mut links: HashSet<PathBuf> = HashSet::new();
    for i in 0..z.len() {
        let (p, folded, is_symlink, entry_size) = {
            let e = z.by_index_raw(i).map_err(|e| e.to_string())?;
            if e.encrypted() {
                return Err("this zip needs a password".into());
            }
            let name = e.name().map_err(|e| e.to_string())?.replace('\\', "/");
            let raw = PathBuf::from(&name);
            if name.contains('\0') || raw.components().any(|c| !matches!(c, Component::Normal(_) | Component::CurDir)) {
                return Err(format!("it holds an unsafe path ({})", name));
            }
            let p: PathBuf = raw.components().filter(|c| matches!(c, Component::Normal(_))).collect();
            let folded = fold_path(&p);
            (p, folded, e.is_symlink(), e.size())
        };
        if is_symlink {
            let mut e = z.by_index(i).map_err(|e| e.to_string())?;
            let mut buf = Vec::new();
            e.by_ref().take((MAX_LINK_TARGET + 1) as u64).read_to_end(&mut buf).map_err(|e| e.to_string())?;
            let target = (buf.len() <= MAX_LINK_TARGET).then(|| std::str::from_utf8(&buf).ok()).flatten();
            if target.map(|t| symlink_target_escapes(&p, t)).unwrap_or(true) {
                return Err(format!("it holds an unsafe link ({})", p.display()));
            }
            links.insert(folded.clone());
        }
        size = size.saturating_add(entry_size);
        entries.push((p, folded, is_symlink));
    }
    for (n, folded, is_symlink) in &entries {
        let collides = !*is_symlink && links.contains(folded);
        if collides || folded.ancestors().skip(1).any(|a| links.contains(a)) {
            return Err(format!("it holds an unsafe link ({})", n.display()));
        }
    }
    Ok(size)
}

/// Unpack into a new folder beside the zip and return that folder. The zip is kept.
pub fn extract_zip(path: &Path) -> Result<PathBuf, String> {
    let size = inspect_zip(path)?;
    let parent = path.parent().ok_or("the zip has no folder")?;
    check_space(parent, size)?;
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("Extracted");
    let out = crate::engine::unique_path(parent, stem);
    std::fs::create_dir(&out).map_err(|e| e.to_string())?;
    let done = unpack(path, &out);
    if let Err(e) = done {
        // Only ever the folder just made here.
        let _ = std::fs::remove_dir_all(&out);
        return Err(e);
    }
    Ok(out)
}

/// The Mac's own unpacker, which keeps apps working (permissions, links, signatures).
#[cfg(target_os = "macos")]
fn unpack(path: &Path, out: &Path) -> Result<(), String> {
    let r = std::process::Command::new("/usr/bin/ditto").args(["-x", "-k"]).arg(path).arg(out).output().map_err(|e| e.to_string())?;
    if r.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&r.stderr).trim().to_string())
    }
}

#[cfg(not(target_os = "macos"))]
fn unpack(path: &Path, out: &Path) -> Result<(), String> {
    let f = std::fs::File::open(path).map_err(|e| e.to_string())?;
    zip::ZipArchive::new(f).map_err(|e| e.to_string())?.extract(out).map_err(|e| e.to_string())
}

// ----- state -------------------------------------------------------------------------

pub struct CreateTorrent {
    pub path: String,
    pub trackers: String,
    pub share: bool,
    pub error: String,
    busy: Option<Receiver<Made>>,
}

type Made = Result<(Vec<u8>, torrent::Meta), String>;

impl CreateTorrent {
    pub fn new(path: PathBuf) -> Self {
        CreateTorrent { path: path.display().to_string(), trackers: String::new(), share: false, error: String::new(), busy: None }
    }
}

pub struct Extras {
    tx: Sender<(u64, Result<PathBuf, String>)>,
    rx: Receiver<(u64, Result<PathBuf, String>)>,
    pub unpacking: HashSet<u64>,
    pub create: Option<CreateTorrent>,
    last_watch: Instant,
}

impl Default for Extras {
    fn default() -> Self {
        let (tx, rx) = channel();
        Extras { tx, rx, unpacking: HashSet::new(), create: None, last_watch: Instant::now() }
    }
}

pub fn parse_trackers(text: &str) -> Result<Vec<String>, String> {
    let mut out: Vec<String> = Vec::new();
    for t in text.split_whitespace() {
        let l = t.to_ascii_lowercase();
        if !["http://", "https://", "udp://"].iter().any(|p| l.starts_with(p)) {
            return Err(format!("\"{}\" isn't a tracker address (http, https or udp).", t));
        }
        if !out.iter().any(|x| x == t) {
            out.push(t.to_string());
        }
    }
    Ok(out)
}

/// Hidden files (.DS_Store and the like) inside a folder, which a torrent would include.
pub fn hidden_files(path: &Path) -> usize {
    fn walk(p: &Path, depth: usize, n: &mut usize) {
        let Ok(rd) = std::fs::read_dir(p) else { return };
        for e in rd.flatten() {
            let hidden = e.file_name().to_string_lossy().starts_with('.');
            match e.file_type() {
                Ok(t) if t.is_dir() && depth < 32 => walk(&e.path(), depth + 1, n),
                Ok(t) if t.is_file() && hidden => *n += 1,
                _ => {}
            }
        }
    }
    let mut n = 0;
    if path.is_dir() {
        walk(path, 0, &mut n);
    }
    n
}

impl App {
    pub fn extras_tick(&mut self) {
        while let Ok((id, res)) = self.extras.rx.try_recv() {
            self.extras.unpacking.remove(&id);
            match res {
                Ok(p) => {
                    self.log_msg(id, format!("extracted to {}", p.display()));
                    self.toast(ToastKind::Success, format!("Extracted to {}", p.display()));
                }
                Err(e) => {
                    self.log_msg(id, format!("could not extract: {}", e));
                    self.toast(ToastKind::Error, format!("Couldn't extract the zip: {}", e));
                }
            }
        }
        if self.screenshot.is_none() && self.extras.last_watch.elapsed() > Duration::from_secs(5) {
            self.extras.last_watch = Instant::now();
            self.scan_watch_folder();
        }
    }

    pub fn extract_task(&mut self, id: u64) {
        let Some(path) = self.task(id).map(|t| t.final_path()) else { return };
        if !is_zip(&path) || !self.extras.unpacking.insert(id) {
            return;
        }
        let tx = self.extras.tx.clone();
        std::thread::spawn(move || {
            let _ = tx.send((id, extract_zip(&path)));
        });
    }

    /// What the person asked to happen to this file once it's here.
    pub fn after_finish(&mut self, id: u64) {
        let Some(t) = self.task(id).cloned() else { return };
        if self.st.settings.auto_extract && is_zip(&t.final_path()) {
            self.extract_task(id);
        }
        if t.open_when_done && self.screenshot.is_none() {
            open_file(&t.final_path());
        }
    }

    /// New .torrent files in the watched folder join the list. Files already there when
    /// watching starts are left alone, and no file is ever moved or deleted.
    pub fn scan_watch_folder(&mut self) -> usize {
        let s = &self.st.settings;
        if !s.bt_watch || s.bt_watch_folder.trim().is_empty() {
            if !self.st.settings.bt_watch_for.is_empty() {
                self.st.settings.bt_watch_for.clear();
                self.st.settings.bt_watch_seen.clear();
                self.mark_dirty();
            }
            return 0;
        }
        let folder = s.bt_watch_folder.trim().to_string();
        let Ok(rd) = std::fs::read_dir(expand_home(&folder)) else { return 0 };
        let mut here: Vec<PathBuf> =
            rd.flatten().map(|e| e.path()).filter(|p| p.is_file() && p.extension().map(|e| e.eq_ignore_ascii_case("torrent")).unwrap_or(false)).collect();
        here.sort();
        let name = |p: &Path| p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        if s.bt_watch_for != folder {
            self.st.settings.bt_watch_for = folder;
            self.st.settings.bt_watch_seen = here.iter().map(|p| name(p)).collect();
            self.mark_dirty();
            return 0;
        }
        // Forget files that are gone, so the same name can be used again later.
        let names: HashSet<String> = here.iter().map(|p| name(p)).collect();
        let before = self.st.settings.bt_watch_seen.len();
        self.st.settings.bt_watch_seen.retain(|n| names.contains(n));
        let mut changed = self.st.settings.bt_watch_seen.len() != before;
        let mut added = 0;
        for p in here {
            let n = name(&p);
            if self.st.settings.bt_watch_seen.contains(&n) || std::fs::metadata(&p).map(|m| m.len() > 20_000_000).unwrap_or(true) {
                continue;
            }
            let Ok(bytes) = std::fs::read(&p) else { continue };
            // A file still being written doesn't read as a torrent yet: try again next time.
            let Ok(meta) = torrent::parse(&bytes) else { continue };
            self.st.settings.bt_watch_seen.push(n);
            changed = true;
            if self.st.tasks.iter().any(|t| t.torrent.as_ref().map(|x| x.hash == meta.hash).unwrap_or(false)) {
                continue;
            }
            let a = crate::torrentui::AddTorrent {
                wanted: vec![true; meta.files.len()],
                folder: self.st.settings.download_folder.clone(),
                meta,
                bytes,
                start: true,
                error: String::new(),
            };
            match self.add_torrent_task(&a) {
                Ok(_) => added += 1,
                Err(e) => self.toast(ToastKind::Error, e),
            }
        }
        if changed {
            self.mark_dirty();
        }
        if added > 0 {
            self.toast(ToastKind::Info, format!("{} torrent{} added from the watched folder", added, if added == 1 { "" } else { "s" }));
        }
        added
    }

    pub fn open_create_torrent(&mut self, folder: bool) {
        let d = rfd::FileDialog::new();
        if let Some(p) = if folder { d.pick_folder() } else { d.pick_file() } {
            self.extras.create = Some(CreateTorrent::new(p));
        }
    }

    /// Put something of the person's own in the list as a torrent they share.
    pub fn share_created(&mut self, source: &Path, bytes: &[u8], meta: &torrent::Meta, trackers: &[String]) -> Result<u64, String> {
        if self.st.tasks.iter().any(|t| t.torrent.as_ref().map(|x| x.hash == meta.hash).unwrap_or(false)) {
            return Err("This torrent is already in your list.".into());
        }
        if self.screenshot.is_none() {
            torrent::save_torrent(&torrent::saved_path(&meta.hash), bytes)?;
        }
        let out = if meta.multi { Some(source) } else { source.parent() }.ok_or("the file has no folder")?;
        let id = self.st.next_id;
        self.st.next_id += 1;
        let mut t = Task::new(id, meta.magnet_with(trackers), out.display().to_string());
        t.name = meta.name.clone();
        t.total = meta.files.iter().map(|f| f.len).sum();
        t.downloaded = t.total;
        t.status = Status::Seeding;
        t.completed = Some(chrono::Local::now().timestamp());
        t.tags = self.auto_tags(&meta.name);
        t.torrent = Some(TorrentInfo {
            hash: meta.hash.clone(),
            out_folder: out.display().to_string(),
            multi: meta.multi,
            files: meta.files.iter().map(|f| TorrentFile { path: f.path.clone(), len: f.len, wanted: true }).collect(),
            uploaded: 0,
        });
        self.push_activity(ActivityKind::Added, format!("Sharing {}", t.name), Some(id));
        self.st.tasks.push(t);
        self.mark_dirty();
        Ok(id)
    }

    pub fn create_torrent_window(&mut self, ctx: &egui::Context, p: &Pal) {
        let Some(mut c) = self.extras.create.take() else { return };
        // The pieces are ready: save the file and, if asked, start sharing.
        let ready = c.busy.as_ref().and_then(|rx| rx.try_recv().ok());
        if let Some(res) = ready {
            c.busy = None;
            match res {
                Err(e) => c.error = e,
                Ok((bytes, meta)) => {
                    let to = rfd::FileDialog::new().set_file_name(format!("{}.torrent", meta.name)).add_filter("Torrent", &["torrent"]).save_file();
                    if let Some(to) = to {
                        let trackers = parse_trackers(&c.trackers).unwrap_or_default();
                        let saved = std::fs::write(&to, &bytes).map_err(|e| format!("Couldn't save the torrent: {}", e));
                        let shared = if c.share && saved.is_ok() { self.share_created(Path::new(&c.path), &bytes, &meta, &trackers).map(|_| ()) } else { Ok(()) };
                        match saved.and(shared) {
                            Ok(()) => {
                                self.toast(ToastKind::Success, format!("Saved {}", to.display()));
                                return;
                            }
                            Err(e) => c.error = e,
                        }
                    }
                }
            }
        }
        let (mut open, mut cancel, mut go) = (true, false, false);
        let busy = c.busy.is_some();
        egui::Window::new("Create Torrent")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .default_width(460.0)
            .anchor(Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .show(ctx, |ui| {
                ui.add(egui::Label::new(RichText::new(&c.path).color(p.sub)).wrap());
                let hidden_id = egui::Id::NULL.with(("hidden_files", &c.path));
                let hidden = ui.data(|d| d.get_temp::<usize>(hidden_id)).unwrap_or_else(|| {
                    let n = hidden_files(Path::new(&c.path));
                    ui.data_mut(|d| d.insert_temp(hidden_id, n));
                    n
                });
                if hidden > 0 {
                    ui.colored_label(p.warning, format!("This folder has {} hidden file{} that will be included.", hidden, if hidden == 1 { "" } else { "s" }));
                }
                ui.label("Trackers, one per line (optional):");
                ui.add(egui::TextEdit::multiline(&mut c.trackers).desired_rows(3).desired_width(f32::INFINITY).hint_text("udp://tracker.example.org:1337/announce"));
                ui.checkbox(&mut c.share, "Start sharing it now");
                ui.label(RichText::new("Anyone with the torrent or its link can download what you share.").small().weak());
                if !c.error.is_empty() {
                    ui.colored_label(p.danger, &c.error);
                }
                ui.allocate_ui_with_layout(vec2(ui.available_width(), 30.0), Layout::right_to_left(Align::Center), |ui| {
                    if ui.add_enabled(!busy, primary_button("Create…", p)).clicked() {
                        go = true;
                    }
                    if ui.add(egui::Button::new("Cancel").min_size(vec2(80.0, 28.0))).clicked() {
                        cancel = true;
                    }
                    if busy {
                        ui.spinner();
                        ui.label(RichText::new("Reading the files…").color(p.sub));
                    }
                });
            });
        if go {
            match parse_trackers(&c.trackers) {
                Err(e) => c.error = e,
                Ok(trackers) => {
                    c.error.clear();
                    let (tx, rx) = channel();
                    let path = PathBuf::from(&c.path);
                    let ctx = ctx.clone();
                    std::thread::spawn(move || {
                        let _ = tx.send(torrent::create(&path, trackers));
                        ctx.request_repaint();
                    });
                    c.busy = Some(rx);
                }
            }
        }
        if open && !cancel {
            self.extras.create = Some(c);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::torrent::tests as bt;
    use std::io::Write;

    fn app() -> App {
        let mut a = App::new(Some(PathBuf::from("/nonexistent/never-written.png")));
        a.st.tasks.clear();
        a
    }

    #[test]
    fn patterns_write_out_links() {
        let e = |s: &str| expand_pattern(s).unwrap();
        assert_eq!(e("https://a.com/i[08-11].jpg"), ["https://a.com/i08.jpg", "https://a.com/i09.jpg", "https://a.com/i10.jpg", "https://a.com/i11.jpg"]);
        assert_eq!(e("https://a.com/[a-b]/[1-2].z").len(), 4);
        assert_eq!(e("https://a.com/[a-b]/[1-2].z")[3], "https://a.com/b/2.z");
        // Not patterns: kept as they are.
        for s in ["https://a.com/x.zip", "https://a.com/[old].zip", "https://a.com/[9-1].zip", "http://[::1]/x.zip", "https://a.com/[1-"] {
            assert_eq!(e(s), [s]);
        }
        assert!(expand_pattern("https://a.com/[1-999999999].z").is_err());
        assert!(expand_pattern("https://a.com/[1-100]/[1-100].z").is_err());
        assert_eq!(expand_links("https://a.com/[1-2] https://a.com/1").unwrap(), ["https://a.com/1", "https://a.com/2"]);
    }

    #[test]
    fn a_pattern_becomes_separate_downloads() {
        let mut a = app();
        let mut f = a.blank_form("https://a.com/p[1-3].zip".into());
        f.start = StartMode::Manually;
        f.open_when_done = true;
        assert!(a.apply_form(f));
        assert_eq!(a.st.tasks.len(), 3);
        assert!(a.st.tasks.iter().all(|t| t.status == Status::Paused && t.open_when_done));
        let f = a.blank_form("https://a.com/[1-5000].zip".into());
        assert!(!a.apply_form(f));
        assert!(a.form.as_ref().unwrap().error.contains("1000"));
    }

    #[test]
    fn replacing_a_link_keeps_progress_only_when_asked() {
        let mut a = app();
        let mut t = Task::new(1, "https://old.com/f.zip".into(), "~/Downloads".into());
        t.status = Status::Failed;
        t.name = "f.zip".into();
        t.total = 100;
        t.downloaded = 40;
        t.ranges = true;
        t.segments = vec![Segment { start: 0, end: 100, done: 40 }];
        a.st.tasks.push(t);
        let mut f = a.form_for_task(1).unwrap();
        f.urls = "https://new.com/f.zip?token=2".into();
        assert!(f.keep_progress);
        assert!(a.apply_form(f));
        let t = a.task(1).unwrap();
        assert!(t.url.contains("new.com") && t.downloaded == 40 && t.segments.len() == 1);
        let mut f = a.form_for_task(1).unwrap();
        f.urls = "https://third.com/f.zip".into();
        f.keep_progress = false;
        a.apply_form(f);
        assert!(a.task(1).unwrap().downloaded == 0 && a.task(1).unwrap().segments.is_empty());
    }

    #[test]
    fn disk_space_is_checked() {
        assert!(space_problem(10, 1 << 40).is_none() && space_problem(0, 0).is_none());
        assert!(space_problem(1 << 30, 1 << 20).unwrap().contains("not enough disk space"));
        assert!(space_problem(u64::MAX, 5).is_some());
        assert!(check_space(&std::env::temp_dir(), 1).is_ok());
        assert!(check_space(&std::env::temp_dir(), u64::MAX / 2).is_err());
    }

    fn make_zip(path: &Path, entries: &[(&str, &str)], link: Option<(&str, &str)>) {
        let mut z = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
        let o = zip::write::SimpleFileOptions::default();
        if let Some((n, to)) = link {
            z.add_symlink(n, to, o).unwrap();
        }
        for (n, body) in entries {
            z.start_file(*n, o).unwrap();
            z.write_all(body.as_bytes()).unwrap();
        }
        z.finish().unwrap();
    }

    #[test]
    fn zips_unpack_safely() {
        let d = bt::temp("zip");
        let good = d.join("Pack.zip");
        make_zip(&good, &[("a.txt", "one"), ("sub/b.txt", "two")], None);
        let out = extract_zip(&good).unwrap();
        assert_eq!(out, d.join("Pack"));
        assert_eq!(std::fs::read_to_string(out.join("sub/b.txt")).unwrap(), "two");
        assert!(good.exists());
        // Again: a new folder, nothing overwritten.
        assert_eq!(extract_zip(&good).unwrap(), d.join("Pack (1)"));
        // Escapes are refused before anything is written.
        let before = std::fs::read_dir(&d).unwrap().count();
        let evil = d.join("evil.zip");
        make_zip(&evil, &[("../escaped.txt", "x")], None);
        assert!(extract_zip(&evil).is_err());
        make_zip(&evil, &[("out/x.txt", "x")], Some(("out", "/tmp")));
        assert!(extract_zip(&evil).unwrap_err().contains("unsafe link"));
        // Mixed-case symlink traversal (case-insensitive APFS bypass) is refused even for relative targets.
        make_zip(&evil, &[("out/payload.txt", "x")], Some(("Out", "/tmp")));
        assert!(extract_zip(&evil).unwrap_err().contains("unsafe link"));
        make_zip(&evil, &[("out/payload.txt", "x")], Some(("Out", "sub")));
        assert!(extract_zip(&evil).unwrap_err().contains("unsafe link"));
        // Mixed-case file colliding with a symlink path is refused.
        make_zip(&evil, &[("link", "x")], Some(("Link", "a.txt")));
        assert!(extract_zip(&evil).unwrap_err().contains("unsafe link"));
        // Standalone symlinks pointing outside the extraction folder are refused.
        make_zip(&evil, &[], Some(("escape", "../outside")));
        assert!(extract_zip(&evil).unwrap_err().contains("unsafe link"));
        make_zip(&evil, &[], Some(("abs", "/etc/passwd")));
        assert!(extract_zip(&evil).unwrap_err().contains("unsafe link"));
        // Internal relative symlinks (such as inside macOS .app frameworks) remain allowed.
        let bundle = d.join("app.zip");
        make_zip(
            &bundle,
            &[("App.app/Frameworks/F.framework/Versions/A/F", "bin")],
            Some(("App.app/Frameworks/F.framework/Versions/Current", "A")),
        );
        assert!(inspect_zip(&bundle).is_ok());
        let _ = std::fs::remove_file(&bundle);
        std::fs::write(&evil, "not a zip").unwrap();
        assert!(extract_zip(&evil).is_err());
        assert_eq!(std::fs::read_dir(&d).unwrap().count(), before + 1);
        assert!(!d.parent().unwrap().join("escaped.txt").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn finished_zip_is_extracted_when_asked() {
        let d = bt::temp("autozip");
        make_zip(&d.join("P.zip"), &[("a.txt", "one")], None);
        let mut a = app();
        let mut t = Task::new(1, "https://a.com/P.zip".into(), d.display().to_string());
        t.name = "P.zip".into();
        t.status = Status::Finished;
        a.st.tasks.push(t);
        a.after_finish(1);
        assert!(a.extras.unpacking.is_empty(), "off unless turned on");
        a.st.settings.auto_extract = true;
        a.after_finish(1);
        bt::wait("extraction", || {
            a.extras_tick();
            a.extras.unpacking.is_empty().then_some(())
        });
        assert!(d.join("P/a.txt").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn created_torrents_can_be_downloaded_by_someone_else() {
        let d = bt::temp("create");
        let file = d.join("mine.bin");
        let body = bt::data(400_000, 5);
        std::fs::write(&file, &body).unwrap();
        let tr = parse_trackers("udp://t.example:1/announce\nudp://t.example:1/announce").unwrap();
        assert_eq!(tr.len(), 1);
        assert!(parse_trackers("example.com").is_err());
        let (bytes, meta) = torrent::create(&file, tr.clone()).unwrap();
        assert!(meta.name == "mine.bin" && !meta.multi);
        assert!(meta.magnet_with(&tr).contains("&tr=udp%3A%2F%2Ft.example"));
        let mut a = app();
        let id = a.share_created(&file, &bytes, &meta, &[]).unwrap();
        assert_eq!(a.task(id).unwrap().final_path(), file);
        assert!(a.share_created(&file, &bytes, &meta, &[]).is_err());
        // Share it, and fetch it from a second client.
        let kept = d.join("k.torrent");
        std::fs::write(&kept, &bytes).unwrap();
        let hub = bt::local_hub();
        let mut s = bt::spec(1, "", kept.clone(), &d);
        s.out_folder = Some(d.clone());
        s.seed = true;
        s.seed_only = true;
        let sj = torrent::spawn(s, hub.clone(), channel().0);
        bt::wait("sharing", || sj.seeding.load(std::sync::atomic::Ordering::Relaxed).then_some(()));
        let mut c = bt::spec(2, "", kept, &d.join("dl"));
        c.peers = vec![hub.addr().unwrap()];
        let cj = torrent::spawn(c, bt::local_hub(), channel().0);
        bt::wait("fetch", || cj.outcome.lock().unwrap().take());
        assert!(std::fs::read(d.join("dl/mine.bin")).unwrap() == body);
        sj.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        std::fs::write(d.join("dl/.DS_Store"), "x").unwrap();
        assert_eq!(hidden_files(&d.join("dl")), 1);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn watched_folder_takes_only_new_torrents() {
        let d = bt::temp("watch");
        let w = d.join("drop");
        std::fs::create_dir_all(&w).unwrap();
        let mk = |name: &str, seed: u32| {
            let f = d.join(name);
            std::fs::write(&f, bt::data(50_000, seed)).unwrap();
            torrent::create(&f, vec![]).unwrap().0
        };
        let (old, new) = (mk("old.bin", 1), mk("new.bin", 2));
        std::fs::write(w.join("old.torrent"), &old).unwrap();
        let mut a = app();
        assert_eq!(a.scan_watch_folder(), 0, "off by default");
        a.st.settings.bt_watch = true;
        a.st.settings.bt_watch_folder = w.display().to_string();
        assert_eq!(a.scan_watch_folder(), 0, "files already there are left alone");
        // Half-written first, complete later.
        std::fs::write(w.join("new.torrent"), &new[..new.len() / 2]).unwrap();
        assert_eq!(a.scan_watch_folder(), 0);
        std::fs::write(w.join("new.torrent"), &new).unwrap();
        assert_eq!(a.scan_watch_folder(), 1);
        assert_eq!(a.st.tasks.len(), 1);
        // Removed from the list: it doesn't come back by itself. The file is untouched.
        a.st.tasks.clear();
        assert_eq!(a.scan_watch_folder(), 0);
        assert!(std::fs::read(w.join("new.torrent")).unwrap() == new);
        let _ = std::fs::remove_dir_all(&d);
    }
}
