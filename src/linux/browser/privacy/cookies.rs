//! WebKitWebsiteDataManager.clear skips cookies for non-zero time spans.
//! Remember when each cookie was last observed to change, with no second
//! copy of its site, name or value. A missing date never authorizes deletion.
use super::*;
use glib::translate::IntoGlib;
use ring::{
    hmac,
    rand::{SecureRandom, SystemRandom},
};
use std::{collections::BTreeMap, fs, io::Read, path::PathBuf};
use webkit6::{CookieManager, soup::Cookie};

const MAGIC: &[u8; 8] = b"BWDATES1";
const MAX_BYTES: u64 = 4 * 1024 * 1024;
type Digest = [u8; 32];

struct Index {
    salt: Digest,
    dates: BTreeMap<Digest, u64>,
    initialized: bool,
}

impl Index {
    fn read(path: &Path) -> Option<Self> {
        if !fs::symlink_metadata(path).ok()?.is_file() {
            return None;
        }
        let mut bytes = Vec::new();
        fs::File::open(path)
            .ok()?
            .take(MAX_BYTES + 1)
            .read_to_end(&mut bytes)
            .ok()?;
        if bytes.len() as u64 > MAX_BYTES || bytes.len() % 40 != 0 || !bytes.starts_with(MAGIC) {
            return None;
        }
        let salt = bytes.get(8..40)?.try_into().ok()?;
        let mut dates = BTreeMap::new();
        for chunk in bytes[40..].chunks_exact(40) {
            let date = u64::from_le_bytes(chunk[..8].try_into().ok()?);
            dates.insert(chunk[8..].try_into().ok()?, date);
        }
        Some(Self {
            salt,
            dates,
            initialized: false,
        })
    }

    fn new() -> Option<Self> {
        let mut salt = [0u8; 32];
        SystemRandom::new().fill(&mut salt).ok()?;
        Some(Self {
            salt,
            dates: BTreeMap::new(),
            initialized: false,
        })
    }

    fn digest(key: &hmac::Key, cookie: &mut Cookie) -> Digest {
        let mut h = hmac::Context::with_key(key);
        for field in [
            cookie.domain(),
            cookie.path(),
            cookie.name(),
            cookie.value(),
        ] {
            let field = field.unwrap_or_default();
            h.update(&(field.len() as u64).to_le_bytes());
            h.update(field.as_bytes());
        }
        h.update(&cookie.expires().map_or(0, |v| v.to_unix()).to_le_bytes());
        h.update(&[cookie.is_secure() as u8, cookie.is_http_only() as u8]);
        h.update(&cookie.same_site_policy().into_glib().to_le_bytes());
        h.sign().as_ref().try_into().unwrap()
    }

    fn observe(&mut self, cookies: &mut [Cookie], now: u64) -> (Vec<u64>, Option<Vec<u8>>) {
        // Existing cookies at the first snapshot may predate this version.
        let date = if self.initialized { now } else { 0 };
        let mut current = BTreeMap::new();
        let key = hmac::Key::new(hmac::HMAC_SHA256, &self.salt);
        let mut dates = Vec::with_capacity(cookies.len());
        let mut bytes = Vec::from(MAGIC.as_slice());
        bytes.extend_from_slice(&self.salt);
        for cookie in cookies {
            let id = Self::digest(&key, cookie);
            let timestamp = self.dates.get(&id).copied().unwrap_or(date);
            current.insert(id, timestamp);
            dates.push(timestamp);
            if timestamp != 0 && cookie.expires().is_some() {
                bytes.extend_from_slice(&timestamp.to_le_bytes());
                bytes.extend_from_slice(&id);
            }
        }
        self.initialized = true;
        let changed = self.dates != current;
        self.dates = current;
        (dates, changed.then_some(bytes))
    }
}

pub(in crate::linux::browser) struct CookieDates {
    index: RefCell<Index>,
    path: PathBuf,
    queued: Cell<bool>,
}

impl CookieDates {
    pub(in crate::linux::browser) fn start(
        manager: CookieManager,
        root: &Path,
    ) -> Option<Rc<Self>> {
        let path = root.join("WebKit/cookie-dates");
        let index = Index::read(&path).or_else(Index::new)?;
        let state = Rc::new(Self {
            index: RefCell::new(index),
            path,
            queued: Cell::new(false),
        });
        state.read(&manager);
        manager.connect_changed(glib::clone!(
            #[weak]
            state,
            move |manager| {
                if state.queued.replace(true) {
                    return;
                }
                let manager = manager.clone();
                let state = state.clone();
                glib::timeout_add_local_once(Duration::from_millis(300), move || {
                    state.queued.set(false);
                    state.read(&manager);
                });
            }
        ));
        Some(state)
    }

    fn read(self: &Rc<Self>, manager: &CookieManager) {
        manager.all_cookies(
            gio::Cancellable::NONE,
            glib::clone!(
                #[weak(rename_to=state)]
                self,
                move |result| {
                    if let Ok(mut cookies) = result {
                        state.record(&mut cookies);
                    }
                }
            ),
        );
    }

    fn record(&self, cookies: &mut [Cookie]) -> Vec<u64> {
        let (dates, change) = self
            .index
            .borrow_mut()
            .observe(cookies, permissions::now_secs());
        if let Some(bytes) = change {
            crate::background_write::queue(self.path.clone(), bytes);
        }
        dates
    }

    pub(super) async fn remove_recent(
        &self,
        manager: &CookieManager,
        seconds: u64,
    ) -> Result<(), String> {
        let mut cookies = manager
            .all_cookies_future()
            .await
            .map_err(|e| e.to_string())?;
        let dates = self.record(&mut cookies);
        let now = permissions::now_secs();
        let start = now.saturating_sub(seconds);
        let mut unknown = false;
        let mut removed = 0;
        for (cookie, date) in cookies.into_iter().zip(dates) {
            if date == 0 || date > now {
                unknown = true;
            } else if date >= start {
                manager
                    .delete_cookie_future(&cookie)
                    .await
                    .map_err(|e| e.to_string())?;
                removed += 1;
            }
        }
        self.record(
            &mut manager
                .all_cookies_future()
                .await
                .map_err(|e| e.to_string())?,
        );
        if unknown {
            return Err(format!(
                "Removed {removed} recent cookies. Some cookies have no known date. Choose Everything to remove them."
            ));
        }
        Ok(())
    }

    pub(super) fn cleared(&self) {
        self.record(&mut []);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(value: &str) -> Cookie {
        let mut c = Cookie::new("private-name", value, "example.org", "/", -1);
        c.set_expires(&glib::DateTime::from_unix_utc(2_000_000_000).unwrap());
        c
    }

    #[test]
    fn dates_follow_changes_and_unknown_ages_survive_restarts() {
        let mut state = Index::new().unwrap();
        let previous = sample("private-value");
        let (dates, _) = state.observe(&mut [previous.clone()], 100);
        assert_eq!(dates, [0]);
        let mut new = sample("other-value");
        new.set_path("/second");
        let (dates, data) = state.observe(&mut [previous.clone(), new.clone()], 230);
        assert_eq!(dates, [0, 230]);
        let data = data.unwrap();
        for text in ["private-name", "other-value", "example.org", "second"] {
            assert!(!data.windows(text.len()).any(|w| w == text.as_bytes()));
        }
        let path = std::env::temp_dir().join(format!("cookie-index-{}", session::new_slot_id()));
        fs::write(&path, &data).unwrap();
        let mut reopened = Index::read(&path).unwrap();
        fs::remove_file(path).unwrap();
        assert_eq!(
            reopened.observe(&mut [new.clone(), previous], 400).0,
            [230, 0]
        );
        new.set_value("changed");
        assert_eq!(reopened.observe(&mut [new], 500).0, [500]);
        let (_, empty) = reopened.observe(&mut [], 600);
        assert_eq!(empty.unwrap().len(), 40);
    }
}
