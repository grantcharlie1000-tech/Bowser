//! GTK key events use keysyms. The profile stores the portable command registry's virtual keys.
use super::*;
use crate::{
    commands::{
        self as registry, ResolveContext, Source,
        chains::{self, Chain},
        chord::Chord,
    },
    internal_page::{InternalPage, Section},
    shortcuts::GatedChords,
};

fn virtual_key(key: gdk::Key) -> Option<u32> {
    use gdk::Key as K;
    Some(match key {
        K::BackSpace => 8,
        K::Tab | K::ISO_Left_Tab => 9,
        K::Return | K::KP_Enter => 13,
        K::Escape => 27,
        K::space => 32,
        K::Page_Up => 33,
        K::Page_Down => 34,
        K::End => 35,
        K::Home => 36,
        K::Left => 37,
        K::Up => 38,
        K::Right => 39,
        K::Down => 40,
        K::Print => 44,
        K::Insert => 45,
        K::Delete => 46,
        K::Menu => 93,
        K::KP_Multiply => 106,
        K::KP_Add => 107,
        K::KP_Subtract => 109,
        K::KP_Decimal => 110,
        K::KP_Divide => 111,
        K::semicolon | K::colon => 186,
        K::equal | K::plus => 187,
        K::comma | K::less => 188,
        K::minus | K::underscore => 189,
        K::period | K::greater => 190,
        K::slash | K::question => 191,
        K::grave | K::asciitilde => 192,
        K::bracketleft | K::braceleft => 219,
        K::backslash | K::bar => 220,
        K::bracketright | K::braceright => 221,
        K::apostrophe | K::quotedbl => 222,
        K::Back => 166,
        K::Forward => 167,
        K::Refresh => 168,
        K::Stop => 169,
        K::Search => 170,
        K::HomePage => 172,
        _ => {
            use glib::translate::IntoGlib;
            let raw = key.into_glib();
            if (K::F1.into_glib()..=K::F24.into_glib()).contains(&raw) {
                112 + raw - K::F1.into_glib()
            } else if (K::KP_0.into_glib()..=K::KP_9.into_glib()).contains(&raw) {
                96 + raw - K::KP_0.into_glib()
            } else {
                let ch = key.to_unicode()?;
                if ch.is_ascii_alphanumeric() {
                    ch.to_ascii_uppercase() as u32
                } else {
                    48 + ")!@#$%^&*(".chars().position(|s| s == ch)? as u32
                }
            }
        }
    })
}

impl Browser {
    pub(super) fn command_key(
        self: &Rc<Self>,
        k: gdk::Key,
        ctrl: bool,
        shift: bool,
        alt: bool,
    ) -> Propagation {
        use gdk::Key as K;
        if registry::capturing() {
            if self
                .stack
                .visible_child()
                .and_downcast::<WebView>()
                .is_some_and(|v| {
                    v.uri().as_deref() == Some(crate::chrome_host::assets::SETTINGS_START_URL)
                        && v.has_focus()
                })
            {
                return Propagation::Proceed;
            }
            registry::set_capturing(false);
        }
        if k == K::Escape
            && self
                .popup
                .borrow()
                .as_ref()
                .is_some_and(|p| !p.has_css_class("bowser-menu"))
        {
            self.close_popup();
            return Propagation::Stop;
        }
        let download_shortcut = (ctrl || alt) && self.bubble.upgrade().is_some();
        if self.popup.borrow().is_some() && !self.passive_popup() && !download_shortcut {
            return Propagation::Proceed;
        }
        if k == K::Escape && self.close_focused_panel() {
            return Propagation::Stop;
        }
        if k == K::Escape && self.suggestions_visible() {
            return Propagation::Proceed;
        }
        if k == K::Escape
            && self
                .tiles
                .pickers
                .borrow()
                .values()
                .any(|view| view.has_focus())
        {
            return Propagation::Proceed;
        }
        if k == K::Escape && self.exit_reader() {
            return Propagation::Stop;
        }
        if k == K::F4 && alt {
            self.window.close();
            return Propagation::Stop;
        }
        if let Some(key) = virtual_key(k) {
            let live = registry::live();
            let chord = Chord::new(key, ctrl, shift, alt);
            if let Some(binding) = live.keymap.lookup(chord) {
                let s = self.shared.settings.borrow();
                let gated = GatedChords::new(
                    s.ctrl_shift_c_copy_link,
                    s.ctrl_s_vertical_tabs,
                    s.tab_layout.sidebar_side().is_some(),
                )
                .with_stacked_split(
                    self.model
                        .borrow()
                        .split
                        .is_some_and(|view| view.has_rows()),
                );
                drop(s);
                let parsed = engine::web_url(&self.url());
                let source = if self.view().is_some_and(|v| v.has_focus()) {
                    Source::Page
                } else {
                    Source::Chrome
                };
                let typing = self.editing_text()
                    || self
                        .stack
                        .visible_child()
                        .and_downcast::<WebView>()
                        .is_some_and(|v| v.has_focus())
                    || self.panel_focused();
                let cx = ResolveContext {
                    gated,
                    source,
                    typing,
                    host: parsed.as_ref().and_then(Url::host_str),
                };
                if registry::resolve_in(&live, key, ctrl, shift, alt, &cx).is_some() {
                    if download_shortcut {
                        self.close_popup();
                    }
                    if binding.id == "close-split-pane" && self.model.borrow().split.is_none() {
                        self.window.close();
                    } else {
                        self.dispatch(&binding.id)
                    }
                    return Propagation::Stop;
                }
                if binding.id != "toggle-sidebar" || gated.toggle_sidebar {
                    return Propagation::Proceed;
                }
            }
        }
        // Linux file and page operations outside the portable keymap.
        self.action(match (ctrl, shift, alt, k) {
            (true, false, false, K::o) => "open",
            (true, false, false, K::s) => "save",
            (true, false, false, K::p) => "print",
            (true, false, false, K::f) => "find",
            (true, false, false, K::k) => "address",
            (false, false, true, K::Home) => "home",
            _ => return Propagation::Proceed,
        });
        Propagation::Stop
    }

    pub(super) fn run_chain(self: &Rc<Self>, chain: &Chain) -> Result<(), String> {
        chains::validate(chain, &[], |id| registry::registry::builtin(id).is_some())?;
        let plan = chains::plan(chain);
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            for step in plan {
                glib::timeout_future(Duration::from_millis(step.delay_ms.into())).await;
                let Some(w) = weak.upgrade() else { break };
                if !w.window.is_visible() {
                    break;
                }
                w.dispatch(&step.command);
            }
        });
        Ok(())
    }

    fn shortcut_priority(&self) {
        if self.private(self.active()) || self.shared.profile.is_guest() {
            return;
        }
        let Some(url) = engine::web_url(&self.url()) else {
            return;
        };
        let Some(host) = url.host_str() else { return };
        let mut store = registry::live().store.clone();
        if store.site_prioritised(host) {
            store.remove_site(host);
        } else if let Err(e) = store.add_site(host) {
            return self.message(&e);
        }
        match registry::save_and_install(store) {
            Ok(_) => self.message("Site shortcut priority updated."),
            Err(e) => self.message(&e),
        }
    }

    pub(super) fn shortcut_sheet(self: &Rc<Self>) {
        if self.shared.ui.is_some() {
            return self.palette(true);
        }
        let rows = gtk::Box::new(Vertical, 6);
        rows.add_css_class("panel");
        let live = registry::live();
        for entry in live.store.entries() {
            let keys = live
                .store
                .effective(&entry)
                .iter()
                .filter_map(Chord::format)
                .collect::<Vec<_>>();
            if keys.is_empty() {
                continue;
            }
            let row = gtk::Box::new(Horizontal, 15);
            row.append(
                &gtk::Label::builder()
                    .label(&entry.label)
                    .xalign(0.)
                    .hexpand(true)
                    .build(),
            );
            for text in keys {
                row.append(&gtk::ShortcutLabel::new(
                    &text
                        .replace("Ctrl+", "<Control>")
                        .replace("Alt+", "<Alt>")
                        .replace("Shift+", "<Shift>"),
                ))
            }
            rows.append(&row);
        }
        let dialog = gtk::Window::builder()
            .transient_for(&self.window)
            .modal(true)
            .title("Keyboard shortcuts")
            .default_width(580)
            .default_height(630)
            .destroy_with_parent(true)
            .child(&panels::scroll(&rows))
            .build();
        let escape = gtk::EventControllerKey::new();
        escape.connect_key_pressed(glib::clone!(
            #[weak]
            dialog,
            #[upgrade_or]
            Propagation::Proceed,
            move |_, key, _, _| {
                if key == gdk::Key::Escape {
                    dialog.close();
                    Propagation::Stop
                } else {
                    Propagation::Proceed
                }
            }
        ));
        dialog.add_controller(escape);
        dialog.present();
    }

    pub(super) fn open_settings(self: &Rc<Self>, section: Section) {
        let url = InternalPage::Settings(Some(section)).url();
        let new = !self.url().is_empty() && !self.url().starts_with("bowser://settings");
        self.open_link(url, new);
    }

    pub(super) fn step_workspace(self: &Rc<Self>, steps: i32) {
        let mut m = self.model.borrow_mut();
        let order = m.spaces.all().iter().map(|s| s.id()).collect::<Vec<_>>();
        if let Some(id) =
            crate::stacks::workspace_scroll_target(&order, m.spaces.active_id(), steps)
        {
            m.switch(id);
            drop(m);
            self.switch();
        }
    }

    pub(super) fn workspace_title(&self, space: &crate::workspaces::Workspace) -> String {
        if self.shared.settings.borrow().tabs.workspace_counts {
            format!(
                "{} · {}",
                space.name(),
                crate::stacks::tab_count_label(space.tabs().len())
            )
        } else {
            space.name().to_owned()
        }
    }

    pub(super) fn dispatch(self: &Rc<Self>, id: &str) {
        if let Some(number) = chains::chain_number(id) {
            if let Some(chain) = registry::live()
                .store
                .chains
                .iter()
                .find(|c| c.id == number)
                && let Err(error) = self.run_chain(chain)
            {
                self.message(&error)
            }
            return;
        }
        if matches!(id, "next-tab" | "prev-tab") {
            let mru = self.shared.settings.borrow().ctrl_tab_mru;
            let target = self.model.borrow().cycle(id == "prev-tab", mru);
            if let Some(tab) = target {
                self.select(tab)
            }
            return;
        }
        if id.starts_with("select-") {
            let tabs = self.model.borrow().visible();
            if tabs.is_empty() {
                return;
            }
            let target = match id {
                "select-last-tab" => tabs.len() - 1,
                _ => match id
                    .strip_prefix("select-tab-")
                    .and_then(|n| n.parse::<usize>().ok())
                {
                    Some(n) if n > 0 => n - 1,
                    _ => return,
                },
            };
            if let Some(&id) = tabs.get(target) {
                self.select(id)
            }
            return;
        }
        self.action(match id {
            "new-tab" => "new",
            "new-private-tab" => "private",
            "close-tab" | "close-split-pane" => "close",
            "close-private-tabs" => return self.close_private(),
            "toggle-notes" => "notes",
            "settings" => "settings",
            "passwords" => return self.open_settings(Section::Passwords),
            "profiles" => return self.open_settings(Section::Profile),
            "save-all-session" => return self.save_tabs_prompt(),
            "open-session" if self.shared.ui.is_some() => return self.saved_session_menu(),
            "save-session" | "sessions" | "open-session" => "sessions",
            "add-bookmark" => "bookmark",
            "extensions" => return self.open_settings(Section::Extensions),
            "reload" | "back" | "forward" | "reader" | "calm" | "history" | "downloads"
            | "translate" | "feeds" => id,
            "focus-address-bar" => "address",
            "hard-reload" => "refresh",
            "stop" => "escape",
            "fill-password" => return self.request_fill(),
            "privacy-dashboard" => return self.privacy_dialog(),
            "delete-browsing-data" => return self.open_settings(Section::Privacy),
            "toggle-blocker" | "cycle-blocking-level" => {
                return self.change_setting(|s| {
                    use crate::settings::BlockerLevel as Level;
                    if id == "toggle-blocker" {
                        s.blocker_enabled = !s.blocker_enabled;
                    } else if !s.blocker_enabled {
                        s.blocker_enabled = true;
                        s.blocker_level = Level::Trackers;
                    } else if s.blocker_level == Level::Trackers {
                        s.blocker_level = Level::Ads
                    } else {
                        s.blocker_enabled = false
                    }
                });
            }
            "toggle-split" => "split",
            "focus-split-left" | "focus-split-right" | "focus-split-up" | "focus-split-down" => {
                return self.focus_neighbour(id);
            }
            "tile-grid" | "tile-vertical" | "tile-horizontal" | "untile" | "turn-tiles"
            | "swap-tiles" => return self.tile_command(id),
            id if id.starts_with("capture-") => return self.capture(id),
            "periodic-reload" => {
                return self.menu_list("tab", self.reload_rows(self.active()), Self::menu_action);
            }
            "stop-all-reloads" => return self.stop_timers(),
            "undo-tab-organisation" | "stack-site-tabs" | "stack-tabs-by-site" | "unstack" => {
                return self.organise_tabs(id);
            }
            "picture-in-picture" => return self.toggle_video(),
            "command-palette" => "commands",
            "zoom-in" => "in",
            "zoom-out" => "out",
            "zoom-reset" => "reset",
            "devtools" => "inspect",
            "new-window" => "window",
            "copy-link" => "copy",
            "toggle-sidebar" => {
                return self.change_setting(|s| s.sidebar_collapsed = !s.sidebar_collapsed);
            }
            "toggle-site-shortcuts" => return self.shortcut_priority(),
            "shortcuts-cheat-sheet" => return self.shortcut_sheet(),
            "keyboard-settings" => return self.open_settings(Section::Keyboard),
            "reopen-tab" => "undo",
            "closed-tabs" => return self.closed_menu(),
            "qr-code" => return self.address_dialog(true),
            "toggle-address-bar" => {
                return self.change_setting(|s| s.address.bar_show = !s.address.bar_show);
            }
            "toggle-auto-hide" => return self.change_setting(|s| s.frameless = !s.frameless),
            "note-from-selection" | "note-append-selection" => {
                return self.selection_note(id == "note-append-selection");
            }
            "toggle-fullscreen" => "fullscreen",
            "bookmarks-panel" => "bookmarks",
            "next-workspace" => return self.step_workspace(1),
            "previous-workspace" => return self.step_workspace(-1),
            _ => id,
        });
    }
}
