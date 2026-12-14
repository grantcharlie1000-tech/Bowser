//! Shared command palette model, shortcut reference and bounded wire payloads.
use crate::commands::{
    PaletteCommand,
    palette::Item,
    registry::PaletteKind,
    store::{Options, ResultType},
};
/// Everything the palette can search, gathered once when it opens. Each list comes from a store that
/// already exists (open tabs, recently closed tabs, workspaces, bookmarks, notes, history and the
/// command registry); the palette keeps no data of its own.
#[derive(Clone, Debug, Default)]
pub(crate) struct PaletteData {
    pub tabs: Vec<(u32, String, String)>,
    /// Recently closed tabs, newest first: title and address.
    pub closed: Vec<(String, String)>,
    /// Workspace id, name and tab count.
    pub workspaces: Vec<(u32, String, usize)>,
    /// Title, address and folder.
    pub bookmarks: Vec<(String, String, String)>,
    /// Note id, title and text.
    pub notes: Vec<(u64, String, String)>,
    /// Time, address and title, oldest first as the file stores them.
    pub history: Vec<(u64, String, String)>,
    pub commands: Vec<PaletteCommand>,
    /// Bookmark nicknames (T2's bookmark dialog) as (address, nickname); empty nicknames are left out.
    pub nicknames: Vec<(String, String)>,
}

impl PaletteData {
    /// The rows the native fallback searches, in the palette's order.
    pub(crate) fn items(&self) -> Vec<Item> {
        let mut items = Vec::new();
        for (id, title, url) in &self.tabs {
            items.push(Item {
                kind: ResultType::Tab,
                label: title.clone(),
                detail: url.clone(),
                action: format!("tab:{id}"),
            });
        }
        for (title, url) in &self.closed {
            items.push(Item {
                kind: ResultType::Closed,
                label: title.clone(),
                detail: url.clone(),
                action: format!("reopen:{url}"),
            });
        }
        for (id, name, tabs) in &self.workspaces {
            items.push(Item {
                kind: ResultType::Workspace,
                label: name.clone(),
                detail: tab_count(*tabs),
                action: format!("workspace:{id}"),
            });
        }
        for command in &self.commands {
            let kind = if command.kind == PaletteKind::Action {
                ResultType::Action
            } else {
                ResultType::Command
            };
            items.push(Item {
                kind,
                label: command.label.clone(),
                detail: command.detail.clone(),
                action: command.id.clone(),
            });
        }
        for (title, url, folder) in &self.bookmarks {
            // The native fallback finds a bookmark by its nickname too (it is part of the searched text).
            let nick = self
                .nickname_of(url)
                .map_or_else(String::new, |nick| format!(" {nick}"));
            items.push(Item {
                kind: ResultType::Bookmark,
                label: title.clone(),
                detail: format!("{url} {folder}{nick}"),
                action: format!("url:{url}"),
            });
        }
        for (id, title, body) in &self.notes {
            items.push(Item {
                kind: ResultType::Note,
                label: note_label(title, body),
                detail: note_detail(body),
                action: format!("note:{id}"),
            });
        }
        for (_, url, title) in self.history.iter().rev() {
            items.push(Item {
                kind: ResultType::History,
                label: title.clone(),
                detail: url.clone(),
                action: format!("url:{url}"),
            });
        }
        items
    }

    /// The nickname of the bookmark at `url`, if it has one.
    fn nickname_of(&self, url: &str) -> Option<&str> {
        self.nicknames
            .iter()
            .find(|(address, nick)| address == url && !nick.is_empty())
            .map(|(_, nick)| nick.as_str())
    }
}

/// Longest nickname sent with a bookmark row (T2's dialog caps nicknames at 24 characters).
pub(crate) const HTML_MAX_NICK: usize = 24;
/// A command's hidden search words (palette-logic.ts MAX_PALETTE_WORDS).
pub(crate) const HTML_MAX_WORDS: usize = 64;

fn tab_count(count: usize) -> String {
    format!("{count} tab{}", if count == 1 { "" } else { "s" })
}

/// A note's row label: its title, else its first line.
fn note_label(title: &str, body: &str) -> String {
    if title.trim().is_empty() {
        body.lines().next().unwrap_or("").trim().to_owned()
    } else {
        title.to_owned()
    }
}

/// A note's row detail: its text on one line.
fn note_detail(body: &str) -> String {
    body.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Most open tabs, closed tabs, workspaces, bookmarks, notes and history entries sent to the HTML palette.
const HTML_MAX_TABS: usize = 100;
const HTML_MAX_CLOSED: usize = 16;
const HTML_MAX_WORKSPACES: usize = 32;
const HTML_MAX_BOOKMARKS: usize = 200;
const HTML_MAX_NOTES: usize = 100;
const HTML_MAX_HISTORY: usize = 200;
/// UTF-16 caps for the label and secondary text of one row (the page's own caps match).
pub(crate) const HTML_MAX_LABEL: usize = 128;
pub(crate) const HTML_MAX_DETAIL: usize = 256;
/// Longest shortcut text of a row: the palette shows one chord, the cheat sheet up to six.
pub(crate) const HTML_MAX_ACCEL: usize = 96;
/// Budget for the item list in bytes, well inside `html_popup::MAX_PAGE_BYTES`.
const HTML_ITEMS_BUDGET: usize = 200 * 1024;

/// One row of the HTML palette. `section` is a result type key: `tab`, `closed`, `workspace`,
/// `command`, `action`, `bookmark`, `note` or `history`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct HtmlItem {
    pub section: &'static str,
    pub label: String,
    pub detail: String,
    pub accel: Option<String>,
    pub action: String,
    /// Optional `data:image/png;base64,...` favicon for tab, closed, bookmark and history rows.
    pub fav: Option<String>,
    /// The cheat sheet's group heading (a command category); unused by the palette.
    pub group: Option<&'static str>,
    /// A bookmark row's nickname: typing it matches the row first, and opens it when
    /// `palette_open_nickname` is on.
    pub nick: Option<String>,
    /// A command's hidden search words (`registry::search_words`): it is found by them, they never
    /// show. Written as `a`.
    pub words: Option<&'static str>,
}

fn cap_utf16(text: &str, max: usize) -> String {
    let mut units = 0;
    for (at, ch) in text.char_indices() {
        units += ch.len_utf16();
        if units > max {
            return text[..at].to_owned();
        }
    }
    text.to_owned()
}

/// The palette's item list, in the user's type order: open tabs, closed tabs, workspaces, commands,
/// page actions, bookmarks, notes, then recent history (newest first, one row per address). Types the
/// user hid are left out. Capped per type and to a byte budget (history goes first, then bookmarks,
/// then notes), so the page message always fits.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn html_items(data: &PaletteData, options: &Options) -> Vec<HtmlItem> {
    html_items_with_favicons(data, options, |_| None, |_| None)
}

/// `html_items` plus favicons: `tab_png` gives an open tab's own favicon by tab id, `host_png` a
/// cached favicon by host (used for closed tabs, bookmarks and history, and for tabs without their
/// own). Only PNGs passing the shared favicon gate are sent, and their bytes count against the
/// item budget.
pub(crate) fn html_items_with_favicons(
    data: &PaletteData,
    options: &Options,
    tab_png: impl Fn(u32) -> Option<Vec<u8>>,
    host_png: impl Fn(&str) -> Option<Vec<u8>>,
) -> Vec<HtmlItem> {
    let shown = |kind: ResultType| options.palette_types.contains(&kind);
    let row =
        |section, label: &str, detail: &str, accel: Option<String>, action: String| HtmlItem {
            section,
            label: cap_utf16(label, HTML_MAX_LABEL),
            detail: cap_utf16(detail, HTML_MAX_DETAIL),
            accel,
            action,
            fav: None,
            group: None,
            nick: None,
            words: None,
        };
    let mut fixed = Vec::new();
    for kind in &options.palette_types {
        match kind {
            ResultType::Tab => {
                for (id, title, url) in data.tabs.iter().take(HTML_MAX_TABS) {
                    let label = if title.trim().is_empty() {
                        url.as_str()
                    } else {
                        title.as_str()
                    };
                    fixed.push(row("tab", label, url, None, format!("tab:{id}")));
                }
            }
            ResultType::Closed => {
                for (title, url) in data
                    .closed
                    .iter()
                    .filter(|(_, url)| is_web_url(url))
                    .take(HTML_MAX_CLOSED)
                {
                    fixed.push(row(
                        "closed",
                        if title.trim().is_empty() { url } else { title },
                        url,
                        None,
                        format!("reopen:{url}"),
                    ));
                }
            }
            ResultType::Workspace => {
                for (id, name, tabs) in data.workspaces.iter().take(HTML_MAX_WORKSPACES) {
                    fixed.push(row(
                        "workspace",
                        name,
                        &tab_count(*tabs),
                        None,
                        format!("workspace:{id}"),
                    ));
                }
            }
            ResultType::Command | ResultType::Action => {
                let wanted = if *kind == ResultType::Action {
                    PaletteKind::Action
                } else {
                    PaletteKind::Command
                };
                for command in data.commands.iter().filter(|c| c.kind == wanted) {
                    let section = if *kind == ResultType::Action {
                        "action"
                    } else {
                        "command"
                    };
                    let mut item = row(
                        section,
                        &command.label,
                        &command.detail,
                        command
                            .accel
                            .as_deref()
                            .map(|a| cap_utf16(a, HTML_MAX_ACCEL)),
                        command.id.clone(),
                    );
                    item.words = crate::commands::registry::search_words(&command.id)
                        .filter(|words| words.len() <= HTML_MAX_WORDS);
                    fixed.push(item);
                }
            }
            ResultType::Bookmark | ResultType::Note | ResultType::History | ResultType::Calc => {}
        }
    }
    let mut marks: Vec<HtmlItem> = if shown(ResultType::Bookmark) {
        data.bookmarks
            .iter()
            .filter(|(_, url, _)| is_web_url(url))
            .take(HTML_MAX_BOOKMARKS)
            .map(|(title, url, folder)| {
                let detail = if folder.is_empty() {
                    url.clone()
                } else {
                    format!("{url}  ·  {folder}")
                };
                let mut item = row(
                    "bookmark",
                    if title.trim().is_empty() { url } else { title },
                    &detail,
                    None,
                    format!("url:{url}"),
                );
                item.nick = data
                    .nickname_of(url)
                    .map(|nick| nick.chars().take(HTML_MAX_NICK).collect());
                item
            })
            .collect()
    } else {
        Vec::new()
    };
    let mut notes: Vec<HtmlItem> = if shown(ResultType::Note) {
        data.notes
            .iter()
            .take(HTML_MAX_NOTES)
            .map(|(id, title, body)| {
                row(
                    "note",
                    &note_label(title, body),
                    &note_detail(body),
                    None,
                    format!("note:{id}"),
                )
            })
            .filter(|item| !item.label.trim().is_empty())
            .collect()
    } else {
        Vec::new()
    };
    let mut seen = std::collections::HashSet::new();
    let mut recent: Vec<HtmlItem> = if shown(ResultType::History) {
        data.history
            .iter()
            .rev()
            .filter(|(_, url, _)| is_web_url(url) && seen.insert(url.clone()))
            .take(HTML_MAX_HISTORY)
            .map(|(_, url, title)| {
                row(
                    "history",
                    if title.trim().is_empty() { url } else { title },
                    url,
                    None,
                    format!("url:{url}"),
                )
            })
            .collect()
    } else {
        Vec::new()
    };
    let cost = |items: &[HtmlItem]| -> usize {
        items
            .iter()
            .map(|item| {
                crate::chrome_host::protocol::json_string(&item.label).len()
                    + crate::chrome_host::protocol::json_string(&item.detail).len()
                    + item.fav.as_ref().map_or(0, |fav| fav.len() + 8)
                    + 64
            })
            .sum()
    };
    let fixed_cost = cost(&fixed);
    while fixed_cost + cost(&marks) + cost(&notes) + cost(&recent) > HTML_ITEMS_BUDGET
        && !(recent.is_empty() && marks.is_empty() && notes.is_empty())
    {
        if !recent.is_empty() {
            recent.truncate(recent.len() / 2);
        } else if !marks.is_empty() {
            marks.truncate(marks.len() / 2);
        } else {
            notes.truncate(notes.len() / 2);
        }
    }
    fixed.extend(marks);
    fixed.extend(notes);
    fixed.extend(recent);
    // Rows of one type stay together and the types follow the user's order (a stable sort).
    fixed.sort_by_key(|item| {
        options
            .palette_types
            .iter()
            .position(|kind| kind.key() == item.section)
    });
    // Favicons are added last, in row order, into whatever budget the text left over; a row that
    // does not fit simply has none.
    let mut remaining = HTML_ITEMS_BUDGET.saturating_sub(cost(&fixed));
    let mut by_host: std::collections::HashMap<String, Option<String>> =
        std::collections::HashMap::new();
    for item in &mut fixed {
        if !matches!(item.section, "tab" | "closed" | "bookmark" | "history") {
            continue;
        }
        let own = item
            .action
            .strip_prefix("tab:")
            .and_then(|id| id.parse::<u32>().ok())
            .and_then(&tab_png);
        let mut uri = own
            .as_deref()
            .and_then(crate::chrome_host::protocol::favicon_data_uri);
        if uri.is_none() {
            let address = item
                .action
                .strip_prefix("url:")
                .or_else(|| item.action.strip_prefix("reopen:"))
                .unwrap_or(&item.detail);
            let host = url::Url::parse(address)
                .ok()
                .and_then(|url| url.host_str().map(str::to_owned));
            if let Some(host) = host {
                uri = by_host
                    .entry(host.clone())
                    .or_insert_with(|| {
                        host_png(&host)
                            .as_deref()
                            .and_then(crate::chrome_host::protocol::favicon_data_uri)
                    })
                    .clone();
            }
        }
        if let Some(uri) = uri.filter(|uri| uri.len() + 8 <= remaining) {
            remaining -= uri.len() + 8;
            item.fav = Some(uri);
        }
    }
    fixed
}

fn is_web_url(text: &str) -> bool {
    url::Url::parse(text).is_ok_and(|url| matches!(url.scheme(), "http" | "https"))
}

fn write_items(out: &mut crate::chrome_host::json::Object<'_>, rows: &[HtmlItem]) {
    out.array("items", |list| {
        for (index, item) in rows.iter().enumerate() {
            list.object(|row| {
                row.uint("id", index as u64);
                row.string("s", item.section);
                row.string("label", &item.label);
                row.string("detail", &item.detail);
                if let Some(accel) = &item.accel {
                    row.string("acc", accel);
                }
                if let Some(fav) = &item.fav {
                    row.string("fav", fav);
                }
                if let Some(group) = item.group {
                    row.string("g", group);
                }
                if let Some(nick) = &item.nick {
                    row.string("k", nick);
                }
                if let Some(words) = item.words {
                    row.string("a", words);
                }
            });
        }
    });
}

/// The cheat sheet (Ctrl+F1): every command that has a shortcut now, grouped by category, with all
/// of its shortcuts. Rows are not pickable: it is a reference, and Escape closes it.
pub(crate) fn shortcuts_items(live: &crate::commands::Live) -> Vec<HtmlItem> {
    use crate::commands::{chord::Chord, registry::Category};
    let entries = live.store.entries();
    let mut rows = Vec::new();
    for category in Category::ALL {
        for entry in entries.iter().filter(|entry| entry.category == category) {
            let chords: Vec<String> = live
                .store
                .effective(entry)
                .iter()
                .filter_map(Chord::format)
                .collect();
            if chords.is_empty() {
                continue;
            }
            rows.push(HtmlItem {
                section: "command",
                label: cap_utf16(&entry.label, HTML_MAX_LABEL),
                detail: cap_utf16(&entry.detail, HTML_MAX_DETAIL),
                accel: Some(cap_utf16(&chords.join("   "), HTML_MAX_ACCEL)),
                action: entry.id.clone(),
                fav: None,
                group: Some(category.label()),
                nick: None,
                words: crate::commands::registry::search_words(&entry.id)
                    .filter(|words| words.len() <= HTML_MAX_WORDS),
            });
        }
    }
    rows
}

pub(crate) fn write_palette(
    out: &mut crate::chrome_host::json::Object<'_>,
    rows: &[HtmlItem],
    options: &Options,
) {
    let (types, ranked, limit, keep, autonick) = (
        options
            .palette_types
            .iter()
            .map(|kind| kind.key())
            .collect::<Vec<_>>(),
        options.palette_ranked(),
        u64::from(options.palette_max_results),
        options.palette_keep_last,
        options.palette_open_nickname,
    );
    out.string(
        "placeholder",
        "Search tabs, bookmarks, notes, history and commands",
    );
    out.string("mode", "palette");
    out.array("types", |list| {
        for key in &types {
            list.string(key);
        }
    });
    out.bool("ranked", ranked);
    out.uint("limit", limit);
    out.bool("keep", keep);
    out.bool("autonick", autonick);
    write_items(out, rows);
}

pub(crate) fn write_shortcuts(
    out: &mut crate::chrome_host::json::Object<'_>,
    rows: &[HtmlItem],
    shortcuts_on: bool,
) {
    out.string(
        "placeholder",
        if shortcuts_on {
            "Filter shortcuts"
        } else {
            "Shortcuts are switched off in Settings"
        },
    );
    out.string("mode", "shortcuts");
    out.array("types", |_| {});
    out.bool("ranked", true);
    out.uint("limit", 0);
    out.bool("keep", false);
    out.bool("autonick", false);
    write_items(out, rows);
}
