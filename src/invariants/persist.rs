//! Persisted files. A store reads back what it wrote, a second save changes nothing, and a file it
//! wrote is never one it refuses to load.

use std::collections::{BTreeMap, HashSet};

use proptest::collection::vec;
use proptest::prelude::*;
use proptest::sample::select;

use super::{TempDir, config};
use crate::bookmarks::{BookmarkKind, BookmarkStore, Removed};
use crate::permissions::{self, Decision, Permission, PermissionStore};
use crate::session::{self, Session, SessionGroup, SessionSplit, SessionTab};
use crate::settings::{self, Settings};
use crate::site_prefs::{self, SitePrefs, SitePrefsStore, SiteTranslate};
use crate::tab_groups::{self, DomainKey, GroupMode, GroupPreferences};
use crate::tabs::TabId;
use crate::workspaces::{WorkspaceId, WorkspaceSet};

// ----- site-prefs.txt -----

/// Text that may or may not be an origin: canonical origins, ones `origin_of` repairs, and junk.
fn origin_text() -> impl Strategy<Value = String> {
    select(vec![
        "https://example.com",
        "http://example.com",
        "https://example.com:8443",
        "https://a.example.co.uk",
        "HTTPS://Example.COM:443/path?q=1#f",
        "http://example.com:80/",
        "https://xn--bcher-kva.example",
        "https://b\u{fc}cher.example",
        "https://[::1]:8080",
        "https://127.0.0.1",
        "file:///c:/a.txt",
        "about:blank",
        "example.com",
        "#https://example.com",
        "",
    ])
    .prop_map(str::to_owned)
}

fn site_prefs_line() -> impl Strategy<Value = String> {
    let field = select(vec!["zoom", "translate", "Zoom", "other"]);
    let value = select(vec!["0", "24", "25", "100", "110", "500", "501", "65536", "-1", "always", "never", "Always", ""]);
    prop_oneof![
        8 => (origin_text(), field, value).prop_map(|(origin, field, value)| format!("{origin} {field} {value}")),
        1 => "[ -~\t]{0,24}",
        1 => (origin_text(), "[ \t]{1,3}").prop_map(|(origin, gap)| format!("{gap}{origin}{gap}zoom{gap}150{gap}extra")),
    ]
}

proptest! {
    #![proptest_config(config(512))]

    /// site-prefs.txt: for any file text, what `parse` reads is written and read back unchanged.
    #[test]
    fn site_prefs_parse_is_a_fixed_point_of_serialise(lines in vec(site_prefs_line(), 0..12)) {
        let sites = site_prefs::parse(&lines.join("\n"));
        for (origin, prefs) in &sites {
            prop_assert_eq!(permissions::origin_of(origin), Some(origin.clone()), "a stored key is a canonical origin");
            prop_assert!(*prefs != SitePrefs::default(), "a site with nothing stored has no entry");
            prop_assert!(prefs.zoom.is_none_or(|zoom| (site_prefs::ZOOM_MIN..=site_prefs::ZOOM_MAX).contains(&zoom)));
        }
        prop_assert_eq!(site_prefs::parse(&site_prefs::serialise(&sites)), sites);
    }

    /// permissions.txt: for any file text, what `parse` reads is written and read back unchanged.
    #[test]
    fn permissions_parse_is_a_fixed_point_of_serialise(
        lines in vec(
            prop_oneof![
                8 => (origin_text(), select(vec!["allow", "block", "Allow", "ask"]), select(vec!["microphone", "camera", "geolocation", "notifications", "popups", "location", ""]))
                    .prop_map(|(origin, decision, permission)| format!("{origin} {decision} {permission}")),
                1 => "[ -~\t]{0,24}",
            ],
            0..12,
        )
    ) {
        let rules = permissions::parse(&lines.join("\n"));
        for (origin, site) in &rules {
            prop_assert_eq!(permissions::origin_of(origin), Some(origin.clone()));
            prop_assert!(!site.is_empty(), "an origin with no decision has no entry");
        }
        prop_assert_eq!(permissions::parse(&permissions::serialise(&rules)), rules);
    }
}

/// Origins as long as a host name may be: four labels, 220 bytes with the scheme.
fn long_origin(index: usize) -> String {
    format!("https://{}.{}.{}.h{index:04}.example", "a".repeat(63), "b".repeat(63), "c".repeat(63))
}

/// Lines of `line(origin)` for as many long origins as stay below `cap` bytes, and the first origin
/// that was left out.
fn fill_below(cap: usize, line: impl Fn(&str) -> String) -> (String, Vec<String>, String) {
    let mut text = String::new();
    let mut origins = Vec::new();
    for index in 0.. {
        let origin = long_origin(index);
        let next = line(&origin);
        if text.len() + next.len() > cap - 1024 {
            return (text, origins, origin);
        }
        text.push_str(&next);
        origins.push(origin);
    }
    unreachable!()
}

/// Counterexample (fixed): `MAX_SITES` origins of 220 bytes serialise to more than `MAX_FILE_BYTES`,
/// and `load` reads an oversized file as an empty store that refuses every change. A change that
/// would take the file past the limit is refused, so the file on disk always loads.
#[test]
fn site_prefs_never_writes_a_file_it_cannot_load() {
    let dir = TempDir::new("site-prefs-cap");
    let path = dir.0.join(site_prefs::FILE_NAME);
    let (text, origins, extra) = fill_below(site_prefs::MAX_FILE_BYTES, |origin| format!("{origin} zoom 110\n"));
    assert!(origins.len() < site_prefs::MAX_SITES, "the byte limit is reached before the site limit");
    std::fs::write(&path, &text).unwrap();
    let mut store = SitePrefsStore::load(&path);
    assert_eq!(store.zoom(&origins[0]), Some(110));

    // Each of these adds a line of about 235 bytes: the fifth or sixth would pass the limit.
    let mut refused = 0;
    for origin in origins.iter().take(8) {
        if store.set_translate(origin, Some(SiteTranslate::Never)).is_err() {
            refused += 1;
            assert_eq!(store.translate(origin), None, "a refused change is not kept in memory");
        }
    }
    assert!(refused > 0, "a change that makes the file too large to load is refused");
    crate::background_write::flush();
    assert!(std::fs::metadata(&path).unwrap().len() <= site_prefs::MAX_FILE_BYTES as u64);

    // The deferred path (Ctrl+wheel zoom) has the same guard.
    let mut deferred = 0;
    for index in 0..8 {
        deferred += usize::from(store.set_zoom_deferred(&format!("{extra}{index}.test"), Some(150), 100).is_err());
    }
    crate::background_write::flush();
    assert!(deferred > 0);
    assert!(std::fs::metadata(&path).unwrap().len() <= site_prefs::MAX_FILE_BYTES as u64);

    let again = SitePrefsStore::load(&path);
    assert_eq!(again.zoom(&origins[0]), Some(110), "the file still loads, with what was stored");
}

/// Counterexample (fixed): the same for `permissions.txt`. `MAX_RULES` decisions for origins of
/// `MAX_ORIGIN_CHARS` take about 570 KiB, over the 256 KiB the loader reads.
#[test]
fn permissions_never_writes_a_file_it_cannot_load() {
    let dir = TempDir::new("permissions-cap");
    let path = dir.0.join(permissions::FILE_NAME);
    let (text, origins, _) = fill_below(permissions::MAX_FILE_BYTES, |origin| format!("{origin} allow camera\n"));
    assert!(origins.len() < permissions::MAX_RULES, "the byte limit is reached before the rule limit");
    std::fs::write(&path, &text).unwrap();
    let mut store = PermissionStore::load(&path);
    assert_eq!(store.decision(&origins[0], Permission::Camera), Some(Decision::Allow));

    let mut refused = 0;
    for origin in origins.iter().take(8) {
        assert!(permissions::canonical_origin(origin).is_some(), "the interface accepts this origin");
        if store.set(origin, Permission::Microphone, Some(Decision::Block)).is_err() {
            refused += 1;
            assert_eq!(store.decision(origin, Permission::Microphone), None, "a refused change is not kept in memory");
        }
    }
    assert!(refused > 0, "a change that makes the file too large to load is refused");
    assert!(std::fs::metadata(&path).unwrap().len() <= permissions::MAX_FILE_BYTES as u64);
    let mut again = PermissionStore::load(&path);
    assert_eq!(again.decision(&origins[0], Permission::Camera), Some(Decision::Allow), "the file still loads");
    assert!(again.set(&origins[0], Permission::Camera, None).is_ok(), "and still takes changes");
}

// ----- session.txt -----

fn session_url() -> impl Strategy<Value = String> {
    select(vec![
        "https://example.com/",
        "https://example.com",
        "http://a.example/p?q=1&r=%20#fragment",
        "https://user:secret@example.com/",
        "https://EXAMPLE.com:443/A b",
        "https://b\u{fc}cher.example/\u{e9}t\u{e9}",
        "bowser://settings",
        "bowser://settings/privacy",
        "bowser://history",
        "about:blank",
        "file:///c:/a.txt",
        "javascript:alert(1)",
        "not a url",
        "",
    ])
    .prop_map(str::to_owned)
}

fn session_line() -> impl Strategy<Value = String> {
    let title = "[a-zA-Z \\\\tnr\t\r\u{e9}\u{1F600}]{0,12}";
    let split_rest = select(vec![
        "", " h", " v", " x", " h 2 - 50 0", " v - 3 30 1", " h - - 50 0", " v 2 3 80 1", " h 2 3 90 1", " h 2 2 50 0", " h 2 - 50 1", " v 2 3 20 0 9",
    ]);
    prop_oneof![
        6 => (select(vec!["0", "1", "2", ""]), session_url(), title).prop_map(|(pinned, url, title)| format!("tab\t{pinned}\t{url}\t{title}")),
        1 => (0u32..6).prop_map(|index| format!("active {index}")),
        1 => select(vec!["0", "1", "1700000000", "x"]).prop_map(|used| format!("used\t{used}")),
        1 => Just("awake\t1".to_owned()),
        2 => (0u32..5).prop_map(|group| format!("group\t{group}")),
        2 => (0u32..5, select(vec!["-", "0", "7", "8", "x"]), select(vec!["0", "1", "2"]), "[a-z \t\u{1F600}]{0,6}")
            .prop_map(|(id, colour, collapsed, name)| format!("tabgroup\t{id}\t{colour}\t{collapsed}\t{name}")),
        2 => (0usize..5, 0usize..5, select(vec!["0", "1", "2"]), select(vec![10u8, 20, 50, 80, 90]), split_rest)
            .prop_map(|(left, right, focused, ratio, rest)| format!("split {left} {right} {focused} {ratio}{rest}")),
        1 => "[ -~\t]{0,16}",
    ]
}

/// What every parsed session holds, whatever the file said.
fn check_session(session: &Session) -> Result<(), TestCaseError> {
    prop_assert!(!session.tabs.is_empty() && session.tabs.len() <= session::MAX_TABS);
    prop_assert!(session.active < session.tabs.len(), "the active tab exists");
    for tab in &session.tabs {
        prop_assert!(tab.url.len() <= session::MAX_URL_BYTES);
        prop_assert!(tab.title.chars().count() <= session::MAX_TITLE_CHARS);
        let url = url::Url::parse(&tab.url).expect("a stored address parses");
        prop_assert_eq!(session::persistable_url(&url), Some(tab.url.clone()), "a stored address is one the app would store");
        prop_assert!(tab.group.is_none_or(|id| session.groups.iter().any(|group| group.id == id)), "a tab's group is in the file");
    }
    prop_assert!(session.groups.len() <= session::MAX_GROUPS);
    for (index, group) in session.groups.iter().enumerate() {
        prop_assert!(group.id != 0 && session.groups[..index].iter().all(|other| other.id != group.id), "group ids are unique and not zero");
        prop_assert!(session.tabs.iter().any(|tab| tab.group == Some(group.id)), "a group has a tab");
    }
    if let Some(split) = session.split {
        let panes: Vec<usize> = [Some(split.left), split.trail[0], Some(split.right), split.trail[1]].into_iter().flatten().collect();
        prop_assert!(panes.iter().all(|pane| *pane < session.tabs.len()), "every pane is a saved tab");
        prop_assert_eq!(panes.iter().collect::<HashSet<_>>().len(), panes.len(), "no tab is in two panes");
        prop_assert!((20..=80).contains(&split.ratio) && (20..=80).contains(&split.cross_ratio));
    }
    Ok(())
}

proptest! {
    #![proptest_config(config(1024))]

    /// session.txt: for any file text that parses, the session is valid and is written and read
    /// back unchanged.
    #[test]
    fn session_parse_is_a_fixed_point_of_serialise(lines in vec(session_line(), 0..14), old_header in any::<bool>()) {
        let header = if old_header { "bowser-session 1" } else { "bowser-session 2" };
        let text = format!("{header}\n{}\n", lines.join("\n"));
        if let Some(parsed) = Session::parse(&text) {
            check_session(&parsed)?;
            prop_assert_eq!(Session::parse(&parsed.serialize()), Some(parsed));
        }
    }
}

/// R-9: the largest session the app can build fits the file-size limit, so it is always written.
/// Each field is at its longest: `MAX_TABS` tabs with a `MAX_URL_BYTES` address, a title of
/// `MAX_TITLE_CHARS` four-byte characters (an escaped character takes two bytes, so this is the
/// longest), the longest `used` and `group` numbers, `awake`, `MAX_GROUPS` groups with the longest
/// name, and a four-pane layout line. The length of the text is the sum of the lengths of its
/// fields, so no other session is longer.
#[test]
fn the_largest_session_fits_the_file_and_reads_back() {
    let url = format!("https://example.com/{}", "a".repeat(session::MAX_URL_BYTES - 20));
    assert_eq!(session::persistable_url(&url::Url::parse(&url).unwrap()).as_deref(), Some(url.as_str()));
    let group_id = |index: usize| u32::MAX - (index % session::MAX_GROUPS) as u32;
    let tabs: Vec<SessionTab> = (0..session::MAX_TABS)
        .map(|index| SessionTab {
            url: url.clone(),
            title: "\u{1F600}".repeat(session::MAX_TITLE_CHARS),
            pinned: false,
            used: u64::MAX,
            group: Some(group_id(index)),
            awake: true,
        })
        .collect();
    let groups: Vec<SessionGroup> = (0..session::MAX_GROUPS)
        .map(|index| SessionGroup {
            id: group_id(index),
            name: Some("\u{1F600}".repeat(tab_groups::MAX_NAME_CHARS)),
            colour: Some(7),
            collapsed: true,
        })
        .collect();
    let last = session::MAX_TABS - 1;
    let split = SessionSplit {
        left: last - 3,
        right: last - 2,
        focused_left: true,
        ratio: 80,
        stacked: true,
        trail: [Some(last - 1), Some(last)],
        cross_ratio: 80,
        focused_trail: true,
    };
    let session = Session { tabs, active: last, split: Some(split), groups };
    let text = session.serialize();
    assert!(text.len() <= session::MAX_FILE_BYTES, "{} bytes", text.len());
    assert_eq!(Session::parse(&text), Some(session));
}

// ----- tab-groups.txt -----

#[derive(Clone, Debug)]
enum GroupOp {
    Mode(usize, u8),
    Collapsed(usize, bool),
    Name(usize, String),
    Colour(usize, Option<u8>),
    Release(Vec<usize>),
}

const DOMAINS: [&str; 6] = ["example.com", "example.co.uk", "a-b.example", "xn--bcher-kva.example", "github.io", "sub.github.io"];

fn group_op() -> impl Strategy<Value = GroupOp> {
    let domain = 0usize..DOMAINS.len();
    prop_oneof![
        (domain.clone(), 0u8..3).prop_map(|(domain, mode)| GroupOp::Mode(domain, mode)),
        (domain.clone(), any::<bool>()).prop_map(|(domain, on)| GroupOp::Collapsed(domain, on)),
        (domain.clone(), "[ a-zA-Z\t\n\u{85}\u{2028}\u{1F600}]{0,60}").prop_map(|(domain, name)| GroupOp::Name(domain, name)),
        (domain.clone(), prop::option::of(0u8..10)).prop_map(|(domain, colour)| GroupOp::Colour(domain, colour)),
        vec(domain, 0..3).prop_map(GroupOp::Release),
    ]
}

proptest! {
    #![proptest_config(config(512))]

    /// tab-groups.txt: after any sequence of changes, the text is one the strict parser accepts and
    /// reads back as the same preferences.
    #[test]
    fn tab_group_preferences_read_back_after_any_changes(ops in vec(group_op(), 0..24)) {
        let keys: Vec<DomainKey> = DOMAINS.iter().filter_map(|domain| DomainKey::parse(domain)).collect();
        prop_assert!(keys.len() >= 4);
        let mut preferences = GroupPreferences::default();
        for op in ops {
            let key = |index: usize| &keys[index % keys.len()];
            match op {
                GroupOp::Mode(domain, mode) => {
                    let _ = preferences.set_mode(key(domain), [GroupMode::Auto, GroupMode::Always, GroupMode::Never][usize::from(mode)]);
                }
                GroupOp::Collapsed(domain, on) => {
                    let _ = preferences.set_collapsed(key(domain), on);
                }
                GroupOp::Name(domain, name) => {
                    let _ = preferences.set_name(key(domain), &name);
                }
                GroupOp::Colour(domain, colour) => {
                    let _ = preferences.set_colour(key(domain), colour);
                }
                GroupOp::Release(live) => {
                    preferences.release_unused_always(&live.into_iter().map(|index| key(index).clone()).collect());
                }
            }
            let text = preferences.serialize();
            let again = GroupPreferences::parse(&text);
            prop_assert!(again.is_ok(), "the saved text is refused: {:?}", text);
            prop_assert_eq!(again.unwrap(), preferences.clone());
        }
    }

    /// A group name: cleaning it twice is the same as cleaning it once, and a cleaned name has no
    /// control character, no outer white space and at most `MAX_NAME_CHARS` characters.
    #[test]
    fn a_cleaned_group_name_is_clean(text in "\\PC{0,8}[ \t\n\u{85}\u{2028}a-z\u{1F600}]{0,60}") {
        if let Some(name) = tab_groups::clean_name(&text) {
            prop_assert!(!name.is_empty() && name.chars().count() <= tab_groups::MAX_NAME_CHARS);
            prop_assert!(!name.chars().any(char::is_control) && name.trim() == name);
            prop_assert_eq!(tab_groups::clean_name(&name), Some(name));
        }
    }
}

/// `GroupPreferences::save` asserts that its text fits `MAX_FILE_BYTES`. The longest line holds a
/// 253-byte domain, the longest mode and state words, a colour digit and a name of `MAX_NAME_CHARS`
/// four-byte characters; `MAX_ENTRIES` of them and the header stay below the limit.
#[test]
fn the_largest_tab_group_file_fits_its_limit() {
    let line = 253 + " always collapsed 7 ".len() + 4 * tab_groups::MAX_NAME_CHARS + 1;
    let header = "bowser-tab-groups 2\n".len();
    assert!(header + tab_groups::MAX_ENTRIES * line <= tab_groups::MAX_FILE_BYTES);

    // The same with real entries: the longest domains the public suffix list allows here.
    let mut preferences = GroupPreferences::default();
    let mut added = 0;
    for index in 0..tab_groups::MAX_ENTRIES + 8 {
        let domain = format!("{}{index:04}.{}", "a".repeat(59), "b".repeat(63));
        let key = DomainKey::parse(&domain).expect("a registrable domain");
        let name = "\u{1F600}".repeat(tab_groups::MAX_NAME_CHARS);
        if preferences.set_name(&key, &name).is_ok() {
            added += 1;
            preferences.set_mode(&key, GroupMode::Always).unwrap();
            preferences.set_collapsed(&key, true).unwrap();
            preferences.set_colour(&key, Some(7)).unwrap();
        }
    }
    assert_eq!(added, tab_groups::MAX_ENTRIES, "the entry limit holds");
    let text = preferences.serialize();
    assert!(text.len() <= tab_groups::MAX_FILE_BYTES, "{} bytes", text.len());
    assert_eq!(GroupPreferences::parse(&text).unwrap(), preferences);
}

// ----- workspaces.txt -----

#[derive(Clone, Debug)]
enum WorkspaceOp {
    AddTab(u32),
    SelectTab(u32),
    RemoveTab(u32),
    ReplaceTab(u32, u32),
    MoveTab(u32, usize),
    MoveTabTo(u32, u32),
    Create(usize, u32),
    Rename(u32, usize),
    Emoji(u32, usize),
    Reorder(u32, usize),
    Remove(u32),
    Switch(u32),
    SyncOrder(Vec<u32>),
    SaveCopy(Vec<u32>),
}

const WORKSPACE_NAMES: [&str; 8] = ["Work", "work", " Home ", "a%20b\tc", "\u{1F600} fun", "", "x=y,z", "50% off"];
const WORKSPACE_EMOJI: [&str; 5] = ["\u{1F600}", "-", "a b", "%41", ""];

fn workspace_op() -> impl Strategy<Value = WorkspaceOp> {
    let tab = 0u32..8;
    let workspace = 0u32..5;
    prop_oneof![
        3 => tab.clone().prop_map(WorkspaceOp::AddTab),
        1 => tab.clone().prop_map(WorkspaceOp::SelectTab),
        2 => tab.clone().prop_map(WorkspaceOp::RemoveTab),
        1 => (tab.clone(), tab.clone()).prop_map(|(old, new)| WorkspaceOp::ReplaceTab(old, new)),
        1 => (tab.clone(), 0usize..5).prop_map(|(tab, index)| WorkspaceOp::MoveTab(tab, index)),
        1 => (tab.clone(), workspace.clone()).prop_map(|(tab, target)| WorkspaceOp::MoveTabTo(tab, target)),
        3 => (0usize..WORKSPACE_NAMES.len(), tab.clone()).prop_map(|(name, tab)| WorkspaceOp::Create(name, tab)),
        1 => (workspace.clone(), 0usize..WORKSPACE_NAMES.len()).prop_map(|(id, name)| WorkspaceOp::Rename(id, name)),
        1 => (workspace.clone(), 0usize..WORKSPACE_EMOJI.len()).prop_map(|(id, emoji)| WorkspaceOp::Emoji(id, emoji)),
        1 => (workspace.clone(), 0usize..5).prop_map(|(id, index)| WorkspaceOp::Reorder(id, index)),
        1 => workspace.clone().prop_map(WorkspaceOp::Remove),
        1 => workspace.prop_map(WorkspaceOp::Switch),
        1 => vec(tab.clone(), 0..8).prop_map(WorkspaceOp::SyncOrder),
        1 => vec(tab, 0..4).prop_map(WorkspaceOp::SaveCopy),
    ]
}

/// Every workspace owns at least one tab, its selected tab is one of them, no tab is in two
/// workspaces, ids and names are unique, and the active workspace exists.
fn check_workspaces(set: &WorkspaceSet) -> Result<(), TestCaseError> {
    let mut tabs = HashSet::new();
    let mut ids = HashSet::new();
    let mut names = HashSet::new();
    for workspace in set.all() {
        prop_assert!(!workspace.tabs().is_empty(), "a workspace has a tab");
        prop_assert!(workspace.tabs().contains(&workspace.active_tab()), "the selected tab is in its workspace");
        for tab in workspace.tabs() {
            prop_assert!(tabs.insert(*tab), "{:?} is in two workspaces", tab);
        }
        prop_assert!(ids.insert(workspace.id()));
        prop_assert!(names.insert(workspace.name().to_ascii_lowercase()), "two workspaces share a name");
    }
    prop_assert!(set.get(set.active_id()).is_some(), "the active workspace exists");
    Ok(())
}

proptest! {
    #![proptest_config(config(512))]

    /// workspaces.txt: after any sequence of operations the set keeps its invariants, and what it
    /// saves (itself, or the copy without private tabs that the app saves) loads as the same set.
    #[test]
    fn workspaces_keep_their_invariants_and_read_back(ops in vec(workspace_op(), 0..30)) {
        let mut set = WorkspaceSet::new("Default", TabId(0));
        for op in ops {
            match op {
                WorkspaceOp::AddTab(tab) => { let _ = set.add_tab(TabId(tab)); }
                WorkspaceOp::SelectTab(tab) => { let _ = set.select_tab(TabId(tab)); }
                WorkspaceOp::RemoveTab(tab) => { let _ = set.remove_tab(TabId(tab)); }
                WorkspaceOp::ReplaceTab(old, new) => { let _ = set.replace_tab(TabId(old), TabId(new)); }
                WorkspaceOp::MoveTab(tab, index) => { let _ = set.move_tab(TabId(tab), index); }
                WorkspaceOp::MoveTabTo(tab, target) => { let _ = set.move_tab_to(TabId(tab), WorkspaceId(target)); }
                WorkspaceOp::Create(name, tab) => { let _ = set.create(WORKSPACE_NAMES[name], TabId(tab)); }
                WorkspaceOp::Rename(id, name) => { let _ = set.rename(WorkspaceId(id), WORKSPACE_NAMES[name]); }
                WorkspaceOp::Emoji(id, emoji) => { let _ = set.set_emoji(WorkspaceId(id), Some(WORKSPACE_EMOJI[emoji])); }
                WorkspaceOp::Reorder(id, index) => { let _ = set.reorder(WorkspaceId(id), index); }
                WorkspaceOp::Remove(id) => { let _ = set.remove_workspace(WorkspaceId(id)); }
                WorkspaceOp::Switch(id) => { let _ = set.switch_to(WorkspaceId(id)); }
                WorkspaceOp::SyncOrder(order) => set.sync_order(&order.into_iter().map(TabId).collect::<Vec<_>>()),
                WorkspaceOp::SaveCopy(private) => {
                    // What `App::save_workspaces_now` writes: private tabs left out, and the saved
                    // session's order (tabs that are members and not private).
                    let private: HashSet<TabId> = private.into_iter().map(TabId).collect();
                    let mut copy = set.without_tabs(&private);
                    let order: Vec<TabId> = copy.all().iter().flat_map(|workspace| workspace.tabs().iter().copied()).filter(|tab| !private.contains(tab)).collect();
                    copy.set_session_order(&order);
                    check_workspaces(&copy)?;
                    let text = copy.serialize();
                    let loaded = WorkspaceSet::parse(&text);
                    prop_assert!(loaded.is_ok(), "the saved text is refused: {:?}", text);
                    prop_assert_eq!(loaded.unwrap().serialize(), text);
                }
            }
            check_workspaces(&set)?;
            let text = set.serialize();
            let loaded = WorkspaceSet::parse(&text);
            prop_assert!(loaded.is_ok(), "the saved text is refused: {:?}", text);
            let loaded = loaded.unwrap();
            prop_assert_eq!(loaded.all(), set.all());
            prop_assert_eq!(loaded.active_id(), set.active_id());
            prop_assert_eq!(loaded.serialize(), text);
        }
    }

    /// Start-up: after `rebind`, every tab of this run is in exactly one workspace, no id of the
    /// last run is left, every workspace has a tab, and the active tab's workspace is active.
    #[test]
    fn rebind_leaves_only_this_runs_tabs(
        ops in vec(workspace_op(), 0..16),
        saved_order in vec(0u32..8, 0..6),
        restored in vec(prop::option::of(100u32..108), 0..6),
        extra in vec(100u32..110, 0..4),
        active_pick in any::<prop::sample::Index>(),
    ) {
        let mut set = WorkspaceSet::new("Default", TabId(0));
        for op in ops {
            match op {
                WorkspaceOp::AddTab(tab) => { let _ = set.add_tab(TabId(tab)); }
                WorkspaceOp::Create(name, tab) => { let _ = set.create(WORKSPACE_NAMES[name], TabId(tab)); }
                WorkspaceOp::Switch(id) => { let _ = set.switch_to(WorkspaceId(id)); }
                WorkspaceOp::SelectTab(tab) => { let _ = set.select_tab(TabId(tab)); }
                _ => {}
            }
        }
        let members: HashSet<TabId> = set.all().iter().flat_map(|workspace| workspace.tabs().iter().copied()).collect();
        let mut order = Vec::new();
        for tab in saved_order.into_iter().map(TabId) {
            if members.contains(&tab) && !order.contains(&tab) {
                order.push(tab);
            }
        }
        set.set_session_order(&order);
        // What the file gives back.
        let mut set = WorkspaceSet::parse(&set.serialize()).expect("a saved set loads");

        // This run's tabs: the restored ones (each id once) and some others.
        let mut tabs: Vec<TabId> = Vec::new();
        let restored: Vec<Option<TabId>> = restored
            .into_iter()
            .map(|id| id.map(TabId).filter(|id| !tabs.contains(id)).inspect(|id| tabs.push(*id)))
            .collect();
        for id in extra.into_iter().map(TabId) {
            if !tabs.contains(&id) {
                tabs.push(id);
            }
        }
        if tabs.is_empty() {
            tabs.push(TabId(100));
        }
        let active = tabs[active_pick.index(tabs.len())];
        let mut next_blank = 200;
        let mut blanks = Vec::new();
        set.rebind(&restored, &tabs, active, || {
            next_blank += 1;
            blanks.push(TabId(next_blank));
            TabId(next_blank)
        });

        check_workspaces(&set)?;
        let now: HashSet<TabId> = set.all().iter().flat_map(|workspace| workspace.tabs().iter().copied()).collect();
        let expected: HashSet<TabId> = tabs.iter().chain(&blanks).copied().collect();
        prop_assert_eq!(now, expected, "the members are this run's tabs and the blank tabs, no more and no less");
        prop_assert_eq!(set.workspace_for(active), Some(set.active_id()));
        prop_assert_eq!(set.active().active_tab(), active);
        prop_assert!(WorkspaceSet::parse(&set.serialize()).is_ok(), "the rebound set saves a file that loads");
    }
}

// ----- bookmarks-v2.txt -----

#[derive(Clone, Debug)]
enum BookmarkOp {
    AddFolder(u64, usize),
    AddLink(u64, usize, usize),
    Rename(u64, usize),
    Update(u64, usize, usize),
    Take(u64),
    Restore,
    Move(u64, u64, usize),
    Sort(u64),
    EnsureOther,
    SetLast(u64),
    Tidy,
    SaveTabs(u64, usize, Vec<usize>),
    Import(Vec<(usize, usize, usize)>),
    Reload,
}

const BOOKMARK_TITLES: [&str; 10] = [
    "News", "Other bookmarks", "Bookmarks bar", "other favorites", "Mobile Bookmarks", "back\\slash \\t", " padded ", "", "tab\there", "\u{1F600}",
];
const BOOKMARK_URLS: [&str; 8] = [
    "https://example.com/",
    "https://example.com/a?b=c#d",
    "http://b\u{fc}cher.example/\u{e9}",
    "HTTPS://Example.com/A",
    "https://example.org/x y",
    "https://user:secret@example.com/",
    "ftp://example.com/",
    "nonsense",
];
const IMPORT_FOLDERS: [&str; 6] = ["", "Bookmarks bar", "Other bookmarks/Deep", "News", "Mobile bookmarks", "a/b/c"];

fn bookmark_op() -> impl Strategy<Value = BookmarkOp> {
    let id = 0u64..12;
    let title = 0usize..BOOKMARK_TITLES.len();
    let url = 0usize..BOOKMARK_URLS.len();
    prop_oneof![
        4 => (id.clone(), title.clone()).prop_map(|(parent, title)| BookmarkOp::AddFolder(parent, title)),
        4 => (id.clone(), title.clone(), url.clone()).prop_map(|(parent, title, url)| BookmarkOp::AddLink(parent, title, url)),
        1 => (id.clone(), title.clone()).prop_map(|(id, title)| BookmarkOp::Rename(id, title)),
        1 => (id.clone(), title.clone(), url.clone()).prop_map(|(id, title, url)| BookmarkOp::Update(id, title, url)),
        2 => id.clone().prop_map(BookmarkOp::Take),
        2 => Just(BookmarkOp::Restore),
        3 => (id.clone(), id.clone(), 0usize..5).prop_map(|(id, parent, index)| BookmarkOp::Move(id, parent, index)),
        1 => id.clone().prop_map(BookmarkOp::Sort),
        1 => Just(BookmarkOp::EnsureOther),
        1 => id.clone().prop_map(BookmarkOp::SetLast),
        1 => Just(BookmarkOp::Tidy),
        1 => (id, title.clone(), vec(url.clone(), 0..4)).prop_map(|(parent, name, pages)| BookmarkOp::SaveTabs(parent, name, pages)),
        1 => vec((0usize..IMPORT_FOLDERS.len(), title, url), 0..4).prop_map(BookmarkOp::Import),
        2 => Just(BookmarkOp::Reload),
    ]
}

/// The tree is sound: ids are unique and not zero, every parent is a folder in the store, no folder
/// is its own ancestor, and "Other bookmarks" is a top-level folder.
fn check_bookmarks(store: &BookmarkStore) -> Result<(), TestCaseError> {
    let items = store.items();
    let folders: HashSet<u64> = items.iter().filter(|item| item.kind == BookmarkKind::Folder).map(|item| item.id).collect();
    let parents: BTreeMap<u64, Option<u64>> = items.iter().map(|item| (item.id, item.parent)).collect();
    prop_assert_eq!(parents.len(), items.len(), "two items share an id");
    for item in items {
        prop_assert!(item.id != 0);
        prop_assert!(item.parent.is_none_or(|parent| folders.contains(&parent)), "{:?} has no folder", item);
        let mut at = item.parent;
        for _ in 0..items.len() {
            at = at.and_then(|id| parents.get(&id).copied().flatten());
        }
        prop_assert!(at.is_none(), "{:?} is inside itself", item);
    }
    if let Some(other) = store.other() {
        prop_assert!(items.iter().any(|item| item.id == other && item.parent.is_none() && item.kind == BookmarkKind::Folder));
    }
    prop_assert!(store.last_folder().is_none_or(|id| folders.contains(&id)));
    Ok(())
}

/// The store as its file gives it back.
fn reloaded(store: &BookmarkStore) -> Result<BookmarkStore, TestCaseError> {
    let text = store.serialize();
    let loaded = BookmarkStore::parse(&text);
    prop_assert!(loaded.is_ok(), "the saved text is refused");
    let loaded = loaded.unwrap();
    prop_assert_eq!(loaded.items(), store.items(), "an item changed or went on the way through the file");
    prop_assert_eq!(loaded.last_folder(), store.last_folder());
    // A second pass through the file changes nothing more. (The first can: a top-level folder the
    // user named "Other bookmarks" becomes that folder when the file is read.)
    let again = BookmarkStore::parse(&loaded.serialize()).unwrap();
    prop_assert_eq!(again.items(), loaded.items());
    prop_assert_eq!(again.other(), loaded.other());
    prop_assert_eq!(again.serialize(), loaded.serialize());
    Ok(loaded)
}

proptest! {
    #![proptest_config(config(768))]

    /// bookmarks-v2.txt: after any sequence of operations (adds, edits, moves, delete and undo,
    /// sort, import, the one-time tidy, and reloads in between) the tree is sound and every item
    /// comes back from the file as it was.
    #[test]
    fn bookmarks_stay_a_sound_tree_and_read_back(ops in vec(bookmark_op(), 0..40)) {
        let parent = |id: u64| (id != 0).then_some(id);
        let mut store = BookmarkStore::new();
        let mut removed: Vec<Removed> = Vec::new();
        for op in ops {
            match op {
                BookmarkOp::AddFolder(id, title) => { let _ = store.add_folder(parent(id), BOOKMARK_TITLES[title]); }
                BookmarkOp::AddLink(id, title, url) => { let _ = store.add_bookmark(parent(id), BOOKMARK_TITLES[title], BOOKMARK_URLS[url]); }
                BookmarkOp::Rename(id, title) => { let _ = store.rename(id, BOOKMARK_TITLES[title]); }
                BookmarkOp::Update(id, title, url) => { let _ = store.update_bookmark(id, BOOKMARK_TITLES[title], BOOKMARK_URLS[url]); }
                BookmarkOp::Take(id) => {
                    let gone = store.take(id);
                    if !gone.is_empty() {
                        removed.push(gone);
                    }
                }
                BookmarkOp::Restore => {
                    if let Some(gone) = removed.pop() {
                        let _ = store.restore(gone);
                    }
                }
                BookmarkOp::Move(id, to, index) => { let _ = store.move_item(id, parent(to), index); }
                BookmarkOp::Sort(id) => store.sort_folder(parent(id)),
                BookmarkOp::EnsureOther => { let _ = store.ensure_other(); }
                BookmarkOp::SetLast(id) => store.set_last_folder(parent(id)),
                BookmarkOp::Tidy => store.tidy_imported_roots(),
                BookmarkOp::SaveTabs(id, name, pages) => {
                    let pages: Vec<(String, String)> = pages.into_iter().map(|url| (BOOKMARK_TITLES[url % BOOKMARK_TITLES.len()].to_owned(), BOOKMARK_URLS[url].to_owned())).collect();
                    let _ = store.bookmark_tabs(parent(id), BOOKMARK_TITLES[name], &pages);
                }
                BookmarkOp::Import(links) => {
                    store.import_links(links.iter().map(|(folder, title, url)| (IMPORT_FOLDERS[*folder], BOOKMARK_TITLES[*title], BOOKMARK_URLS[*url])));
                }
                BookmarkOp::Reload => store = reloaded(&store)?,
            }
            check_bookmarks(&store)?;
            let mut urls = HashSet::new();
            for item in store.items() {
                if let BookmarkKind::Link { url, .. } = &item.kind {
                    prop_assert!(urls.insert(url), "editing a new store saved {} twice", url);
                }
            }
            reloaded(&store)?;
        }
    }

    /// bookmarks-v2.txt: for any rows (damaged and hand-edited ones too), the tree `parse` builds is
    /// sound, and writing it and reading it again gives the same tree.
    #[test]
    fn bookmark_parse_is_a_fixed_point_of_serialise(
        rows in vec(
            prop_oneof![
                10 => (0u64..7, select(vec!["-", "1", "2", "3", "4", "5", "9", "x"]), select(vec!["F", "F", "B", "X"]), 0usize..BOOKMARK_TITLES.len(), 0usize..BOOKMARK_URLS.len())
                    .prop_map(|(id, parent, kind, title, url)| format!("{id}\t{parent}\t{kind}\t{}\t{}\thost\t5", BOOKMARK_TITLES[title].replace('\t', "\\t"), BOOKMARK_URLS[url])),
                1 => select(vec!["next\t3", "next\t99", "next\tx", "other\t0", "other\t2", "other\t9", "last\t1", "last\t9", "", "junk"]).prop_map(str::to_owned),
            ],
            0..12,
        )
    ) {
        let text = format!("bowser-bookmarks-v2\n{}\n", rows.join("\n"));
        let store = BookmarkStore::parse(&text).expect("rows that do not parse are skipped, not fatal");
        check_bookmarks(&store)?;
        reloaded(&store)?;
    }
}

/// The editor rejects a new duplicate. A file from an older or external writer can
/// already contain two records for an address. Reading it preserves both identities.
#[test]
fn duplicate_addresses_in_existing_files_survive_reload() {
    let address = "https://example.com/a?b=c#d";
    let text = format!("bowser-bookmarks-v2\n1\t-\tB\tFirst\t{address}\thost\t5\n2\t-\tB\tSecond\t{address}\thost\t5\n");
    let mut store = BookmarkStore::parse(&text).unwrap();
    assert!(store.add_bookmark(None, "Third", address).is_err());
    let loaded = reloaded(&store).unwrap();
    let records: Vec<_> = loaded.items().iter().map(|item| (item.id, item.title.as_str())).collect();
    assert_eq!(records, [(1, "First"), (2, "Second")]);
}

/// A folder with a missing parent and its child must both remain accessible after reload.
#[test]
fn orphaned_folders_keep_their_bookmarks() {
    let text = "bowser-bookmarks-v2\n2\t9\tF\tGone\t\t\t0\n3\t2\tB\tInside\thttps://example.com/\texample.com\t5\n1\t-\tF\tKept\t\t\t0\n";
    let store = BookmarkStore::parse(text).unwrap();
    let ids: Vec<u64> = store.items().iter().map(|item| item.id).collect();
    assert_eq!(ids, [2, 3, 1]);
    assert_eq!(store.items()[0].parent, None);
    assert_eq!(store.items()[1].parent, Some(2));
    assert!(store.is_bookmarked("https://example.com/"));
    assert_eq!(BookmarkStore::parse(&store.serialize()).unwrap(), store);
}

/// Counterexample (fixed): an address within the 2048-byte limit as typed, whose stored form is
/// longer (each non-ASCII byte becomes three). It was saved, and the next load refused it for its
/// length, so the bookmark was lost. The limit now applies to the stored form.
#[test]
fn a_bookmark_address_that_is_saved_is_loaded_again() {
    let typed = format!("https://example.com/{}", "\u{e9}".repeat(1000));
    assert!(typed.len() <= 2048);
    let mut store = BookmarkStore::new();
    if store.add_bookmark(None, "Long", &typed).is_ok() {
        let loaded = BookmarkStore::parse(&store.serialize()).unwrap();
        assert_eq!(loaded.items(), store.items(), "a saved bookmark went on reload");
    }
    assert!(store.items().is_empty(), "the stored form is 6020 bytes, over the limit, so it is refused when added");

    // The longest address that is kept comes back.
    let fits = format!("https://example.com/{}", "a".repeat(2048 - 20));
    store.add_bookmark(None, "Fits", &fits).unwrap();
    assert_eq!(BookmarkStore::parse(&store.serialize()).unwrap().items(), store.items());
}

/// 300 bookmarks with 4000-byte titles take 1.2 MiB, over the 1 MiB that `load` accepts. `save`
/// refuses a file that `load` would refuse, so the file on disk stays loadable.
#[test]
fn bookmarks_never_save_a_file_they_cannot_load() {
    let dir = TempDir::new("bookmarks-cap");
    let mut store = BookmarkStore::new();
    store.add_bookmark(None, "First", "https://example.com/first").unwrap();
    store.save(&dir.0).unwrap();
    for index in 0..300 {
        let title = format!("{index} {}", "t".repeat(4000));
        store.add_bookmark(None, &title, &format!("https://example.com/{index}")).unwrap();
    }
    assert!(store.serialize().len() > 1024 * 1024);
    assert!(store.save(&dir.0).is_err(), "a file too large to load is not written");
    let loaded = BookmarkStore::load(&dir.0).expect("the file on disk still loads");
    assert_eq!(loaded.items().len(), 1);
}

// ----- settings.txt -----

/// Every key the settings file can hold, with its default value, as `render_updated` writes them.
fn setting_keys() -> Vec<(String, String)> {
    settings::render_updated("", &Settings::default())
        .lines()
        .filter_map(|line| line.split_once('='))
        .map(|(key, value)| (key.to_owned(), value.to_owned()))
        .collect()
}

/// Values worth trying for any key: every word in the template and in the defaults, numbers at and
/// past the limits, lists, and junk.
fn setting_values() -> Vec<String> {
    let mut values: Vec<String> = [
        "", "true", "false", "1", "0", "yes", "off", "TRUE", "-1", "2", "24", "25", "30", "50", "99", "100", "101", "150", "179", "180", "260", "300", "360", "361", "500",
        "501", "520", "604800", "604801", "65535", "65536", "4294967296", "18446744073709551616", "1.5", "#fff", "#12AB9f", "12ab9f", "a,b", "a,,b", ",", "back,forward,reload",
        "x y", "C:\\Users\\me\\Downloads", "\\\\server\\share", "en", "en-GB", "zz-Zzzz-ZZ", "08:00", "20:30", "24:00", "8:5", "https://example.com/", "bowser://settings",
        "https://a.example/|https://b.example/", "\u{e9}t\u{e9}", "a=b", "a#b", "auto", "always", "never", "left", "right", "top", "bottom", "none", "all",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    for line in settings::TEMPLATE.lines() {
        let line = line.trim_start_matches('#').trim();
        if let Some((_, value)) = line.split_once('=') {
            values.extend(value.split(['|', ',', ' ', '(', ')']).map(str::trim).filter(|word| !word.is_empty()).map(str::to_owned));
        }
    }
    values.extend(setting_keys().into_iter().map(|(_, value)| value));
    values.sort();
    values.dedup();
    values
}

fn settings_text() -> impl Strategy<Value = String> {
    let keys = setting_keys();
    let values = setting_values();
    let line = prop_oneof![
        12 => (select(keys.clone()), select(values.clone())).prop_map(|((key, _), value)| format!("{key}={value}")),
        2 => (select(keys.clone()), "[ -~\u{e9}]{0,12}").prop_map(|((key, _), value)| format!("{key}={value}")),
        1 => (select(keys), select(values)).prop_map(|((key, _), value)| format!("  {key} =  {value}  ")),
        1 => select(vec!["# a comment", "", "unknown_key=1", "no equals sign", "=", "tabs_=x"]).prop_map(str::to_owned),
    ];
    (vec(line, 0..10), any::<bool>()).prop_map(|(lines, crlf)| lines.join(if crlf { "\r\n" } else { "\n" }))
}

proptest! {
    #![proptest_config(config(1024))]

    /// settings.txt: for any file text, saving the settings that were read and reading the file
    /// again gives the same settings, and a second save changes no byte. The same holds for a save
    /// into an empty file.
    #[test]
    fn settings_read_back_after_a_save(text in settings_text()) {
        let read = Settings::parse(&text);
        let saved = settings::render_updated(&text, &read);
        prop_assert_eq!(&Settings::parse(&saved), &read, "saved over the file:\n{}", saved);
        prop_assert_eq!(&settings::render_updated(&saved, &read), &saved, "a second save changed the file");
        let fresh = settings::render_updated("", &read);
        prop_assert_eq!(&Settings::parse(&fresh), &read, "saved into an empty file:\n{}", fresh);
    }

    /// The three-way merge of a save from memory: with nothing changed in memory the file's settings
    /// win whole, and with nothing changed in the file the memory's settings win whole.
    #[test]
    fn settings_merge_keeps_the_side_that_changed(base in settings_text(), other in settings_text()) {
        let (base, other) = (Settings::parse(&base), Settings::parse(&other));
        prop_assert_eq!(&settings::merge_changed(&base, &base, &other), &other, "memory did not change, so the file wins");
        prop_assert_eq!(&settings::merge_changed(&base, &other, &base), &other, "only memory changed, so memory wins");
        prop_assert_eq!(&settings::mark_agreed(&base, &other, &other), &other, "memory and the file agree on every key");
    }
}
