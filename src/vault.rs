//! Download passwords live in the Mac's Keychain, as one item holding every password, so an
//! updated app asks for permission at most once. The saved list only keeps a random key per task.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

type Map = BTreeMap<String, String>;

/// Elsewhere than macOS there is no Keychain and passwords stay in the saved list.
pub const SUPPORTED: bool = cfg!(any(target_os = "macos", test));

#[derive(Default)]
pub struct Vault {
    cache: Option<Map>,
    /// After a refusal, don't ask again for every queued download.
    refused: Option<(Instant, String)>,
}

impl Vault {
    pub fn get(&mut self, key: &str) -> Result<Option<String>, String> {
        if self.cache.is_none() {
            if let Some((at, e)) = &self.refused {
                if at.elapsed() < Duration::from_secs(30) {
                    return Err(e.clone());
                }
            }
            match load() {
                Ok(m) => {
                    self.refused = None;
                    self.cache = Some(m);
                }
                Err(e) => {
                    self.refused = Some((Instant::now(), e.clone()));
                    return Err(e);
                }
            }
        }
        Ok(self.cache.as_ref().and_then(|m| m.get(key).cloned()))
    }

    /// Adds and removes in one write. What's there is always read first: if it can't be read,
    /// nothing is written, so a refusal never wipes other passwords.
    pub fn change(&mut self, add: &[(String, String)], remove: &[String]) -> Result<(), String> {
        let mut m = load()?;
        let before = m.clone();
        for k in remove {
            m.remove(k);
        }
        for (k, v) in add {
            m.insert(k.clone(), v.clone());
        }
        if m != before {
            store(&m)?;
        }
        self.refused = None;
        self.cache = Some(m);
        Ok(())
    }
}

pub fn new_key() -> String {
    let mut b = [0u8; 16];
    if getrandom::fill(&mut b).is_err() {
        let n = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        b = n.to_le_bytes();
    }
    b.iter().map(|x| format!("{:02x}", x)).collect()
}

fn decode(bytes: &[u8]) -> Result<Map, String> {
    serde_json::from_slice(bytes).map_err(|_| "the saved passwords in the Keychain can't be read".to_string())
}

#[cfg(all(target_os = "macos", not(test)))]
mod os {
    use super::*;
    use security_framework::passwords::{delete_generic_password, get_generic_password, set_generic_password};
    const SERVICE: &str = "CatFetcher";
    const ACCOUNT: &str = "download-passwords";
    const NOT_FOUND: i32 = -25300;

    pub fn load() -> Result<Map, String> {
        match get_generic_password(SERVICE, ACCOUNT) {
            Ok(b) => decode(&b),
            Err(e) if e.code() == NOT_FOUND => Ok(Map::new()),
            Err(e) => Err(e.to_string()),
        }
    }

    pub fn store(m: &Map) -> Result<(), String> {
        if m.is_empty() {
            return match delete_generic_password(SERVICE, ACCOUNT) {
                Err(e) if e.code() != NOT_FOUND => Err(e.to_string()),
                _ => Ok(()),
            };
        }
        let b = serde_json::to_vec(m).map_err(|e| e.to_string())?;
        set_generic_password(SERVICE, ACCOUNT, &b).map_err(|e| e.to_string())
    }
}

#[cfg(all(not(target_os = "macos"), not(test)))]
mod os {
    use super::*;
    pub fn load() -> Result<Map, String> {
        let _ = decode;
        Ok(Map::new())
    }
    pub fn store(_: &Map) -> Result<(), String> {
        Err("there is no Keychain here".into())
    }
}

/// Tests never touch the person's Keychain. One pretend Keychain per test thread.
#[cfg(test)]
pub mod os {
    use super::*;
    use std::cell::RefCell;
    thread_local! {
        pub static DATA: RefCell<Option<Vec<u8>>> = const { RefCell::new(None) };
        pub static DENY: RefCell<bool> = const { RefCell::new(false) };
    }
    pub fn load() -> Result<Map, String> {
        if DENY.with(|d| *d.borrow()) {
            return Err("denied".into());
        }
        DATA.with(|d| d.borrow().as_ref().map(|b| decode(b)).unwrap_or_else(|| Ok(Map::new())))
    }
    pub fn store(m: &Map) -> Result<(), String> {
        if DENY.with(|d| *d.borrow()) {
            return Err("denied".into());
        }
        DATA.with(|d| *d.borrow_mut() = (!m.is_empty()).then(|| serde_json::to_vec(m).unwrap()));
        Ok(())
    }
}

use os::{load, store};

impl crate::app::App {
    /// Move passwords that are only in memory (or in an older plain-text list) to the Keychain.
    /// `drop_keys` are entries no longer needed.
    pub fn secure_passwords(&mut self, drop_keys: &[String]) {
        if !SUPPORTED || self.screenshot.is_some() && !cfg!(test) {
            return;
        }
        let mut add = Vec::new();
        let mut ids = Vec::new();
        for t in self.st.tasks.iter().filter(|t| !t.password.is_empty()) {
            let k = new_key();
            add.push((k.clone(), t.password.clone()));
            ids.push((t.id, k));
        }
        if add.is_empty() && drop_keys.is_empty() {
            return;
        }
        match self.vault.change(&add, drop_keys) {
            Ok(()) => {
                for (id, k) in ids {
                    if let Some(t) = self.task_mut(id) {
                        t.password.clear();
                        t.plain_before = false;
                        t.password_key = k;
                    }
                }
                self.mark_dirty();
                self.save_now();
            }
            Err(e) if !add.is_empty() => {
                let kept = self.st.tasks.iter().any(|t| t.plain_before && !t.password.is_empty());
                let text = if kept {
                    format!("Couldn't move passwords to the Keychain ({}). They stay in the saved list for now.", e)
                } else {
                    format!("Couldn't save the password in the Keychain ({}). It works until you quit.", e)
                };
                self.toast(crate::features::ToastKind::Error, text);
            }
            Err(e) => self.log_msg(0, format!("a removed download's password is still in the Keychain: {}", e)),
        }
    }

    /// The password to use now. Err is a message for the person.
    pub fn password_for(&mut self, id: u64) -> Result<String, String> {
        let Some(t) = self.task(id) else { return Ok(String::new()) };
        if !t.password.is_empty() || t.password_key.is_empty() || t.username.is_empty() || t.torrent.is_some() {
            return Ok(t.password.clone());
        }
        let key = t.password_key.clone();
        match self.vault.get(&key) {
            Ok(Some(p)) => Ok(p),
            Ok(None) => Err("the password is no longer in the Keychain — enter it again in Edit Task".into()),
            Err(e) => Err(format!("couldn't read the password from the Keychain ({})", e)),
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::app::App;
    use crate::model::*;
    use super::os::{DATA, DENY};
    use std::path::PathBuf;

    fn app() -> App {
        let mut a = App::new(Some(PathBuf::from("/nonexistent/never-written.png")));
        a.st.tasks.clear();
        a
    }
    fn add(a: &mut App, url: &str, user: &str, pass: &str) -> u64 {
        let mut f = a.blank_form(url.into());
        f.username = user.into();
        f.password = pass.into();
        f.start = StartMode::Manually;
        assert!(a.apply_form(f));
        a.st.tasks.last().unwrap().id
    }
    fn stored() -> String {
        DATA.with(|d| d.borrow().as_ref().map(|b| String::from_utf8_lossy(b).into_owned()).unwrap_or_default())
    }

    #[test]
    fn passwords_go_to_the_keychain_and_not_the_list() {
        let mut a = app();
        let one = add(&mut a, "https://ex.com/one.zip", "me", "s3cret-one");
        let two = add(&mut a, "https://ex.com/two.zip", "me", "s3cret-two");
        assert!(!disk_json(&a.st).unwrap().contains("s3cret"));
        assert!(stored().contains("s3cret-one") && stored().contains("s3cret-two"));
        // After a restart the password comes back.
        let mut b = app();
        b.st = parse_state(&disk_json(&a.st).unwrap()).unwrap();
        assert_eq!(b.password_for(one).unwrap(), "s3cret-one");
        // Editing something else keeps it; a new one replaces it; no user removes it.
        let mut f = b.form_for_task(one).unwrap();
        assert!(f.password.is_empty() && f.saved_password);
        f.description = "x".into();
        assert!(b.apply_form(f));
        assert_eq!(b.password_for(one).unwrap(), "s3cret-one");
        let mut f = b.form_for_task(one).unwrap();
        f.password = "changed".into();
        assert!(b.apply_form(f));
        assert_eq!(b.password_for(one).unwrap(), "changed");
        assert!(!stored().contains("s3cret-one") && stored().contains("s3cret-two"));
        let mut f = b.form_for_task(one).unwrap();
        f.username.clear();
        assert!(b.apply_form(f));
        assert!(!stored().contains("changed"));
        // Removing keeps it while Undo is possible.
        b.remove_with_undo(&[two]);
        b.undo_remove();
        assert_eq!(b.password_for(two).unwrap(), "s3cret-two");
        b.remove_with_undo(&[two]);
        b.expire_undo_now();
        assert_eq!(stored(), "");
    }

    #[test]
    fn older_plain_passwords_move_and_are_never_lost() {
        let mut a = app();
        let mut t = Task::new(5, "https://ex.com/a.zip".into(), "~/Downloads".into());
        t.username = "me".into();
        t.password = "old-plain".into();
        let old = SavedState { tasks: vec![t], next_id: 6, ..Default::default() };
        let json = serde_json::to_string(&old).unwrap();
        a.st = parse_state(&json).unwrap();
        DENY.with(|d| *d.borrow_mut() = true);
        a.secure_passwords(&[]);
        assert!(disk_json(&a.st).unwrap().contains("old-plain"), "kept until it is safely moved");
        DENY.with(|d| *d.borrow_mut() = false);
        a.secure_passwords(&[]);
        assert!(!disk_json(&a.st).unwrap().contains("old-plain"));
        assert_eq!(a.password_for(5).unwrap(), "old-plain");
    }

    #[test]
    fn a_refusal_writes_no_plain_text_and_wipes_nothing() {
        let mut a = app();
        let one = add(&mut a, "https://ex.com/one.zip", "me", "first-pw");
        DENY.with(|d| *d.borrow_mut() = true);
        let two = add(&mut a, "https://ex.com/two.zip", "me", "second-pw");
        assert!(!disk_json(&a.st).unwrap().contains("second-pw"));
        assert_eq!(a.password_for(two).unwrap(), "second-pw");
        let mut b = app();
        b.st = parse_state(&disk_json(&a.st).unwrap()).unwrap();
        assert!(b.password_for(one).is_err());
        DENY.with(|d| *d.borrow_mut() = false);
        assert!(stored().contains("first-pw"));
    }
}
