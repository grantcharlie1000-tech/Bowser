//! Menus use the same card layout and wire validator as the other desktop.
//! Only enabled leaves get callbacks. A title or URL never becomes a command.
use super::*;
use crate::{
    chrome_host::{
        self as host, assets,
        protocol::{Command, MenuCards},
    },
    commands as registry,
    internal_page::Section,
    linux::ui,
    tab_groups::{DomainKey, GroupMode},
};
use serde_json::{Value, json};

pub(super) struct Item {
    row: Value,
    action: Option<String>,
    children: Vec<Item>,
}

pub(super) fn item(action: impl Into<String>, label: &str, icon: &str) -> Item {
    let action = action.into();
    let label = label.chars().take(64).collect::<String>();
    let mut row = json!({"enabled":true,"checked":false,"label":label});
    if !icon.is_empty() {
        row["icon"] = json!(icon)
    }
    let live = registry::live();
    if live.store.options.shortcuts_enabled
        && let Some(e) = registry::entry(&live, &action)
        && let Some(shortcut) = live
            .store
            .effective(&e)
            .first()
            .and_then(registry::chord::Chord::format)
    {
        row["shortcut"] = json!(shortcut);
    }
    Item {
        row,
        action: Some(action),
        children: vec![],
    }
}

pub(super) fn separator() -> Item {
    Item {
        row: json!({"separator":true}),
        action: None,
        children: vec![],
    }
}
pub(super) fn submenu(label: &str, icon: &str, children: Vec<Item>) -> Item {
    let mut parent = item("", label, icon).enabled(!children.is_empty());
    parent.children = children;
    parent
}

impl Item {
    pub(super) fn enabled(mut self, on: bool) -> Self {
        self.row["enabled"] = json!(on);
        self
    }
    pub(super) fn checked(mut self, on: bool) -> Self {
        self.row["checked"] = json!(on);
        self
    }
    pub(super) fn hint(mut self, keys: &str) -> Self {
        self.row["shortcut"] = json!(keys);
        self
    }
}

fn entries(rows: Vec<Item>, picks: &mut Vec<Option<String>>) -> Vec<Value> {
    let mut result = Vec::new();
    for mut item in rows.into_iter().take(128) {
        if picks.len() >= 256 {
            break;
        }
        let id = picks.len();
        picks.push(None);
        if let Some(action) = item.action {
            item.row["id"] = json!(id);
            if !item.children.is_empty() {
                item.row["submenu"] = json!(entries(item.children, picks));
            } else if !action.is_empty() && item.row["enabled"] == true {
                picks[id] = Some(action);
            }
        }
        result.push(item.row);
    }
    result
}

// WebKit paints the whole flyout surface including transparent gutters. The
// parent stays under its anchor when a child opens, even beside a screen edge.
fn inside(cards: MenuCards, x: f64, y: f64) -> bool {
    for (l, t, w, h) in [
        (
            cards.parent_x,
            cards.parent_y,
            cards.parent_w,
            cards.parent_h,
        ),
        (cards.child_x, cards.child_y, cards.child_w, cards.child_h),
        (cards.grand_x, cards.grand_y, cards.grand_w, cards.grand_h),
    ] {
        if w > 0
            && h > 0
            && x >= f64::from(l) - 2.
            && y >= f64::from(t) - 2.
            && x <= f64::from(l.saturating_add(w)) + 2.
            && y <= f64::from(t.saturating_add(h)) + 2.
        {
            return true;
        }
    }
    false
}

impl Browser {
    pub(super) fn menu_list(
        self: &Rc<Self>,
        kind: &'static str,
        rows: Vec<Item>,
        pick: impl Fn(&Rc<Self>, &str) + 'static,
    ) {
        self.menu_with_price(kind, rows, None, pick)
    }

    pub(super) fn menu_with_price(
        self: &Rc<Self>,
        kind: &'static str,
        mut rows: Vec<Item>,
        price: Option<crate::currency::Price>,
        pick: impl Fn(&Rc<Self>, &str) + 'static,
    ) {
        let Some(context) = &self.shared.ui else {
            return;
        };
        if let Some(price) = price {
            if price.currency == crate::currency::target() {
                crate::currency::cycle();
            }
            crate::currency::refresh();
            rows.insert(0, item("convert", "", ""));
        }
        self.close_popup();
        let mut picks = Vec::new();
        let mut msg = json!({"v":1,"t":"menu","kind":kind,"tok":1});
        if kind == "main" {
            let p = &self.shared.profile;
            let meta = profile::ProfileMetadata::load(p);
            let name = p.display_name();
            msg["header"] = json!({"name":name,"caption":if p.is_guest(){"Guest window"}else{"Profile"},
                "avatar":meta.avatar_glyph(&name),"accent": host::css_colour(meta.accent_colour()),"id":0,"action":"Profile settings"});
            picks.push(Some("profiles".to_owned()));
        }
        msg["entries"] = json!(entries(rows, &mut picks));
        let message = move || {
            let Some(price) = price else {
                return msg.to_string();
            };
            let mut changed = msg.clone();
            let entry = &mut changed["entries"][0];
            entry["label"] = json!(crate::currency::label(price));
            entry["currency"] = json!({
                "symbol": crate::currency::SYMBOLS[crate::currency::target()],
                "loading": crate::currency::loading()
            });
            changed.to_string()
        };
        let pop = self.popup_backdrop();
        let (anchor_x, anchor_y) = self
            .pointer()
            .map_or((self.overlay.width(), 0), |(_, _, x, y)| {
                (x as i32, y as i32)
            });
        let bounds = Rc::new(Cell::new(gdk::Rectangle::new(
            0,
            0,
            self.overlay.width().max(320),
            self.overlay.height().max(240),
        )));
        let cards = Rc::new(Cell::new(None));
        pop.connect_get_child_position(glib::clone!(
            #[strong]
            bounds,
            move |_, _| Some(bounds.get())
        ));
        let view=context.view(assets::POPUP_START_URL,glib::clone!(
            #[weak(rename_to=w)] self, #[weak] pop, #[strong] cards,
            move |v,cmd| {
                if w.popup.borrow().as_ref()!=Some(&pop){return}
                match cmd {
                    Command::Ready=>{
                        let mut theme=w.view_state().theme_only();
                        // WebKitGTK composites the flyout gutters over the page. Only the cards are opaque.
                        theme.solid=false;
                        ui::send(v,&[theme.to_json(),message()])
                    }
                    Command::PopupDismiss{tok:1}|Command::Escape=>w.close_popup(),
                    Command::PopupAct{tok:1,id:0,n} if price.is_some()=>{
                        if n==1 { crate::currency::cycle() }
                        ui::send(v,&[message()])
                    }
                    Command::PopupPick{tok:1,id}=>{
                        if let Some(Some(action))=picks.get(id as usize) {
                            w.close_popup();
                            pick(&w,action);
                        }
                    }
                    Command::PopupSize{tok:1,w:width,h:height,cards:layout}=>{
                        let area_w=pop.width().max(1);
                        let area_h=pop.height().max(1);
                        let card_w=layout.map_or(width,|c|c.parent_w) as i32;
                        let card_h=layout.map_or(height,|c|c.parent_h) as i32;
                        let x=(anchor_x-card_w/2).clamp(0,(area_w-card_w).max(0));
                        let y=anchor_y.clamp(0,(area_h-card_h).max(0));
                        cards.set(layout);
                        let rect=gdk::Rectangle::new(x-layout.map_or(0,|c|i32::from(c.parent_x)), y,
                          i32::from(width), if layout.is_some(){area_h-y}else{i32::from(height).min(area_h)});
                        if bounds.replace(rect)!=rect{
                            pop.queue_allocate();
                            if layout.is_some(){
                                ui::send(v,&[json!({"v":1,"t":"room","tok":1,"l":x,"r":(area_w-card_w-x).max(0)}).to_string()]);
                            }
                        }
                    }
                    _=>{}
                }
            }
        ));
        let click = gtk::GestureClick::builder()
            .button(0)
            .propagation_phase(gtk::PropagationPhase::Capture)
            .build();
        click.connect_pressed(glib::clone!(
            #[weak(rename_to=w)]
            self,
            move |gesture, _, x, y| {
                if cards.get().is_some_and(|c| !inside(c, x, y)) {
                    gesture.set_state(gtk::EventSequenceState::Claimed);
                    w.close_popup();
                }
            }
        ));
        view.add_controller(click);
        pop.add_overlay(&view);
        pop.set_clip_overlay(&view, true);
        pop.add_css_class("bowser-menu");
        self.overlay.add_overlay(&pop);
        self.popup.replace(Some(pop));
        view.grab_focus();
    }

    fn history_menu(&self) -> Vec<Item> {
        let m = self.model.borrow();
        let mut rows = vec![
            item("history", "History", "history"),
            item("side-history", "History panel", "sidebar"),
            item("reopen-tab", "Reopen closed tab", "reset").enabled(!m.closed.is_empty()),
        ];
        if !self.private(self.active()) {
            for (i, url) in m.closed.iter().enumerate().rev().take(10) {
                if engine::web_url(url).is_some() {
                    rows.push(item(format!("closed-{i}"), url, "clock"))
                }
            }
        }
        rows
    }

    pub(super) fn closed_menu(self: &Rc<Self>) {
        let rows = self.history_menu();
        if self.shared.ui.is_some() {
            self.menu_list("closed-tabs", rows, Self::menu_action)
        } else {
            self.action("undo")
        }
    }

    fn domain(&self, id: TabId) -> Option<DomainKey> {
        if self.private(id) || self.shared.profile.is_guest() {
            return None;
        }
        engine::web_url(self.model.borrow().tabs.get(id)?.url.as_deref()?)
            .as_ref()
            .and_then(DomainKey::from_url)
    }

    fn group_options(&self, id: TabId) -> Vec<Item> {
        let mode = self
            .domain(id)
            .map(|d| self.shared.groups.borrow().mode(&d));
        let mut rows = self.group_choices(id);
        rows.extend([
            item("group-always", "Always group this site", "")
                .checked(mode == Some(GroupMode::Always))
                .enabled(mode.is_some()),
            item("group-auto", "Group this site automatically", "")
                .checked(mode == Some(GroupMode::Auto))
                .enabled(mode.is_some()),
            item("group-never", "Never group this site", "")
                .checked(mode == Some(GroupMode::Never))
                .enabled(mode.is_some()),
            item("stack-settings", "Stack and workspace settings", "settings"),
        ]);
        rows
    }

    pub(super) fn main_menu(self: &Rc<Self>) {
        let web = engine::web_url(&self.url()).is_some();
        let saved = !self.shared.profile.is_guest();
        let tools = vec![
            item("toggle-notes", "Notes & Tasks…", "notes").enabled(saved),
            self.translate_menu(),
            item("feeds", "Feeds…", "feed"),
            item("command-palette", "Command palette…", "command"),
            item("sessions", "Saved sessions…", "folder").enabled(saved),
            item("calm", "Hide distractions", "eye-off").enabled(web),
            self.capture_menu(),
            item("picture-in-picture", "Picture in picture", "pip").enabled(web),
            item("ocr", "Extract visible text", "file-text").enabled(web),
            item("passwords", "Passwords & autofill", "key").enabled(saved),
            item("extensions", "Extensions", "puzzle"),
            item("shortcuts-cheat-sheet", "Keyboard shortcuts", "keyboard"),
            item("find", "Find in page", "find")
                .hint("Ctrl+F")
                .enabled(web),
            item("open", "Open file…", "file").hint("Ctrl+O"),
            item("save", "Save web archive…", "save")
                .hint("Ctrl+S")
                .enabled(web),
            item("print", "Print…", "print").hint("Ctrl+P").enabled(web),
            item("devtools", "Developer tools", "workspace-code").enabled(web),
        ];
        let mut spaces = self
            .model
            .borrow()
            .spaces
            .all()
            .iter()
            .take(70)
            .map(|space| {
                item(
                    format!("space-{}", space.id().0),
                    &self.workspace_title(space),
                    "workspace",
                )
                .checked(space.id() == self.model.borrow().spaces.active_id())
            })
            .collect::<Vec<_>>();
        spaces.push(item("workspaces", "Manage workspaces…", "workspace-add"));
        let rows = vec![
            item("new-tab", "New tab", "plus"),
            item("new-window", "New window", "window"),
            item("new-private-tab", "New private tab", "private"),
            item("guest", "New private window", "private-window"),
            item("close-private-tabs", "Close all private tabs", "glasses")
                .enabled(!self.model.borrow().private.is_empty()),
            separator(),
            submenu("History", "history", self.history_menu()),
            item("downloads", "Downloads", "download"),
            submenu(
                "Bookmarks",
                "bookmark",
                vec![
                    item("add-bookmark", "Bookmark this page", "star").enabled(saved && web),
                    item("bookmarks-panel", "All bookmarks", "bookmark").enabled(saved),
                    item("bookmark-settings", "Bookmark settings", "settings"),
                ],
            ),
            submenu("Tab groups", "tab-group", self.group_options(self.active())),
            submenu("Workspaces", "workspace", spaces),
            self.app_menu(),
            item("toggle-auto-hide", "Auto-hide interface", "eye-off")
                .checked(self.shared.settings.borrow().frameless),
            item("toggle-split", "Split view", "split-view")
                .checked(self.model.borrow().split.is_some()),
            self.tile_commands(),
            item("toggle-blocker", "Block ads & trackers", "shield")
                .checked(self.shared.settings.borrow().blocker_enabled),
            item("reader", "Reader view", "reader").enabled(web),
            submenu("More tools", "more", tools),
            submenu(
                "Zoom",
                "zoom-in",
                vec![
                    item("zoom-in", "Zoom in", "zoom-in"),
                    item("zoom-out", "Zoom out", "zoom-out"),
                    item("zoom-reset", "Reset zoom", "reset"),
                    item("toggle-fullscreen", "Full screen", "grid"),
                ],
            ),
            separator(),
            item("delete-browsing-data", "Delete browsing data…", "trash"),
            submenu(
                "Customise",
                "customize",
                vec![
                    item("toolbar", "Edit toolbar…", "address-bar"),
                    item("customize", "Customise panels…", "sidebar"),
                    item("layout", "Horizontal or vertical tabs", "tab-switch"),
                ],
            ),
            item("about", "About Bowser", "info"),
            item("settings", "Settings", "gear"),
            item("exit", "Exit", "close").hint("Alt+F4"),
        ];
        self.menu_list("main", rows, Self::menu_action);
    }

    pub(super) fn menu_action(self: &Rc<Self>, id: &str) {
        match id {
            "translate-always" | "translate-never" => {
                self.translate_choice(id == "translate-always")
            }
            "guest" => {
                if !profile::spawn_guest_window() {
                    self.message("Could not open a guest window.")
                }
            }
            _ if id.starts_with("move-space-") => {
                if let Ok(n) = id[11..].parse() {
                    self.move_to_space(self.active(), crate::workspaces::WorkspaceId(n), false);
                }
            }
            "make-group" | "manage-group" | "leave-group" => self.organise_tabs(id),
            _ if id.starts_with("join-") => self.organise_tabs(id),
            "rename-tab" => self.title_prompt(self.active()),
            "hibernate" => self.hibernate(self.active()),
            "keep-awake" => self.keep_awake(self.active()),
            "interval-custom" => self.interval_prompt(self.active()),
            _ if id.starts_with("interval-") => {
                if let Ok(seconds) = id[9..].parse() {
                    self.set_interval(self.active(), seconds)
                }
            }
            "toolbar" => self.dock_panel("toolbar"),
            "app-add" => self.compose(crate::chrome_host::protocol::ComposerMode::AppAdd, None),
            _ if id.starts_with("web-panel-") => {
                if let Ok(n) = id[10..].parse() {
                    self.open_app(n)
                }
            }
            _ if id.starts_with("restore-panel-") => {
                if let Ok(n) = id[14..].parse() {
                    self.restore_app(n)
                }
            }
            "exit" => self.window.close(),
            "about" => self.open_settings(Section::About),
            "bookmark-settings" => self.open_settings(Section::Bookmarks),
            "stack-settings" => self.open_settings(Section::Stacks),
            "group-auto" | "group-always" | "group-never" => {
                if let Some(domain) = self.domain(self.active()) {
                    let mode = match id {
                        "group-auto" => GroupMode::Auto,
                        "group-always" => GroupMode::Always,
                        _ => GroupMode::Never,
                    };
                    self.group_mode(domain, mode);
                }
            }
            _ if id.starts_with("closed-") => {
                let Some(index) = id[7..].parse::<usize>().ok() else {
                    return;
                };
                let url = self
                    .model
                    .borrow()
                    .closed
                    .get(index)
                    .and_then(|url| engine::web_url(url));
                if let Some(url) = url {
                    self.model.borrow_mut().closed.remove(index);
                    self.new_tab(false);
                    self.navigate(url)
                }
            }
            _ if id.starts_with("space-") => {
                if let Ok(index) = id[6..].parse() {
                    self.model
                        .borrow_mut()
                        .switch(crate::workspaces::WorkspaceId(index));
                    self.switch()
                }
            }
            _ => self.dispatch(id),
        }
    }

    pub(super) fn show_tab_menu(self: &Rc<Self>, id: TabId, playing: bool) {
        let Some(tab) = self.model.borrow().tabs.get(id).cloned() else {
            return;
        };
        let muted = self
            .views
            .borrow()
            .get(&id)
            .is_some_and(|view| view.is_muted());
        let mut rows = vec![
            item("new-tab", "New tab", "plus"),
            item("reload", "Reload", "reload"),
            item(
                "pin",
                if tab.pinned { "Unpin tab" } else { "Pin tab" },
                "pin",
            ),
            item(
                "mute",
                if muted { "Unmute tab" } else { "Mute tab" },
                "mute",
            ),
            submenu("Reload every", "timer", self.reload_rows(id))
                .enabled(tab.url.as_deref().and_then(engine::web_url).is_some()),
            item("rename-tab", "Rename tab…", "pencil"),
            self.marker_menu(id),
            item("duplicate", "Duplicate tab", "copy"),
            item("detach", "Move to new window", "window").enabled(self.can_detach(id)),
            item("hibernate", "Hibernate tab", "pause")
                .enabled(!self.private(id) && self.views.borrow().contains_key(&id)),
            item("keep-awake", "Never hibernate", "")
                .enabled(!self.private(id))
                .checked(
                    self.model
                        .borrow()
                        .extra
                        .get(&id)
                        .is_some_and(|e| e.keep_awake),
                ),
            item("toggle-split", "Split view", "split-view"),
            self.tile_commands(),
            submenu("Tab groups", "tab-group", self.group_options(id)),
            item("add-bookmark", "Bookmark this page", "star")
                .enabled(tab.url.as_deref().and_then(engine::web_url).is_some()),
            separator(),
            item("reopen-tab", "Reopen closed tab", "tab-restore"),
            item("close-tab", "Close tab", "tab-close"),
        ];
        if self.shared.settings.borrow().tabs.workspaces && !tab.pinned {
            let m = self.model.borrow();
            let targets = m
                .spaces
                .all()
                .iter()
                .filter(|ws| ws.id() != m.spaces.active_id())
                .map(|ws| item(format!("move-space-{}", ws.id().0), ws.name(), "workspace"))
                .collect::<Vec<_>>();
            if !targets.is_empty() {
                rows.insert(
                    rows.len() - 3,
                    submenu("Move to workspace", "workspace", targets),
                );
            }
        }
        if crate::page_tools::pip_menu_entry(
            playing,
            self.shared.settings.borrow().page_tools.pip_menu,
        ) {
            rows.insert(4, item("picture-in-picture", "Picture in picture", "pip"));
        }
        self.menu_list("tab", rows, move |w, action| {
            if w.model.borrow().tabs.get(id).is_none() {
                return;
            }
            if let Some(marker) = action
                .strip_prefix("mark-")
                .and_then(|s| s.parse().ok())
                .and_then(crate::chrome::tab_card::Marker::from_id)
            {
                return w.mark_tab(id, marker);
            }
            if action == "detach" {
                return w.transfer_tab(id, None);
            }
            if action == "toggle-split"
                && w.active() != id
                && w.tileable(id)
                && w.model.borrow().split.is_none()
            {
                return w.split_with(Some(id));
            }
            if w.active() != id {
                let selected = w.selected.borrow().clone();
                w.select(id);
                if selected.contains(&id) {
                    w.selected.replace(selected);
                }
            }
            if action == "duplicate" {
                if let Ok(url) = Url::parse(&w.url()) {
                    w.follow(id, url, false, true)
                } else {
                    w.new_tab(w.private(id))
                }
            } else {
                w.menu_action(action)
            }
        })
    }
}
