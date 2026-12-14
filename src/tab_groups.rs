//! Smart tab group primitives: registrable-domain keys and per-domain group
//! preferences.
//!
//! This module is pure metadata. It never touches tabs, WebViews, or timers.
//! Keys are derived only from a committed HTTP(S) [`Url`] using the static
//! Public Suffix List embedded in the `psl` crate (private suffixes included),
//! so no network lookup or refresh ever happens.
//!
//! [`GroupPreferences`] stores only a per-domain [`GroupMode`], collapsed flag,
//! optional island name, and optional island colour. Load it once at startup
//! with [`GroupPreferences::load`] and call [`GroupPreferences::save`] after an
//! explicit user change.
//!
//! Besides site groups there are *manual* groups ([`TabGroupKey::Manual`]): groups the user made
//! from the tab menu ("Add tab to new group"), with no site behind them. Their name, colour and
//! collapsed flag ride along in [`GroupPreferences`] so every projection sees them, but they are
//! never written to `tab-groups.txt`: a manual group belongs to its tabs, so it is saved with the
//! session (`session.rs`) and comes back with them. A tab in a manual group is never part of a site
//! group, so automatic grouping can never pull it out.

use std::collections::BTreeMap;
use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::Path;

use crate::tabs::TabId;
use url::{Host, Url};

/// File name within Bowser's local settings directory (`%LOCALAPPDATA%\Bowser`).
pub const FILE_NAME: &str = "tab-groups.txt";
/// Largest settings file that will be read or written.
pub const MAX_FILE_BYTES: usize = 256 * 1024;
/// Largest number of non-default domain entries kept.
pub const MAX_ENTRIES: usize = 512;

/// Version 2 header. Version 1 files (mode and collapsed only) are still read.
const HEADER: &str = "bowser-tab-groups 2";
const HEADER_V1: &str = "bowser-tab-groups 1";
const MAX_DOMAIN_BYTES: usize = 253;
/// Number of island colours. Stored colour ids are `0..COLOUR_COUNT`.
pub const COLOUR_COUNT: usize = 8;
/// Longest island name, in characters, after cleaning.
pub const MAX_NAME_CHARS: usize = 48;

/// Canonical registrable domain (for example `example.co.uk`) in lowercase
/// ASCII/punycode. A `DomainKey` can only be built through validation, so it
/// can never hold a URL, path, port, credentials, or an IP address.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DomainKey(String);

impl DomainKey {
    /// Key for a committed HTTP(S) URL, or `None` for non-web schemes, IP
    /// addresses, single-label hosts, and hosts with no registrable domain.
    /// Scheme and port never affect the key.
    pub fn from_url(url: &Url) -> Option<Self> {
        if !matches!(url.scheme(), "http" | "https") {
            return None;
        }
        match url.host()? {
            Host::Domain(host) => Self::from_host(host),
            Host::Ipv4(_) | Host::Ipv6(_) => None,
        }
    }

    /// Parses an already-canonical key, as stored in the settings file.
    /// Rejects anything that is not exactly its own registrable domain.
    pub fn parse(text: &str) -> Option<Self> {
        let key = Self::from_host(text)?;
        (key.0 == text).then_some(key)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    fn from_host(host: &str) -> Option<Self> {
        // One trailing dot denotes a fully qualified name; it is not part of
        // the grouping identity.
        let host = host.strip_suffix('.').unwrap_or(host);
        if host.is_empty()
            || host.len() > MAX_DOMAIN_BYTES
            || !host.contains('.')
            || !host.split('.').all(valid_label)
            // psl expects lowercase ASCII; `Url` already supplies it.
            || host.bytes().any(|byte| byte.is_ascii_uppercase())
        {
            return None;
        }
        // `None` when the host is itself a public suffix.
        let domain = psl::domain(host.as_bytes())?;
        let domain = std::str::from_utf8(domain.as_bytes()).ok()?;
        Some(Self(domain.to_owned()))
    }
}

impl fmt::Display for DomainKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Whether `url` is a results page of a well-known search engine. Searches on one engine are
/// unrelated to each other, so such a page is never grouped by its site. Only a results URL counts,
/// with a query in it: the engine's other pages (mail, documents, its home page) still group.
pub fn is_search_results(url: &Url) -> bool {
    let Some(key) = DomainKey::from_url(url) else {
        return false;
    };
    let host = url.host_str().unwrap_or_default();
    let path = url.path();
    let has = |names: &[&str]| {
        url.query_pairs()
            .any(|(name, value)| names.contains(&&*name) && !value.trim().is_empty())
    };
    match key.as_str() {
        domain if domain.starts_with("google.") => {
            matches!(host.strip_prefix("www."), Some(rest) if rest == domain)
                && path == "/search"
                && has(&["q"])
        }
        // Covers both duckduckgo.com/?q= and html.duckduckgo.com/html/?q=.
        "duckduckgo.com" => has(&["q"]),
        "bing.com" => path.starts_with("/search") && has(&["q"]),
        "yahoo.com" => host == "search.yahoo.com" && has(&["p"]),
        "brave.com" => host == "search.brave.com" && path.starts_with("/search") && has(&["q"]),
        "ecosia.org" => path.starts_with("/search") && has(&["q"]),
        "startpage.com" => path.ends_with("/search") && has(&["query"]),
        "kagi.com" => path.starts_with("/search") && has(&["q"]),
        _ => false,
    }
}

fn valid_label(label: &str) -> bool {
    !label.is_empty()
        && label.len() <= 63
        && label
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

/// How a domain's tabs are grouped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GroupMode {
    /// Group once at least two unpinned tabs share the domain.
    #[default]
    Auto,
    /// Group even a single unpinned tab.
    Always,
    /// Never group this domain.
    Never,
}

impl GroupMode {
    /// Whether `unpinned_members` tabs of one domain form a group. Callers
    /// must exclude pinned tabs from the count.
    pub fn forms_group(self, unpinned_members: usize) -> bool {
        match self {
            Self::Auto => unpinned_members >= 2,
            Self::Always => unpinned_members >= 1,
            Self::Never => false,
        }
    }

    fn token(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Always => "always",
            Self::Never => "never",
        }
    }

    fn from_token(token: &str) -> Option<Self> {
        match token {
            "auto" => Some(Self::Auto),
            "always" => Some(Self::Always),
            "never" => Some(Self::Never),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct Entry {
    mode: GroupMode,
    collapsed: bool,
    /// Index into the island colours, or `None` for the theme accent.
    colour: Option<u8>,
    /// Cleaned user name for the island, or `None` for no name.
    name: Option<String>,
}

impl Entry {
    fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// Trims, drops control characters, and caps the length. Returns `None` for an empty result, so
/// a blank name is the same as no name.
pub fn clean_name(text: &str) -> Option<String> {
    let kept: String = text
        .chars()
        .filter(|character| !character.is_control())
        .take(MAX_NAME_CHARS)
        .collect();
    let trimmed = kept.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

#[derive(Debug)]
pub enum PreferencesError {
    /// Setting this would exceed [`MAX_ENTRIES`] non-default domains.
    TooManyEntries,
    /// The file is larger than [`MAX_FILE_BYTES`].
    TooLarge,
    /// The file is not a valid version-1 preferences file.
    Malformed,
    Io(io::Error),
}

impl fmt::Display for PreferencesError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooManyEntries => write!(f, "Too many tab group preferences."),
            Self::TooLarge => write!(f, "The tab group preferences file is too large."),
            Self::Malformed => write!(f, "The tab group preferences file is not valid."),
            Self::Io(_) => write!(f, "The tab group preferences could not be read or saved."),
        }
    }
}

impl std::error::Error for PreferencesError {}

impl From<io::Error> for PreferencesError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// Identity of a manual tab group, unique within one window. Ids start at 1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ManualGroupId(pub u32);

/// Display state of a manual group. Kept in memory and in the session file, never in
/// `tab-groups.txt`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ManualGroup {
    /// Cleaned user name, or `None` for the default ("Group 1").
    pub name: Option<String>,
    /// Index into the island colours, or `None` for the theme accent.
    pub colour: Option<u8>,
    pub collapsed: bool,
}

/// Most manual groups one window keeps. Creating one more is refused.
pub const MAX_MANUAL_GROUPS: usize = 64;

/// Name shown for a manual group the user has not named.
pub fn default_manual_name(id: ManualGroupId) -> String {
    format!("Group {}", id.0)
}

/// Per-domain grouping mode and collapsed state. Domains left at the default
/// (Auto, expanded) are not stored. Manual groups are kept alongside (see the module notes) and
/// are never serialized here.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GroupPreferences {
    entries: BTreeMap<DomainKey, Entry>,
    manual: BTreeMap<ManualGroupId, ManualGroup>,
}

impl GroupPreferences {
    /// Synchronise profile-wide website choices without sharing window-local manual groups.
    pub fn sync_sites(&mut self, other: &Self) {
        self.entries.clone_from(&other.entries);
    }

    // ----- manual groups -----

    /// Makes a new manual group and returns its id: one more than the highest id in use, so ids
    /// stay small and readable ("Group 3"). `None` when [`MAX_MANUAL_GROUPS`] already exist.
    pub fn create_manual_group(&mut self) -> Option<ManualGroupId> {
        if self.manual.len() >= MAX_MANUAL_GROUPS {
            return None;
        }
        let next = self.manual.keys().next_back().map_or(1, |id| id.0.saturating_add(1));
        let id = ManualGroupId(next);
        self.manual.insert(id, ManualGroup::default());
        Some(id)
    }

    pub fn manual_group(&self, id: ManualGroupId) -> Option<&ManualGroup> {
        self.manual.get(&id)
    }

    /// Every manual group, by id.
    pub fn manual_groups(&self) -> impl Iterator<Item = (ManualGroupId, &ManualGroup)> {
        self.manual.iter().map(|(id, group)| (*id, group))
    }

    /// Forgets every manual group for which `keep` is false. Returns whether any went.
    pub fn retain_manual_groups(&mut self, mut keep: impl FnMut(ManualGroupId) -> bool) -> bool {
        let before = self.manual.len();
        self.manual.retain(|id, _| keep(*id));
        self.manual.len() != before
    }

    // ----- any group, by key -----

    /// The name the user gave the group, if any.
    pub fn group_name(&self, key: &TabGroupKey) -> Option<&str> {
        match key {
            TabGroupKey::Domain(domain) => self.name(domain),
            TabGroupKey::Manual(id) => self.manual.get(id).and_then(|group| group.name.as_deref()),
        }
    }

    /// The group's colour index, or `None` for the theme accent.
    pub fn group_colour(&self, key: &TabGroupKey) -> Option<u8> {
        match key {
            TabGroupKey::Domain(domain) => self.colour(domain),
            TabGroupKey::Manual(id) => self.manual.get(id).and_then(|group| group.colour),
        }
    }

    pub fn group_collapsed(&self, key: &TabGroupKey) -> bool {
        match key {
            TabGroupKey::Domain(domain) => self.is_collapsed(domain),
            TabGroupKey::Manual(id) => self.manual.get(id).is_some_and(|group| group.collapsed),
        }
    }

    /// Sets the collapsed flag of any group; returns whether anything changed. An unknown manual
    /// group changes nothing.
    pub fn set_group_collapsed(
        &mut self,
        key: &TabGroupKey,
        collapsed: bool,
    ) -> Result<bool, PreferencesError> {
        match key {
            TabGroupKey::Domain(domain) => self.set_collapsed(domain, collapsed),
            TabGroupKey::Manual(id) => Ok(self.update_manual(*id, |group| group.collapsed = collapsed)),
        }
    }

    /// Renames any group after [`clean_name`]; a blank name clears it.
    pub fn set_group_name(&mut self, key: &TabGroupKey, name: &str) -> Result<bool, PreferencesError> {
        match key {
            TabGroupKey::Domain(domain) => self.set_name(domain, name),
            TabGroupKey::Manual(id) => {
                let name = clean_name(name);
                Ok(self.update_manual(*id, |group| group.name = name))
            }
        }
    }

    /// Recolours any group; `None` restores the theme accent. Colour ids at or above
    /// [`COLOUR_COUNT`] are rejected without changing anything.
    pub fn set_group_colour(
        &mut self,
        key: &TabGroupKey,
        colour: Option<u8>,
    ) -> Result<bool, PreferencesError> {
        match key {
            TabGroupKey::Domain(domain) => self.set_colour(domain, colour),
            TabGroupKey::Manual(id) => {
                if colour.is_some_and(|id| usize::from(id) >= COLOUR_COUNT) {
                    return Err(PreferencesError::Malformed);
                }
                Ok(self.update_manual(*id, |group| group.colour = colour))
            }
        }
    }

    fn update_manual(&mut self, id: ManualGroupId, change: impl FnOnce(&mut ManualGroup)) -> bool {
        let Some(group) = self.manual.get_mut(&id) else {
            return false;
        };
        let before = group.clone();
        change(group);
        *group != before
    }

    // ----- site groups -----

    pub fn mode(&self, key: &DomainKey) -> GroupMode {
        self.entries.get(key).map_or(GroupMode::Auto, |e| e.mode)
    }

    pub fn is_collapsed(&self, key: &DomainKey) -> bool {
        self.entries.get(key).is_some_and(|e| e.collapsed)
    }

    /// The island's name, when the user has set one.
    pub fn name(&self, key: &DomainKey) -> Option<&str> {
        self.entries.get(key).and_then(|e| e.name.as_deref())
    }

    /// The island's colour index, or `None` for the theme accent.
    pub fn colour(&self, key: &DomainKey) -> Option<u8> {
        self.entries.get(key).and_then(|e| e.colour)
    }

    /// Whether `unpinned_members` tabs of `key` form a group under the user's
    /// mode for that domain.
    pub fn forms_group(&self, key: &DomainKey, unpinned_members: usize) -> bool {
        self.mode(key).forms_group(unpinned_members)
    }

    /// Sets the mode; returns whether anything changed (and so needs saving).
    pub fn set_mode(&mut self, key: &DomainKey, mode: GroupMode) -> Result<bool, PreferencesError> {
        self.update(key, |entry| entry.mode = mode)
    }

    /// Sets the collapsed flag; returns whether anything changed.
    pub fn set_collapsed(
        &mut self,
        key: &DomainKey,
        collapsed: bool,
    ) -> Result<bool, PreferencesError> {
        self.update(key, |entry| entry.collapsed = collapsed)
    }

    /// These preferences, but with the collapsed flag of every domain taken from `current`. Undo
    /// restores names, colours and modes without reverting a collapse or expand made since.
    pub fn with_collapse_from(&self, current: &Self) -> Self {
        let mut merged = self.clone();
        let domains: std::collections::BTreeSet<&DomainKey> =
            self.entries.keys().chain(current.entries.keys()).collect();
        for domain in domains {
            let mut entry = merged.entries.remove(domain).unwrap_or_default();
            entry.collapsed = current.is_collapsed(domain);
            if !entry.is_default() {
                merged.entries.insert(domain.clone(), entry);
            }
        }
        // A manual group that still exists keeps its current fold; one that undo brings back keeps
        // the fold it had then.
        for (id, group) in &mut merged.manual {
            if let Some(now) = current.manual.get(id) {
                group.collapsed = now.collapsed;
            }
        }
        merged
    }

    /// Sets the island name after [`clean_name`]. A blank name clears it.
    pub fn set_name(&mut self, key: &DomainKey, name: &str) -> Result<bool, PreferencesError> {
        let name = clean_name(name);
        self.update(key, |entry| entry.name = name)
    }

    /// Sets the island colour. `None` restores the theme accent. Colour ids at or above
    /// [`COLOUR_COUNT`] are rejected without changing anything.
    pub fn set_colour(
        &mut self,
        key: &DomainKey,
        colour: Option<u8>,
    ) -> Result<bool, PreferencesError> {
        if colour.is_some_and(|id| usize::from(id) >= COLOUR_COUNT) {
            return Err(PreferencesError::Malformed);
        }
        self.update(key, |entry| entry.colour = colour)
    }

    /// Resets an `Always` rule to `Auto` for every domain with no live tab in `live`. A standing rule
    /// only applies while its site is open; kept longer, it would turn a later lone tab of that site
    /// into a group. Name, colour and collapsed state are kept. Returns whether anything changed.
    pub fn release_unused_always(&mut self, live: &std::collections::BTreeSet<DomainKey>) -> bool {
        let stale: Vec<DomainKey> = self
            .entries
            .iter()
            .filter(|(key, entry)| entry.mode == GroupMode::Always && !live.contains(*key))
            .map(|(key, _)| key.clone())
            .collect();
        let mut changed = false;
        for key in &stale {
            changed |= self
                .update(key, |entry| entry.mode = GroupMode::Auto)
                .unwrap_or(false);
        }
        changed
    }

    fn update(
        &mut self,
        key: &DomainKey,
        change: impl FnOnce(&mut Entry),
    ) -> Result<bool, PreferencesError> {
        let before = self.entries.get(key).cloned();
        let mut entry = before.clone().unwrap_or_default();
        change(&mut entry);
        if before.clone().unwrap_or_default() == entry {
            return Ok(false);
        }
        if entry.is_default() {
            self.entries.remove(key);
        } else {
            if before.is_none() && self.entries.len() >= MAX_ENTRIES {
                return Err(PreferencesError::TooManyEntries);
            }
            self.entries.insert(key.clone(), entry);
        }
        Ok(true)
    }

    /// Strict parser for the version-1 and version-2 text formats. Version 2
    /// lines are `domain mode state colour [name]`, where colour is `-` or a
    /// colour id and the name is the rest of the line. Any deviation (header,
    /// unknown token, duplicate or unsorted domain, default-valued entry, bad
    /// domain, unclean name, size or count over limits) rejects the whole file.
    pub fn parse(text: &str) -> Result<Self, PreferencesError> {
        if text.len() > MAX_FILE_BYTES {
            return Err(PreferencesError::TooLarge);
        }
        let mut lines = text.split('\n');
        let version_two = match lines.next() {
            Some(HEADER) => true,
            Some(HEADER_V1) => false,
            _ => return Err(PreferencesError::Malformed),
        };
        let mut lines = lines.peekable();
        let mut preferences = Self::default();
        let mut previous: Option<DomainKey> = None;
        while let Some(line) = lines.next() {
            if line.is_empty() && lines.peek().is_none() {
                break; // single trailing newline
            }
            let mut fields = line.splitn(5, ' ');
            let (Some(domain), Some(mode), Some(state)) =
                (fields.next(), fields.next(), fields.next())
            else {
                return Err(PreferencesError::Malformed);
            };
            let key = DomainKey::parse(domain).ok_or(PreferencesError::Malformed)?;
            let collapsed = match state {
                "collapsed" => true,
                "expanded" => false,
                _ => return Err(PreferencesError::Malformed),
            };
            let (colour, name) = if version_two {
                let colour = match fields.next() {
                    Some("-") => None,
                    Some(token) => Some(
                        token
                            .parse::<u8>()
                            .ok()
                            .filter(|id| usize::from(*id) < COLOUR_COUNT)
                            .ok_or(PreferencesError::Malformed)?,
                    ),
                    None => return Err(PreferencesError::Malformed),
                };
                let name = match fields.next() {
                    Some(name) if clean_name(name).as_deref() == Some(name) => {
                        Some(name.to_owned())
                    }
                    Some(_) => return Err(PreferencesError::Malformed),
                    None => None,
                };
                (colour, name)
            } else if fields.next().is_some() {
                return Err(PreferencesError::Malformed);
            } else {
                (None, None)
            };
            let entry = Entry {
                mode: GroupMode::from_token(mode).ok_or(PreferencesError::Malformed)?,
                collapsed,
                colour,
                name,
            };
            // Sorted-and-unique is what `serialize` emits; requiring it also
            // rejects duplicates.
            if entry.is_default()
                || preferences.entries.len() >= MAX_ENTRIES
                || previous.as_ref().is_some_and(|prev| *prev >= key)
            {
                return Err(PreferencesError::Malformed);
            }
            previous = Some(key.clone());
            preferences.entries.insert(key, entry);
        }
        Ok(preferences)
    }

    /// Canonical version-2 text. Never exceeds [`MAX_FILE_BYTES`].
    pub fn serialize(&self) -> String {
        let mut text = String::from(HEADER);
        text.push('\n');
        for (key, entry) in &self.entries {
            text.push_str(key.as_str());
            text.push(' ');
            text.push_str(entry.mode.token());
            text.push(' ');
            text.push_str(if entry.collapsed {
                "collapsed"
            } else {
                "expanded"
            });
            text.push(' ');
            match entry.colour {
                Some(id) => text.push_str(&id.to_string()),
                None => text.push('-'),
            }
            if let Some(name) = &entry.name {
                text.push(' ');
                text.push_str(name);
            }
            text.push('\n');
        }
        text
    }

    /// Reads preferences once. A missing file yields defaults; an oversized,
    /// malformed, or unreadable file is an error.
    pub fn read(path: &Path) -> Result<Self, PreferencesError> {
        let file = match File::open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(error) => return Err(error.into()),
        };
        let mut bytes = Vec::new();
        file.take(MAX_FILE_BYTES as u64 + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() > MAX_FILE_BYTES {
            return Err(PreferencesError::TooLarge);
        }
        let text = String::from_utf8(bytes).map_err(|_| PreferencesError::Malformed)?;
        Self::parse(&text)
    }

    /// Startup load: any problem falls back to defaults. The bad file is left
    /// in place until the next [`save`](Self::save) replaces it.
    pub fn load(path: &Path) -> Self {
        Self::read(path).unwrap_or_default()
    }

    /// Atomically replaces `path`: writes and flushes a sibling temporary
    /// file, then renames it over the target. Call only after a user change.
    pub fn save(&self, path: &Path) -> Result<(), PreferencesError> {
        let text = self.serialize();
        debug_assert!(text.len() <= MAX_FILE_BYTES);
        if let Some(parent) = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            fs::create_dir_all(parent)?;
        }
        let mut temp = path.as_os_str().to_owned();
        temp.push(".tmp");
        let temp = std::path::PathBuf::from(temp);
        let written = (|| {
            let mut file = File::create(&temp)?;
            file.write_all(text.as_bytes())?;
            file.sync_all()?;
            fs::rename(&temp, path)
        })();
        if written.is_err() {
            let _ = fs::remove_file(&temp);
        }
        Ok(written?)
    }
}

/// One tab's immutable grouping inputs for the current committed address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TabGroupInput {
    pub id: TabId,
    pub domain: Option<DomainKey>,
    pub pinned: bool,
    /// Placed into this domain's group by the user. Such a member keeps the group formed even when
    /// it is below the mode's threshold, unless the domain is `Never`.
    pub manual: bool,
    /// The manual group the user put this tab in. It wins over `domain`: such a tab is in that
    /// group alone (even as its only member) and never in a site group.
    pub group: Option<ManualGroupId>,
}

/// Identity of a projected tab group: a site group or a group the user made.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TabGroupKey {
    /// Group formed by tabs sharing a registrable domain.
    Domain(DomainKey),
    /// Group the user made by hand from the tab menu.
    Manual(ManualGroupId),
}

impl TabGroupKey {
    /// The site of a site group; `None` for a manual group.
    pub fn domain(&self) -> Option<&DomainKey> {
        match self {
            Self::Domain(domain) => Some(domain),
            Self::Manual(_) => None,
        }
    }
}

/// One visible island in the strip. A group's members are emitted as one contiguous run at its
/// first member's position, in model order, even when other tabs sit between them in the model; a
/// collapsed group has one slot at that position and represents the active member when the active
/// tab belongs to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StripSlot {
    /// Index in the unmodified tab model whose title/favicon this island represents.
    pub tab_index: usize,
    /// The site of the site group this island is in; `None` for a manual group or no group.
    pub domain: Option<DomainKey>,
    /// Present when this island participates in a group.
    pub group_key: Option<TabGroupKey>,
    /// Number of unpinned group members, including this tab where applicable.
    pub group_size: usize,
    /// True for the one member island carrying the group's collapse/expand control.
    pub group_control: bool,
    /// True when this one slot stands in for a collapsed group.
    pub collapsed: bool,
    /// True for a collapsed group whose active tab is elsewhere: the slot is only the group's colour
    /// marker, and `tab_index` names a member for lookups but is not drawn as a tab.
    pub marker_only: bool,
    /// Colour id of the island's group, or `None` for the theme accent and for slots in no group.
    pub island_colour: Option<u8>,
}

/// Projects ordered model tabs into visible tab-strip slots without mutating or
/// reordering the source tabs.
pub fn project_strip(
    tabs: &[TabGroupInput],
    active_index: usize,
    preferences: &GroupPreferences,
) -> Vec<StripSlot> {
    let groups = all_groups(tabs, preferences)
        .into_iter()
        .collect::<BTreeMap<_, _>>();
    let mut group_for_index = vec![None; tabs.len()];
    for (key, indices) in &groups {
        for &index in indices {
            group_for_index[index] = Some(key);
        }
    }
    let mut emitted_groups = std::collections::BTreeSet::new();
    let mut slots = Vec::with_capacity(tabs.len());
    for (index, group_key) in group_for_index.iter().copied().enumerate() {
        let Some(group_key) = group_key else {
            slots.push(StripSlot {
                tab_index: index,
                domain: None,
                group_key: None,
                group_size: 1,
                group_control: false,
                collapsed: false,
                marker_only: false,
                island_colour: None,
            });
            continue;
        };
        // The first time a group is reached is at its lowest model index, so its members are
        // emitted here as one run and later members are skipped.
        if !emitted_groups.insert(group_key) {
            continue;
        }
        let mut group_members = groups[group_key].clone();
        group_members.sort_unstable();
        let domain = group_key.domain().cloned();
        let collapsed = preferences.group_collapsed(group_key);
        let island_colour = preferences.group_colour(group_key);
        if collapsed {
            // The active member keeps a compact island. Otherwise the group is only its marker.
            let active_member = group_members.contains(&active_index);
            let representative = if active_member {
                active_index
            } else {
                group_members[0]
            };
            slots.push(StripSlot {
                tab_index: representative,
                domain,
                group_key: Some(group_key.clone()),
                group_size: group_members.len(),
                group_control: true,
                collapsed: true,
                marker_only: !active_member,
                island_colour,
            });
        } else {
            for (position, &member) in group_members.iter().enumerate() {
                slots.push(StripSlot {
                    tab_index: member,
                    domain: domain.clone(),
                    group_key: Some(group_key.clone()),
                    group_size: group_members.len(),
                    group_control: position == 0,
                    collapsed: false,
                    marker_only: false,
                    island_colour,
                });
            }
        }
    }
    slots
}

/// Group identity of each tab, by model index: `None` for a tab in no group. Uses the same rules as
/// [`project_strip`], so a tab's key here matches the `group_key` of its strip slot.
pub fn group_keys(
    tabs: &[TabGroupInput],
    preferences: &GroupPreferences,
) -> Vec<Option<TabGroupKey>> {
    let mut keys = vec![None; tabs.len()];
    for (key, indices) in all_groups(tabs, preferences) {
        for index in indices {
            keys[index] = Some(key.clone());
        }
    }
    keys
}

/// Model indices of the tabs whose group identity is `key`, in model order. Built from
/// [`group_keys`] output, so it matches what the strip shows as one island.
pub fn group_members(keys: &[Option<TabGroupKey>], key: &TabGroupKey) -> Vec<usize> {
    keys.iter()
        .enumerate()
        .filter(|(_, member)| member.as_ref() == Some(key))
        .map(|(index, _)| index)
        .collect()
}

/// The tabs in the order the strip draws them, each with its group key: a group's members as one
/// run at its first member's place, as [`project_strip`] lays an open group out. `keys` is
/// [`group_keys`] of `tabs`. This is the order a drop slot is seen in, which can differ from the model
/// order when a group's members are not next to each other in the model.
pub fn strip_order(tabs: &[TabGroupInput], keys: &[Option<TabGroupKey>]) -> Vec<(TabId, Option<TabGroupKey>)> {
    let mut emitted = std::collections::BTreeSet::new();
    let mut order = Vec::with_capacity(tabs.len());
    for (index, tab) in tabs.iter().enumerate() {
        match keys.get(index).and_then(Option::as_ref) {
            None => order.push((tab.id, None)),
            Some(key) => {
                if emitted.insert(key.clone()) {
                    for member in group_members(keys, key) {
                        order.push((tabs[member].id, Some(key.clone())));
                    }
                }
            }
        }
    }
    order
}

/// Domains of the unpinned tabs in `tabs`. A pinned tab never joins a group, so a domain held only by
/// pinned tabs is not live for [`GroupPreferences::release_unused_always`].
pub fn live_domains(tabs: &[TabGroupInput]) -> std::collections::BTreeSet<DomainKey> {
    tabs.iter()
        .filter(|tab| !tab.pinned)
        .filter_map(|tab| tab.domain.clone())
        .collect()
}

/// Every group over unpinned tabs: manual groups first (any number of members, as long as the
/// group exists), then site groups over the tabs in no manual group, each satisfying its mode.
fn all_groups(
    tabs: &[TabGroupInput],
    preferences: &GroupPreferences,
) -> Vec<(TabGroupKey, Vec<usize>)> {
    let mut manual = BTreeMap::<ManualGroupId, Vec<usize>>::new();
    let mut members = BTreeMap::<DomainKey, Vec<usize>>::new();
    for (index, tab) in tabs.iter().enumerate() {
        if tab.pinned {
            continue;
        }
        if let Some(group) = tab.group.filter(|group| preferences.manual.contains_key(group)) {
            manual.entry(group).or_default().push(index);
        } else if let Some(domain) = &tab.domain {
            members.entry(domain.clone()).or_default().push(index);
        }
    }
    let manual = manual
        .into_iter()
        .map(|(id, indices)| (TabGroupKey::Manual(id), indices));
    let sites = members
        .into_iter()
        .filter(|(domain, indices)| {
            preferences.forms_group(domain, indices.len())
                || (preferences.mode(domain) != GroupMode::Never
                    && indices.iter().any(|&index| tabs[index].manual))
        })
        .map(|(domain, indices)| (TabGroupKey::Domain(domain), indices));
    manual.chain(sites).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static NEXT_TEMP: AtomicUsize = AtomicUsize::new(0);

    fn temp_dir() -> PathBuf {
        let id = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("bowser-tab-groups-{}-{id}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    fn key_of(url: &str) -> Option<String> {
        DomainKey::from_url(&Url::parse(url).unwrap()).map(|key| key.0)
    }

    fn key(domain: &str) -> DomainKey {
        DomainKey::parse(domain).unwrap()
    }

    fn input(domain: Option<&str>, pinned: bool) -> TabGroupInput {
        TabGroupInput {
            id: crate::tabs::TabId(0),
            domain: domain.map(|host| {
                DomainKey::from_url(&Url::parse(&format!("https://{host}/")).unwrap()).unwrap()
            }),
            pinned,
            manual: false,
            group: None,
        }
    }

    fn linked_input(id: u32, domain: &str, pinned: bool) -> TabGroupInput {
        TabGroupInput {
            id: crate::tabs::TabId(id),
            domain: Some(
                DomainKey::from_url(&Url::parse(&format!("https://{domain}/")).unwrap()).unwrap(),
            ),
            pinned,
            manual: false,
            group: None,
        }
    }

    #[test]
    fn search_results_are_recognised_only_on_known_engines_with_a_query() {
        let results = [
            "https://www.google.com/search?q=beans",
            "https://www.google.co.uk/search?q=beans&tbm=isch",
            "https://duckduckgo.com/?q=beans",
            "https://html.duckduckgo.com/html/?q=beans&k1=-1",
            "https://www.bing.com/search?q=beans",
            "https://search.yahoo.com/search?p=beans",
            "https://search.brave.com/search?q=beans",
        ];
        for url in results {
            assert!(is_search_results(&Url::parse(url).unwrap()), "{url}");
        }
        let other = [
            "https://www.google.com/",
            "https://www.google.com/search?q=",
            "https://mail.google.com/search?q=beans",
            "https://duckduckgo.com/",
            "https://example.com/search?q=beans",
            "https://www.bing.com/maps?q=beans",
            "about:blank",
        ];
        for url in other {
            assert!(!is_search_results(&Url::parse(url).unwrap()), "{url}");
        }
    }

    #[test]
    fn a_manual_group_forms_with_one_tab_and_takes_its_tabs_out_of_site_groups() {
        let mut preferences = GroupPreferences::default();
        let group = preferences.create_manual_group().unwrap();
        assert_eq!(group, ManualGroupId(1));
        let mut tabs = [
            input(Some("github.com"), false),
            input(Some("github.com"), false),
            input(Some("example.net"), false),
        ];
        // Before: the two GitHub tabs are a site group.
        assert_eq!(group_keys(&tabs, &preferences)[0], Some(TabGroupKey::Domain(key("github.com"))));

        tabs[0].group = Some(group);
        let keys = group_keys(&tabs, &preferences);

        // The manual group holds its one tab; the GitHub tab left behind is alone, so no site group.
        assert_eq!(keys, vec![Some(TabGroupKey::Manual(group)), None, None]);
        let slots = project_strip(&tabs, 0, &preferences);
        assert_eq!(slots[0].group_key, Some(TabGroupKey::Manual(group)));
        assert_eq!(slots[0].domain, None, "a manual group has no site");
        assert!(slots[0].group_control);
        assert_eq!(slots[0].group_size, 1);
    }

    #[test]
    fn manual_groups_span_sites_and_ignore_site_modes() {
        let mut preferences = GroupPreferences::default();
        let group = preferences.create_manual_group().unwrap();
        preferences.set_mode(&key("example.net"), GroupMode::Never).unwrap();
        let mut tabs = [
            input(Some("github.com"), false),
            input(Some("example.net"), false),
            input(None, false),
            input(Some("github.com"), true),
        ];
        for tab in &mut tabs {
            tab.group = Some(group);
        }

        let keys = group_keys(&tabs, &preferences);

        let manual = Some(TabGroupKey::Manual(group));
        assert_eq!(keys, vec![manual.clone(), manual.clone(), manual, None], "a pinned tab never joins");
    }

    #[test]
    fn a_tab_naming_a_manual_group_that_no_longer_exists_falls_back_to_its_site() {
        let preferences = GroupPreferences::default();
        let mut tabs = [input(Some("github.com"), false), input(Some("github.com"), false)];
        tabs[0].group = Some(ManualGroupId(7));

        let site = Some(TabGroupKey::Domain(key("github.com")));
        assert_eq!(group_keys(&tabs, &preferences), vec![site.clone(), site]);
    }

    #[test]
    fn manual_and_site_groups_project_side_by_side() {
        let mut preferences = GroupPreferences::default();
        let group = preferences.create_manual_group().unwrap();
        preferences.set_group_collapsed(&TabGroupKey::Manual(group), true).unwrap();
        preferences.set_group_colour(&TabGroupKey::Manual(group), Some(3)).unwrap();
        let mut tabs = [
            input(Some("alpha.example.com"), false),
            input(Some("one.example.org"), false),
            input(Some("alpha.example.com"), false),
            input(Some("two.example.io"), false),
        ];
        tabs[1].group = Some(group);
        tabs[3].group = Some(group);

        let slots = project_strip(&tabs, 0, &preferences);

        // Site group (0, 2) expanded; the manual group folds to one marker at its first member.
        assert_eq!(slots.iter().map(|slot| slot.tab_index).collect::<Vec<_>>(), [0, 2, 1]);
        assert_eq!(slots[2].group_key, Some(TabGroupKey::Manual(group)));
        assert!(slots[2].collapsed && slots[2].marker_only);
        assert_eq!(slots[2].group_size, 2);
        assert_eq!(slots[2].island_colour, Some(3));
        assert_eq!(strip_order(&tabs, &group_keys(&tabs, &preferences)).len(), 4);
    }

    #[test]
    fn manual_group_ids_count_up_and_are_bounded() {
        let mut preferences = GroupPreferences::default();
        let first = preferences.create_manual_group().unwrap();
        let second = preferences.create_manual_group().unwrap();
        assert_eq!((first, second), (ManualGroupId(1), ManualGroupId(2)));
        assert!(preferences.retain_manual_groups(|id| id != first));
        assert_eq!(preferences.create_manual_group(), Some(ManualGroupId(3)));
        assert_eq!(preferences.manual_group(ManualGroupId(3)), Some(&ManualGroup::default()));
        while preferences.manual_groups().count() < MAX_MANUAL_GROUPS {
            preferences.create_manual_group().unwrap();
        }
        assert_eq!(preferences.create_manual_group(), None);
        assert_eq!(default_manual_name(ManualGroupId(4)), "Group 4");
    }

    #[test]
    fn manual_group_name_colour_and_fold_change_through_the_key() {
        let mut preferences = GroupPreferences::default();
        let id = preferences.create_manual_group().unwrap();
        let key = TabGroupKey::Manual(id);
        assert!(preferences.set_group_name(&key, "  Trip\tplanning ").unwrap());
        assert_eq!(preferences.group_name(&key), Some("Tripplanning"));
        assert!(!preferences.set_group_name(&key, "Tripplanning").unwrap(), "unchanged");
        assert!(preferences.set_group_colour(&key, Some(5)).unwrap());
        assert!(preferences.set_group_colour(&key, Some(COLOUR_COUNT as u8)).is_err());
        assert_eq!(preferences.group_colour(&key), Some(5));
        assert!(preferences.set_group_collapsed(&key, true).unwrap());
        assert!(preferences.group_collapsed(&key));
        assert!(preferences.set_group_name(&key, "   ").unwrap());
        assert_eq!(preferences.group_name(&key), None);
        // A group that does not exist changes nothing.
        assert!(!preferences.set_group_collapsed(&TabGroupKey::Manual(ManualGroupId(9)), true).unwrap());
    }

    #[test]
    fn manual_groups_are_never_written_to_the_site_preferences_file() {
        let mut preferences = GroupPreferences::default();
        let id = preferences.create_manual_group().unwrap();
        preferences.set_group_name(&TabGroupKey::Manual(id), "Holiday").unwrap();

        let text = preferences.serialize();

        assert!(!text.contains("Holiday"));
        assert_eq!(GroupPreferences::parse(&text).unwrap(), GroupPreferences::default());
    }

    #[test]
    fn undo_keeps_the_current_fold_of_a_manual_group() {
        let mut before = GroupPreferences::default();
        let id = before.create_manual_group().unwrap();
        let key = TabGroupKey::Manual(id);
        let mut now = before.clone();
        now.set_group_name(&key, "Renamed").unwrap();
        now.set_group_collapsed(&key, true).unwrap();

        let merged = before.with_collapse_from(&now);

        assert_eq!(merged.group_name(&key), None);
        assert!(merged.group_collapsed(&key));
    }

    #[test]
    fn manual_member_keeps_its_group_below_the_auto_threshold() {
        let mut tabs = [
            input(Some("alpha.example.com"), false),
            input(Some("beta.example.net"), false),
        ];
        tabs[0].manual = true;

        let slots = project_strip(&tabs, 0, &GroupPreferences::default());

        assert_eq!(slots[0].group_size, 1);
        assert_eq!(
            slots[0].group_key,
            Some(TabGroupKey::Domain(key("example.com")))
        );
        assert_eq!(slots[1].group_key, None);
    }

    #[test]
    fn never_mode_ignores_manual_members() {
        let mut tabs = [input(Some("alpha.example.com"), false)];
        tabs[0].manual = true;
        let mut preferences = GroupPreferences::default();
        preferences
            .set_mode(&key("example.com"), GroupMode::Never)
            .unwrap();

        assert_eq!(group_keys(&tabs, &preferences), vec![None]);
    }

    #[test]
    fn with_collapse_from_takes_only_the_collapsed_flags() {
        let example = key("example.com");
        let mut before = GroupPreferences::default();
        before.set_name(&example, "Work").unwrap();
        before.set_colour(&example, Some(2)).unwrap();
        let mut now = before.clone();
        now.set_collapsed(&example, true).unwrap();
        let mut restored_from = before.clone();
        restored_from.set_name(&example, "Renamed").unwrap();

        let merged = restored_from.with_collapse_from(&now);

        assert_eq!(merged.name(&example), Some("Renamed"));
        assert_eq!(merged.colour(&example), Some(2));
        assert!(merged.is_collapsed(&example));
        assert!(
            !now.with_collapse_from(&GroupPreferences::default())
                .is_collapsed(&example)
        );
    }

    #[test]
    fn tabs_group_only_when_they_share_a_domain() {
        let tabs = [
            linked_input(11, "shared.other", false),
            linked_input(12, "shared.other", false),
            linked_input(13, "lonely.third", false),
        ];

        let slots = project_strip(&tabs, 0, &GroupPreferences::default());

        assert_eq!(slots[0].group_size, 2);
        assert_eq!(slots[1].group_size, 2);
        assert!(matches!(slots[0].group_key, Some(TabGroupKey::Domain(_))));
        assert_eq!(slots[2].group_key, None);
    }

    #[test]
    fn pinned_tabs_never_join() {
        let tabs = [
            linked_input(10, "parent.example", true),
            linked_input(11, "child.other", false),
            linked_input(12, "parent.example", true),
        ];

        let slots = project_strip(&tabs, 1, &GroupPreferences::default());

        assert_eq!(slots.len(), 3);
        assert!(slots.iter().all(|slot| slot.group_key.is_none()));
        assert!(slots.iter().all(|slot| !slot.group_control));
    }

    #[test]
    fn opening_a_second_chatgpt_tab_automatically_groups_it_with_the_first() {
        let tabs = [
            input(Some("chatgpt.com"), false),
            input(Some("chatgpt.com"), false),
        ];

        let slots = project_strip(&tabs, 1, &GroupPreferences::default());

        assert_eq!(slots.len(), 2);
        assert!(slots[0].group_control);
        assert_eq!(slots[0].group_size, 2);
        assert_eq!(slots[0].domain, slots[1].domain);
        assert!(!slots[1].group_control);
    }

    #[test]
    fn projection_pulls_noncontiguous_group_members_together_without_reordering_the_model() {
        let tabs = [
            input(Some("alpha.example.com"), false),
            input(Some("beta.example.net"), false),
            input(Some("alpha.example.com"), false),
        ];

        let slots = project_strip(&tabs, 1, &GroupPreferences::default());

        // Alpha's pair is shown together at the first alpha's position; beta follows.
        assert_eq!(
            slots.iter().map(|slot| slot.tab_index).collect::<Vec<_>>(),
            [0, 2, 1]
        );
        assert!(slots[0].group_control);
        assert!(!slots[1].group_control);
        assert!(!slots[2].group_control);
        assert_eq!(slots[0].group_size, 2);
        assert_eq!(slots[1].group_size, 2);
        assert_eq!(slots[1].domain.as_ref().unwrap().as_str(), "example.com");
        assert_eq!(slots[2].group_key, None);
    }

    #[test]
    fn group_keys_match_the_strip_slots_they_project_to() {
        let tabs = [
            input(Some("alpha.example.com"), false),
            input(Some("beta.example.net"), false),
            input(Some("alpha.example.com"), false),
            linked_input(13, "parent.example", false),
            linked_input(14, "child.other", false),
            input(None, false),
        ];
        let preferences = GroupPreferences::default();

        let keys = group_keys(&tabs, &preferences);
        let slots = project_strip(&tabs, 0, &preferences);

        assert_eq!(keys[1], None);
        assert_eq!(keys[5], None);
        assert_eq!(keys[0], keys[2]);
        assert!(keys[0].is_some());
        assert_eq!((keys[3].clone(), keys[4].clone()), (None, None), "a page and one opened from it on another site do not group");
        for slot in &slots {
            assert_eq!(
                keys[slot.tab_index], slot.group_key,
                "slot {}",
                slot.tab_index
            );
        }
    }

    #[test]
    fn group_keys_skip_pinned_tabs_and_singletons() {
        let tabs = [
            input(Some("alpha.example.com"), true),
            input(Some("alpha.example.com"), true),
            linked_input(20, "solo.example", false),
        ];

        let keys = group_keys(&tabs, &GroupPreferences::default());

        assert_eq!(keys, vec![None, None, None]);
    }

    #[test]
    fn collapsed_projection_hides_members_but_keeps_active_one_in_first_slot() {
        let tabs = [
            input(Some("alpha.example.com"), false),
            input(Some("beta.example.net"), false),
            input(Some("alpha.example.com"), false),
        ];
        let alpha = key("example.com");
        let mut preferences = GroupPreferences::default();
        preferences.set_collapsed(&alpha, true).unwrap();

        let slots = project_strip(&tabs, 2, &preferences);

        assert_eq!(
            slots.iter().map(|slot| slot.tab_index).collect::<Vec<_>>(),
            [2, 1]
        );
        assert_eq!(slots[0].domain.as_ref(), Some(&alpha));
        assert_eq!(slots[0].group_size, 2);
        assert!(slots[0].collapsed && slots[0].group_control);
    }

    #[test]
    fn pinned_tabs_are_never_members_and_manual_modes_control_singletons() {
        let tabs = [
            input(Some("alpha.example.com"), true),
            input(Some("alpha.example.com"), false),
        ];
        let alpha = key("example.com");
        assert_eq!(
            project_strip(&tabs, 0, &GroupPreferences::default()).len(),
            2
        );

        let mut preferences = GroupPreferences::default();
        preferences.set_mode(&alpha, GroupMode::Always).unwrap();
        let slots = project_strip(&tabs, 0, &preferences);
        assert_eq!(slots.len(), 2);
        assert!(!slots[0].group_control);
        assert!(slots[1].group_control);
        assert_eq!(slots[1].group_size, 1);

        preferences.set_mode(&alpha, GroupMode::Never).unwrap();
        assert!(
            project_strip(&tabs, 0, &preferences)
                .iter()
                .all(|slot| slot.domain.is_none())
        );
    }

    #[test]
    fn registrable_domain_ignores_subdomains_scheme_and_port() {
        for url in [
            "https://example.com/",
            "http://www.example.com/a?b#c",
            "https://a.b.example.com:8443/",
            "https://EXAMPLE.com./",
        ] {
            assert_eq!(key_of(url).as_deref(), Some("example.com"), "{url}");
        }
    }

    #[test]
    fn multi_label_and_private_suffixes_are_respected() {
        for (url, expected) in [
            ("https://www.bbc.co.uk/news", "bbc.co.uk"),
            ("https://a.b.example.com.au/", "example.com.au"),
            ("https://alice.github.io/", "alice.github.io"),
            ("https://www.alice.github.io/", "alice.github.io"),
            ("https://bob.github.io/", "bob.github.io"),
            ("https://site.blogspot.com/", "site.blogspot.com"),
        ] {
            assert_eq!(key_of(url).as_deref(), Some(expected), "{url}");
        }
        assert_ne!(
            key_of("https://alice.github.io/"),
            key_of("https://bob.github.io/")
        );
    }

    #[test]
    fn idn_hosts_use_punycode_and_match_their_ascii_form() {
        let unicode = key_of("https://www.münich.example/");
        assert_eq!(unicode.as_deref(), Some("xn--mnich-kva.example"));
        assert_eq!(unicode, key_of("https://xn--mnich-kva.example:444/x"));
        assert_eq!(
            key_of("https://news.例え.jp/").as_deref(),
            Some("xn--r8jz45g.jp")
        );
    }

    #[test]
    fn non_web_ip_single_label_and_suffix_only_hosts_have_no_key() {
        for url in [
            "file:///C:/a.txt",
            "about:blank",
            "data:text/plain,hi",
            "ftp://example.com/",
            "chrome://settings/",
            "https://127.0.0.1/",
            "https://127.0.0.1:8080/",
            "https://[::1]/",
            "https://[2001:db8::1]:8443/",
            "https://localhost/",
            "https://intranet/",
            "https://com/",
            "https://co.uk/",
            "https://github.io/",
            "https://co.uk./",
        ] {
            assert_eq!(key_of(url), None, "{url}");
        }
    }

    #[test]
    fn parse_accepts_only_canonical_registrable_domains() {
        assert!(DomainKey::parse("example.co.uk").is_some());
        for bad in [
            "",
            "www.example.com",
            "Example.com",
            "example.com.",
            "co.uk",
            "localhost",
            "127.0.0.1",
            "https://example.com",
            "example.com/path",
            "user@example.com",
            "example.com:80",
            "exa mple.com",
        ] {
            assert!(DomainKey::parse(bad).is_none(), "{bad:?}");
        }
    }

    #[test]
    fn group_thresholds_follow_the_mode() {
        for (mode, counts) in [
            (GroupMode::Auto, [false, false, true, true]),
            (GroupMode::Always, [false, true, true, true]),
            (GroupMode::Never, [false, false, false, false]),
        ] {
            for (members, expected) in counts.iter().enumerate() {
                assert_eq!(mode.forms_group(members), *expected, "{mode:?} {members}");
            }
        }
    }

    #[test]
    fn preferences_default_to_auto_expanded_and_prune_defaults() {
        let mut prefs = GroupPreferences::default();
        let example = key("example.com");
        assert_eq!(prefs.mode(&example), GroupMode::Auto);
        assert!(!prefs.is_collapsed(&example));
        assert!(!prefs.forms_group(&example, 1));
        assert!(prefs.forms_group(&example, 2));

        assert!(!prefs.set_mode(&example, GroupMode::Auto).unwrap());
        assert!(prefs.set_mode(&example, GroupMode::Always).unwrap());
        assert!(prefs.forms_group(&example, 1));
        assert!(prefs.set_collapsed(&example, true).unwrap());
        assert!(!prefs.set_collapsed(&example, true).unwrap());
        assert!(prefs.set_mode(&example, GroupMode::Never).unwrap());
        assert!(!prefs.forms_group(&example, 5));
        assert!(prefs.is_collapsed(&example));

        assert!(prefs.set_mode(&example, GroupMode::Auto).unwrap());
        assert!(prefs.set_collapsed(&example, false).unwrap());
        assert_eq!(prefs, GroupPreferences::default());
    }

    #[test]
    fn auto_never_groups_a_lone_tab() {
        let tabs = [input(Some("google.com"), false)];

        assert!(!GroupMode::Auto.forms_group(1));
        assert_eq!(group_keys(&tabs, &GroupPreferences::default()), vec![None]);
    }

    #[test]
    fn release_unused_always_resets_mode_when_no_live_tab_has_domain() {
        let google = key("google.com");
        let mut prefs = GroupPreferences::default();
        prefs.set_mode(&google, GroupMode::Always).unwrap();

        assert!(prefs.release_unused_always(&std::collections::BTreeSet::new()));

        assert_eq!(prefs.mode(&google), GroupMode::Auto);
        assert_eq!(prefs.serialize(), "bowser-tab-groups 2\n");
        assert!(!prefs.release_unused_always(&std::collections::BTreeSet::new()));
    }

    #[test]
    fn release_unused_always_keeps_mode_while_a_member_is_live() {
        let google = key("google.com");
        let mut prefs = GroupPreferences::default();
        prefs.set_mode(&google, GroupMode::Always).unwrap();
        let tabs = [input(Some("mail.google.com"), false)];

        assert!(!prefs.release_unused_always(&live_domains(&tabs)));

        assert_eq!(prefs.mode(&google), GroupMode::Always);
        let slots = project_strip(&tabs, 0, &prefs);
        assert_eq!(slots.len(), 1);
        assert!(slots[0].group_control);
    }

    #[test]
    fn release_keeps_name_colour_collapsed() {
        let google = key("google.com");
        let mut prefs = GroupPreferences::default();
        prefs.set_mode(&google, GroupMode::Always).unwrap();
        prefs.set_name(&google, "Search").unwrap();
        prefs.set_colour(&google, Some(3)).unwrap();
        prefs.set_collapsed(&google, true).unwrap();

        assert!(prefs.release_unused_always(&std::collections::BTreeSet::new()));

        assert_eq!(prefs.mode(&google), GroupMode::Auto);
        assert_eq!(prefs.name(&google), Some("Search"));
        assert_eq!(prefs.colour(&google), Some(3));
        assert!(prefs.is_collapsed(&google));
    }

    #[test]
    fn release_ignores_pinned_only_domains() {
        let google = key("google.com");
        let mut prefs = GroupPreferences::default();
        prefs.set_mode(&google, GroupMode::Always).unwrap();
        let tabs = [input(Some("google.com"), true)];

        assert!(!live_domains(&tabs).contains(&google));
        assert!(prefs.release_unused_always(&live_domains(&tabs)));
        assert_eq!(prefs.mode(&google), GroupMode::Auto);
    }

    #[test]
    fn parse_then_release_drops_stale_always() {
        let mut prefs =
            GroupPreferences::parse("bowser-tab-groups 2\ngoogle.com always expanded -\n").unwrap();

        assert!(prefs.release_unused_always(&std::collections::BTreeSet::new()));

        assert_eq!(prefs.serialize(), "bowser-tab-groups 2\n");
        let tabs = [input(Some("www.google.com"), false)];
        let slots = project_strip(&tabs, 0, &prefs);
        assert_eq!(slots.len(), 1);
        assert_eq!(slots[0].group_key, None);
    }

    #[test]
    fn entry_count_is_bounded() {
        let mut prefs = GroupPreferences::default();
        for index in 0..MAX_ENTRIES {
            assert!(
                prefs
                    .set_collapsed(&key(&format!("site{index}.example")), true)
                    .unwrap()
            );
        }
        assert!(matches!(
            prefs.set_collapsed(&key("one-too-many.example"), true),
            Err(PreferencesError::TooManyEntries)
        ));
        // Existing entries remain editable and removable at the cap.
        assert!(
            prefs
                .set_mode(&key("site0.example"), GroupMode::Never)
                .unwrap()
        );
        assert!(prefs.set_collapsed(&key("site0.example"), false).unwrap());
        assert!(
            prefs
                .set_mode(&key("site0.example"), GroupMode::Auto)
                .unwrap()
        );
        assert!(
            prefs
                .set_collapsed(&key("one-too-many.example"), true)
                .is_ok()
        );
        assert!(prefs.serialize().len() <= MAX_FILE_BYTES);
    }

    #[test]
    fn serialized_preferences_round_trip_without_urls_or_credentials() {
        let mut prefs = GroupPreferences::default();
        prefs
            .set_mode(&key("zebra.example"), GroupMode::Always)
            .unwrap();
        prefs.set_collapsed(&key("alpha.co.uk"), true).unwrap();
        prefs
            .set_mode(&key("alpha.co.uk"), GroupMode::Never)
            .unwrap();
        prefs.set_collapsed(&key("mid.example"), true).unwrap();

        let text = prefs.serialize();
        assert_eq!(
            text,
            "bowser-tab-groups 2\n\
             alpha.co.uk never collapsed -\n\
             mid.example auto collapsed -\n\
             zebra.example always expanded -\n"
        );
        assert!(!text.contains("://") && !text.contains('@'));
        assert_eq!(GroupPreferences::parse(&text).unwrap(), prefs);
        assert_eq!(
            GroupPreferences::parse("bowser-tab-groups 2\n").unwrap(),
            GroupPreferences::default()
        );
        assert_eq!(
            GroupPreferences::parse("bowser-tab-groups 1\n").unwrap(),
            GroupPreferences::default()
        );
        // The trailing newline is optional.
        assert_eq!(GroupPreferences::parse(text.trim_end()).unwrap(), prefs);
    }

    #[test]
    fn island_name_and_colour_round_trip_with_spaces_in_the_name() {
        let mut prefs = GroupPreferences::default();
        let example = key("example.com");
        assert!(prefs.set_name(&example, "  Research  notes ").unwrap());
        assert!(prefs.set_colour(&example, Some(5)).unwrap());

        let text = prefs.serialize();
        assert_eq!(
            text,
            "bowser-tab-groups 2\nexample.com auto expanded 5 Research  notes\n"
        );
        let parsed = GroupPreferences::parse(&text).unwrap();
        assert_eq!(parsed, prefs);
        assert_eq!(parsed.name(&example), Some("Research  notes"));
        assert_eq!(parsed.colour(&example), Some(5));
    }

    #[test]
    fn version_one_files_load_without_names_or_colours() {
        let prefs =
            GroupPreferences::parse("bowser-tab-groups 1\nexample.com always collapsed\n").unwrap();
        let example = key("example.com");
        assert_eq!(prefs.mode(&example), GroupMode::Always);
        assert!(prefs.is_collapsed(&example));
        assert_eq!(prefs.name(&example), None);
        assert_eq!(prefs.colour(&example), None);
    }

    #[test]
    fn rename_recolour_and_reset_prune_the_entry_when_it_becomes_default() {
        let mut prefs = GroupPreferences::default();
        let example = key("example.com");

        assert!(!prefs.set_name(&example, "   \t").unwrap());
        assert!(prefs.set_name(&example, "Work").unwrap());
        assert!(!prefs.set_name(&example, "Work").unwrap());
        assert_eq!(prefs.name(&example), Some("Work"));
        assert!(prefs.set_colour(&example, Some(0)).unwrap());
        assert_eq!(prefs.colour(&example), Some(0));
        assert!(prefs.set_colour(&example, None).unwrap());
        assert!(prefs.set_name(&example, "").unwrap());
        assert_eq!(prefs, GroupPreferences::default());
    }

    #[test]
    fn colour_ids_outside_the_palette_are_rejected_without_change() {
        let mut prefs = GroupPreferences::default();
        let example = key("example.com");
        assert!(
            prefs
                .set_colour(&example, Some(COLOUR_COUNT as u8))
                .is_err()
        );
        assert_eq!(prefs, GroupPreferences::default());
        assert!(
            prefs
                .set_colour(&example, Some(COLOUR_COUNT as u8 - 1))
                .is_ok()
        );
    }

    #[test]
    fn names_are_cleaned_and_capped() {
        assert_eq!(clean_name("  a\tb\u{7}  ").as_deref(), Some("ab"));
        assert_eq!(clean_name("\n\r"), None);
        let long = "x".repeat(MAX_NAME_CHARS + 10);
        assert_eq!(
            clean_name(&long).map(|name| name.chars().count()),
            Some(MAX_NAME_CHARS)
        );
        // A name that cleaning would change is not canonical, so the file is rejected.
        for bad in [
            "bowser-tab-groups 2\nexample.com auto expanded - \n",
            "bowser-tab-groups 2\nexample.com auto expanded - pad \n",
            "bowser-tab-groups 2\nexample.com auto expanded 8\n",
            "bowser-tab-groups 2\nexample.com auto expanded red\n",
            "bowser-tab-groups 2\nexample.com auto expanded\n",
            "bowser-tab-groups 2\nexample.com auto expanded -\u{1b}\n",
        ] {
            assert!(
                matches!(
                    GroupPreferences::parse(bad),
                    Err(PreferencesError::Malformed)
                ),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn group_members_follow_the_island_key_in_model_order() {
        let alpha = TabGroupKey::Domain(key("example.com"));
        let keys = vec![
            Some(alpha.clone()),
            None,
            Some(TabGroupKey::Domain(key("example.net"))),
            Some(alpha.clone()),
        ];
        assert_eq!(group_members(&keys, &alpha), [0, 3]);
        assert!(group_members(&keys, &TabGroupKey::Domain(key("example.org"))).is_empty());
    }

    #[test]
    fn malformed_preferences_are_rejected() {
        let long_domain = format!("{}.example", "a".repeat(250));
        let cases = [
            "".to_owned(),
            "bowser-tab-groups 3\n".to_owned(),
            "bowser-tab-groups 1 \n".to_owned(),
            "Bowser-Tab-Groups 1\n".to_owned(),
            "bowser-tab-groups 1\r\nexample.com always expanded\r\n".to_owned(),
            "bowser-tab-groups 1\nexample.com always\n".to_owned(),
            "bowser-tab-groups 1\nexample.com always expanded extra\n".to_owned(),
            "bowser-tab-groups 1\nexample.com sometimes expanded\n".to_owned(),
            "bowser-tab-groups 1\nexample.com always hidden\n".to_owned(),
            "bowser-tab-groups 1\nexample.com auto expanded\n".to_owned(),
            "bowser-tab-groups 1\nexample.com  always expanded\n".to_owned(),
            "bowser-tab-groups 1\n\nexample.com always expanded\n".to_owned(),
            "bowser-tab-groups 1\nexample.com always expanded\n\n".to_owned(),
            "bowser-tab-groups 1\nwww.example.com always expanded\n".to_owned(),
            "bowser-tab-groups 1\nhttps://example.com always expanded\n".to_owned(),
            "bowser-tab-groups 1\nexample.com always expanded\nexample.com never expanded\n"
                .to_owned(),
            "bowser-tab-groups 1\nb.example always expanded\na.example always expanded\n"
                .to_owned(),
            format!("bowser-tab-groups 1\n{long_domain} always expanded\n"),
        ];
        for case in cases {
            assert!(
                matches!(
                    GroupPreferences::parse(&case),
                    Err(PreferencesError::Malformed)
                ),
                "{case:?}"
            );
        }

        let mut too_many = String::from("bowser-tab-groups 1\n");
        for index in 0..=MAX_ENTRIES {
            too_many.push_str(&format!("site{index:04}.example always expanded\n"));
        }
        assert!(matches!(
            GroupPreferences::parse(&too_many),
            Err(PreferencesError::Malformed)
        ));
        assert!(matches!(
            GroupPreferences::parse(&format!(
                "bowser-tab-groups 1\n{}",
                "x".repeat(MAX_FILE_BYTES)
            )),
            Err(PreferencesError::TooLarge)
        ));
    }

    #[test]
    fn save_and_read_round_trip_atomically() {
        let dir = temp_dir();
        let path = dir.join("nested").join(FILE_NAME);
        assert_eq!(
            GroupPreferences::read(&path).unwrap(),
            GroupPreferences::default(),
            "a missing file is not an error"
        );

        let mut prefs = GroupPreferences::default();
        prefs
            .set_mode(&key("example.com"), GroupMode::Always)
            .unwrap();
        prefs.set_collapsed(&key("example.com"), true).unwrap();
        prefs.save(&path).unwrap();
        assert_eq!(GroupPreferences::read(&path).unwrap(), prefs);
        assert_eq!(GroupPreferences::load(&path), prefs);

        // Overwriting replaces the previous contents and leaves no temp file.
        prefs.set_collapsed(&key("example.com"), false).unwrap();
        prefs.save(&path).unwrap();
        assert_eq!(GroupPreferences::read(&path).unwrap(), prefs);
        let names: Vec<_> = fs::read_dir(path.parent().unwrap())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(names, [std::ffi::OsString::from(FILE_NAME)]);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn corrupt_oversized_and_non_utf8_files_fall_back_to_defaults() {
        let dir = temp_dir();
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join(FILE_NAME);
        let oversized = vec![b'a'; MAX_FILE_BYTES + 1];
        for contents in [
            b"not preferences".to_vec(),
            b"bowser-tab-groups 1\nexample.com always expanded"
                .to_vec()
                .into_iter()
                .chain(*b"\xff\xfe")
                .collect(),
            oversized,
        ] {
            fs::write(&path, &contents).unwrap();
            assert!(GroupPreferences::read(&path).is_err());
            assert_eq!(GroupPreferences::load(&path), GroupPreferences::default());
        }
        assert!(matches!(
            fs::write(&path, vec![b'a'; MAX_FILE_BYTES + 1]).map(|_| GroupPreferences::read(&path)),
            Ok(Err(PreferencesError::TooLarge))
        ));

        // A subsequent explicit save replaces the corrupt file.
        GroupPreferences::default().save(&path).unwrap();
        assert_eq!(
            GroupPreferences::read(&path).unwrap(),
            GroupPreferences::default()
        );
        let _ = fs::remove_dir_all(dir);
    }
}
