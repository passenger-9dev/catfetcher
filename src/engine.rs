//! The download engine: one manager thread per task, which splits the file into parts and
//! runs one worker thread per part. Workers that finish early take over half of the
//! largest unfinished part, so every thread keeps busy until the end.

use crate::model::{HashKind, Segment};
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub type LogSender = Sender<(u64, String)>;

/// A token bucket shared by every thread it limits. Rate 0 means unlimited.
pub struct Limiter {
    rate: AtomicU64,
    state: Mutex<(f64, Instant)>,
}

impl Limiter {
    pub fn new() -> Self {
        Limiter { rate: AtomicU64::new(0), state: Mutex::new((0.0, Instant::now())) }
    }

    pub fn set_rate(&self, bytes_per_sec: u64) {
        self.rate.store(bytes_per_sec, Ordering::Relaxed);
    }

    pub fn rate(&self) -> u64 {
        self.rate.load(Ordering::Relaxed)
    }

    pub fn acquire(&self, n: u64) {
        let rate = self.rate.load(Ordering::Relaxed);
        if rate == 0 {
            return;
        }
        let wait = {
            let mut st = self.state.lock().unwrap();
            let now = Instant::now();
            let el = now.duration_since(st.1).as_secs_f64();
            st.1 = now;
            let burst = (rate as f64 * 0.25).max(16_384.0);
            st.0 = (st.0 + el * rate as f64).min(burst);
            st.0 -= n as f64;
            if st.0 < 0.0 {
                -st.0 / rate as f64
            } else {
                0.0
            }
        };
        if wait > 0.0 {
            std::thread::sleep(Duration::from_secs_f64(wait.min(2.0)));
        }
    }
}

pub enum Outcome {
    Done { path: PathBuf, hash: String },
    Failed { msg: String, retry: bool },
    Stopped,
}

pub struct Job {
    pub stop: AtomicBool,
    pub downloaded: AtomicU64,
    pub total: AtomicU64,
    pub ranges: AtomicBool,
    pub active_threads: AtomicUsize,
    pub segments: Mutex<Vec<Segment>>,
    pub name: Mutex<String>,
    pub outcome: Mutex<Option<Outcome>>,
    pub limiter: Limiter,
    pub phase: Mutex<String>,
    /// Torrents only: what the swarm reports, whether it's now sharing, a new file choice,
    /// and whether to remove its files once it leaves the swarm.
    pub torrent: Mutex<crate::torrent::Live>,
    pub seeding: AtomicBool,
    pub want: Mutex<Option<Vec<usize>>>,
    pub delete_files: AtomicBool,
}

impl Job {
    pub fn new(downloaded: u64, total: u64, ranges: bool, segments: Vec<Segment>, name: String, phase: &str) -> Arc<Job> {
        Arc::new(Job {
            stop: AtomicBool::new(false),
            downloaded: AtomicU64::new(downloaded),
            total: AtomicU64::new(total),
            ranges: AtomicBool::new(ranges),
            active_threads: AtomicUsize::new(0),
            segments: Mutex::new(segments),
            name: Mutex::new(name),
            outcome: Mutex::new(None),
            limiter: Limiter::new(),
            phase: Mutex::new(phase.to_string()),
            torrent: Mutex::new(Default::default()),
            seeding: AtomicBool::new(false),
            want: Mutex::new(None),
            delete_files: AtomicBool::new(false),
        })
    }
}

#[derive(Clone)]
pub struct JobSpec {
    pub id: u64,
    pub url: String,
    pub folder: PathBuf,
    pub name: String,
    pub threads: u32,
    pub min_thread_bytes: u64,
    pub segments: Vec<Segment>,
    pub total: u64,
    pub ranges: bool,
    pub referer: String,
    pub username: String,
    pub password: String,
    pub user_agent: String,
    pub proxy: Option<String>,
    pub hash_kind: HashKind,
    pub hash_expected: String,
    pub speed_limit_bps: u64,
}

pub fn spawn(spec: JobSpec, global: Arc<Limiter>, log: LogSender) -> Arc<Job> {
    let done = spec.segments.iter().map(|s| s.done).sum();
    let job = Job::new(done, spec.total, spec.ranges, spec.segments.clone(), spec.name.clone(), "Connecting");
    job.limiter.set_rate(spec.speed_limit_bps);
    let j = job.clone();
    std::thread::spawn(move || {
        let id = spec.id;
        let res = run(spec, &j, &global, &log);
        let out = match res {
            Ok(o) => o,
            Err((msg, retry)) => {
                let _ = log.send((id, format!("error: {}", msg)));
                Outcome::Failed { msg, retry }
            }
        };
        *j.outcome.lock().unwrap() = Some(out);
    });
    job
}

fn agent_for(spec: &JobSpec) -> ureq::Agent {
    let mut cfg = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_connect(Some(Duration::from_secs(20)))
        .timeout_recv_response(Some(Duration::from_secs(40)))
        .max_redirects(10)
        .user_agent(spec.user_agent.as_str());
    if let Some(p) = &spec.proxy {
        cfg = cfg.proxy(ureq::Proxy::new(p).ok());
    }
    cfg.build().into()
}

type Resp = ureq::http::Response<ureq::Body>;

fn request(agent: &ureq::Agent, spec: &JobSpec, range: Option<(u64, u64)>) -> Result<Resp, (String, bool)> {
    let mut req = agent.get(&spec.url);
    if !spec.referer.is_empty() {
        req = req.header("Referer", &spec.referer);
    }
    if !spec.username.is_empty() {
        let token = base64(format!("{}:{}", spec.username, spec.password).as_bytes());
        req = req.header("Authorization", &format!("Basic {}", token));
    }
    if let Some((from, end)) = range {
        let v = if end == u64::MAX { format!("bytes={}-", from) } else { format!("bytes={}-{}", from, end - 1) };
        req = req.header("Range", &v);
    }
    req = req.header("Accept-Encoding", "identity");
    req.call().map_err(|e| (format!("could not connect: {}", e), true))
}

fn status_error(code: u16) -> (String, bool) {
    let retry = code >= 500 || code == 429 || code == 408;
    let text = match code {
        401 | 403 => "access denied by the server",
        404 => "file not found on the server",
        410 => "file is gone from the server",
        416 => "requested range not satisfiable",
        _ if code >= 500 => "server error",
        _ => "unexpected server response",
    };
    (format!("HTTP {} — {}", code, text), retry)
}

fn header(resp: &Resp, name: &str) -> Option<String> {
    resp.headers().get(name).and_then(|v| v.to_str().ok()).map(|s| s.to_string())
}

fn content_range_total(v: &str) -> Option<u64> {
    v.rsplit('/').next().and_then(|t| t.trim().parse().ok())
}

fn filename_from_disposition(v: &str) -> Option<String> {
    for part in v.split(';') {
        let p = part.trim();
        if let Some(rest) = p.strip_prefix("filename*=") {
            let val = rest.splitn(3, '\'').last().unwrap_or(rest);
            let n = crate::model::percent_decode(val.trim_matches('"'));
            if !n.is_empty() {
                return Some(crate::model::sanitize(&n));
            }
        }
    }
    for part in v.split(';') {
        let p = part.trim();
        if let Some(rest) = p.strip_prefix("filename=") {
            let n = rest.trim_matches('"');
            if !n.is_empty() {
                return Some(crate::model::sanitize(n));
            }
        }
    }
    None
}

fn part_path(folder: &Path, name: &str) -> PathBuf {
    folder.join(format!("{}.sfpart", name))
}

pub fn unique_path(folder: &Path, name: &str) -> PathBuf {
    let p = folder.join(name);
    if !p.exists() {
        return p;
    }
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s.to_string(), format!(".{}", e)),
        _ => (name.to_string(), String::new()),
    };
    for i in 1..10_000 {
        let c = folder.join(format!("{} ({}){}", stem, i, ext));
        if !c.exists() {
            return c;
        }
    }
    p
}

fn plan_segments(total: u64, ranges: bool, threads: u32, min_bytes: u64) -> Vec<Segment> {
    if !ranges || total == 0 {
        return vec![Segment { start: 0, end: if total == 0 { u64::MAX } else { total }, done: 0 }];
    }
    let by_size = (total / min_bytes.max(1)).max(1);
    let n = (threads.max(1) as u64).min(by_size).max(1);
    let chunk = total / n;
    (0..n)
        .map(|i| {
            let start = i * chunk;
            let end = if i == n - 1 { total } else { (i + 1) * chunk };
            Segment { start, end, done: 0 }
        })
        .collect()
}

fn run(mut spec: JobSpec, job: &Arc<Job>, global: &Arc<Limiter>, log: &LogSender) -> Result<Outcome, (String, bool)> {
    let id = spec.id;
    let agent = agent_for(&spec);
    // Resuming needs the partial file to really be there; otherwise start from nothing.
    let part_ok = std::fs::metadata(part_path(&spec.folder, &spec.name)).map(|m| m.len() == spec.total).unwrap_or(false);
    let resuming = !spec.segments.is_empty() && spec.total > 0 && spec.ranges && !spec.name.is_empty() && part_ok;
    let mut first: Option<Resp> = None;

    if !resuming {
        let _ = log.send((id, format!("connecting to {}", spec.url)));
        let resp = request(&agent, &spec, Some((0, u64::MAX)))?;
        let code = resp.status().as_u16();
        if code >= 400 {
            return Err(status_error(code));
        }
        let ranges = code == 206;
        let total = if ranges {
            header(&resp, "content-range").and_then(|v| content_range_total(&v)).unwrap_or(0)
        } else {
            header(&resp, "content-length").and_then(|v| v.trim().parse().ok()).unwrap_or(0)
        };
        if spec.name.is_empty() {
            let from_header = header(&resp, "content-disposition").and_then(|v| filename_from_disposition(&v));
            spec.name = from_header.unwrap_or_else(|| crate::model::name_from_url(&spec.url));
        }
        let _ = log.send((
            id,
            format!(
                "size {} — {}",
                if total > 0 { crate::model::fmt_bytes(total) } else { "unknown".into() },
                if ranges { "server supports resuming" } else { "server does not support resuming downloads" }
            ),
        ));
        spec.total = total;
        spec.ranges = ranges && total > 0;
        spec.segments = plan_segments(total, spec.ranges, spec.threads, spec.min_thread_bytes);
        *job.segments.lock().unwrap() = spec.segments.clone();
        *job.name.lock().unwrap() = spec.name.clone();
        job.total.store(total, Ordering::Relaxed);
        job.ranges.store(spec.ranges, Ordering::Relaxed);
        job.downloaded.store(0, Ordering::Relaxed);
        first = Some(resp);
    } else {
        let _ = log.send((id, "resuming download".into()));
    }

    std::fs::create_dir_all(&spec.folder).map_err(|e| (format!("cannot create folder: {}", e), false))?;
    let left = spec.total.saturating_sub(job.downloaded.load(Ordering::Relaxed));
    crate::extras::check_space(&spec.folder, left).map_err(|e| (e, false))?;
    let part = part_path(&spec.folder, &spec.name);
    {
        let f = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(!resuming)
            .open(&part)
            .map_err(|e| (format!("could not write data to file: {}", e), false))?;
        if !resuming && spec.total > 0 {
            let _ = f.set_len(spec.total);
        }
    }
    *job.phase.lock().unwrap() = "Downloading".into();

    let spec = Arc::new(spec);
    let failed: Arc<Mutex<Option<(String, bool)>>> = Arc::new(Mutex::new(None));
    let seg_count = job.segments.lock().unwrap().len();
    let mut handles = Vec::new();
    for i in 0..seg_count {
        if job.segments.lock().unwrap()[i].finished() {
            continue;
        }
        let initial = if i == 0 { first.take() } else { None };
        let (job, global, log, spec, part, failed, agent) =
            (job.clone(), global.clone(), log.clone(), spec.clone(), part.clone(), failed.clone(), agent.clone());
        handles.push(std::thread::spawn(move || {
            worker(i, initial, &spec, &job, &global, &log, &part, &agent, &failed);
        }));
    }
    drop(first);
    if handles.is_empty() {
        // Everything was already on disk; fall through to finishing.
    }
    for h in handles {
        let _ = h.join();
    }

    if job.stop.load(Ordering::Relaxed) {
        let _ = log.send((id, "task stopped".into()));
        return Ok(Outcome::Stopped);
    }
    if let Some(err) = failed.lock().unwrap().take() {
        return Err(err);
    }
    let segs = job.segments.lock().unwrap().clone();
    if segs.iter().any(|s| !s.finished()) {
        return Err(("download ended before the file was complete".into(), true));
    }

    *job.phase.lock().unwrap() = "Finishing".into();
    let final_path = unique_path(&spec.folder, &spec.name);
    std::fs::rename(&part, &final_path).map_err(|e| (format!("could not rename file: {}", e), false))?;
    if let Some(n) = final_path.file_name().and_then(|n| n.to_str()) {
        *job.name.lock().unwrap() = n.to_string();
    }
    let _ = log.send((id, format!("saved to {}", final_path.display())));

    let mut hash = String::new();
    if spec.hash_kind != HashKind::None {
        *job.phase.lock().unwrap() = "Checking file".into();
        hash = hash_file(&final_path, spec.hash_kind).unwrap_or_default();
        let expected = spec.hash_expected.trim().to_lowercase();
        if !expected.is_empty() && hash != expected {
            let _ = log.send((id, format!("checksum mismatch: got {}", hash)));
            return Ok(Outcome::Failed { msg: "Checksum does not match — the file may be damaged".into(), retry: false });
        }
        let _ = log.send((id, format!("checksum {} ok", hash)));
    }
    Ok(Outcome::Done { path: final_path, hash })
}

#[allow(clippy::too_many_arguments)]
fn worker(
    mut idx: usize,
    mut initial: Option<Resp>,
    spec: &JobSpec,
    job: &Arc<Job>,
    global: &Arc<Limiter>,
    log: &LogSender,
    part: &Path,
    agent: &ureq::Agent,
    failed: &Arc<Mutex<Option<(String, bool)>>>,
) {
    let id = spec.id;
    job.active_threads.fetch_add(1, Ordering::Relaxed);
    let _ = log.send((id, format!("thread {} started", idx + 1)));
    let mut file = match OpenOptions::new().write(true).open(part) {
        Ok(f) => f,
        Err(e) => {
            *failed.lock().unwrap() = Some((format!("could not open file: {}", e), false));
            job.active_threads.fetch_sub(1, Ordering::Relaxed);
            return;
        }
    };
    let mut attempts = 0u32;
    'outer: loop {
        if job.stop.load(Ordering::Relaxed) || failed.lock().unwrap().is_some() {
            break;
        }
        let (pos, end) = {
            let s = &job.segments.lock().unwrap()[idx];
            (s.start + s.done, s.end)
        };
        if end != u64::MAX && pos >= end {
            // Part finished: take over half of the largest part still running.
            initial = None;
            match steal(job, spec.min_thread_bytes) {
                Some(n) => {
                    idx = n;
                    let _ = log.send((id, format!("thread {} started (split)", idx + 1)));
                    attempts = 0;
                    continue;
                }
                None => break,
            }
        }
        let resp = match initial.take() {
            Some(r) => Ok(r),
            None => {
                let range = if spec.ranges || pos > 0 { Some((pos, end)) } else { None };
                request(agent, spec, range)
            }
        };
        let resp = match resp {
            Ok(r) => r,
            Err(e) => {
                attempts += 1;
                if attempts > 5 {
                    *failed.lock().unwrap() = Some(e);
                    break;
                }
                std::thread::sleep(Duration::from_millis(800 * attempts as u64));
                continue;
            }
        };
        let code = resp.status().as_u16();
        if code >= 400 {
            let e = status_error(code);
            attempts += 1;
            if !e.1 || attempts > 5 {
                *failed.lock().unwrap() = Some(e);
                break;
            }
            std::thread::sleep(Duration::from_millis(800 * attempts as u64));
            continue;
        }
        if pos > 0 && code != 206 {
            *failed.lock().unwrap() = Some(("server does not support resuming downloads — starting again from the beginning".into(), true));
            break;
        }
        // A replaced link, or a file changed on the server, must not be mixed with what's here.
        let total = job.total.load(Ordering::Relaxed);
        let theirs = if code == 206 { header(&resp, "content-range").and_then(|v| content_range_total(&v)) } else { None };
        if total > 0 && theirs.map(|t| t != total).unwrap_or(false) {
            *failed.lock().unwrap() = Some(("the file on the server has a different size — use Download Again to start over".into(), false));
            break;
        }
        if file.seek(SeekFrom::Start(pos)).is_err() {
            *failed.lock().unwrap() = Some(("seeking error: cannot augment file".into(), false));
            break;
        }
        let mut reader = resp.into_body().into_reader();
        let mut buf = vec![0u8; 32 * 1024];
        let mut cur = pos;
        loop {
            if job.stop.load(Ordering::Relaxed) {
                break 'outer;
            }
            let want = {
                let s = &job.segments.lock().unwrap()[idx];
                if s.end == u64::MAX { buf.len() as u64 } else { s.end.saturating_sub(cur).min(buf.len() as u64) }
            };
            if want == 0 {
                continue 'outer;
            }
            let n = match reader.read(&mut buf[..want as usize]) {
                Ok(n) => n,
                Err(e) => {
                    attempts += 1;
                    let _ = log.send((id, format!("thread {}: {} — reconnecting", idx + 1, e)));
                    if attempts > 5 {
                        *failed.lock().unwrap() = Some((format!("connection error: {}", e), true));
                        break 'outer;
                    }
                    std::thread::sleep(Duration::from_millis(500 * attempts as u64));
                    continue 'outer;
                }
            };
            if n == 0 {
                let mut segs = job.segments.lock().unwrap();
                if segs[idx].end == u64::MAX {
                    segs[idx].end = cur;
                    job.total.store(cur, Ordering::Relaxed);
                    continue 'outer;
                }
                drop(segs);
                attempts += 1;
                if attempts > 5 {
                    *failed.lock().unwrap() = Some(("server closed the connection early".into(), true));
                    break 'outer;
                }
                continue 'outer;
            }
            global.acquire(n as u64);
            job.limiter.acquire(n as u64);
            if file.write_all(&buf[..n]).is_err() {
                *failed.lock().unwrap() = Some(("could not write data to file".into(), false));
                break 'outer;
            }
            cur += n as u64;
            job.segments.lock().unwrap()[idx].done += n as u64;
            job.downloaded.fetch_add(n as u64, Ordering::Relaxed);
            attempts = 0;
        }
    }
    let _ = file.flush();
    let _ = log.send((id, format!("thread {} finished", idx + 1)));
    job.active_threads.fetch_sub(1, Ordering::Relaxed);
}

/// Split the largest unfinished part in two; returns the index of the new second half.
fn steal(job: &Arc<Job>, min_bytes: u64) -> Option<usize> {
    if !job.ranges.load(Ordering::Relaxed) {
        return None;
    }
    let mut segs = job.segments.lock().unwrap();
    let (j, rem) = segs
        .iter()
        .enumerate()
        .filter(|(_, s)| !s.finished() && s.end != u64::MAX)
        .map(|(i, s)| (i, s.remaining()))
        .max_by_key(|x| x.1)?;
    if rem < min_bytes.max(64 * 1024) * 2 {
        return None;
    }
    let s = &segs[j];
    let mid = s.start + s.done + rem / 2;
    let end = s.end;
    segs[j].end = mid;
    segs.push(Segment { start: mid, end, done: 0 });
    Some(segs.len() - 1)
}

pub fn hash_file(path: &Path, kind: HashKind) -> Option<String> {
    use sha2::Digest;
    let mut f = File::open(path).ok()?;
    let mut buf = vec![0u8; 256 * 1024];
    match kind {
        HashKind::None => None,
        HashKind::Sha256 => {
            let mut h = sha2::Sha256::new();
            loop {
                let n = f.read(&mut buf).ok()?;
                if n == 0 {
                    break;
                }
                h.update(&buf[..n]);
            }
            Some(hex(&h.finalize()))
        }
        HashKind::Md5 => {
            let mut h = md5::Md5::new();
            loop {
                let n = f.read(&mut buf).ok()?;
                if n == 0 {
                    break;
                }
                h.update(&buf[..n]);
            }
            Some(hex(&h.finalize()))
        }
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{:02x}", x)).collect()
}

fn base64(input: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for c in input.chunks(3) {
        let b = [c[0], *c.get(1).unwrap_or(&0), *c.get(2).unwrap_or(&0)];
        let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | b[2] as u32;
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if c.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if c.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn plan_respects_min_size() {
        let s = plan_segments(1000, true, 8, 400);
        assert_eq!(s.len(), 2);
        assert_eq!(s.last().unwrap().end, 1000);
        let s = plan_segments(10_000_000, true, 20, 400 * 1024);
        assert_eq!(s.len(), 20);
    }
    #[test]
    fn b64() {
        assert_eq!(base64(b"user:pass"), "dXNlcjpwYXNz");
    }
}

#[cfg(test)]
mod live_tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;

    /// A tiny local server that answers Range requests, so the split download can be checked
    /// without the internet.
    fn serve(data: Arc<Vec<u8>>) -> String {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        std::thread::spawn(move || {
            for s in l.incoming().flatten() {
                let data = data.clone();
                std::thread::spawn(move || {
                    let mut r = BufReader::new(s.try_clone().unwrap());
                    let mut range = None;
                    loop {
                        let mut line = String::new();
                        if r.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                            break;
                        }
                        let low = line.to_lowercase();
                        if let Some(v) = low.strip_prefix("range: bytes=") {
                            let v = v.trim();
                            let (a, b) = v.split_once('-').unwrap();
                            let a: usize = a.parse().unwrap();
                            let b: usize = if b.is_empty() { data.len() - 1 } else { b.parse().unwrap() };
                            range = Some((a, b));
                        }
                    }
                    let mut s = s;
                    let (a, b) = range.unwrap_or((0, data.len() - 1));
                    let head = if range.is_some() {
                        format!("HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {}-{}/{}\r\nConnection: close\r\n\r\n", b - a + 1, a, b, data.len())
                    } else {
                        format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", data.len())
                    };
                    let _ = s.write_all(head.as_bytes());
                    for chunk in data[a..=b].chunks(8192) {
                        if s.write_all(chunk).is_err() {
                            return;
                        }
                        std::thread::sleep(Duration::from_micros(200));
                    }
                });
            }
        });
        format!("http://{}/files/test%20file.bin", addr)
    }

    fn spec(url: String, folder: &Path, data: &[u8], segments: Vec<Segment>) -> JobSpec {
        JobSpec {
            id: 1,
            url,
            folder: folder.to_path_buf(),
            name: "f.bin".into(),
            threads: 2,
            min_thread_bytes: 64 * 1024,
            segments,
            total: data.len() as u64,
            ranges: true,
            referer: String::new(),
            username: String::new(),
            password: String::new(),
            user_agent: "test".into(),
            proxy: None,
            hash_kind: HashKind::None,
            hash_expected: String::new(),
            speed_limit_bps: 0,
        }
    }

    fn run_to_end(s: JobSpec) -> Outcome {
        let (tx, _rx) = std::sync::mpsc::channel();
        let job = spawn(s, Arc::new(Limiter::new()), tx);
        let start = Instant::now();
        loop {
            if let Some(o) = job.outcome.lock().unwrap().take() {
                return o;
            }
            assert!(start.elapsed() < Duration::from_secs(60), "timeout");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Continuing from a new link: kept bytes are used, a file of another size is refused,
    /// and a missing partial file means starting over rather than a file full of holes.
    #[test]
    fn resume_is_never_mixed_or_holed() {
        let dir = std::env::temp_dir().join(format!("catfetcher-resume-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let data: Arc<Vec<u8>> = Arc::new((0..400_000u32).map(|i| (i.wrapping_mul(2654435761) >> 13) as u8).collect());
        let half = || vec![Segment { start: 0, end: 400_000, done: 200_000 }];
        let part = part_path(&dir, "f.bin");
        let write_half = || {
            let mut d = data.to_vec();
            d[200_000..].fill(0);
            std::fs::write(&part, &d).unwrap();
        };
        write_half();
        match run_to_end(spec(serve(data.clone()), &dir, &data, half())) {
            Outcome::Done { path, .. } => assert!(std::fs::read(path).unwrap() == *data),
            _ => panic!("should continue"),
        }
        // Same request, but the server's file has another size.
        write_half();
        let other = Arc::new(vec![7u8; 500_000]);
        match run_to_end(spec(serve(other), &dir, &data, half())) {
            Outcome::Failed { msg, retry } => assert!(msg.contains("different size") && !retry, "{}", msg),
            _ => panic!("must be refused"),
        }
        // The partial file is gone.
        std::fs::rename(&part, dir.join("set-aside")).unwrap();
        match run_to_end(spec(serve(data.clone()), &dir, &data, half())) {
            Outcome::Done { path, .. } => assert!(std::fs::read(path).unwrap() == *data),
            _ => panic!("should finish"),
        }
    }

    #[test]
    fn split_download_matches_source() {
        let data: Arc<Vec<u8>> = Arc::new((0..3_000_000u32).map(|i| (i.wrapping_mul(2654435761) >> 13) as u8).collect());
        let url = serve(data.clone());
        let dir = std::env::temp_dir().join(format!("catfetcher-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (tx, rx) = std::sync::mpsc::channel();
        let spec = JobSpec {
            id: 1,
            url,
            folder: dir.clone(),
            name: String::new(),
            threads: 4,
            min_thread_bytes: 64 * 1024,
            segments: vec![],
            total: 0,
            ranges: false,
            referer: String::new(),
            username: String::new(),
            password: String::new(),
            user_agent: "test".into(),
            proxy: None,
            hash_kind: HashKind::Sha256,
            hash_expected: String::new(),
            speed_limit_bps: 0,
        };
        let job = spawn(spec, Arc::new(Limiter::new()), tx);
        let start = Instant::now();
        loop {
            if let Some(o) = job.outcome.lock().unwrap().take() {
                match o {
                    Outcome::Done { path, .. } => {
                        assert_eq!(path.file_name().unwrap().to_str().unwrap(), "test file.bin");
                        let got = std::fs::read(&path).unwrap();
                        assert_eq!(got.len(), data.len());
                        assert!(got == *data);
                        assert!(job.segments.lock().unwrap().len() >= 4);
                        break;
                    }
                    Outcome::Failed { msg, .. } => panic!("failed: {} / log: {:?}", msg, rx.try_iter().collect::<Vec<_>>()),
                    Outcome::Stopped => panic!("stopped"),
                }
            }
            assert!(start.elapsed() < Duration::from_secs(60), "timeout");
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
