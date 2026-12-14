//! Tab persistence: a small, versioned snapshot of the open tabs plus a "running" marker.
//!
//! The open tabs survive everything except the person closing them: a normal close, a Windows
//! restart or sign-out, an update, a crash, a power cut, and a crash loop all bring them back on the
//! next start, without asking. Closing every tab is recorded as an empty session, so tabs that were
//! closed on purpose do not come back.
//!
//! Files in `%LOCALAPPDATA%\Bowser`:
//! * `session.txt`     - latest snapshot (atomic temp + rename, size capped).
//! * `session.prev`    - the snapshot that existed when this run first saved (one-step backup). It is
//!   read when `session.txt` is missing or damaged.
//! * `session.crashed-<unix>` - a copy of the snapshot taken by the crash-loop guard. Never
//!   overwritten; only the newest [`MAX_CRASHED_KEPT`] are kept. A legacy `session.crashed` is left
//!   alone.
//! * `session-windows\<id>\` - the same three kinds of file for each further window of the profile
//!   (a window opened with Ctrl+N or "Move tab to new window" is a process of its own). Its tabs
//!   are saved there while it runs; the folder is removed when the person closes that window while
//!   another window of the profile stays open. A folder left by a crash, a power cut or a Windows
//!   shutdown is reopened as a window at the next start ([`stale_slots`]).
//! * `running.lock`    - created when the session is opened, removed on clean exit. Its presence
//!   at the next open means the previous run ended unexpectedly. It holds the number of
//!   consecutive crashed runs and is kept open with no sharing from the moment the session is
//!   claimed, so a second live instance can tell it apart from a stale marker (and then leaves
//!   the session files alone). The count is reset to 0 after the first successful save of a run,
//!   so one crash long after a restore is not a crash loop.
//!
//! Only committed `http`/`https` URLs without embedded credentials are stored, together with the
//! title, pinned flag, active tab and the manual tab group each tab is in (with the group's name,
//! colour and fold). Per-tab back/forward history is not stored. Bowser has no
//! private/incognito mode, so there is nothing to exclude on that account. Page contents, form
//! data and cookies are never written. A corrupt or partial file is ignored (and left in place
//! until the next successful save, which first backs it up to `session.prev`).

use crate::line_fields::unescape;
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::mpsc::{self, Sender},
    thread::{self, JoinHandle},
};

use url::Url;

/// Session and guest markers use the same non-blocking, exclusive lock.
pub(crate) fn open_marker(options: &mut OpenOptions, path: &Path) -> io::Result<File> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(0).open(path)
    }
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::MetadataExt;
        let file = options.open(path)?;
        fs2::FileExt::try_lock_exclusive(&file)?;
        // The previous owner may have unlinked this marker between open and flock.
        if file.metadata()?.ino() != fs::metadata(path)?.ino() {
            return Err(io::Error::other("session marker changed"));
        }
        Ok(file)
    }
}

pub const FILE_NAME: &str = "session.txt";
pub const PREV_NAME: &str = "session.prev";
pub const CRASHED_NAME: &str = "session.crashed";
pub const CRASHED_PREFIX: &str = "session.crashed-";
pub const MAX_CRASHED_KEPT: usize = 3;
pub const LOCK_NAME: &str = "running.lock";
/// Left by "Restart to update" just before a clean close. Every start now restores the saved tabs,
/// so the marker no longer changes anything; it is still removed when the session is opened.
pub const RESTART_NAME: &str = "restart.marker";
/// Room for every snapshot `Session::from_tabs` can build: [`MAX_TABS`] tabs with addresses of
/// [`MAX_URL_BYTES`] and titles of [`MAX_TITLE_CHARS`] four-byte characters come to about 963 KiB.
/// At 512 KiB such a session was silently never written (R-9).
pub const MAX_FILE_BYTES: usize = 1024 * 1024;
pub const MAX_TABS: usize = 200;
pub const MAX_URL_BYTES: usize = 4096;
pub const MAX_TITLE_CHARS: usize = 200;
/// Minimum time between two writes, enforced by the one-shot timer in the window procedure. A crash
/// or power cut loses at most this much tab activity. Writes run on [`SessionWriter`]'s thread and
/// an unchanged snapshot is never written, so a short interval costs the UI thread nothing.
pub const SAVE_DEBOUNCE_MS: u32 = 1_000;
/// This many crashed runs in a row (the original and a run that restored its session) make the
/// next start restore the tabs in safe mode: every tab comes back asleep and none loads until it is
/// selected, so a page that crashes Bowser cannot crash it again on its own. A copy of the snapshot
/// is also kept as `session.crashed-<unix>`.
pub const CRASH_LOOP_LIMIT: u32 = 2;

/// Folder, inside the session folder, with one sub-folder per further window ("slot").
pub const WINDOWS_DIR: &str = "session-windows";
/// At most this many further windows are reopened at a start.
pub const MAX_WINDOW_SLOTS: usize = 16;

const HEADER_V1: &str = "bowser-session 1";
const HEADER: &str = "bowser-session 2";

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SessionTab {
    pub url: String,
    pub title: String,
    pub pinned: bool,
    /// Unix seconds the tab was last used (0 when unknown); saved as an optional `used` line.
    pub used: u64,
    /// The manual tab group the tab is in: an id of [`Session::groups`]. Saved as an optional
    /// `group` line after the tab, which older builds skip.
    pub group: Option<u32>,
    /// "Never hibernate" is on for the tab. Saved as an optional `awake` line, which older builds skip.
    pub awake: bool,
}

/// A manual tab group (`tab_groups::TabGroupKey::Manual`) and how it looks. Saved as a
/// `tabgroup <id> <colour|-> <0|1 collapsed> [name]` line (tab separated), which older builds skip.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SessionGroup {
    /// Non-zero, unique in the file. Only links tabs to the group; a restore gives it a new id.
    pub id: u32,
    pub name: Option<String>,
    /// Island colour index (below `tab_groups::COLOUR_COUNT`), or `None` for the accent.
    pub colour: Option<u8>,
    pub collapsed: bool,
}

/// Most manual groups one session file keeps (as many as a window may have).
pub const MAX_GROUPS: usize = crate::tab_groups::MAX_MANUAL_GROUPS;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Session {
    pub tabs: Vec<SessionTab>,
    pub active: usize,
    pub split: Option<SessionSplit>,
    /// Manual tab groups that at least one saved tab is in.
    pub groups: Vec<SessionGroup>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SessionSplit {
    /// The first pane's tab index (left, or top when `stacked`).
    pub left: usize,
    /// The second pane's tab index (right, or bottom when `stacked`).
    pub right: usize,
    pub focused_left: bool,
    pub ratio: u8,
    /// Top over bottom instead of side by side. Saved as an optional fifth field (`v`) only when
    /// set, so a side-by-side pair keeps the four-field line older builds read; a line without it
    /// (every older file) restores side by side.
    pub stacked: bool,
    /// The trail cell's tab index of each half (a layout of three or four panes,
    /// `split_view::SplitView::trail`); both `None` for a pair.
    pub trail: [Option<usize>; 2],
    /// The cross ratio of a divided layout (20..=80).
    pub cross_ratio: u8,
    /// The focused pane is the trail cell of the focused half (`focused_left` names the half).
    pub focused_trail: bool,
}

impl SessionSplit {
    /// Missing and private tabs have no saved index. Shrink the layout around the remaining panes.
    pub fn from_view(mut view: crate::split_view::SplitView, saved: &std::collections::HashMap<crate::tabs::TabId, usize>) -> Option<Self> {
        use crate::split_view::{Pane, Remains};
        for tab in view.tabs().collect::<Vec<_>>() {
            if !saved.contains_key(&tab) && view.contains(tab) {
                match view.without(tab)? {
                    Remains::Layout(next) => view = next,
                    Remains::Single(_) => return None,
                }
            }
        }
        let trail = view.trail.map(|tab| tab.and_then(|t| saved.get(&t).copied()));
        Some(Self {
            left: *saved.get(&view.left)?,
            right: *saved.get(&view.right)?,
            focused_left: view.focused.half() == Pane::Left,
            ratio: view.ratio,
            stacked: view.orientation.is_stacked(),
            trail,
            cross_ratio: view.cross_ratio,
            focused_trail: view.focused.is_trail() && trail[view.focused.half_index()].is_some(),
        })
    }

    pub fn restore(self, ids: &[Option<crate::tabs::TabId>]) -> Option<crate::split_view::SplitView> {
        use crate::split_view::{Orientation, Pane, SplitView};
        let tab = |index| ids.get(index).copied().flatten();
        let focus = if self.focused_left { Pane::Left } else { Pane::Right };
        let mut view = SplitView::new(tab(self.left)?, tab(self.right)?, focus)?;
        view.set_ratio(self.ratio);
        if self.stacked { view.orientation = Orientation::Stacked; }
        let trail = self.trail.map(|index| index.and_then(tab));
        if trail.iter().flatten().all(|t| !view.contains(*t)) && (trail[0].is_none() || trail[0] != trail[1]) {
            view.trail = trail;
            view.set_cross_ratio(self.cross_ratio);
            if self.focused_trail { view.focus(view.focused.sibling()); }
        }
        Some(view)
    }
}

impl Default for SessionSplit {
    /// A side-by-side 50/50 pair of the first two tabs (the cross ratio of a pair is unused, 50).
    fn default() -> Self {
        Self { left: 0, right: 1, focused_left: true, ratio: 50, stacked: false, trail: [None, None], cross_ratio: 50, focused_trail: false }
    }
}

impl SessionSplit {
    /// Every tab index the layout names, in tree order.
    fn indexes(&self) -> impl Iterator<Item = usize> + '_ {
        [Some(self.left), self.trail[0], Some(self.right), self.trail[1]].into_iter().flatten()
    }
    /// The layout names distinct tabs below `tabs`, and a focused trail exists.
    fn valid(&self, tabs: usize) -> bool {
        let indexes: Vec<usize> = self.indexes().collect();
        let distinct = indexes.iter().enumerate().all(|(i, a)| indexes[i + 1..].iter().all(|b| a != b));
        let focus_ok = !self.focused_trail || self.trail[usize::from(!self.focused_left)].is_some();
        distinct && focus_ok && indexes.iter().all(|index| *index < tabs)
    }
}

/// The URL text to persist, or `None` for anything that must not be stored: non-web schemes,
/// `about:blank`, URLs with userinfo, host-less or oversized URLs. The fragment (`#...`) is
/// dropped: it can carry tokens or other page state that has no place on disk.
pub fn persistable_url(url: &Url) -> Option<String> {
    // A settings tab comes back as the settings page (canonical `bowser://settings[/section]` only).
    if crate::internal_page::persistable(url) {
        return Some(url.as_str().to_owned());
    }
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none_or(str::is_empty)
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return None;
    }
    let mut url = url.clone();
    url.set_fragment(None);
    let text = url.as_str();
    (text.len() <= MAX_URL_BYTES).then(|| text.to_owned())
}

impl Session {
    /// No tabs worth keeping (every tab was closed, or only New Tab pages are open). Saved so the
    /// next start does not bring back tabs that were closed on purpose.
    pub fn empty() -> Self {
        Self { tabs: Vec::new(), active: 0, split: None, groups: Vec::new() }
    }

    /// Builds a snapshot from `(url, title, pinned)` in strip order. Tabs without a persistable
    /// URL are dropped. `active` indexes the input; if the active tab was dropped the first
    /// remaining tab is active. `None` when nothing is worth saving.
    pub fn from_tabs<'a>(
        tabs: impl IntoIterator<Item = (Option<&'a Url>, &'a str, bool)>,
        active: usize,
    ) -> Option<Self> {
        let mut kept = Vec::new();
        let mut kept_active = 0;
        for (index, (url, title, pinned)) in tabs.into_iter().enumerate() {
            let Some(url) = url.and_then(persistable_url) else {
                continue;
            };
            if kept.len() >= MAX_TABS {
                break;
            }
            if index == active {
                kept_active = kept.len();
            }
            kept.push(SessionTab {
                url,
                title: title.chars().take(MAX_TITLE_CHARS).collect(),
                pinned,
                used: 0,
                group: None,
                awake: false,
            });
        }
        (!kept.is_empty()).then_some(Self {
            tabs: kept,
            active: kept_active,
            split: None,
            groups: Vec::new(),
        })
    }

    pub fn serialize(&self) -> String {
        let mut text = format!("{HEADER}\nactive {}\n", self.active);
        for tab in &self.tabs {
            text.push_str("tab\t");
            text.push(if tab.pinned { '1' } else { '0' });
            text.push('\t');
            text.push_str(&tab.url);
            text.push('\t');
            for c in tab.title.chars() {
                match c {
                    '\\' => text.push_str("\\\\"),
                    '\t' => text.push_str("\\t"),
                    '\n' => text.push_str("\\n"),
                    '\r' => text.push_str("\\r"),
                    c => text.push(c),
                }
            }
            text.push('\n');
            // Older builds skip a line they do not know, so this stays readable by them.
            if tab.used != 0 {
                text.push_str(&format!("used\t{}\n", tab.used));
            }
            if tab.awake {
                text.push_str("awake\t1\n");
            }
            if let Some(group) = tab.group.filter(|id| self.groups.iter().any(|group| group.id == *id)) {
                text.push_str(&format!("group\t{group}\n"));
            }
        }
        for group in self.groups.iter().filter(|group| self.tabs.iter().any(|tab| tab.group == Some(group.id))).take(MAX_GROUPS) {
            text.push_str(&format!(
                "tabgroup\t{}\t{}\t{}",
                group.id,
                group.colour.map_or_else(|| "-".to_owned(), |colour| colour.to_string()),
                u8::from(group.collapsed)
            ));
            // A cleaned name holds no control characters, so no tab or line break can reach the file.
            if let Some(name) = group.name.as_deref().and_then(crate::tab_groups::clean_name) {
                text.push('\t');
                text.push_str(&name);
            }
            text.push('\n');
        }
        if let Some(split) = self.split.filter(|split| split.valid(self.tabs.len())) {
            // A layout of three or four panes appends `<h|v> <trail1|-> <trail2|-> <cross> <focused
            // trail 0|1>`: older builds read a fifth field other than `h`/`v` followed by more
            // fields as unknown and drop the layout (restoring the tabs alone). A pair keeps the
            // line older builds read.
            let layout = if split.trail == [None, None] {
                if split.stacked { " v".to_owned() } else { String::new() }
            } else {
                let trail = |index: Option<usize>| index.map_or_else(|| "-".to_owned(), |index| index.to_string());
                format!(
                    " {} {} {} {} {}",
                    if split.stacked { "v" } else { "h" },
                    trail(split.trail[0]),
                    trail(split.trail[1]),
                    split.cross_ratio.clamp(20, 80),
                    u8::from(split.focused_trail)
                )
            };
            text.push_str(&format!(
                "split {} {} {} {}{}\n",
                split.left,
                split.right,
                u8::from(split.focused_left),
                split.ratio.clamp(20, 80),
                layout
            ));
        }
        text
    }

    /// Tolerant parser: a wrong header or oversized text gives `None`; individual bad lines are
    /// skipped so a partially damaged file still restores what it can.
    pub fn parse(text: &str) -> Option<Self> {
        if text.len() > MAX_FILE_BYTES {
            return None;
        }
        let mut lines = text.lines();
        let version = lines.next()?;
        if version != HEADER && version != HEADER_V1 {
            return None;
        }
        let mut active = 0usize;
        let mut tabs = Vec::<SessionTab>::new();
        let mut split = None;
        let mut groups = Vec::<SessionGroup>::new();
        for line in lines {
            if let Some(value) = line.strip_prefix("active ") {
                active = value.trim().parse().unwrap_or(0);
                continue;
            }
            if version == HEADER && line.starts_with("split ") {
                let mut fields = line.split_whitespace();
                if fields.next() == Some("split") {
                    if let (Some(Ok(left)), Some(Ok(right)), Some(focused), Some(Ok(ratio))) = (
                        fields.next().map(str::parse::<usize>),
                        fields.next().map(str::parse::<usize>),
                        fields.next(),
                        fields.next().map(str::parse::<u8>),
                    ) {
                        // Optional fifth field: `v` stacked, `h` (or nothing) side by side.
                        let stacked = match fields.next() {
                            None | Some("h") => Some(false),
                            Some("v") => Some(true),
                            Some(_) => None,
                        };
                        // Optional sixth to ninth fields: a layout of three or four panes. Exactly
                        // four or none; anything else (a newer format) drops the layout.
                        let rest: Vec<&str> = fields.collect();
                        let trail = |field: &str| -> Option<Option<usize>> {
                            if field == "-" { Some(None) } else { field.parse::<usize>().ok().map(Some) }
                        };
                        let layout = match rest.as_slice() {
                            [] => Some(([None, None], 50, false)),
                            [first, second, cross, focused_trail] => match (trail(first), trail(second), cross.parse::<u8>().ok(), *focused_trail) {
                                (Some(first), Some(second), Some(cross), "0" | "1") if (20..=80).contains(&cross) && (first.is_some() || second.is_some()) => {
                                    Some(([first, second], cross, *focused_trail == "1"))
                                }
                                _ => None,
                            },
                            _ => None,
                        };
                        if let (Some(stacked), Some((trail, cross_ratio, focused_trail))) = (stacked, layout)
                            && left != right
                            && matches!(focused, "0" | "1")
                            && (20..=80).contains(&ratio)
                        {
                            let candidate = SessionSplit {
                                left,
                                right,
                                focused_left: focused == "1",
                                ratio,
                                stacked,
                                trail,
                                cross_ratio,
                                focused_trail,
                            };
                            split = candidate.valid(usize::MAX).then_some(candidate);
                        }
                    }
                }
                continue;
            }
            if let Some(used) = line.strip_prefix("used\t") {
                if let (Some(tab), Ok(used)) = (tabs.last_mut(), used.trim().parse::<u64>()) {
                    tab.used = used;
                }
                continue;
            }
            if line == "awake\t1" {
                if let Some(tab) = tabs.last_mut() {
                    tab.awake = true;
                }
                continue;
            }
            if let Some(group) = line.strip_prefix("group\t") {
                if let (Some(tab), Ok(group)) = (tabs.last_mut(), group.trim().parse::<u32>()) {
                    tab.group = (group != 0).then_some(group);
                }
                continue;
            }
            if let Some(fields) = line.strip_prefix("tabgroup\t") {
                if let Some(group) = parse_group(fields)
                    && groups.len() < MAX_GROUPS
                    && !groups.iter().any(|known| known.id == group.id)
                {
                    groups.push(group);
                }
                continue;
            }
            let mut fields = line.splitn(4, '\t');
            if fields.next() != Some("tab") {
                continue;
            }
            let (Some(pinned), Some(url), Some(title)) =
                (fields.next(), fields.next(), fields.next())
            else {
                continue;
            };
            let pinned = match pinned {
                "1" => true,
                "0" => false,
                _ => continue,
            };
            let Some(url) = Url::parse(url).ok().and_then(|url| persistable_url(&url)) else {
                continue;
            };
            if tabs.len() >= MAX_TABS {
                break;
            }
            tabs.push(SessionTab {
                url,
                title: unescape(title).chars().take(MAX_TITLE_CHARS).collect(),
                pinned,
                used: 0,
                group: None,
                awake: false,
            });
        }
        if tabs.is_empty() {
            return None;
        }
        // A tab naming a group the file does not define is in no group; a group no tab is in is
        // dropped.
        for tab in &mut tabs {
            if tab.group.is_some_and(|id| !groups.iter().any(|group| group.id == id)) {
                tab.group = None;
            }
        }
        groups.retain(|group| tabs.iter().any(|tab| tab.group == Some(group.id)));
        if active >= tabs.len() {
            active = 0;
        }
        if split.is_some_and(|split: SessionSplit| !split.valid(tabs.len())) {
            split = None;
        }
        Some(Self {
            tabs,
            active,
            split,
            groups,
        })
    }
}

/// The fields of a `tabgroup` line after its keyword: `id colour collapsed [name]`, tab separated.
/// `None` for anything malformed.
fn parse_group(fields: &str) -> Option<SessionGroup> {
    let mut fields = fields.splitn(4, '\t');
    let id = fields.next()?.parse::<u32>().ok().filter(|id| *id != 0)?;
    let colour = match fields.next()? {
        "-" => None,
        token => Some(token.parse::<u8>().ok().filter(|colour| usize::from(*colour) < crate::tab_groups::COLOUR_COUNT)?),
    };
    let collapsed = match fields.next()? {
        "0" => false,
        "1" => true,
        _ => return None,
    };
    let name = fields.next().and_then(crate::tab_groups::clean_name);
    Some(SessionGroup { id, name, colour, collapsed })
}

/// Reads a session file's text. `Ok(None)` is a valid file that records no tabs (every tab was
/// closed on purpose); `Err` is a damaged file (wrong header, oversized, or tab lines of which none
/// could be read), for which the caller falls back to the backup.
fn parse_file(text: &str) -> Result<Option<Session>, ()> {
    if text.len() > MAX_FILE_BYTES {
        return Err(());
    }
    let header = text.lines().next().ok_or(())?;
    if header != HEADER && header != HEADER_V1 {
        return Err(());
    }
    if !text.lines().any(|line| line.starts_with("tab\t")) {
        return Ok(None);
    }
    Session::parse(text).map(Some).ok_or(())
}


#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StartDecision {
    /// Previous run exited cleanly (or this is the first run).
    Clean,
    /// Previous run crashed; `consecutive` crashed runs in a row including it.
    OfferRestore { consecutive: u32 },
    /// Too many crashed runs in a row: start fresh and set the snapshot aside.
    CrashLoop,
}

/// `lock` is the count stored in a leftover `running.lock`, or `None` if there was no lock.
pub fn decide_start(lock: Option<u32>) -> StartDecision {
    match lock {
        None => StartDecision::Clean,
        Some(before) => {
            let consecutive = before.saturating_add(1);
            if consecutive >= CRASH_LOOP_LIMIT {
                StartDecision::CrashLoop
            } else {
                StartDecision::OfferRestore { consecutive }
            }
        }
    }
}

/// Whether this profile's running marker belongs to a live Bowser. A live instance holds the
/// marker open with no sharing, so it cannot be opened; a marker that can be read is a leftover
/// from a crashed run and does not count as open.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LockState {
    Free,
    HeldByLiveInstance,
}

/// Reads the crash count from a leftover marker: `Ok(None)` when there is no marker, and `Err`
/// when it is held open by a live instance.
fn read_lock_marker(dir: &Path) -> Result<Option<u32>, ()> {
    let lock_path = dir.join(LOCK_NAME);
    if !lock_path.exists() {
        return Ok(None);
    }
    let mut text = String::new();
    match open_marker(OpenOptions::new().read(true), &lock_path).and_then(|file| file.take(256).read_to_string(&mut text)) {
        Ok(_) => Ok(Some(parse_lock(&text))),
        Err(_) => Err(()),
    }
}

pub fn lock_state(dir: &Path) -> LockState {
    match read_lock_marker(dir) {
        Ok(_) => LockState::Free,
        Err(()) => LockState::HeldByLiveInstance,
    }
}

/// What a launch does when its profile may already be open in another Bowser.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LaunchDecision {
    Open,
    /// Another live Bowser has this profile open. Show a message and exit without a window.
    RefuseAlreadyOpen,
    /// Another live Bowser has this profile open and this launch carries an address. Hand the
    /// address to that window and exit. Do not open a window and do not read the session.
    ForwardToRunning,
}

/// A plain launch of a tracked profile is refused while a live Bowser holds its marker. A launch
/// that carries an address is forwarded to that window instead, so it does not start a second
/// session. A stale marker from a crash still opens, so crash restore is unchanged. `new_window`
/// is passed by "Move tab to new window" and "open profile window": that window intentionally
/// shares the profile with the one that is already open, so it is never refused or forwarded.
/// Guests and benchmark or custom-directory launches are not tracked and always open.
pub fn decide_launch(
    lock: LockState,
    is_guest: bool,
    is_tracked: bool,
    new_window: bool,
    has_launch_url: bool,
) -> LaunchDecision {
    if is_guest || !is_tracked || new_window {
        return LaunchDecision::Open;
    }
    match lock {
        LockState::Free => LaunchDecision::Open,
        LockState::HeldByLiveInstance if has_launch_url => LaunchDecision::ForwardToRunning,
        LockState::HeldByLiveInstance => LaunchDecision::RefuseAlreadyOpen,
    }
}

fn parse_lock(text: &str) -> u32 {
    text.trim()
        .strip_prefix("bowser-lock ")
        .and_then(|n| n.trim().parse().ok())
        .unwrap_or(0)
}

/// The tabs to bring back at this start. Always restored, never asked about.
#[derive(Debug)]
pub struct Offer {
    pub session: Session,
    /// Crashed runs in a row, including the one this restores from (0 after a clean exit).
    pub consecutive: u32,
    /// A crash loop: restore every tab asleep and load none of them, so a page that crashes
    /// Bowser is not reopened automatically.
    pub safe: bool,
}

/// Records that this profile is closing only to restart. The clean close still saves the tabs.
pub fn mark_restart(dir: &Path) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    fs::write(dir.join(RESTART_NAME), crate::permissions::now_secs().to_string())
}

pub struct SessionStore {
    dir: PathBuf,
    lock: Option<File>,
    /// Crash count currently recorded in the running marker.
    lock_count: u32,
    rotated: bool,
    last_text: Option<String>,
    /// This open created `running.lock` (there was no marker yet). Dropped without
    /// [`begin_run`](Self::begin_run), that new file is removed so a process that never started
    /// does not look like a crash.
    created_lock: bool,
    /// [`begin_run`](Self::begin_run) has written the marker this run will leave behind on a crash.
    began: bool,
}

enum SessionCommand {
    Save(Session),
    Finish(Option<Session>),
    /// The window's tabs were closed on purpose: release the marker and remove the slot folder.
    Discard,
}

/// Serializes session snapshots on a worker so durability writes never block the UI thread.
pub struct SessionWriter {
    sender: Sender<SessionCommand>,
    worker: Option<JoinHandle<()>>,
}

impl SessionWriter {
    pub fn new(mut store: SessionStore) -> io::Result<Self> {
        let (sender, receiver) = mpsc::channel();
        let worker = thread::Builder::new()
            .name("bowser-session-writer".into())
            .spawn(move || {
                while let Ok(command) = receiver.recv() {
                    match command {
                        SessionCommand::Save(snapshot) => {
                            let _ = store.save(&snapshot);
                        }
                        SessionCommand::Finish(snapshot) => {
                            store.finish(snapshot.as_ref());
                            return;
                        }
                        SessionCommand::Discard => {
                            store.discard();
                            return;
                        }
                    }
                }
                store.finish(None);
            })?;
        Ok(Self {
            sender,
            worker: Some(worker),
        })
    }

    pub fn save(&self, snapshot: Session) {
        let _ = self.sender.send(SessionCommand::Save(snapshot));
    }

    pub fn finish(mut self, snapshot: Option<Session>) {
        let _ = self.sender.send(SessionCommand::Finish(snapshot));
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }

    /// See [`SessionStore::discard`]. Only for a further window's slot.
    pub fn discard(mut self) {
        let _ = self.sender.send(SessionCommand::Discard);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Drop for SessionWriter {
    fn drop(&mut self) {
        let _ = self.sender.send(SessionCommand::Finish(None));
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

/// A slot id as [`new_slot_id`] makes it: lowercase hex and `-`, so it can never leave
/// [`WINDOWS_DIR`] when joined to a path.
pub fn valid_slot_id(id: &str) -> bool {
    (1..=40).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b) || b == b'-')
}

/// A new, unique slot id: the time in milliseconds (zero-padded, so ids sort oldest first) and
/// the process id and a counter for windows opened in the same millisecond.
pub fn new_slot_id() -> String {
    use std::sync::atomic::{AtomicU32, Ordering};
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let serial = NEXT.fetch_add(1, Ordering::Relaxed);
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    format!("{millis:012x}-{:x}-{serial:08x}", std::process::id())
}

/// The folder of the further window `id`.
pub fn slot_dir(dir: &Path, id: &str) -> PathBuf {
    dir.join(WINDOWS_DIR).join(id)
}

fn slot_ids(dir: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(dir.join(WINDOWS_DIR)) else {
        return Vec::new();
    };
    let mut ids: Vec<String> = entries
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|id| valid_slot_id(id))
        .collect();
    ids.sort();
    ids
}

/// Further windows of the profile that are open now (their slot's marker is held), other than
/// `except`.
pub fn live_slots(dir: &Path, except: Option<&str>) -> Vec<String> {
    slot_ids(dir)
        .into_iter()
        .filter(|id| Some(id.as_str()) != except)
        .filter(|id| lock_state(&slot_dir(dir, id)) == LockState::HeldByLiveInstance)
        .collect()
}

/// Further windows that were open when Bowser last stopped without their being closed (a crash,
/// a power cut, a Windows shutdown), oldest first: their slot has saved tabs and no live window
/// holds it. A slot with a leftover marker but no saved tabs (a window that crashed before its
/// first save) is removed.
pub fn stale_slots(dir: &Path) -> Vec<String> {
    slot_ids(dir)
        .into_iter()
        .filter(|id| {
            let slot = slot_dir(dir, id);
            if lock_state(&slot) == LockState::HeldByLiveInstance {
                return false;
            }
            let saved = slot.join(FILE_NAME).exists() || slot.join(PREV_NAME).exists();
            if !saved && slot.join(LOCK_NAME).exists() {
                let _ = fs::remove_dir_all(&slot);
            }
            saved
        })
        .collect()
}

/// Copies `session.txt` to a new `session.crashed-<unix>` name (never overwriting an existing
/// file), then keeps only the newest [`MAX_CRASHED_KEPT`] copies. `session.txt` itself stays, so the
/// tabs are still restored.
fn keep_crashed_copy(dir: &Path) {
    let path = dir.join(FILE_NAME);
    if !path.exists() {
        return;
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    for n in 0u32..1000 {
        let name = if n == 0 {
            format!("{CRASHED_PREFIX}{now}")
        } else {
            format!("{CRASHED_PREFIX}{now}-{n}")
        };
        let target = dir.join(name);
        // Reserve the name exclusively: rename would silently replace an existing file.
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&target)
        {
            Ok(file) => {
                // Drop the placeholder before copying the snapshot onto it.
                drop(file);
                if fs::copy(&path, &target).is_err() {
                    let _ = fs::remove_file(&target);
                }
                break;
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(_) => break,
        }
    }
    prune_crashed(dir);
}

/// Sort key for `session.crashed-<unix>[-<n>]`; `None` for any other name (never deleted).
fn crashed_key(name: &str) -> Option<(u64, u32)> {
    let rest = name.strip_prefix(CRASHED_PREFIX)?;
    let mut parts = rest.splitn(2, '-');
    let stamp = parts.next()?.parse().ok()?;
    let n = match parts.next() {
        Some(suffix) => suffix.parse().ok()?,
        None => 0,
    };
    Some((stamp, n))
}

fn prune_crashed(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut kept: Vec<((u64, u32), PathBuf)> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let key = crashed_key(entry.file_name().to_str()?)?;
            Some((key, entry.path()))
        })
        .collect();
    kept.sort();
    let excess = kept.len().saturating_sub(MAX_CRASHED_KEPT);
    for (_, path) in kept.into_iter().take(excess) {
        let _ = fs::remove_file(path);
    }
}

impl SessionStore {
    /// Inspects the previous run and returns the tabs to restore: those of a clean exit, of a crash,
    /// and (in safe mode) of a crash loop alike. The offer is `None` only when there is nothing to
    /// restore (first run, or every tab was closed).
    ///
    /// The running marker is taken exclusively here, before any restore decision is returned, so two
    /// launches cannot both read the same snapshot and both rebuild it. `None` means another live
    /// Bowser already holds the marker: the caller must not restore, rewrite, or open a second
    /// session.
    pub fn open(dir: &Path) -> Option<(Self, Option<Offer>)> {
        fs::create_dir_all(dir).ok()?;
        let path = dir.join(LOCK_NAME);
        let existed = path.is_file();
        let mut file = crate::session::open_marker(OpenOptions::new().read(true).write(true).create(true).truncate(false), &path)
            .ok()?;
        let mut buf = [0u8; 256];
        let n = file.read(&mut buf).unwrap_or(0);
        let text = String::from_utf8_lossy(&buf[..n]);
        // No marker yet is a clean start. An existing marker, including an empty one, is the crash
        // count (`parse_lock` treats an unreadable body as zero).
        let prior = existed.then(|| parse_lock(text.trim()));
        let store = Self {
            dir: dir.to_owned(),
            lock: Some(file),
            lock_count: 0,
            rotated: false,
            last_text: None,
            created_lock: !existed,
            began: false,
        };
        // Every start restores now, so the "Restart to update" marker only needs clearing.
        let _ = fs::remove_file(dir.join(RESTART_NAME));
        let (consecutive, safe) = match decide_start(prior) {
            StartDecision::Clean => (0, false),
            StartDecision::OfferRestore { consecutive } => (consecutive, false),
            StartDecision::CrashLoop => {
                // Keep a copy, never overwrite; a bad or missing file is simply left alone.
                keep_crashed_copy(dir);
                (prior.unwrap_or(0).saturating_add(1), true)
            }
        };
        let offer = store.read_session().map(|session| Offer { session, consecutive, safe });
        Some((store, offer))
    }

    /// The saved tabs: `session.txt`, or `session.prev` when that is missing or damaged. A valid
    /// file that records no tabs gives `None` without consulting the backup, so tabs that were
    /// closed on purpose stay closed.
    fn read_session(&self) -> Option<Session> {
        let read = |name: &str| -> Result<Option<Session>, ()> {
            let mut bytes = Vec::new();
            File::open(self.dir.join(name))
                .and_then(|file| file.take(MAX_FILE_BYTES as u64 + 1).read_to_end(&mut bytes))
                .map_err(|_| ())?;
            parse_file(&String::from_utf8(bytes).map_err(|_| ())?)
        };
        read(FILE_NAME).or_else(|()| read(PREV_NAME)).ok().flatten()
    }

    /// Records the crash count for this run in the marker [`open`](Self::open) already holds.
    /// `restored` carries the count when tabs were restored; otherwise the count restarts at zero. The same handle is rewritten, so the exclusive claim is never dropped
    /// between the decision and the running window.
    pub fn begin_run(&mut self, restored: Option<&Offer>) {
        let count = restored.map_or(0, |offer| offer.consecutive);
        if self.lock.is_none() {
            let path = self.dir.join(LOCK_NAME);
            let existed = path.is_file();
            if let Ok(file) = crate::session::open_marker(OpenOptions::new().read(true).write(true).create(true).truncate(false), &path)
            {
                self.created_lock = !existed;
                self.lock = Some(file);
            }
        }
        // Even if the rewrite fails, this run has claimed the marker: dropping the store must not
        // delete a file another launch could mistake for "never started".
        self.began = true;
        if let Some(lock) = self.lock.as_mut() {
            let rewritten = (|| -> io::Result<()> {
                lock.set_len(0)?;
                lock.seek(SeekFrom::Start(0))?;
                write!(lock, "bowser-lock {count}")?;
                lock.flush()
            })();
            if rewritten.is_ok() {
                self.lock_count = count;
            }
        }
    }

    /// Rewrites the running marker with a zero crash count, through the handle already held.
    fn reset_crash_count(&mut self) {
        if self.lock_count == 0 {
            return;
        }
        if let Some(lock) = self.lock.as_mut() {
            let rewritten = (|| -> io::Result<()> {
                lock.set_len(0)?;
                lock.seek(SeekFrom::Start(0))?;
                write!(lock, "bowser-lock 0")?;
                lock.flush()
            })();
            if rewritten.is_ok() {
                self.lock_count = 0;
            }
        }
    }

    /// Writes the snapshot unless it is unchanged. The first write of a run first copies any
    /// existing `session.txt` to `session.prev`.
    pub fn save(&mut self, session: &Session) -> io::Result<()> {
        let text = session.serialize();
        if text.len() > MAX_FILE_BYTES || self.last_text.as_deref() == Some(text.as_str()) {
            return Ok(());
        }
        let path = self.dir.join(FILE_NAME);
        if !self.rotated {
            if path.exists() {
                let _ = fs::copy(&path, self.dir.join(PREV_NAME));
            }
            self.rotated = true;
        }
        let mut temp = path.as_os_str().to_owned();
        temp.push(".tmp");
        let temp = PathBuf::from(temp);
        let written = (|| {
            let mut file = File::create(&temp)?;
            file.write_all(text.as_bytes())?;
            file.sync_all()?;
            fs::rename(&temp, &path)
        })();
        if written.is_err() {
            let _ = fs::remove_file(&temp);
        } else {
            self.last_text = Some(text);
            self.reset_crash_count();
        }
        written
    }

    /// Clean exit: final save (if there is anything to save; an empty session records that every
    /// tab was closed), then remove the running marker.
    pub fn finish(&mut self, session: Option<&Session>) {
        if let Some(session) = session {
            let _ = self.save(session);
        }
        if self.lock.take().is_some() {
            let _ = fs::remove_file(self.dir.join(LOCK_NAME));
        }
    }
}

impl SessionStore {
    /// A further window was closed on purpose: its slot folder (saved tabs, backup, marker) is
    /// removed, so it is not reopened. Only for a slot made by [`slot_dir`]: on any other folder it
    /// just releases the marker like a crash would, and removes nothing.
    pub fn discard(&mut self) {
        self.lock.take();
        self.began = true;
        if self.dir.parent().and_then(Path::file_name).is_some_and(|name| name == WINDOWS_DIR) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }
}

impl Drop for SessionStore {
    fn drop(&mut self) {
        let created = self.created_lock;
        let began = self.began;
        // Close the handle before deleting, or the delete fails while we still hold it.
        self.lock.take();
        if created && !began {
            let _ = fs::remove_file(self.dir.join(LOCK_NAME));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(text: &str) -> Url {
        Url::parse(text).unwrap()
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("bowser-session-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    fn sample() -> Session {
        let a = url("https://example.com/a?x=1#frag");
        let b = url("http://example.org/");
        Session::from_tabs(
            [
                (Some(&a), "Tab\twith\\odd\nchars", true),
                (None, "blank", false),
                (Some(&b), "B", false),
            ],
            2,
        )
        .unwrap()
    }

    #[test]
    fn writer_processes_snapshots_in_order_and_flushes_final_state_on_finish() {
        let dir = temp_dir("writer-order");
        let (mut store, _) = SessionStore::open(&dir).unwrap();
        store.begin_run(None);
        let writer = SessionWriter::new(store).unwrap();
        let first = sample();
        writer.save(first.clone());
        let mut final_state = sample();
        final_state.active = 0;
        writer.finish(Some(final_state.clone()));
        let saved = Session::parse(&fs::read_to_string(dir.join(FILE_NAME)).unwrap()).unwrap();
        assert_eq!(saved, final_state);
        assert!(!dir.join(LOCK_NAME).exists());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn an_unchanged_snapshot_is_not_written_again() {
        let dir = temp_dir("unchanged");
        let (mut store, _) = SessionStore::open(&dir).unwrap();
        store.begin_run(None);
        let snapshot = sample();
        store.save(&snapshot).unwrap();
        assert!(dir.join(FILE_NAME).exists());
        // Without a write the file stays gone: the second save never touches the disk.
        fs::remove_file(dir.join(FILE_NAME)).unwrap();
        store.save(&snapshot).unwrap();
        assert!(!dir.join(FILE_NAME).exists());
        let mut changed = snapshot.clone();
        changed.active = 0;
        store.save(&changed).unwrap();
        assert_eq!(
            Session::parse(&fs::read_to_string(dir.join(FILE_NAME)).unwrap()).unwrap(),
            changed
        );
        store.finish(None);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn the_first_successful_write_clears_the_crash_count() {
        let dir = temp_dir("crash-count");
        let (mut store, _) = SessionStore::open(&dir).unwrap();
        let offer = Offer {
            session: sample(),
            consecutive: 2,
            safe: false,
        };
        store.begin_run(Some(&offer));
        assert_eq!(store.lock_count, 2);
        store.save(&sample()).unwrap();
        assert_eq!(store.lock_count, 0);
        store.finish(None);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn only_plain_web_urls_are_persisted() {
        assert_eq!(
            persistable_url(&url("https://example.com/p?q=1#f")).as_deref(),
            Some("https://example.com/p?q=1"),
            "fragments are never persisted"
        );
        assert_eq!(
            persistable_url(&url("https://example.com/#access_token=secret")).as_deref(),
            Some("https://example.com/")
        );
        assert!(persistable_url(&url("about:blank")).is_none());
        assert!(persistable_url(&url("file:///C:/secret.txt")).is_none());
        assert!(persistable_url(&url("javascript:alert(1)")).is_none());
        assert!(persistable_url(&url("https://user:pw@example.com/")).is_none());
        assert!(persistable_url(&url("https://user@example.com/")).is_none());
        let long = format!("https://example.com/{}", "a".repeat(MAX_URL_BYTES));
        assert!(persistable_url(&url(&long)).is_none());
    }

    #[test]
    fn settings_tabs_are_persisted_in_canonical_form_only() {
        assert_eq!(persistable_url(&url("bowser://settings")).as_deref(), Some("bowser://settings"));
        assert_eq!(persistable_url(&url("bowser://settings/privacy")).as_deref(), Some("bowser://settings/privacy"));
        for text in ["bowser://settings/", "bowser://settings#x", "bowser://settings/Privacy", "bowser://newtab", "bowser://settings/nope"] {
            assert!(persistable_url(&url(text)).is_none(), "{text}");
        }
        let settings = url("bowser://settings/updates");
        let page = url("https://example.com/");
        let session = Session::from_tabs([(Some(&page), "Example", false), (Some(&settings), "Settings", false)], 1).unwrap();
        assert_eq!(session.active, 1);
        let restored = Session::parse(&session.serialize()).unwrap();
        assert_eq!(restored.tabs[1].url, "bowser://settings/updates");
        assert_eq!(restored.tabs[1].title, "Settings");
    }

    #[test]
    fn history_tabs_are_persisted_in_canonical_form_only() {
        assert_eq!(persistable_url(&url("bowser://history")).as_deref(), Some("bowser://history"));
        for text in ["bowser://history/", "bowser://History", "bowser://history?q=x", "bowser://history#today", "bowser://history/today"] {
            assert!(persistable_url(&url(text)).is_none(), "{text}");
        }
        let history = url("bowser://history");
        let page = url("https://example.com/");
        let session = Session::from_tabs([(Some(&history), "History", false), (Some(&page), "Example", false)], 0).unwrap();
        let restored = Session::parse(&session.serialize()).unwrap();
        assert_eq!(restored.active, 0);
        assert_eq!(restored.tabs[0].url, "bowser://history");
        assert_eq!(restored.tabs[0].title, "History");
    }

    #[test]
    fn snapshot_round_trips_and_remaps_active() {
        let session = sample();
        assert_eq!(session.tabs.len(), 2);
        assert_eq!(session.active, 1);
        assert!(session.tabs[0].pinned);
        let parsed = Session::parse(&session.serialize()).unwrap();
        assert_eq!(parsed, session);
        assert_eq!(parsed.tabs[0].title, "Tab\twith\\odd\nchars");
        assert_eq!(parsed.tabs[0].url, "https://example.com/a?x=1");
        assert!(!session.serialize().contains('#'));
    }

    #[test]
    fn split_session_round_trips_ratio_and_focus_and_ignores_invalid_pairs() {
        let mut session = sample();
        session.split = Some(SessionSplit {
            left: 0,
            right: 1,
            focused_left: false,
            ratio: 63,
            stacked: false,
            ..Default::default()
        });
        assert_eq!(Session::parse(&session.serialize()).unwrap(), session);

        session.split = Some(SessionSplit {
            left: 0,
            right: 1,
            focused_left: true,
            ratio: 99,
            stacked: false,
            ..Default::default()
        });
        assert_eq!(
            Session::parse(&session.serialize()).unwrap().split,
            Some(SessionSplit {
                left: 0,
                right: 1,
                focused_left: true,
                ratio: 80,
                stacked: false,
                ..Default::default()
            })
        );
        assert!(
            Session::parse("bowser-session 1\nactive 0\ntab\t0\thttps://example.com/\told\n")
                .unwrap()
                .split
                .is_none()
        );
    }

    #[test]
    fn when_a_tab_was_last_used_round_trips_and_older_text_still_parses() {
        let mut session = sample();
        session.tabs[0].used = 1_700_000_000;
        let text = session.serialize();
        assert!(text.contains("used\t1700000000\n"));
        let parsed = Session::parse(&text).unwrap();
        assert_eq!(parsed.tabs[0].used, 1_700_000_000);
        assert!(parsed.tabs[1..].iter().all(|tab| tab.used == 0));
        // A tab line without one (what older builds wrote) reads as unknown.
        let plain = sample().serialize();
        assert!(!plain.contains("used\t"));
        assert!(Session::parse(&plain).unwrap().tabs.iter().all(|tab| tab.used == 0));
    }

    #[test]
    fn never_hibernate_round_trips_and_older_text_reads_as_off() {
        let mut session = sample();
        session.tabs[1].awake = true;
        let text = session.serialize();
        assert!(text.contains("awake\t1\n"));
        let parsed = Session::parse(&text).unwrap();
        assert!(parsed.tabs[1].awake);
        assert!(!parsed.tabs[0].awake);
        assert!(!sample().serialize().contains("awake\t"));
    }

    #[test]
    fn manual_tab_groups_round_trip_with_their_name_colour_and_fold() {
        let mut session = sample();
        session.tabs[0].group = Some(3);
        session.tabs[1].group = Some(3);
        session.groups = vec![
            SessionGroup { id: 3, name: Some("Trip planning".into()), colour: Some(4), collapsed: true },
            // No tab is in this one, so it is not written.
            SessionGroup { id: 8, name: None, colour: None, collapsed: false },
        ];
        let text = session.serialize();
        assert!(text.contains("group\t3\n"));
        assert!(text.contains("tabgroup\t3\t4\t1\tTrip planning\n"));
        assert!(!text.contains("tabgroup\t8"));

        let parsed = Session::parse(&text).unwrap();

        assert_eq!(parsed.tabs.iter().map(|tab| tab.group).collect::<Vec<_>>(), [Some(3), Some(3)]);
        assert_eq!(parsed.groups, vec![SessionGroup { id: 3, name: Some("Trip planning".into()), colour: Some(4), collapsed: true }]);
        // Older text (no group lines) still reads, with every tab in no group.
        let plain = Session::parse(&sample().serialize()).unwrap();
        assert!(plain.groups.is_empty() && plain.tabs.iter().all(|tab| tab.group.is_none()));
    }

    #[test]
    fn bad_group_lines_are_skipped_without_losing_the_tabs() {
        let text = "bowser-session 2\nactive 0\n\
            tab\t0\thttps://a.example/\tA\ngroup\t5\n\
            tab\t0\thttps://b.example/\tB\ngroup\t6\n\
            tab\t0\thttps://c.example/\tC\ngroup\tnope\n\
            tabgroup\t6\t9\t0\tBad colour\n\
            tabgroup\t0\t-\t0\tZero id\n\
            tabgroup\t5\t-\t2\tBad fold\n\
            tabgroup\t5\t-\t0\n\
            tabgroup\t5\t1\t1\tDuplicate\n";

        let parsed = Session::parse(text).unwrap();

        assert_eq!(parsed.tabs.len(), 3);
        assert_eq!(parsed.tabs.iter().map(|tab| tab.group).collect::<Vec<_>>(), [Some(5), None, None]);
        assert_eq!(parsed.groups, vec![SessionGroup { id: 5, name: None, colour: None, collapsed: false }]);
    }

    #[test]
    fn a_group_name_cannot_break_the_file() {
        let mut session = sample();
        session.tabs[0].group = Some(1);
        session.groups = vec![SessionGroup { id: 1, name: Some("a\tb\nc".into()), colour: None, collapsed: false }];
        let text = session.serialize();
        assert!(text.contains("tabgroup\t1\t-\t0\tabc\n"));
        assert_eq!(Session::parse(&text).unwrap().groups[0].name.as_deref(), Some("abc"));
    }

    #[test]
    fn layouts_of_three_and_four_panes_round_trip_and_bad_lines_drop_the_layout() {
        let mut session = sample();
        let tab = |n: usize| SessionTab { url: format!("https://t{n}.test/"), title: format!("T{n}"), pinned: false, used: 0, group: None, awake: false };
        session.tabs = (0..5).map(tab).collect();
        let quad = SessionSplit {
            left: 0,
            right: 1,
            focused_left: false,
            ratio: 40,
            stacked: false,
            trail: [Some(2), Some(3)],
            cross_ratio: 65,
            focused_trail: true,
        };
        session.split = Some(quad);
        let text = session.serialize();
        assert!(text.contains("split 0 1 0 40 h 2 3 65 1\n"), "{text}");
        assert_eq!(Session::parse(&text).unwrap().split, Some(quad));
        let tee = SessionSplit { trail: [None, Some(4)], stacked: true, focused_trail: false, ..quad };
        session.split = Some(tee);
        let text = session.serialize();
        assert!(text.contains("split 0 1 0 40 v - 4 65 0\n"), "{text}");
        assert_eq!(Session::parse(&text).unwrap().split, Some(tee));
        // A pair still writes the line older builds read.
        session.split = Some(SessionSplit { trail: [None, None], ..tee });
        assert!(session.serialize().contains("split 0 1 0 40 v\n"));
        let tabs: String = (0..5).map(|n| format!("tab\t0\thttps://t{n}.test/\tT{n}\n")).collect();
        let parse = |line: &str| Session::parse(&format!("bowser-session 2\nactive 0\n{tabs}{line}\n")).unwrap().split;
        assert_eq!(parse("split 0 1 1 50 h 2 - 30 0").map(|split| split.trail), Some([Some(2), None]));
        for bad in [
            "split 0 1 1 50 h 2 - 30",        // a field short
            "split 0 1 1 50 h 2 - 30 0 x",    // a newer, longer format
            "split 0 1 1 50 h - - 30 0",      // no trail at all
            "split 0 1 1 50 h 1 - 30 0",      // a tab twice
            "split 0 1 1 50 h 2 - 90 0",      // cross ratio out of range
            "split 0 1 1 50 h 2 - 30 2",      // focus flag
            "split 0 1 0 50 h 2 - 30 1",      // focused trail that does not exist
            "split 0 1 1 50 h 9 - 30 0",      // no such tab
            "split 0 1 1 50 x 2 - 30 0",      // unknown orientation
        ] {
            assert_eq!(parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn stacked_split_round_trips_and_older_split_lines_restore_side_by_side() {
        let mut session = sample();
        session.split = Some(SessionSplit { left: 1, right: 0, focused_left: true, ratio: 35, stacked: true, ..Default::default() });
        let text = session.serialize();
        assert!(text.contains("split 1 0 1 35 v\n"), "{text}");
        assert_eq!(Session::parse(&text).unwrap(), session);
        // A side-by-side pair keeps the four-field line older builds read.
        session.split = Some(SessionSplit { left: 0, right: 1, focused_left: false, ratio: 50, stacked: false, ..Default::default() });
        assert!(session.serialize().contains("split 0 1 0 50\n"));
        // An old file (four fields) restores side by side; `h` is accepted; anything else drops the pair.
        let tabs = "tab\t0\thttps://a.test/\tA\ntab\t0\thttps://b.test/\tB\n";
        let parse = |line: &str| Session::parse(&format!("bowser-session 2\nactive 0\n{tabs}{line}\n")).unwrap().split;
        assert_eq!(parse("split 0 1 0 64"), Some(SessionSplit { left: 0, right: 1, focused_left: false, ratio: 64, stacked: false, ..Default::default() }));
        assert_eq!(parse("split 0 1 1 64 h"), Some(SessionSplit { left: 0, right: 1, focused_left: true, ratio: 64, stacked: false, ..Default::default() }));
        assert_eq!(parse("split 0 1 1 64 v").map(|split| split.stacked), Some(true));
        assert_eq!(parse("split 0 1 1 64 x"), None);
        assert_eq!(parse("split 0 1 1 64 v v"), None);
    }

    #[test]
    fn fragments_in_an_old_file_are_dropped_on_parse() {
        let text = "bowser-session 1\nactive 0\ntab\t0\thttps://a.test/p#token=abc\tA\n";
        let parsed = Session::parse(text).unwrap();
        assert_eq!(parsed.tabs[0].url, "https://a.test/p");
    }

    #[test]
    fn dropped_active_tab_falls_back_to_first_and_empty_gives_none() {
        let a = url("https://a.test/");
        let s = Session::from_tabs([(None, "x", false), (Some(&a), "a", false)], 0).unwrap();
        assert_eq!(s.active, 0);
        assert!(Session::from_tabs([(None, "x", false)], 0).is_none());
        assert!(Session::from_tabs(std::iter::empty(), 0).is_none());
    }

    #[test]
    fn corrupt_or_partial_files_are_tolerated() {
        assert!(Session::parse("").is_none());
        assert!(Session::parse("garbage\ntab\t0\thttps://a.test/\tA\n").is_none());
        assert!(Session::parse("bowser-session 2\n").is_none());
        assert!(Session::parse("bowser-session 1\nactive 0\n").is_none());
        let text = "bowser-session 1\nactive 9\ntab\t0\thttps://a.test/\tA\nbroken line\n\
                    tab\t7\thttps://bad.test/\tX\ntab\t0\tjavascript:x\tY\n\
                    tab\t1\thttps://u:p@c.test/\tZ\ntab\t1\thttps://b.test/\tB\ntab\t0\thttps://c.te";
        let s = Session::parse(text).unwrap();
        assert_eq!(s.tabs.len(), 2);
        assert_eq!(s.active, 0, "out-of-range active resets");
        assert_eq!(s.tabs[1].url, "https://b.test/");
        let oversized = format!("bowser-session 1\n{}", "x".repeat(MAX_FILE_BYTES));
        assert!(Session::parse(&oversized).is_none());
    }

    #[test]
    fn tab_count_and_title_are_capped() {
        let u = url("https://a.test/");
        let title = "t".repeat(MAX_TITLE_CHARS * 2);
        let tabs: Vec<_> = (0..MAX_TABS + 50)
            .map(|_| (Some(&u), title.as_str(), false))
            .collect();
        let s = Session::from_tabs(tabs, 0).unwrap();
        assert_eq!(s.tabs.len(), MAX_TABS);
        assert_eq!(s.tabs[0].title.chars().count(), MAX_TITLE_CHARS);
        assert!(s.serialize().len() < MAX_FILE_BYTES);
    }

    /// R-9: 200 tabs with long addresses (search results, mail links) serialize past the 512 KiB
    /// cap, and `save` then returned Ok without writing, so a crash restored an old snapshot. Every
    /// snapshot `from_tabs` can build (most tabs, longest addresses, longest titles) now fits.
    #[test]
    fn a_crash_snapshot_of_the_most_tabs_with_the_longest_addresses_is_still_written() {
        let title: String = "\u{1F600}".repeat(MAX_TITLE_CHARS);
        let urls: Vec<Url> = (0..MAX_TABS)
            .map(|n| {
                let base = format!("https://search.example/{n}?q=");
                url(&format!("{base}{}", "a".repeat(MAX_URL_BYTES - base.len())))
            })
            .collect();
        let mut session = Session::from_tabs(urls.iter().map(|u| (Some(u), title.as_str(), true)), 0).unwrap();
        assert_eq!(session.tabs.len(), MAX_TABS);
        for tab in &mut session.tabs {
            tab.used = u64::MAX;
        }
        assert!(session.serialize().len() <= MAX_FILE_BYTES, "{} bytes", session.serialize().len());
        let dir = temp_dir("long-urls");
        let (mut store, _) = SessionStore::open(&dir).unwrap();
        store.begin_run(None);
        store.save(&session).unwrap();
        drop(store);
        let (_, offer) = SessionStore::open(&dir).unwrap();
        assert_eq!(offer.expect("the crash is offered").session, session, "the snapshot was not written");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn start_decision_offers_once_then_stops_a_crash_loop() {
        assert_eq!(decide_start(None), StartDecision::Clean);
        assert_eq!(
            decide_start(Some(0)),
            StartDecision::OfferRestore { consecutive: 1 }
        );
        assert_eq!(decide_start(Some(1)), StartDecision::CrashLoop);
        assert_eq!(decide_start(Some(u32::MAX)), StartDecision::CrashLoop);
        assert_eq!(parse_lock("bowser-lock 1"), 1);
        assert_eq!(parse_lock("junk"), 0);
        assert_eq!(parse_lock(""), 0);
    }

    #[test]
    fn clean_exit_removes_lock_and_saves() {
        let dir = temp_dir("clean");
        let (mut store, offer) = SessionStore::open(&dir).unwrap();
        assert!(offer.is_none());
        store.begin_run(None);
        assert!(dir.join(LOCK_NAME).exists());
        store.finish(Some(&sample()));
        assert!(!dir.join(LOCK_NAME).exists());
        let (_, offer) = SessionStore::open(&dir).unwrap();
        let offer = offer.expect("a clean exit's tabs come back");
        assert_eq!(offer.session, sample());
        assert_eq!(offer.consecutive, 0);
        assert!(!offer.safe);
        assert_eq!(
            Session::parse(&fs::read_to_string(dir.join(FILE_NAME)).unwrap()),
            Some(sample())
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn tabs_survive_every_clean_restart_until_they_are_closed() {
        let dir = temp_dir("restore-clean");
        for _ in 0..3 {
            let (mut store, offer) = SessionStore::open(&dir).unwrap();
            store.begin_run(offer.as_ref());
            store.finish(Some(&offer.map_or_else(sample, |offer| offer.session)));
            drop(store);
            let (_, offer) = SessionStore::open(&dir).unwrap();
            assert_eq!(offer.expect("restored after a clean exit").session, sample());
        }
        // Every tab closed on purpose: recorded as an empty session, which brings nothing back and
        // does not fall back to the older snapshot in `session.prev`.
        let (mut store, offer) = SessionStore::open(&dir).unwrap();
        store.begin_run(offer.as_ref());
        store.finish(Some(&Session::empty()));
        drop(store);
        assert!(dir.join(PREV_NAME).exists());
        let (_, offer) = SessionStore::open(&dir).unwrap();
        assert!(offer.is_none(), "closed tabs stay closed");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_damaged_session_file_falls_back_to_the_backup() {
        let dir = temp_dir("fallback");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(PREV_NAME), sample().serialize()).unwrap();
        for damaged in [&b"\x00\x01not a session"[..], b"", b"bowser-session 2\ntab\t9\tnot a url\tX\n", &[0xff, 0xfe, 0x00]] {
            fs::write(dir.join(FILE_NAME), damaged).unwrap();
            let (_, offer) = SessionStore::open(&dir).unwrap();
            assert_eq!(offer.expect("the backup is restored").session, sample(), "{damaged:?}");
        }
        fs::remove_file(dir.join(FILE_NAME)).unwrap();
        let (_, offer) = SessionStore::open(&dir).unwrap();
        assert_eq!(offer.expect("a missing file falls back too").session, sample());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn parse_file_tells_an_empty_session_from_a_damaged_one() {
        assert_eq!(parse_file(&Session::empty().serialize()), Ok(None));
        assert_eq!(parse_file("bowser-session 1\nactive 0\n"), Ok(None));
        assert_eq!(parse_file(&sample().serialize()), Ok(Some(sample())));
        assert_eq!(parse_file(""), Err(()));
        assert_eq!(parse_file("garbage\n"), Err(()));
        assert_eq!(parse_file("bowser-session 2\ntab\tbroken\n"), Err(()));
    }

    #[test]
    fn restart_marker_is_cleared_and_tabs_come_back_on_every_start() {
        let dir = temp_dir("restart");
        let (mut store, _) = SessionStore::open(&dir).unwrap();
        store.begin_run(None);
        mark_restart(&dir).unwrap();
        store.finish(Some(&sample()));
        let (mut store, offer) = SessionStore::open(&dir).unwrap();
        let offer = offer.expect("a restart reopens the saved tabs");
        assert_eq!(offer.consecutive, 0);
        assert_eq!(offer.session, sample());
        assert!(!dir.join(RESTART_NAME).exists(), "the marker is cleared");
        store.begin_run(Some(&offer));
        store.finish(Some(&sample()));
        let (_, offer) = SessionStore::open(&dir).unwrap();
        assert!(offer.is_some(), "an ordinary start restores as well");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_crash_restores_without_asking_and_a_crash_loop_restores_in_safe_mode() {
        let dir = temp_dir("crash");
        {
            let (mut store, _) = SessionStore::open(&dir).unwrap();
            store.begin_run(None);
            store.save(&sample()).unwrap();
            // Crash: no finish; the handle is closed but the lock file remains.
        }
        let (mut store, offer) = SessionStore::open(&dir).unwrap();
        let offer = offer.expect("a crash restores the tabs");
        assert!(!offer.safe);
        assert_eq!(offer.consecutive, 1);
        assert_eq!(offer.session, sample());
        store.begin_run(Some(&offer));
        drop(store); // crashes again, before any save

        for round in 0..3 {
            let (mut store, offer) = SessionStore::open(&dir).unwrap();
            let offer = offer.unwrap_or_else(|| panic!("round {round}: a crash loop still restores the tabs"));
            assert!(offer.safe, "round {round}: in safe mode");
            assert_eq!(offer.session, sample());
            assert!(dir.join(FILE_NAME).exists(), "the snapshot stays in place");
            assert!(!crashed_files(&dir).is_empty(), "a copy is kept");
            store.begin_run(Some(&offer));
            drop(store); // and crashes yet again
        }
        // A run in safe mode that saves clears the streak: the next crash is an ordinary one.
        let (mut store, offer) = SessionStore::open(&dir).unwrap();
        store.begin_run(offer.as_ref());
        let mut changed = sample();
        changed.active = 0;
        store.save(&changed).unwrap();
        drop(store);
        let (_, offer) = SessionStore::open(&dir).unwrap();
        let offer = offer.unwrap();
        assert!(!offer.safe);
        assert_eq!(offer.session, changed);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn slot_ids_are_safe_path_components() {
        let id = new_slot_id();
        assert!(valid_slot_id(&id), "{id}");
        assert_ne!(id, new_slot_id());
        for bad in ["", "..", "a/b", "a\\b", "C:", "ABC", "x", &"a".repeat(41)] {
            assert!(!valid_slot_id(bad), "{bad}");
        }
    }

    #[test]
    fn a_further_window_left_open_is_reopened_and_one_closed_on_purpose_is_not() {
        let dir = temp_dir("slots");
        let (ended, crashed, closed, empty) = ("0000000001-1", "0000000002-2", "0000000003-3", "0000000004-4");
        // Shut down with Windows: saved and released.
        let (mut store, _) = SessionStore::open(&slot_dir(&dir, ended)).unwrap();
        store.begin_run(None);
        store.finish(Some(&sample()));
        // Crashed: saved, marker left behind.
        {
            let (mut store, _) = SessionStore::open(&slot_dir(&dir, crashed)).unwrap();
            store.begin_run(None);
            store.save(&sample()).unwrap();
        }
        // Closed on purpose.
        let (mut store, _) = SessionStore::open(&slot_dir(&dir, closed)).unwrap();
        store.begin_run(None);
        store.save(&sample()).unwrap();
        store.discard();
        assert!(!slot_dir(&dir, closed).exists());
        // Crashed before its first save: nothing to reopen, and the folder is tidied away.
        {
            let (mut store, _) = SessionStore::open(&slot_dir(&dir, empty)).unwrap();
            store.begin_run(None);
        }
        // A window that is still open is neither stale nor reopened.
        let live = "0000000005-5";
        let (mut open, _) = SessionStore::open(&slot_dir(&dir, live)).unwrap();
        open.begin_run(None);
        open.save(&sample()).unwrap();
        assert_eq!(live_slots(&dir, None), [live]);
        assert!(live_slots(&dir, Some(live)).is_empty());

        assert_eq!(stale_slots(&dir), [ended, crashed]);
        assert!(!slot_dir(&dir, empty).exists());
        for id in [ended, crashed] {
            let (_, offer) = SessionStore::open(&slot_dir(&dir, id)).unwrap();
            assert_eq!(offer.expect("its tabs come back").session, sample(), "{id}");
        }
        open.finish(None);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn discard_never_removes_the_main_session_folder() {
        let dir = temp_dir("discard-main");
        let (mut store, _) = SessionStore::open(&dir).unwrap();
        store.begin_run(None);
        store.save(&sample()).unwrap();
        store.discard();
        assert!(dir.join(FILE_NAME).exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_run_that_restores_nothing_resets_the_crash_count() {
        let dir = temp_dir("decline");
        {
            let (mut store, _) = SessionStore::open(&dir).unwrap();
            store.begin_run(None);
            store.save(&sample()).unwrap();
        }
        {
            let (mut store, offer) = SessionStore::open(&dir).unwrap();
            assert!(offer.is_some());
            store.begin_run(None);
        }
        let (_, offer) = SessionStore::open(&dir).unwrap();
        let offer = offer.expect("still restored");
        assert!(!offer.safe, "only one crashed run in a row");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn live_instance_lock_disables_a_second_store() {
        let dir = temp_dir("live");
        let (mut first, _) = SessionStore::open(&dir).unwrap();
        first.begin_run(None);
        assert!(SessionStore::open(&dir).is_none());
        first.finish(None);
        assert!(SessionStore::open(&dir).is_some());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn first_save_backs_up_previous_file_and_unchanged_saves_are_skipped() {
        let dir = temp_dir("prev");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(FILE_NAME), "old").unwrap();
        let (mut store, _) = SessionStore::open(&dir).unwrap();
        store.begin_run(None);
        store.save(&sample()).unwrap();
        assert_eq!(fs::read_to_string(dir.join(PREV_NAME)).unwrap(), "old");
        let first = fs::read_to_string(dir.join(FILE_NAME)).unwrap();
        store.save(&sample()).unwrap();
        let other = Session::from_tabs([(Some(&url("https://n.test/")), "n", false)], 0).unwrap();
        store.save(&other).unwrap();
        assert_eq!(
            fs::read_to_string(dir.join(PREV_NAME)).unwrap(),
            "old",
            "backup is once per run"
        );
        assert_ne!(fs::read_to_string(dir.join(FILE_NAME)).unwrap(), first);
        assert!(!dir.join("session.txt.tmp").exists());
        store.finish(None);
        let _ = fs::remove_dir_all(&dir);
    }

    fn crashed_files(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .filter_map(|e| e.ok()?.file_name().into_string().ok())
            .filter(|name| name.starts_with(CRASHED_PREFIX))
            .collect();
        names.sort();
        names
    }

    /// Writes a session file and a stale running marker that records `count` crashed runs.
    fn crashed_session(dir: &Path, count: u32) {
        fs::create_dir_all(dir).unwrap();
        fs::write(dir.join(FILE_NAME), sample().serialize()).unwrap();
        fs::write(dir.join(LOCK_NAME), format!("bowser-lock {count}")).unwrap();
    }

    #[test]
    fn set_aside_snapshots_are_timestamped_never_overwritten_and_capped() {
        let dir = temp_dir("aside");
        for round in 0..5 {
            crashed_session(&dir, CRASH_LOOP_LIMIT - 1);
            // Pre-existing name for the same second must not be overwritten.
            fs::write(dir.join(format!("{CRASHED_PREFIX}9999999999")), "keep").unwrap();
            let (mut store, offer) = SessionStore::open(&dir).unwrap();
            assert!(offer.is_some_and(|offer| offer.safe), "round {round} is a crash loop");
            store.finish(None);
        }
        assert_eq!(
            fs::read_to_string(dir.join(format!("{CRASHED_PREFIX}9999999999"))).unwrap(),
            "keep"
        );
        let names = crashed_files(&dir);
        assert!(names.len() <= MAX_CRASHED_KEPT, "{names:?}");
        assert!(names.iter().all(|n| crashed_key(n).is_some()));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_crashed_file_is_never_pruned() {
        let dir = temp_dir("legacy");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(CRASHED_NAME), "old").unwrap();
        for _ in 0..(MAX_CRASHED_KEPT + 2) {
            crashed_session(&dir, CRASH_LOOP_LIMIT - 1);
            let (mut store, _) = SessionStore::open(&dir).unwrap();
            store.finish(None);
        }
        assert_eq!(fs::read_to_string(dir.join(CRASHED_NAME)).unwrap(), "old");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn successful_save_resets_the_crash_count() {
        let dir = temp_dir("reset");
        {
            let (mut store, _) = SessionStore::open(&dir).unwrap();
            store.begin_run(None);
            store.save(&sample()).unwrap();
        }
        {
            // Crash once, get offered a restore, and this time the run saves.
            let (mut store, offer) = SessionStore::open(&dir).unwrap();
            let offer = offer.expect("first crash is offered");
            assert_eq!(offer.consecutive, 1);
            store.begin_run(Some(&offer));
            store.save(&sample()).unwrap();
            // Crashes again, much later: this is the first crash of a new streak. (The marker is
            // held open without sharing, so its count is checked through the next start below.)
        }
        let (mut store, offer) = SessionStore::open(&dir).unwrap();
        let offer = offer.expect("a later single crash is still offered, not a crash loop");
        assert_eq!(offer.consecutive, 1);
        store.begin_run(Some(&offer));
        store.finish(None);
        assert!(crashed_files(&dir).is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_session_without_a_backup_is_not_offered_and_is_left_in_place() {
        let dir = temp_dir("corrupt");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(FILE_NAME), "\u{0}\u{1}not a session").unwrap();
        fs::write(dir.join(LOCK_NAME), "bowser-lock 0").unwrap();
        let (_, offer) = SessionStore::open(&dir).unwrap();
        assert!(offer.is_none());
        assert!(dir.join(FILE_NAME).exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn lock_state_is_held_only_while_a_live_instance_has_the_marker_open() {
        let dir = temp_dir("lockstate");
        fs::create_dir_all(&dir).unwrap();
        assert_eq!(lock_state(&dir), LockState::Free, "no marker");
        fs::write(dir.join(LOCK_NAME), "bowser-lock 0").unwrap();
        assert_eq!(
            lock_state(&dir),
            LockState::Free,
            "stale marker left by a crash"
        );
        let live = crate::session::open_marker(OpenOptions::new().write(true).create(true).truncate(false), &dir.join(LOCK_NAME))
            .unwrap();
        assert_eq!(lock_state(&dir), LockState::HeldByLiveInstance);
        drop(live);
        assert_eq!(lock_state(&dir), LockState::Free, "marker released on exit");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn stale_lock_from_a_crash_does_not_refuse_the_launch() {
        assert_eq!(
            decide_launch(LockState::Free, false, true, false, false),
            LaunchDecision::Open
        );
        assert_eq!(
            decide_launch(LockState::Free, false, true, false, true),
            LaunchDecision::Open,
            "a cold external link still opens in a new process"
        );
    }

    #[test]
    fn plain_launch_is_refused_when_a_live_instance_owns_a_tracked_profile() {
        assert_eq!(
            decide_launch(LockState::HeldByLiveInstance, false, true, false, false),
            LaunchDecision::RefuseAlreadyOpen
        );
    }

    #[test]
    fn an_external_link_is_forwarded_when_a_live_instance_owns_the_profile() {
        assert_eq!(
            decide_launch(LockState::HeldByLiveInstance, false, true, false, true),
            LaunchDecision::ForwardToRunning
        );
    }

    #[test]
    fn new_window_launch_opens_even_when_the_profile_is_already_open() {
        assert_eq!(
            decide_launch(LockState::HeldByLiveInstance, false, true, true, false),
            LaunchDecision::Open
        );
        assert_eq!(
            decide_launch(LockState::HeldByLiveInstance, false, true, true, true),
            LaunchDecision::Open,
            "an explicit new window is not turned into a handoff"
        );
    }

    #[test]
    fn guest_and_untracked_launches_always_open() {
        assert_eq!(
            decide_launch(LockState::HeldByLiveInstance, true, true, false, true),
            LaunchDecision::Open,
            "guest"
        );
        assert_eq!(
            decide_launch(LockState::HeldByLiveInstance, false, false, false, true),
            LaunchDecision::Open,
            "benchmark or custom user-data directory"
        );
    }

    #[test]
    fn the_session_lock_is_held_as_soon_as_the_store_opens() {
        let dir = temp_dir("early-lock");
        let (first, offer) = SessionStore::open(&dir).unwrap();
        assert!(offer.is_none());
        assert!(
            SessionStore::open(&dir).is_none(),
            "the opener holds the marker before begin_run, so a second launch cannot restore"
        );
        drop(first);
        assert!(
            !dir.join(LOCK_NAME).exists(),
            "a process that never called begin_run must not leave a crash marker"
        );
        assert!(SessionStore::open(&dir).is_some());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_second_open_does_not_offer_or_rewrite_the_session_while_the_first_is_alive() {
        let dir = temp_dir("no-replay");
        let (mut first, _) = SessionStore::open(&dir).unwrap();
        first.begin_run(None);
        first.save(&sample()).unwrap();
        let before = fs::read(dir.join(FILE_NAME)).unwrap();
        assert!(
            SessionStore::open(&dir).is_none(),
            "continue-where-you-left-off must not run in the second process"
        );
        assert_eq!(
            fs::read(dir.join(FILE_NAME)).unwrap(),
            before,
            "the live session file is left untouched"
        );
        first.finish(None);
        let _ = fs::remove_dir_all(&dir);
    }
}
