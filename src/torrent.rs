//! BitTorrent: one shared session (DHT, trackers, peers) and a driver per torrent that reports
//! through the same `Job` the link downloads use, so queue, pause, retry and undo all apply.

use crate::engine::{Job, LogSender, Outcome};
use crate::model::{data_dir, sanitize};
use librqbit::limits::LimitsConfig;
use librqbit::{AddTorrent, AddTorrentOptions, AddTorrentResponse, ListenerOptions, Magnet, Session, SessionOptions, TorrentStatsState};
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::num::NonZeroU32;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Clone, Debug)]
pub struct HubOptions {
    pub port: u16,
    pub dht: bool,
    pub local_discovery: bool,
    pub upnp: bool,
    /// Only this computer (tests).
    pub loopback: bool,
    pub peer_limit: usize,
}

/// The shared session, started the first time a torrent needs it.
pub struct Hub {
    rt: tokio::runtime::Runtime,
    opts: HubOptions,
    session: tokio::sync::Mutex<Option<Arc<Session>>>,
    ready: std::sync::Mutex<Option<Arc<Session>>>,
}

fn bps(v: u64) -> Option<NonZeroU32> {
    NonZeroU32::new(v.min(u32::MAX as u64) as u32)
}

impl Hub {
    pub fn new(opts: HubOptions) -> Result<Arc<Hub>, String> {
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(4).enable_all().build().map_err(|e| e.to_string())?;
        Ok(Arc::new(Hub { rt, opts, session: tokio::sync::Mutex::new(None), ready: std::sync::Mutex::new(None) }))
    }

    async fn start(&self, port: u16) -> Result<Arc<Session>, String> {
        let o = &self.opts;
        let addr: SocketAddr = if o.loopback { (Ipv4Addr::LOCALHOST, port).into() } else { (Ipv6Addr::UNSPECIFIED, port).into() };
        // DHT state isn't written to disk, so nothing is left outside the app's own folder.
        let dht = librqbit::DhtSessionConfig { bootstrap_addrs: None, port: None, persistence: None };
        Session::new_with_opts(
            data_dir().join("torrents"),
            SessionOptions {
                dht: o.dht.then_some(dht),
                listen: Some(ListenerOptions { listen_addr: addr, enable_upnp_port_forwarding: o.upnp, ..Default::default() }),
                disable_local_service_discovery: !o.local_discovery,
                peer_limit: Some(o.peer_limit),
                ..Default::default()
            },
        )
        .await
        .map_err(|e| format!("{:#}", e))
    }

    async fn session(&self) -> Result<Arc<Session>, String> {
        let mut g = self.session.lock().await;
        if let Some(s) = g.as_ref() {
            return Ok(s.clone());
        }
        // If the usual port is taken, any free one will do.
        let s = match self.start(self.opts.port).await {
            Ok(s) => s,
            Err(_) => self.start(0).await?,
        };
        *self.ready.lock().unwrap() = Some(s.clone());
        *g = Some(s.clone());
        Ok(s)
    }

    /// Shared limits for all torrents, in bytes per second (0 = unlimited).
    pub fn set_limits(&self, down: u64, up: u64) {
        if let Some(s) = self.ready.lock().unwrap().as_ref() {
            if s.ratelimits.get_download_bps() != bps(down) {
                s.ratelimits.set_download_bps(bps(down));
            }
            if s.ratelimits.get_upload_bps() != bps(up) {
                s.ratelimits.set_upload_bps(bps(up));
            }
        }
    }

    #[cfg(test)]
    pub fn addr(&self) -> Option<SocketAddr> {
        self.ready.lock().unwrap().as_ref().and_then(|s| s.listen_addr())
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct MetaFile {
    pub path: String,
    pub len: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Meta {
    pub hash: String,
    pub name: String,
    pub files: Vec<MetaFile>,
    /// True when the torrent makes a folder of files.
    pub multi: bool,
}

impl Meta {
    pub fn magnet(&self) -> String {
        format!("magnet:?xt=urn:btih:{}&dn={}", self.hash, percent_encode(&self.name))
    }
}

impl Meta {
    /// A magnet link that also names the trackers (for torrents made here: other people's
    /// trackers can hold private keys, so those are never copied into links).
    pub fn magnet_with(&self, trackers: &[String]) -> String {
        let tr: String = trackers.iter().map(|t| format!("&tr={}", percent_encode(t))).collect();
        format!("{}{}", self.magnet(), tr)
    }
}

/// Make a torrent of a file or folder: its contents and description.
pub fn create(path: &Path, trackers: Vec<String>) -> Result<(Vec<u8>, Meta), String> {
    fn size(p: &Path, depth: usize) -> u64 {
        match std::fs::symlink_metadata(p) {
            Ok(m) if m.is_file() => m.len(),
            Ok(m) if m.is_dir() && depth < 64 => std::fs::read_dir(p).map(|r| r.flatten().map(|e| size(&e.path(), depth + 1)).sum()).unwrap_or(0),
            _ => 0,
        }
    }
    if path.to_str().is_none() {
        return Err("that name can't be used in a torrent".into());
    }
    let total = size(path, 0);
    if total == 0 {
        return Err("there's nothing in it to share".into());
    }
    // About 1,500 pieces, between 16 KB and 16 MB each.
    let piece = (total / 1500).clamp(16 << 10, 16 << 20).next_power_of_two() as u32;
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().map_err(|e| e.to_string())?;
    let bytes = rt.block_on(async {
        let sp = librqbit::spawn_utils::BlockingSpawner::new(1);
        let o = librqbit::CreateTorrentOptions { piece_length: Some(piece), trackers, ..Default::default() };
        let t = librqbit::create_torrent(path, o, &sp).await.map_err(|e| format!("{:#}", e))?;
        t.as_bytes().map(|b| b.to_vec()).map_err(|e| format!("{:#}", e))
    })?;
    let meta = parse(&bytes)?;
    Ok((bytes, meta))
}

fn percent_encode(s: &str) -> String {
    s.bytes()
        .map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{:02X}", b) })
        .collect()
}

/// Read a .torrent file's contents. Paths that would leave the download folder are refused.
pub fn parse(bytes: &[u8]) -> Result<Meta, String> {
    let t = librqbit::torrent_from_bytes(bytes).map_err(|_| "This isn't a valid torrent file".to_string())?;
    let hash = t.info_hash.as_string();
    let multi = t.info.data.files.is_some();
    let info = t.info.data.validate().map_err(|e| format!("This torrent file can't be used: {}", e))?;
    let name = info.name().map(|n| sanitize(&n)).unwrap_or_else(|| format!("torrent-{}", &hash[..8]));
    let mut files = Vec::new();
    for f in info.iter_file_details() {
        let path = f.filename.to_pathbuf();
        if path.components().any(|c| !matches!(c, Component::Normal(_))) {
            return Err("This torrent has unsafe file paths, so it was refused".into());
        }
        files.push(MetaFile { path: path.to_string_lossy().into_owned(), len: f.len });
    }
    Ok(Meta { hash, name, files, multi })
}

pub fn is_source(url: &str) -> bool {
    let l = url.trim().to_ascii_lowercase();
    if l.starts_with("magnet:?") {
        return true;
    }
    (l.starts_with("http://") || l.starts_with("https://")) && l.split(['?', '#']).next().unwrap_or("").ends_with(".torrent")
}

/// The identifying hash inside a magnet link, when it has a usable one.
pub fn magnet_hash(url: &str) -> Option<String> {
    Magnet::parse(url).ok()?.as_id20().map(|h| h.as_string())
}

/// Peer addresses written into a magnet link (`x.pe=`).
fn magnet_peers(url: &str) -> Vec<SocketAddr> {
    url.split(['?', '&']).filter_map(|p| p.strip_prefix("x.pe=")).filter_map(|a| crate::model::percent_decode(a).parse().ok()).collect()
}

pub fn saved_path(hash: &str) -> PathBuf {
    data_dir().join("torrents").join(format!("{}.torrent", hash))
}

pub fn save_torrent(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
    }
    std::fs::write(path, bytes).map_err(|e| e.to_string())
}

/// Where a new torrent's files go, without landing on anything already there.
pub fn choose_out_folder(folder: &Path, meta: &Meta) -> PathBuf {
    if meta.multi {
        crate::engine::unique_path(folder, &meta.name)
    } else if folder.join(&meta.files[0].path).exists() {
        crate::engine::unique_path(folder, &format!("{} (torrent)", meta.name))
    } else {
        folder.to_path_buf()
    }
}

/// Delete exactly the files a torrent made, then any of its folders left empty.
pub fn remove_files(out: &Path, multi: bool, files: &[String]) {
    let mut dirs: Vec<PathBuf> = Vec::new();
    for f in files {
        let rel = Path::new(f);
        if rel.components().any(|c| !matches!(c, Component::Normal(_))) {
            continue;
        }
        let full = out.join(rel);
        let _ = std::fs::remove_file(&full);
        let mut d = full.parent();
        while let Some(x) = d {
            if x == out || !x.starts_with(out) {
                break;
            }
            dirs.push(x.to_path_buf());
            d = x.parent();
        }
    }
    dirs.sort_by_key(|d| std::cmp::Reverse(d.components().count()));
    dirs.dedup();
    for d in dirs {
        let _ = std::fs::remove_dir(d); // only succeeds when empty
    }
    if multi {
        let _ = std::fs::remove_dir(out);
    }
}

/// What the driver reports while it runs.
#[derive(Clone, Debug, Default)]
pub struct Live {
    pub meta: Option<Meta>,
    pub out_folder: Option<PathBuf>,
    pub peers: usize,
    pub down_bps: u64,
    pub up_bps: u64,
    /// Received from peers in this run (not counting data already on disk).
    pub fetched: u64,
    /// Sent to peers in this run.
    pub uploaded: u64,
    pub file_done: Vec<u64>,
    /// Per-torrent download limit currently applied to librqbit (0 = unlimited).
    pub down_limit: u64,
}

#[derive(Clone)]
pub struct Spec {
    pub id: u64,
    pub source: String,
    /// Where the .torrent contents are (or will be) kept; empty until the hash is known.
    pub saved: Option<PathBuf>,
    pub folder: PathBuf,
    pub out_folder: Option<PathBuf>,
    pub wanted: Option<Vec<usize>>,
    pub uploaded_before: u64,
    pub seed: bool,
    /// Stop seeding at this upload ÷ size; 0 = never.
    pub seed_ratio: f32,
    /// Only share finished files; never fetch missing ones again.
    pub seed_only: bool,
    pub down_limit: u64,
    pub peers: Vec<SocketAddr>,
}

pub fn spawn(spec: Spec, hub: Arc<Hub>, log: LogSender) -> Arc<Job> {
    let job = Job::new(0, 0, true, Vec::new(), String::new(), "Connecting");
    job.limiter.set_rate(spec.down_limit);
    let j = job.clone();
    std::thread::spawn(move || {
        let id = spec.id;
        let fallback_out = spec.out_folder.clone();
        let fallback_saved = spec.saved.clone();
        let res = hub.rt.block_on(drive(spec, &hub, &j, &log));
        let out = res.unwrap_or_else(|(msg, retry)| {
            let _ = log.send((id, format!("error: {}", msg)));
            Outcome::Failed { msg, retry }
        });
        j.active_threads.store(0, Ordering::Relaxed);
        let delete = {
            let mut outcome = j.outcome.lock().unwrap();
            *outcome = Some(out);
            j.delete_files.load(Ordering::Acquire)
        };
        if delete {
            let live = j.torrent.lock().unwrap().clone();
            let target = match (live.out_folder, live.meta) {
                (Some(dir), Some(meta)) => Some((dir, meta)),
                _ => fallback_out.and_then(|dir| {
                    let bytes = fallback_saved.as_ref().and_then(|p| std::fs::read(p).ok())?;
                    let meta = parse(&bytes).ok()?;
                    Some((dir, meta))
                }),
            };
            if let Some((dir, meta)) = target {
                let names: Vec<String> = meta.files.iter().map(|f| f.path.clone()).collect();
                remove_files(&dir, meta.multi, &names);
            }
        }
    });
    job
}

async fn until_stopped(job: &Job) {
    while !job.stop.load(Ordering::Relaxed) {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

type DriveResult = Result<Outcome, (String, bool)>;

async fn drive(spec: Spec, hub: &Hub, job: &Arc<Job>, log: &LogSender) -> DriveResult {
    let id = spec.id;
    let session = hub.session().await.map_err(|e| (format!("torrents couldn't start: {}", e), true))?;
    let mut peers = spec.peers.clone();
    peers.extend(magnet_peers(&spec.source));
    let trackers: Vec<String> = Magnet::parse(&spec.source).map(|m| m.trackers).unwrap_or_default();

    // 1. The torrent's description: kept from before, or fetched from peers / the web.
    let stored = spec.saved.as_ref().and_then(|p| std::fs::read(p).ok());
    let bytes = match stored {
        Some(b) => b,
        None => {
            *job.phase.lock().unwrap() = "Finding torrent details".into();
            let _ = log.send((id, "asking peers for the torrent's details".into()));
            let opts = AddTorrentOptions { list_only: true, initial_peers: Some(peers.clone()), ..Default::default() };
            let add = session.add_torrent(AddTorrent::from_url(spec.source.as_str()), Some(opts));
            let res = tokio::select! {
                r = add => r,
                _ = until_stopped(job) => return Ok(Outcome::Stopped),
                _ = tokio::time::sleep(Duration::from_secs(180)) => return Err(("nobody sharing this torrent was found yet".into(), true)),
            };
            match res {
                Ok(AddTorrentResponse::ListOnly(l)) => {
                    peers.extend(l.seen_peers.iter().copied());
                    l.torrent_bytes.to_vec()
                }
                Ok(AddTorrentResponse::AlreadyManaged(..)) => return Err(("this torrent is already in your list".into(), false)),
                Ok(_) => return Err(("the torrent's details couldn't be read".into(), false)),
                Err(e) => {
                    let msg = format!("{:#}", e);
                    let bad = msg.contains("not a valid") || msg.contains("infohash");
                    return Err((format!("torrent details: {}", msg), !bad));
                }
            }
        }
    };
    let meta = parse(&bytes).map_err(|e| (e, false))?;
    let keep = spec.saved.clone().unwrap_or_else(|| saved_path(&meta.hash));
    if !keep.exists() {
        save_torrent(&keep, &bytes).map_err(|e| (format!("couldn't keep the torrent's details: {}", e), false))?;
    }
    let out = spec.out_folder.clone().unwrap_or_else(|| choose_out_folder(&spec.folder, &meta));
    let mut wanted: Option<Vec<usize>> = spec
        .wanted
        .clone()
        .map(|w| w.into_iter().filter(|i| *i < meta.files.len()).collect::<Vec<_>>())
        .filter(|w| !w.is_empty() && w.len() < meta.files.len());
    let is_wanted = |i: usize| wanted.as_ref().map(|w| w.contains(&i)).unwrap_or(true);
    let size: u64 = meta.files.iter().enumerate().filter(|(i, _)| is_wanted(*i)).map(|(_, f)| f.len).sum();
    *job.name.lock().unwrap() = meta.name.clone();
    job.total.store(size, Ordering::Relaxed);
    {
        let mut l = job.torrent.lock().unwrap();
        l.meta = Some(meta.clone());
        l.out_folder = Some(out.clone());
    }
    let done_path = if meta.multi { out.clone() } else { out.join(&meta.files[0].path) };

    if spec.seed_only {
        let intact = meta
            .files
            .iter()
            .enumerate()
            .all(|(i, f)| !is_wanted(i) || std::fs::metadata(out.join(&f.path)).map(|m| m.len() == f.len).unwrap_or(false));
        if !intact {
            let _ = log.send((id, "seeding stopped: the files were moved or changed".into()));
            return Ok(Outcome::Stopped);
        }
    }

    // 2. Join the swarm. Right after a pause the old copy may need a moment to let go.
    std::fs::create_dir_all(&out).map_err(|e| (format!("cannot create folder: {}", e), false))?;
    if !spec.seed_only {
        // Files already partly here count towards what's needed.
        let have = |f: &MetaFile| std::fs::metadata(out.join(&f.path)).map(|m| m.len().min(f.len)).unwrap_or(0);
        let here: u64 = meta.files.iter().enumerate().filter(|(i, _)| is_wanted(*i)).map(|(_, f)| have(f)).sum();
        crate::extras::check_space(&out, size.saturating_sub(here)).map_err(|e| (e, false))?;
    }
    let mut base_uploaded = 0u64;
    let mut base_fetched = 0u64;
    loop {
        if job.stop.load(Ordering::Acquire) {
            return Ok(Outcome::Stopped);
        }
        let applied_limit = job.limiter.rate();
        *job.phase.lock().unwrap() = "Checking files".into();
        let started = Instant::now();
        let (tid, handle) = loop {
            let opts = AddTorrentOptions {
                // Safe: `out` was chosen so it can only hold this torrent's own files.
                overwrite: true,
                output_folder: Some(out.to_string_lossy().into_owned()),
                only_files: wanted.clone(),
                ratelimits: LimitsConfig { upload_bps: None, download_bps: bps(applied_limit) },
                initial_peers: Some(peers.clone()),
                trackers: Some(trackers.clone()),
                ..Default::default()
            };
            match session.add_torrent(AddTorrent::from_bytes(bytes.clone()), Some(opts)).await {
                Ok(AddTorrentResponse::Added(tid, h)) => break (tid, h),
                Ok(_) if started.elapsed() < Duration::from_secs(6) => tokio::time::sleep(Duration::from_millis(300)).await,
                Ok(_) => return Err(("this torrent is already in your list".into(), false)),
                Err(e) => return Err((format!("{:#}", e), true)),
            }
            if job.stop.load(Ordering::Acquire) {
                return Ok(Outcome::Stopped);
            }
        };
        job.torrent.lock().unwrap().down_limit = applied_limit;
        let result = follow(&spec, &session, &handle, job, log, applied_limit, &mut base_uploaded, &mut base_fetched, &mut wanted, meta.files.len()).await;
        if let Err(e) = session.delete(librqbit::api::TorrentIdOrHash::Id(tid), false).await {
            let _ = log.send((id, format!("leaving the swarm: {:#}", e)));
        }
        match result? {
            Follow::Done => return Ok(Outcome::Done { path: done_path, hash: String::new() }),
            Follow::Stopped => return Ok(Outcome::Stopped),
            Follow::Reload => {}
        }
    }
}

enum Follow {
    Done,
    Stopped,
    /// Re-add the torrent to the session so an updated per-torrent download limit takes effect.
    Reload,
}

/// Watch a running torrent until it finishes, is stopped, or needs a reload for a new limit.
#[allow(clippy::too_many_arguments)]
async fn follow(
    spec: &Spec,
    session: &Arc<Session>,
    handle: &Arc<librqbit::ManagedTorrent>,
    job: &Arc<Job>,
    log: &LogSender,
    mut applied_limit: u64,
    base_uploaded: &mut u64,
    base_fetched: &mut u64,
    wanted: &mut Option<Vec<usize>>,
    file_count: usize,
) -> Result<Follow, (String, bool)> {
    loop {
        let st = handle.stats();
        match st.state {
            TorrentStatsState::Error => return Err((st.error.unwrap_or_else(|| "torrent error".into()), true)),
            TorrentStatsState::Live => {
                let size = st.total_bytes;
                job.total.store(size, Ordering::Relaxed);
                job.downloaded.store(st.progress_bytes, Ordering::Relaxed);
                {
                    let mut l = job.torrent.lock().unwrap();
                    l.uploaded = *base_uploaded + st.uploaded_bytes;
                    l.file_done = st.file_progress.clone();
                    if let Some(live) = &st.live {
                        l.peers = live.snapshot.peer_stats.live as usize;
                        l.down_bps = live.download_speed.as_bytes();
                        l.up_bps = live.upload_speed.as_bytes();
                        l.fetched = *base_fetched + live.snapshot.fetched_bytes;
                    }
                    job.active_threads.store(l.peers, Ordering::Relaxed);
                }
                // The person changed which files to fetch.
                let change = job.want.lock().unwrap().take();
                if let Some(w) = change {
                    let set = w.iter().copied().collect();
                    if let Err(e) = session.update_only_files(handle, &set).await {
                        let _ = log.send((spec.id, format!("couldn't change the files: {:#}", e)));
                    } else {
                        *wanted = (!w.is_empty() && w.len() < file_count).then_some(w);
                    }
                } else if st.finished {
                    let sent = spec.uploaded_before + *base_uploaded + st.uploaded_bytes;
                    let enough = spec.seed_ratio > 0.0 && size > 0 && sent as f64 >= spec.seed_ratio as f64 * size as f64;
                    if !spec.seed || enough {
                        return Ok(Follow::Done);
                    }
                    if !job.seeding.swap(true, Ordering::Relaxed) {
                        *job.phase.lock().unwrap() = "Seeding".into();
                        let _ = log.send((spec.id, "complete — now sharing with others".into()));
                    }
                } else {
                    job.seeding.store(false, Ordering::Relaxed);
                    *job.phase.lock().unwrap() = if job.active_threads.load(Ordering::Relaxed) == 0 { "Looking for peers" } else { "Downloading" }.into();
                }
            }
            _ => {}
        }
        if job.stop.load(Ordering::Acquire) {
            return Ok(Follow::Stopped);
        }
        let want_limit = job.limiter.rate();
        if bps(want_limit) != bps(applied_limit) {
            if st.finished {
                applied_limit = want_limit;
                job.torrent.lock().unwrap().down_limit = want_limit;
            } else {
                *base_uploaded += st.uploaded_bytes;
                if let Some(live) = &st.live {
                    *base_fetched += live.snapshot.fetched_bytes;
                }
                return Ok(Follow::Reload);
            }
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::sync::mpsc::channel;

    pub fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("catfetcher-bt-{}-{}", name, std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    pub fn local_hub() -> Arc<Hub> {
        Hub::new(HubOptions { port: 0, dht: false, local_discovery: false, upnp: false, loopback: true, peer_limit: 20 }).unwrap()
    }

    pub fn data(n: usize, seed: u32) -> Vec<u8> {
        (0..n as u32).map(|i| (i.wrapping_mul(2654435761).wrapping_add(seed) >> 11) as u8).collect()
    }

    pub fn make_torrent(hub: &Hub, path: &Path) -> Vec<u8> {
        hub.rt.block_on(async {
            let sp = librqbit::spawn_utils::BlockingSpawner::new(1);
            let o = librqbit::CreateTorrentOptions { piece_length: Some(32768), ..Default::default() };
            librqbit::create_torrent(path, o, &sp).await.unwrap().as_bytes().unwrap().to_vec()
        })
    }

    pub fn spec(id: u64, source: &str, saved: PathBuf, folder: &Path) -> Spec {
        Spec {
            id,
            source: source.into(),
            saved: Some(saved),
            folder: folder.to_path_buf(),
            out_folder: None,
            wanted: None,
            uploaded_before: 0,
            seed: false,
            seed_ratio: 0.0,
            seed_only: false,
            down_limit: 0,
            peers: vec![],
        }
    }

    pub fn wait<T>(what: &str, mut f: impl FnMut() -> Option<T>) -> T {
        let t = Instant::now();
        loop {
            if let Some(v) = f() {
                return v;
            }
            assert!(t.elapsed() < Duration::from_secs(60), "timed out: {}", what);
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn outcome(job: &Job) -> Option<Outcome> {
        job.outcome.lock().unwrap().take()
    }

    /// A seeder and a downloader on this computer exchange a real two-file torrent.
    #[test]
    fn real_transfer_by_magnet_with_chosen_files_and_seeding() {
        let root = temp("xfer");
        let src = root.join("seed").join("Pack");
        std::fs::create_dir_all(src.join("sub")).unwrap();
        let (a, b) = (data(700_000, 1), data(1_500_000, 9));
        std::fs::write(src.join("a.bin"), &a).unwrap();
        std::fs::write(src.join("sub").join("b.bin"), &b).unwrap();
        let seeder = local_hub();
        let bytes = make_torrent(&seeder, &src);
        let meta = parse(&bytes).unwrap();
        assert!(meta.multi && meta.name == "Pack" && meta.files.len() == 2);
        let kept = root.join("seed.torrent");
        std::fs::write(&kept, &bytes).unwrap();
        let (tx, _rx) = channel();
        let mut s = spec(1, &meta.magnet(), kept, &root.join("seed"));
        s.out_folder = Some(src.clone());
        s.seed = true;
        s.seed_only = true;
        let sjob = spawn(s.clone(), seeder.clone(), tx.clone());
        wait("seeder ready", || sjob.seeding.load(Ordering::Relaxed).then_some(()));
        let addr = wait("seeder address", || seeder.addr());

        // Whole torrent, from nothing but its magnet link.
        let client = local_hub();
        let dl = root.join("dl");
        let saved = root.join("client.torrent");
        let mut c = spec(2, &meta.magnet(), saved.clone(), &dl);
        c.peers = vec![addr];
        let job = spawn(c.clone(), client.clone(), tx.clone());
        match wait("download", || outcome(&job)) {
            Outcome::Done { path, .. } => assert_eq!(path, dl.join("Pack")),
            Outcome::Failed { msg, .. } => panic!("{}", msg),
            Outcome::Stopped => panic!("stopped"),
        }
        assert!(std::fs::read(dl.join("Pack/a.bin")).unwrap() == a);
        assert!(std::fs::read(dl.join("Pack/sub/b.bin")).unwrap() == b);
        assert!(saved.exists());
        wait("seeder counts upload", || (sjob.torrent.lock().unwrap().uploaded > 2_000_000).then_some(()));

        // Adding it again must not land on the existing folder.
        assert_eq!(choose_out_folder(&dl, &meta), dl.join("Pack (1)"));

        // One chosen file only.
        let dl2 = root.join("dl2");
        let ia = meta.files.iter().position(|f| f.path == "a.bin").unwrap();
        c.folder = dl2.clone();
        c.wanted = Some(vec![ia]);
        let job = spawn(c.clone(), client.clone(), tx.clone());
        assert!(matches!(wait("one file", || outcome(&job)), Outcome::Done { .. }));
        assert!(std::fs::read(dl2.join("Pack/a.bin")).unwrap() == a);
        let other = std::fs::read(dl2.join("Pack/sub/b.bin")).unwrap_or_default();
        assert!(other != b, "the unchosen file must not be downloaded");
        assert!(job.total.load(Ordering::Relaxed) < 1_500_000);

        // Pause mid-way under a speed limit, then resume and finish.
        let dl3 = root.join("dl3");
        c.folder = dl3.clone();
        c.wanted = None;
        c.down_limit = 400_000;
        let job = spawn(c.clone(), client.clone(), tx.clone());
        wait("some data", || (job.downloaded.load(Ordering::Relaxed) > 100_000).then_some(()));
        job.stop.store(true, Ordering::Relaxed);
        assert!(matches!(wait("pause", || outcome(&job)), Outcome::Stopped));
        assert!(std::fs::read(dl3.join("Pack/sub/b.bin")).unwrap_or_default() != b);
        c.out_folder = Some(dl3.join("Pack"));
        c.down_limit = 0;
        // Finishes, then keeps sharing until told to stop.
        c.seed = true;
        let job = spawn(c.clone(), client.clone(), tx.clone());
        wait("seeding after resume", || job.seeding.load(Ordering::Relaxed).then_some(()));
        assert!(std::fs::read(dl3.join("Pack/sub/b.bin")).unwrap() == b);
        job.stop.store(true, Ordering::Relaxed);
        assert!(matches!(wait("stop seeding", || outcome(&job)), Outcome::Stopped));

        // Seeding again after the files moved away must not fetch them again.
        std::fs::rename(dl3.join("Pack/a.bin"), root.join("moved.bin")).unwrap();
        c.seed_only = true;
        let job = spawn(c, client.clone(), tx);
        assert!(matches!(wait("moved files", || outcome(&job)), Outcome::Stopped));
        assert!(!dl3.join("Pack/a.bin").exists());

        sjob.stop.store(true, Ordering::Relaxed);
        wait("seeder stop", || outcome(&sjob));

        // Deleting removes only the torrent's own files.
        std::fs::write(dl.join("Pack/mine.txt"), "keep").unwrap();
        let names: Vec<String> = meta.files.iter().map(|f| f.path.clone()).collect();
        remove_files(&dl.join("Pack"), true, &names);
        assert!(!dl.join("Pack/a.bin").exists() && !dl.join("Pack/sub").exists());
        assert!(dl.join("Pack/mine.txt").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn seeding_stops_at_the_ratio() {
        let root = temp("ratio");
        let file = root.join("one.bin");
        std::fs::write(&file, data(300_000, 4)).unwrap();
        let hub = local_hub();
        let bytes = make_torrent(&hub, &file);
        let meta = parse(&bytes).unwrap();
        assert!(!meta.multi);
        let kept = root.join("one.torrent");
        std::fs::write(&kept, &bytes).unwrap();
        let (tx, _rx) = channel();
        let mut s = spec(1, &meta.magnet(), kept, &root);
        s.out_folder = Some(root.clone());
        s.seed = true;
        s.seed_only = true;
        s.seed_ratio = 1.0;
        s.uploaded_before = 300_000;
        let job = spawn(s, hub, tx);
        assert!(matches!(wait("ratio reached", || outcome(&job)), Outcome::Done { .. }));
        // A second copy of a single file doesn't overwrite the first.
        assert_ne!(choose_out_folder(&root, &meta), root);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn recognises_torrent_links() {
        assert!(is_source("magnet:?xt=urn:btih:cab507494d02ebb1178b38f2e9d7be299c86b862"));
        assert!(is_source("https://example.com/a.torrent?x=1"));
        assert!(!is_source("https://example.com/a.zip"));
        assert_eq!(magnet_hash("magnet:?xt=urn:btih:CAB507494D02EBB1178B38F2E9D7BE299C86B862").unwrap(), "cab507494d02ebb1178b38f2e9d7be299c86b862");
        assert!(magnet_hash("magnet:?dn=x").is_none());
        assert!(parse(b"not a torrent").is_err());
    }
}
