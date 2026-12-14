//! The shared bookmarks row sits above or below the browser viewport.
use super::*;
use crate::{
    address_settings::BarDisplay,
    bookmarks::{Bookmark, BookmarkKind, BookmarkStore},
    chrome_host::{
        address_page::{self as bar, BarAction, BarGroup, BarItem},
        assets,
        panels::bookmarks as marks,
        protocol::{self, Command, PanelType},
    },
    internal_page::Section,
    linux::ui,
    settings::BookmarksBar,
    tab_groups::{DomainKey, TabGroupKey},
};
use menu::{item, separator};

#[derive(PartialEq)]
struct Snapshot {
    folder: u64,
    display: BarDisplay,
    theme: String,
    chips: Vec<BarGroup>,
}

#[derive(Default)]
pub(super) struct Bar {
    view: OnceCell<WebView>,
    ready: Cell<bool>,
    icon_revision: Cell<usize>,
    last: RefCell<Option<Snapshot>>,
    groups: RefCell<Option<Vec<String>>>,
}

impl Bar {
    pub(super) fn invalidate(&self) {
        self.last.take();
    }
}

fn row(window: &Browser, mark: Bookmark) -> BarItem {
    let Bookmark {
        id, title, kind, ..
    } = mark;
    let (folder, url) = match kind {
        BookmarkKind::Folder => (true, String::new()),
        BookmarkKind::Link { url, .. } => (false, url),
    };
    let fav = engine::web_url(&url)
        .and_then(|u| window.bookmark_icon(u.host_str()?))
        .and_then(|bytes| protocol::favicon_data_uri(&bytes))
        .filter(|s| s.len() <= 8192)
        .unwrap_or_default();
    BarItem {
        id,
        folder,
        title,
        url,
        fav,
    }
}

impl Browser {
    pub(super) fn bookmark_icon(&self, host: &str) -> Option<Vec<u8>> {
        let icon = crate::bookmark_icons::icon_png(host);
        if icon.is_none() && !self.private(self.active()) {
            crate::bookmark_icons::fetch_missing(0, [host]);
        }
        icon
    }

    pub(super) fn poll_icons(self: &Rc<Self>) {
        let revision = crate::bookmark_icons::REVISION.load(std::sync::atomic::Ordering::Relaxed);
        if self.bookmark_bar.icon_revision.replace(revision) == revision {
            return;
        }
        self.bookmark_bar.invalidate();
        self.sync_bookmark_bar();
        self.redraw_bookmarks("");
        if self.url().is_empty()
            && !self.private(self.active())
            && let Some(view) = self.stack.visible_child().and_downcast::<WebView>()
            && view.uri().as_deref() == Some(assets::SPLIT_START_URL)
        {
            self.start_snapshot(&view, None);
        }
    }

    fn live_groups(&self) -> Vec<(String, Vec<TabId>)> {
        let mut groups = Vec::<(String, Vec<TabId>)>::new();
        for (id, key) in self.strip_rows() {
            if let Some(TabGroupKey::Domain(d)) = key {
                if let Some((_, members)) = groups.iter_mut().find(|(name, _)| name == d.as_str()) {
                    members.push(id)
                } else {
                    groups.push((d.as_str().to_owned(), vec![id]))
                }
            }
        }
        groups
    }

    fn bar_state(self: &Rc<Self>) -> Snapshot {
        let active = self.live_groups();
        let names: Vec<_> = active.iter().map(|(d, _)| d.clone()).collect();
        let new = self
            .bookmark_bar
            .groups
            .replace(Some(names.clone()))
            .map_or_else(Vec::new, |before| {
                names.into_iter().filter(|d| !before.contains(d)).collect()
            });
        let pins = {
            let s = self.shared.settings.borrow();
            bar::pins_after(s.pin_new_tab_groups, new, &s.address.bar_groups)
        };
        if let Some(pins) = pins {
            self.change_setting(|s| s.address.bar_groups = pins)
        }
        let settings = self.shared.settings.borrow();
        Snapshot {
            folder: settings.address.bar_folder,
            display: settings.address.bar_display,
            theme: self.view_state().theme_only().to_json(),
            chips: bar::group_chips(&settings, &self.shared.groups.borrow(), &active),
        }
    }

    pub(super) fn sync_bookmark_bar(self: &Rc<Self>) {
        let Some(context) = &self.shared.ui else {
            return;
        };
        let bar = &self.bookmark_bar;
        let shown = {
            let s = self.shared.settings.borrow();
            !self.shared.profile.is_guest()
                && match s.bookmarks_bar {
                    BookmarksBar::Never => false,
                    BookmarksBar::Always => true,
                    BookmarksBar::NewTab => self.url().is_empty(),
                }
        };
        if self.chrome.has_bookmarks.replace(shown) != shown {
            self.chrome_layout(false);
        }
        if !shown {
            if let Some(view) = bar.view.get() {
                view.set_visible(false)
            }
            return;
        }
        let view = bar.view.get_or_init(|| {
            let view = context.view(
                assets::BOOKMARK_BAR_START_URL,
                glib::clone!(
                    #[weak(rename_to=w)]
                    self,
                    move |view, cmd| {
                        match cmd {
                            Command::Ready => {
                                w.bookmark_bar.invalidate();
                                w.bookmark_bar.ready.set(true);
                                w.refresh_controls()
                            }
                            Command::Panel {
                                kind: PanelType::Address,
                                f,
                            } if view.is_visible() => {
                                if let Some(action) = bar::bar_command(&f) {
                                    w.bar_action(action)
                                }
                            }
                            _ => {}
                        }
                    }
                ),
            );
            view.set_height_request(28);
            view.set_hexpand(true);
            view.set_vexpand(false);
            self.chrome.attach_bookmarks(&view);
            view
        });
        view.set_visible(true);
        if !bar.ready.get() {
            return;
        }
        let snapshot = self.bar_state();
        if bar.last.borrow().as_ref() == Some(&snapshot) {
            return;
        }
        let store = self.shared.bookmarks.borrow();
        let marks = bar::bar_items(&store, snapshot.folder)
            .into_iter()
            .take(bar::MAX_BAR_ITEMS)
            .map(|mark| row(self, mark))
            .collect::<Vec<_>>();
        let json = bar::bar_snapshot_json(
            snapshot.display.key(),
            &marks,
            &snapshot.chips,
            bar::other_button(&store, snapshot.folder),
        );
        ui::send(view, &[snapshot.theme.clone(), json]);
        bar.last.replace(Some(snapshot));
    }

    fn bar_item(&self, id: u64) -> Option<Bookmark> {
        self.shared
            .bookmarks
            .borrow()
            .items()
            .iter()
            .find(|item| item.id == id)
            .cloned()
    }

    fn bar_action(self: &Rc<Self>, action: BarAction) {
        self.close_popup();
        match action {
            BarAction::Import => self.open_settings(Section::Profile),
            BarAction::Open { id, new_tab } => {
                if let Some(Bookmark {
                    kind: BookmarkKind::Link { url, .. },
                    ..
                }) = self.bar_item(id)
                    && let Some(url) = engine::web_url(&url)
                {
                    let new = new_tab || self.shared.settings.borrow().address.bookmark_new_tab;
                    self.open_link(url, new);
                }
            }
            BarAction::Folder { id, .. } => self.list_folder(id),
            BarAction::Overflow { first, .. } => {
                let folder = self.shared.settings.borrow().address.bar_folder;
                let marks = bar::bar_items(&self.shared.bookmarks.borrow(), folder);
                self.bookmark_list(marks.into_iter().skip(first).collect(), None);
            }
            BarAction::Background => self.bar_context(None),
            BarAction::Context { id } => self.bar_context(Some(id)),
            BarAction::Group { key } | BarAction::GroupContext { key }
                if DomainKey::parse(&key).is_none() => {}
            BarAction::Group { key } => {
                let live = self.live_groups();
                if let Some((_, members)) = live.iter().find(|(d, _)| *d == key) {
                    if !members.contains(&self.active()) {
                        self.select(members[0])
                    }
                } else if self
                    .shared
                    .settings
                    .borrow()
                    .address
                    .bar_groups
                    .contains(&key)
                    && let Some(url) = engine::web_url(&format!("https://{key}/"))
                {
                    self.open_link(url, true)
                }
            }
            BarAction::GroupContext { key } => self.bar_group_menu(key),
        }
    }

    fn list_folder(self: &Rc<Self>, id: u64) {
        let children = self
            .shared
            .bookmarks
            .borrow()
            .children(Some(id))
            .into_iter()
            .cloned()
            .collect();
        self.bookmark_list(children, Some(id))
    }

    fn bookmark_list(self: &Rc<Self>, marks: Vec<Bookmark>, folder: Option<u64>) {
        let mut rows = Vec::new();
        if let Some(id) = folder {
            rows.push(
                item(format!("all-{id}"), "Open all in tabs", "external")
                    .enabled(!marks.is_empty()),
            );
        }
        for mark in marks.iter().take(124) {
            let icon = if matches!(mark.kind, BookmarkKind::Folder) {
                "folder"
            } else {
                "bookmark"
            };
            rows.push(item(mark.id.to_string(), &mark.title, icon));
        }
        rows.push(separator());
        rows.push(item("bookmarks", "All bookmarks", "bookmark"));
        self.menu_list("bookmark-folder", rows, move |w, command| {
            if command == "bookmarks" {
                return w.action(command);
            }
            if let Some(id) = command.strip_prefix("all-").and_then(|s| s.parse().ok()) {
                return w.open_folder(id);
            }
            let Ok(id) = command.parse() else { return };
            if let Some(mark) = w.bar_item(id) {
                if matches!(mark.kind, BookmarkKind::Folder) {
                    w.list_folder(id)
                } else {
                    w.bar_action(BarAction::Open { id, new_tab: false })
                }
            }
        })
    }

    fn open_folder(self: &Rc<Self>, id: u64) {
        let links = marks::links_under(self.shared.bookmarks.borrow().items(), id);
        self.open_bookmarks(links);
    }

    fn bar_context(self: &Rc<Self>, selected: Option<u64>) {
        let mut rows = vec![];
        if let Some(id) = selected
            && let Some(mark) = self.bar_item(id)
        {
            if matches!(mark.kind, BookmarkKind::Folder) {
                rows.push(item("all", "Open all in tabs", "external"));
            } else {
                rows.extend([
                    item("open", "Open", "enter"),
                    item("new", "Open in a new tab", "external"),
                    item("copy", "Copy address", "copy"),
                    item("edit", "Edit…", "edit"),
                ]);
            }
            if !self.shared.bookmarks.borrow().is_permanent(id) {
                rows.push(item("delete", "Delete", "trash"))
            }
            rows.push(separator());
        }
        rows.extend([
            item("add-bookmark", "Bookmark this page", "star")
                .enabled(engine::web_url(&self.url()).is_some()),
            item("bookmarks-panel", "All bookmarks", "bookmark"),
            item("bookmark-settings", "Bookmark settings", "gear"),
            item("hide", "Hide bookmarks bar", "eye-off"),
        ]);
        self.menu_list("bookmark-item", rows, move |w, action| {
            if action == "hide" {
                return w.change_setting(|s| s.bookmarks_bar = BookmarksBar::Never);
            }
            if let Some(id) = selected
                && let Some(mark) = w.bar_item(id)
            {
                match (action, mark.kind) {
                    ("open" | "new", _) => {
                        return w.bar_action(BarAction::Open {
                            id,
                            new_tab: action == "new",
                        });
                    }
                    ("all", _) => return w.open_folder(id),
                    ("copy", BookmarkKind::Link { url, .. }) => {
                        return w.window.clipboard().set_text(&url);
                    }
                    ("edit", BookmarkKind::Link { url, .. }) => {
                        return w.bookmark_dialog(url, false);
                    }
                    ("delete", _) => {
                        return w.confirm("Delete this bookmark or folder?", "Delete", move |w| {
                            match w.mutate_bookmark(marks::Action::Delete(id)) {
                                Ok(()) => w.bookmarks_changed(),
                                Err(e) => w.message(&e),
                            }
                        });
                    }
                    _ => {}
                }
            }
            w.menu_action(action)
        })
    }

    fn bar_group_menu(self: &Rc<Self>, key: String) {
        let pinned = self
            .shared
            .settings
            .borrow()
            .address
            .bar_groups
            .contains(&key);
        let members = self
            .live_groups()
            .into_iter()
            .find(|(d, _)| *d == key)
            .map(|(_, m)| m)
            .unwrap_or_default();
        let rows = vec![
            item(
                "pin",
                if pinned {
                    "Unpin from the bookmarks bar"
                } else {
                    "Pin to the bookmarks bar"
                },
                "pin",
            ),
            item("save", "Bookmark all tabs in this group", "bookmark")
                .enabled(!members.is_empty()),
        ];
        self.menu_list("bookmark-group", rows, move |w, action| {
            if action == "pin" {
                if !pinned
                    && w.shared.settings.borrow().address.bar_groups.len() >= bar::MAX_BAR_GROUPS
                {
                    return w.message("The bookmarks bar already has 32 pinned groups.");
                }
                w.change_setting(|s| {
                    s.address.bar_groups.retain(|d| d != &key);
                    if !pinned {
                        s.address.bar_groups.push(key.clone())
                    }
                });
            } else {
                w.bookmark_tabs(&members, &key);
            }
        })
    }

    pub(super) fn bookmark_tabs(&self, members: &[TabId], name: &str) {
        let m = self.model.borrow();
        let pages = members
            .iter()
            .filter_map(|&id| {
                let t = m.tabs.get(id)?;
                let url = engine::web_url(t.url.as_deref()?)?;
                Some((t.title.clone(), url.to_string()))
            })
            .collect::<Vec<_>>();
        drop(m);
        let root = self.shared.profile.root();
        match BookmarkStore::load(root).and_then(|mut store| {
            store.bookmark_tabs(None, name, &pages)?;
            store.save(root)
        }) {
            Ok(()) => self.bookmarks_changed(),
            Err(e) => self.message(&e.to_string()),
        }
    }
}
