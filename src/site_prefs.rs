//! Per-site preferences, keyed by origin like [`crate::permissions`]. Today that is the page zoom and
//! the translation choice; the line format has a field name so later preferences can share the file.
//!
//! Pure logic and file I/O only. The file is `site-prefs.txt` in the profile directory, one value
//! per line:
//!
//! ```text
//! https://docs.example zoom 125
//! http://localhost:8080 zoom 80
//! https://lemonde.fr translate always
//! ```
//!
//! Each line is `<origin> <field> <value>`. The origin is the page's scheme, host and port (default
//! port dropped). A zoom equal to the `default_zoom` setting is never stored; any other one is, 100
//! included (a site kept at 100% while the default is 125). Blank lines, `#` comments,
//! unknown fields, unknown values and malformed lines are ignored, and the file is capped at [`MAX_FILE_BYTES`].
//! Guest sessions use [`SitePrefsStore::in_memory`], which never touches the disk.

use std::{
    collections::BTreeMap,
    fs::File,
    io::{self, Read},
    path::{Path, PathBuf},
};

pub use crate::permissions::origin_of;

pub const FILE_NAME: &str = "site-prefs.txt";
pub const MAX_FILE_BYTES: usize = 256 * 1024;
/// Why a change was refused when the file could not be read: saving would replace every stored line.
const UNREADABLE: &str = "the site preferences file could not be read, so it was not changed";
/// `load` reads a file over [`MAX_FILE_BYTES`] as unreadable, so one is never written.
const TOO_LARGE: &str = "the site preferences file would be too large to read back, so it was not changed";
/// Largest number of sites with stored preferences.
pub const MAX_SITES: usize = 2048;

/// Page zoom in percent. 100 is the default.
pub const ZOOM_DEFAULT: u16 = 100;
pub const ZOOM_MIN: u16 = 25;
pub const ZOOM_MAX: u16 = 500;
/// The zoom levels Ctrl+Plus and Ctrl+Minus step through, as in Chrome.
pub const ZOOM_STEPS: [u16; 17] = [
    25, 33, 50, 67, 75, 80, 90, 100, 110, 125, 150, 175, 200, 250, 300, 400, 500,
];

const HEADER: &str = "# Bowser per-site preferences: <origin> <field> <value>.\n\
# Fields: zoom (percent, 25 to 500), translate (always or never). A site without a line uses the defaults.\n";

/// The next zoom level above `percent`, or the maximum. Works from any value, not just a step.
pub fn zoom_in(percent: u16) -> u16 {
    ZOOM_STEPS
        .into_iter()
        .find(|step| *step > percent)
        .unwrap_or(ZOOM_MAX)
}

/// The next zoom level below `percent`, or the minimum.
pub fn zoom_out(percent: u16) -> u16 {
    ZOOM_STEPS
        .into_iter()
        .rev()
        .find(|step| *step < percent)
        .unwrap_or(ZOOM_MIN)
}

/// The zoom percent for a WebView2 zoom factor, clamped to the supported range. A non-finite factor
/// reads as the default.
pub fn percent_of_factor(factor: f64) -> u16 {
    if !factor.is_finite() {
        return ZOOM_DEFAULT;
    }
    (factor * 100.0)
        .round()
        .clamp(f64::from(ZOOM_MIN), f64::from(ZOOM_MAX)) as u16
}

/// A zoom command: Ctrl+Plus, Ctrl+Minus or Ctrl+0.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ZoomStep {
    In,
    Out,
    Reset,
}

impl ZoomStep {
    /// The zoom this command leads to from `current`, with Ctrl+0 going to 100.
    pub fn apply(self, current: u16) -> u16 {
        self.apply_with_default(current, ZOOM_DEFAULT)
    }

    /// The zoom this command leads to from `current`. Ctrl+0 goes to `default` (the `default_zoom`
    /// setting), the zoom a site with nothing stored shows.
    pub fn apply_with_default(self, current: u16, default: u16) -> u16 {
        match self {
            Self::In => zoom_in(current),
            Self::Out => zoom_out(current),
            Self::Reset => default.clamp(ZOOM_MIN, ZOOM_MAX),
        }
    }
}

/// The WebView2 zoom factor for a percent.
pub fn factor_of_percent(percent: u16) -> f64 {
    f64::from(percent.clamp(ZOOM_MIN, ZOOM_MAX)) / 100.0
}

/// The store shared between the app (zoom commands, navigation commits) and the user interface.
pub type SitePrefsHandle = std::rc::Rc<std::cell::RefCell<SitePrefsStore>>;

/// A site's page-translation choice. No stored value means "follow the global setting".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SiteTranslate {
    /// Translate pages from this site automatically (when the global automatic setting allows it).
    Always,
    /// Never offer to translate this site.
    Never,
}

impl SiteTranslate {
    fn key(self) -> &'static str {
        match self {
            Self::Always => "always",
            Self::Never => "never",
        }
    }

    fn parse(text: &str) -> Option<Self> {
        match text {
            "always" => Some(Self::Always),
            "never" => Some(Self::Never),
            _ => None,
        }
    }
}

/// What is stored for one site. Every field is optional: `None` means the default.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SitePrefs {
    pub zoom: Option<u16>,
    pub translate: Option<SiteTranslate>,
}

impl SitePrefs {
    fn is_default(self) -> bool {
        self.zoom.is_none() && self.translate.is_none()
    }
}

pub(crate) type Sites = BTreeMap<String, SitePrefs>;

/// Stored preferences, keyed by canonical origin. A change is written to disk before it counts, so
/// the in-memory store always matches the file.
#[derive(Debug, Default)]
pub struct SitePrefsStore {
    path: Option<PathBuf>,
    /// The file is there but could not be read, so nothing is saved over it.
    unreadable: bool,
    sites: Sites,
}

impl SitePrefsStore {
    /// Loads `path`. A missing file gives an empty store. An unreadable or oversized one also reads as
    /// empty, but its store refuses every change so the file is never overwritten.
    pub fn load(path: &Path) -> Self {
        let text = read_capped(path);
        Self {
            path: Some(path.to_path_buf()),
            sites: text.as_deref().map(parse).unwrap_or_default(),
            unreadable: text.is_none(),
        }
    }

    /// A store that is never written: guest sessions remember zoom for the session only.
    pub fn in_memory() -> Self {
        Self::default()
    }

    /// Whether changes are saved to disk.
    pub fn persists(&self) -> bool {
        self.path.is_some()
    }

    /// The stored zoom percent for an origin, or `None` for the default.
    pub fn zoom(&self, origin: &str) -> Option<u16> {
        self.sites.get(origin)?.zoom
    }

    /// The zoom a page at `uri` should show: its stored value, or `default` (the `default_zoom`
    /// setting) for a site with none. Non-web addresses and a stored value of exactly `default` both
    /// read as `default`.
    pub fn zoom_for_uri(&self, uri: &str, default: u16) -> u16 {
        origin_of(uri)
            .and_then(|origin| self.zoom(&origin))
            .unwrap_or(default)
    }

    /// Stores a zoom percent for one origin (`None` or 100 clears it), then saves. A value outside
    /// the supported range is clamped. On a failed save the previous value is restored.
    pub fn set_zoom(&mut self, origin: &str, percent: Option<u16>) -> io::Result<()> {
        self.set_zoom_with_default(origin, percent, ZOOM_DEFAULT)
    }

    /// [`Self::set_zoom`] when the `default_zoom` setting is `default`: that value (or `None`) clears
    /// the entry so the site follows the setting, and any other one is stored, 100 included.
    pub fn set_zoom_with_default(&mut self, origin: &str, percent: Option<u16>, default: u16) -> io::Result<()> {
        let wanted = percent
            .map(|value| value.clamp(ZOOM_MIN, ZOOM_MAX))
            .filter(|value| *value != default.clamp(ZOOM_MIN, ZOOM_MAX));
        self.update(origin, |prefs| {
            let changed = prefs.zoom != wanted;
            prefs.zoom = wanted;
            changed
        })
    }

    /// [`Self::set_zoom_with_default`] for the page's own zoom (Ctrl+wheel, one call per notch): the
    /// file is replaced on the writer thread ([`crate::background_write`]), a burst as one write. An
    /// unreadable file or a full store is still refused here.
    pub fn set_zoom_deferred(&mut self, origin: &str, percent: Option<u16>, default: u16) -> io::Result<()> {
        let wanted = percent
            .map(|value| value.clamp(ZOOM_MIN, ZOOM_MAX))
            .filter(|value| *value != default.clamp(ZOOM_MIN, ZOOM_MAX));
        let previous = self.sites.get(origin).copied();
        let mut next = previous.unwrap_or_default();
        if next.zoom == wanted {
            return Ok(());
        }
        next.zoom = wanted;
        let Some(path) = self.path.clone() else {
            self.write(origin, next);
            return Ok(());
        };
        if self.unreadable {
            return Err(io::Error::other(UNREADABLE));
        }
        if previous.is_none() && !next.is_default() && self.sites.len() >= MAX_SITES {
            return Err(io::Error::other("too many sites with stored preferences"));
        }
        self.write(origin, next);
        let text = serialise(&self.sites);
        if text.len() > MAX_FILE_BYTES {
            self.write(origin, previous.unwrap_or_default());
            return Err(io::Error::other(TOO_LARGE));
        }
        crate::background_write::queue(path, text.into_bytes());
        Ok(())
    }

    /// The stored translation choice for an origin, or `None` to follow the global setting.
    pub fn translate(&self, origin: &str) -> Option<SiteTranslate> {
        self.sites.get(origin)?.translate
    }

    /// Stores (or with `None` clears) the translation choice for one origin, then saves. On a failed
    /// save the previous value is restored. The app never calls this for a private tab.
    pub fn set_translate(&mut self, origin: &str, choice: Option<SiteTranslate>) -> io::Result<()> {
        self.update(origin, |prefs| {
            let changed = prefs.translate != choice;
            prefs.translate = choice;
            changed
        })
    }

    /// Applies `change` to one origin's preferences and saves. `change` returns whether it altered
    /// anything. A failed save puts the previous value back.
    fn update(&mut self, origin: &str, change: impl FnOnce(&mut SitePrefs) -> bool) -> io::Result<()> {
        let previous = self.sites.get(origin).copied();
        let mut next = previous.unwrap_or_default();
        if !change(&mut next) {
            return Ok(());
        }
        if previous.is_none() && !next.is_default() && self.sites.len() >= MAX_SITES {
            return Err(io::Error::other("too many sites with stored preferences"));
        }
        self.write(origin, next);
        if let Err(error) = self.save() {
            match previous {
                Some(prefs) => self.write(origin, prefs),
                None => {
                    self.sites.remove(origin);
                }
            }
            return Err(error);
        }
        Ok(())
    }

    /// Forgets every site's stored zoom and translation choice (Delete Browsing Data, site
    /// settings), then saves. Returns how many sites had one. A failed save puts them back.
    pub fn clear_all(&mut self) -> io::Result<usize> {
        if self.sites.is_empty() {
            return Ok(0);
        }
        let previous = std::mem::take(&mut self.sites);
        let count = previous.len();
        if let Err(error) = self.save() {
            self.sites = previous;
            return Err(error);
        }
        Ok(count)
    }

    /// Number of sites with at least one stored preference.
    pub fn len(&self) -> usize {
        self.sites.len()
    }

    pub fn is_empty(&self) -> bool {
        self.sites.is_empty()
    }

    fn write(&mut self, origin: &str, prefs: SitePrefs) {
        if prefs.is_default() {
            self.sites.remove(origin);
        } else {
            self.sites.insert(origin.to_owned(), prefs);
        }
    }

    fn save(&self) -> io::Result<()> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        if self.unreadable {
            return Err(io::Error::other(UNREADABLE));
        }
        let text = serialise(&self.sites);
        if text.len() > MAX_FILE_BYTES {
            return Err(io::Error::other(TOO_LARGE));
        }
        // In order with a zoom still queued for the writer thread.
        crate::background_write::write_now(path, text.as_bytes())
    }
}

pub(crate) fn parse(text: &str) -> Sites {
    let mut sites = Sites::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut fields = line.split_whitespace();
        let (Some(origin), Some(field), Some(value), None) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        let Some(origin) = origin_of(origin) else {
            continue;
        };
        match field {
            "zoom" => {
                let Some(zoom) = value
                    .parse::<u16>()
                    .ok()
                    .filter(|zoom| (ZOOM_MIN..=ZOOM_MAX).contains(zoom))
                else {
                    continue;
                };
                if !sites.contains_key(&origin) && sites.len() >= MAX_SITES {
                    break;
                }
                sites.entry(origin).or_default().zoom = Some(zoom);
            }
            "translate" => {
                let Some(choice) = SiteTranslate::parse(value) else {
                    continue;
                };
                if !sites.contains_key(&origin) && sites.len() >= MAX_SITES {
                    break;
                }
                sites.entry(origin).or_default().translate = Some(choice);
            }
            _ => continue,
        }
    }
    sites
}

pub(crate) fn serialise(sites: &Sites) -> String {
    let mut text = String::from(HEADER);
    for (origin, prefs) in sites {
        if let Some(zoom) = prefs.zoom {
            text.push_str(&format!("{origin} zoom {zoom}\n"));
        }
        if let Some(choice) = prefs.translate {
            text.push_str(&format!("{origin} translate {}\n", choice.key()));
        }
    }
    text
}

/// The file's text: empty when there is no file. A byte that is not UTF-8 (a hand edit saved as
/// ANSI) spoils only its own line, never every other one. `None` when a file is there but cannot be
/// read (locked, oversized): the store then refuses to save, so a change cannot replace what is in it.
fn read_capped(path: &Path) -> Option<String> {
    let mut bytes = Vec::new();
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Some(String::new()),
        Err(_) => return None,
    };
    file.take(MAX_FILE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() > MAX_FILE_BYTES {
        return None;
    }
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn temp_file(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("bowser-site-prefs-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir.join(FILE_NAME)
    }

    #[test]
    fn clear_all_forgets_every_site_on_disk() {
        let path = temp_file("clear-all");
        let mut store = SitePrefsStore::load(&path);
        assert_eq!(store.clear_all().unwrap(), 0);
        store.set_zoom("https://a.test", Some(150)).unwrap();
        store.set_translate("https://b.test", Some(SiteTranslate::Never)).unwrap();
        assert_eq!(store.clear_all().unwrap(), 2);
        assert!(store.is_empty());
        assert!(SitePrefsStore::load(&path).is_empty(), "the file is empty too");
        // In-memory stores (guests) clear too, with nothing to write.
        let mut guest = SitePrefsStore::in_memory();
        guest.set_zoom("https://a.test", Some(150)).unwrap();
        assert_eq!(guest.clear_all().unwrap(), 1);
    }

    #[test]
    fn zoom_steps_are_the_chrome_levels_in_order() {
        assert_eq!(ZOOM_STEPS.first(), Some(&ZOOM_MIN));
        assert_eq!(ZOOM_STEPS.last(), Some(&ZOOM_MAX));
        assert!(ZOOM_STEPS.windows(2).all(|pair| pair[0] < pair[1]));
        assert!(ZOOM_STEPS.contains(&ZOOM_DEFAULT));
    }

    #[test]
    fn zooming_in_and_out_walks_the_steps_and_stops_at_the_limits() {
        assert_eq!(zoom_in(100), 110);
        assert_eq!(zoom_in(110), 125);
        assert_eq!(zoom_out(100), 90);
        assert_eq!(zoom_out(25), 25);
        assert_eq!(zoom_in(500), 500);
        assert_eq!(zoom_out(26), 25);
        // From a value between steps (a pinch or wheel result), the next step in that direction.
        assert_eq!(zoom_in(105), 110);
        assert_eq!(zoom_out(105), 100);
        // Walking all the way up and down visits every step once.
        let mut value = ZOOM_MIN;
        let mut up = vec![value];
        while value != ZOOM_MAX {
            value = zoom_in(value);
            up.push(value);
        }
        assert_eq!(up, ZOOM_STEPS);
        let mut down = vec![value];
        while value != ZOOM_MIN {
            value = zoom_out(value);
            down.push(value);
        }
        down.reverse();
        assert_eq!(down, ZOOM_STEPS);
    }

    #[test]
    fn zoom_commands_step_from_the_current_value_and_reset_goes_to_100() {
        assert_eq!(ZoomStep::In.apply(100), 110);
        assert_eq!(ZoomStep::Out.apply(100), 90);
        assert_eq!(ZoomStep::Reset.apply(250), 100);
        assert_eq!(ZoomStep::Reset.apply(100), 100);
        assert_eq!(ZoomStep::In.apply(ZOOM_MAX), ZOOM_MAX);
        assert_eq!(ZoomStep::Out.apply(ZOOM_MIN), ZOOM_MIN);
    }

    #[test]
    fn factors_convert_to_clamped_percent_and_back() {
        assert_eq!(percent_of_factor(1.0), 100);
        assert_eq!(percent_of_factor(1.25), 125);
        assert_eq!(percent_of_factor(0.8), 80);
        assert_eq!(percent_of_factor(0.01), ZOOM_MIN);
        assert_eq!(percent_of_factor(99.0), ZOOM_MAX);
        assert_eq!(percent_of_factor(f64::NAN), ZOOM_DEFAULT);
        assert_eq!(percent_of_factor(f64::INFINITY), ZOOM_DEFAULT);
        assert!((factor_of_percent(125) - 1.25).abs() < 1e-9);
        assert!((factor_of_percent(5) - 0.25).abs() < 1e-9);
        assert!((factor_of_percent(900) - 5.0).abs() < 1e-9);
    }

    #[test]
    fn parse_is_tolerant_and_keeps_only_valid_zoom_lines() {
        let sites = parse(
            "# comment\n\n\
             https://a.test zoom 125\n\
             https://a.test zoom 150\n\
             https://b.test zoom 100\n\
             https://c.test zoom 24\n\
             https://c.test zoom 501\n\
             https://c.test zoom abc\n\
             https://c.test zoom -5\n\
             https://c.test zoom\n\
             https://c.test zoom 125 extra\n\
             https://c.test colour blue\n\
             file:///x.html zoom 150\n\
             HTTPS://D.test:443 zoom 200\n",
        );
        assert_eq!(sites.len(), 3, "{sites:?}");
        assert_eq!(sites["https://a.test"].zoom, Some(150), "a later line replaces an earlier one");
        assert_eq!(sites["https://b.test"].zoom, Some(100), "100 is kept: the default zoom may differ");
        assert_eq!(sites["https://d.test"].zoom, Some(200));
    }

    #[test]
    fn serialise_round_trips_and_is_sorted() {
        let mut sites = Sites::new();
        sites.insert("https://z.test".to_owned(), SitePrefs { zoom: Some(80), translate: None });
        sites.insert("https://a.test:8443".to_owned(), SitePrefs { zoom: Some(175), translate: None });
        sites.insert("https://none.test".to_owned(), SitePrefs { zoom: None, translate: None });
        let text = serialise(&sites);
        assert!(text.ends_with("https://a.test:8443 zoom 175\nhttps://z.test zoom 80\n"), "{text}");
        let parsed = parse(&text);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed["https://z.test"].zoom, Some(80));
    }

    #[test]
    fn zoom_persists_across_a_reload_and_is_keyed_by_exact_origin() {
        let path = temp_file("persist");
        {
            let mut store = SitePrefsStore::load(&path);
            assert!(store.persists());
            store.set_zoom("https://a.test", Some(125)).unwrap();
            store.set_zoom("http://localhost:8080", Some(80)).unwrap();
        }
        let reloaded = SitePrefsStore::load(&path);
        assert_eq!(reloaded.zoom_for_uri("https://a.test/some/page?q=1", 100), 125);
        assert_eq!(reloaded.zoom_for_uri("http://localhost:8080/x", 100), 80);
        assert_eq!(reloaded.zoom_for_uri("http://a.test/", 100), 100, "scheme differs");
        assert_eq!(reloaded.zoom_for_uri("https://sub.a.test/", 100), 100, "host differs");
        assert_eq!(reloaded.zoom_for_uri("https://a.test:8443/", 100), 100, "port differs");
        assert_eq!(reloaded.zoom_for_uri("file:///C:/x.html", 100), 100);
        assert_eq!(reloaded.zoom_for_uri("not a url", 100), 100);
        assert_eq!(reloaded.zoom_for_uri("https://no-override.test/", 150), 150, "a configured default is used when a site has no override");
    }

    #[test]
    fn resetting_to_the_default_removes_the_line() {
        let path = temp_file("reset");
        let mut store = SitePrefsStore::load(&path);
        store.set_zoom("https://a.test", Some(150)).unwrap();
        store.set_zoom("https://a.test", Some(100)).unwrap();
        assert!(store.is_empty());
        let text = fs::read_to_string(&path).unwrap();
        assert!(!text.lines().any(|line| line.starts_with("https://")), "{text}");
        store.set_zoom("https://a.test", Some(150)).unwrap();
        store.set_zoom("https://a.test", None).unwrap();
        assert_eq!(store.zoom("https://a.test"), None);
    }

    #[test]
    fn out_of_range_values_are_clamped_when_set() {
        let mut store = SitePrefsStore::in_memory();
        store.set_zoom("https://a.test", Some(9000)).unwrap();
        assert_eq!(store.zoom("https://a.test"), Some(ZOOM_MAX));
        store.set_zoom("https://a.test", Some(1)).unwrap();
        assert_eq!(store.zoom("https://a.test"), Some(ZOOM_MIN));
    }

    #[test]
    fn an_in_memory_store_remembers_but_never_writes() {
        let mut store = SitePrefsStore::in_memory();
        assert!(!store.persists());
        store.set_zoom("https://a.test", Some(150)).unwrap();
        assert_eq!(store.zoom_for_uri("https://a.test/", 100), 150);
    }

    #[test]
    fn a_failed_save_restores_the_previous_value() {
        let dir = std::env::temp_dir().join(format!(
            "bowser-site-prefs-{}-missing",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        let mut store = SitePrefsStore::load(&dir.join(FILE_NAME));
        assert!(store.set_zoom("https://a.test", Some(150)).is_err(), "the parent directory does not exist");
        assert_eq!(store.zoom("https://a.test"), None);
        assert!(store.is_empty());
    }

    #[test]
    fn oversized_or_unreadable_files_give_an_empty_store() {
        let path = temp_file("oversized");
        let mut big = String::new();
        while big.len() <= MAX_FILE_BYTES {
            big.push_str("https://a.test zoom 150\n");
        }
        fs::write(&path, big).unwrap();
        assert_eq!(SitePrefsStore::load(&path).zoom("https://a.test"), None);
        assert!(SitePrefsStore::load(&path.with_file_name("absent.txt")).is_empty());
        fs::write(&path, [0xff, 0xfe, 0x00]).unwrap();
        assert!(SitePrefsStore::load(&path).is_empty(), "not UTF-8");
    }

    #[test]
    fn the_site_count_is_capped_in_parse_and_set() {
        let mut text = String::new();
        for index in 0..MAX_SITES + 10 {
            text.push_str(&format!("https://site{index}.test zoom 150\n"));
        }
        assert_eq!(parse(&text).len(), MAX_SITES);
        let mut store = SitePrefsStore::in_memory();
        for index in 0..MAX_SITES {
            store.set_zoom(&format!("https://site{index}.test"), Some(150)).unwrap();
        }
        assert!(store.set_zoom("https://extra.test", Some(150)).is_err());
        assert_eq!(store.zoom("https://extra.test"), None);
        store.set_zoom("https://site0.test", Some(200)).unwrap();
        store.set_zoom("https://site1.test", None).unwrap();
        assert_eq!(store.len(), MAX_SITES - 1);
    }

    #[test]
    fn translate_lines_round_trip_and_coexist_with_zoom() {
        let path = temp_file("translate");
        {
            let mut store = SitePrefsStore::load(&path);
            store.set_translate("https://lemonde.fr", Some(SiteTranslate::Always)).unwrap();
            store.set_translate("https://a.test", Some(SiteTranslate::Never)).unwrap();
            store.set_zoom("https://a.test", Some(125)).unwrap();
        }
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("https://lemonde.fr translate always\n"), "{text}");
        assert!(text.contains("https://a.test translate never\n"), "{text}");
        let reloaded = SitePrefsStore::load(&path);
        assert_eq!(reloaded.translate("https://lemonde.fr"), Some(SiteTranslate::Always));
        assert_eq!(reloaded.translate("https://a.test"), Some(SiteTranslate::Never));
        assert_eq!(reloaded.zoom("https://a.test"), Some(125));
        assert_eq!(reloaded.translate("https://other.test"), None);
        assert_eq!(reloaded.len(), 2);
    }

    #[test]
    fn unknown_translate_values_are_ignored_and_clearing_removes_the_line() {
        let sites = parse(
            "https://a.test translate maybe\n\
             https://b.test translate ALWAYS\n\
             https://c.test translate always extra\n\
             https://d.test translate never\n",
        );
        assert_eq!(sites.len(), 1, "{sites:?}");
        assert_eq!(sites["https://d.test"].translate, Some(SiteTranslate::Never));

        let mut store = SitePrefsStore::in_memory();
        store.set_translate("https://a.test", Some(SiteTranslate::Always)).unwrap();
        store.set_translate("https://a.test", None).unwrap();
        assert!(store.is_empty());
        // Clearing one field keeps the other.
        store.set_zoom("https://a.test", Some(150)).unwrap();
        store.set_translate("https://a.test", Some(SiteTranslate::Never)).unwrap();
        store.set_zoom("https://a.test", None).unwrap();
        assert_eq!(store.translate("https://a.test"), Some(SiteTranslate::Never));
    }

    /// R-14: every Ctrl+wheel notch stored the site's zoom with a temp write, `sync_all` and rename
    /// on the UI thread. The page's own zoom changes are now queued for the writer thread: a burst
    /// of notches writes nothing on the calling thread and lands as the last value.
    #[test]
    fn a_burst_of_wheel_zoom_changes_never_writes_on_the_calling_thread() {
        let path = temp_file("wheel-zoom");
        let mut store = SitePrefsStore::load(&path);
        {
            let _held = crate::background_write::hold_writes();
            for percent in (110..=200).step_by(10) {
                store.set_zoom_deferred("https://a.test", Some(percent), 100).unwrap();
            }
            assert_eq!(store.zoom("https://a.test"), Some(200));
            assert!(!path.exists(), "a wheel notch wrote site-prefs.txt on the calling thread");
        }
        crate::background_write::flush();
        assert_eq!(SitePrefsStore::load(&path).zoom("https://a.test"), Some(200));
        // A store whose file could not be read still refuses at once, and nothing is queued.
        fs::write(&path, vec![b'x'; MAX_FILE_BYTES + 1]).unwrap();
        let mut unreadable = SitePrefsStore::load(&path);
        assert!(unreadable.set_zoom_deferred("https://b.test", Some(150), 100).is_err());
        assert_eq!(unreadable.zoom("https://b.test"), None);
        crate::background_write::flush();
        assert_eq!(fs::metadata(&path).unwrap().len(), MAX_FILE_BYTES as u64 + 1);
    }

    #[test]
    fn a_site_kept_at_100_percent_survives_a_default_zoom_of_125_and_a_reload() {
        let path = temp_file("zoom100");
        let mut store = SitePrefsStore::load(&path);
        store.set_zoom_with_default("https://a.test", Some(100), 125).unwrap();
        assert_eq!(store.zoom_for_uri("https://a.test/", 125), 100, "the user chose 100% for this site");
        assert_eq!(SitePrefsStore::load(&path).zoom_for_uri("https://a.test/", 125), 100, "after a restart too");
        // Choosing the default itself clears the entry, so the site follows the setting again.
        store.set_zoom_with_default("https://a.test", Some(125), 125).unwrap();
        assert_eq!(store.zoom("https://a.test"), None);
        assert_eq!(store.zoom_for_uri("https://a.test/", 150), 150);
        assert_eq!(ZoomStep::Reset.apply_with_default(200, 125), 125, "Ctrl+0 goes to the default zoom");
        assert_eq!(ZoomStep::In.apply_with_default(100, 125), 110);
    }

    #[test]
    fn one_byte_that_is_not_utf8_keeps_every_other_site_and_the_next_change_keeps_them_too() {
        let path = temp_file("bad-byte");
        let mut bytes = b"https://a.test zoom 150\nhttps://a.test translate never\n# caf".to_vec();
        bytes.extend_from_slice(&[0xE9, b'\n']);
        fs::write(&path, bytes).unwrap();
        let mut store = SitePrefsStore::load(&path);
        assert_eq!(store.zoom("https://a.test"), Some(150), "the valid line is read");
        store.set_zoom("https://b.test", Some(125)).unwrap();
        let reloaded = SitePrefsStore::load(&path);
        assert_eq!(reloaded.zoom("https://a.test"), Some(150), "a later change does not wipe a.test");
        assert_eq!(reloaded.translate("https://a.test"), Some(SiteTranslate::Never));
        assert_eq!(reloaded.zoom("https://b.test"), Some(125));
    }

    #[test]
    fn a_file_that_cannot_be_read_is_never_overwritten_by_a_change() {
        let path = temp_file("oversized-kept");
        let mut big = String::new();
        while big.len() <= MAX_FILE_BYTES {
            big.push_str("https://a.test zoom 150\n");
        }
        fs::write(&path, &big).unwrap();
        let mut store = SitePrefsStore::load(&path);
        assert!(store.set_zoom("https://b.test", Some(125)).is_err());
        assert!(store.set_translate("https://b.test", Some(SiteTranslate::Always)).is_err());
        assert_eq!(store.zoom("https://b.test"), None, "a refused change does not count");
        assert_eq!(fs::read_to_string(&path).unwrap(), big, "the file is unchanged");
        let mut missing = SitePrefsStore::load(&path.with_file_name("absent.txt"));
        missing.set_zoom("https://b.test", Some(125)).unwrap();
    }

    #[test]
    fn an_in_memory_store_never_writes_translate_choices_either() {
        let mut store = SitePrefsStore::in_memory();
        store.set_translate("https://a.test", Some(SiteTranslate::Always)).unwrap();
        assert!(!store.persists());
        assert_eq!(store.translate("https://a.test"), Some(SiteTranslate::Always));
    }
}
