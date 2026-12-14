//! Native menu and Quick Commands use the same actions and keyboard hints.
use super::*;
use crate::commands::{
    palette::{self, Item},
    store::{ResultType, Store},
};

const MENU: &[(&str, &str, &str)] = &[
    ("Quick Commands", "commands", "Ctrl+Shift+K"),
    ("New private tab", "private", "Ctrl+Shift+P"),
    ("New window", "window", "Ctrl+N"),
    ("Reopen closed tab", "undo", "Ctrl+Shift+T"),
    ("Pin or unpin tab", "pin", ""),
    ("Mute or unmute tab", "mute", ""),
    ("Horizontal or vertical tabs", "layout", ""),
    ("Split or unsplit view", "split", "Ctrl+Shift+\\"),
    ("Workspaces", "workspaces", ""),
    ("Saved sessions", "sessions", ""),
    ("Bookmarks", "bookmarks", "Ctrl+B"),
    ("History", "history", "Ctrl+H"),
    ("History panel", "side-history", ""),
    ("Customize panels", "customize", ""),
    ("Downloads", "downloads", "Ctrl+J"),
    ("Notes", "notes", "Ctrl+Shift+N"),
    ("Find in page", "find", "Ctrl+F"),
    ("Extract visible text", "ocr", "Ctrl+Shift+O"),
    ("Reader view", "reader", "Ctrl+Alt+R"),
    ("Open file", "open", "Ctrl+O"),
    ("Save web archive", "save", "Ctrl+S"),
    ("Print", "print", "Ctrl+P"),
    ("Settings", "settings", "Ctrl+,"),
];

fn row(label: &str, hint: &str) -> gtk::Button {
    let line = gtk::Box::new(Horizontal, 16);
    line.append(
        &gtk::Label::builder()
            .label(label)
            .hexpand(true)
            .xalign(0.0)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .build(),
    );
    line.append(
        &gtk::Label::builder()
            .label(hint)
            .max_width_chars(32)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .css_classes(["dim-label"])
            .build(),
    );
    gtk::Button::builder()
        .child(&line)
        .css_classes(["flat"])
        .build()
}

impl Browser {
    pub(super) fn menu_popover(self: &Rc<Self>) -> gtk::Popover {
        let pop = gtk::Popover::new();
        let items = gtk::Box::new(Vertical, 1);
        for &(label, action, hint) in MENU {
            let cb = self.callback(move |w| w.action(action));
            let button = row(label, hint);
            button.connect_clicked(glib::clone!(
                #[weak]
                pop,
                move |_| {
                    pop.popdown();
                    cb()
                }
            ));
            items.append(&button);
        }
        let list = panels::scroll(&items);
        list.set_min_content_width(292);
        list.set_size_request(320, -1);
        list.set_max_content_height(590);
        list.set_propagate_natural_height(true);
        pop.set_child(Some(&list));
        pop
    }

    pub(super) fn menu(self: &Rc<Self>) -> gtk::MenuButton {
        let pop = self.menu_popover();
        gtk::MenuButton::builder()
            .icon_name("open-menu-symbolic")
            .tooltip_text("Bowser menu")
            .popover(&pop)
            .build()
    }

    fn local_links(&self) -> Vec<Item> {
        let profile = &self.shared.profile;
        if self.private(self.active()) || profile.is_guest() {
            return vec![];
        }
        let bookmarks = productivity::read_bookmarks(&profile.bookmarks_file())
            .into_iter()
            .map(|(title, url, _)| (ResultType::Bookmark, title, url));
        let history = productivity::read_history(&profile.history_file())
            .into_iter()
            .map(|(_, url, title)| (ResultType::History, title, url));
        bookmarks
            .chain(history)
            .take(1500)
            .filter_map(|(kind, label, detail)| {
                let url = engine::web_url(&detail)?;
                Some(Item {
                    kind,
                    label,
                    detail,
                    action: format!("url:{url}"),
                })
            })
            .collect()
    }

    pub(super) fn connect_completion(self: &Rc<Self>) {
        let focus = gtk::EventControllerFocus::new();
        focus.connect_enter(glib::clone!(
            #[weak(rename_to=w)]
            self,
            move |_| {
                if !w.shared.settings.borrow().address.dropdown_while_typing {
                    w.address.set_completion(None::<&gtk::EntryCompletion>);
                    return;
                }
                let links = w.local_links();
                if links.is_empty() {
                    w.address.set_completion(None::<&gtk::EntryCompletion>);
                    return;
                }
                let store = gtk::ListStore::new(&[String::static_type(), String::static_type()]);
                let mut seen = std::collections::HashSet::new();
                for item in links {
                    if seen.insert(item.detail.clone()) {
                        let search = format!("{} {}", item.label, item.detail).to_lowercase();
                        store.insert_with_values(None, &[(0, &item.detail), (1, &search)]);
                    }
                }
                let completion = gtk::EntryCompletion::new();
                completion.set_model(Some(&store));
                completion.set_text_column(0);
                completion.set_minimum_key_length(2);
                completion.set_match_func(move |_, query, iter| {
                    store.get::<String>(iter, 1).contains(query)
                });
                w.address.set_completion(Some(&completion));
            }
        ));
        self.address.add_controller(focus);
    }

    pub(super) fn commands(self: &Rc<Self>) {
        let profile = &self.shared.profile;
        let opts = Store::load(&profile.keybindings_file(), &profile.chains_file()).options;
        let mut items = self.local_links();
        let model = self.model.borrow();
        for tab in model
            .tabs
            .iter()
            .filter(|t| model.private.contains(&t.id) == self.private(self.active()))
        {
            items.push(Item {
                kind: ResultType::Tab,
                label: tab.title.clone(),
                detail: tab.url.clone().unwrap_or_default(),
                action: format!("tab:{}", tab.id.0),
            });
        }
        for space in model.spaces.all() {
            items.push(Item {
                kind: ResultType::Workspace,
                label: space.name().into(),
                detail: "Workspace".into(),
                action: format!("space:{}", space.id().0),
            });
        }
        drop(model);
        for &(label, action, hint) in MENU.iter().skip(1).chain(
            [
                ("New tab", "new", "Ctrl+T"),
                ("Close tab", "close", "Ctrl+W"),
                ("Bookmark this page", "bookmark", "Ctrl+D"),
                ("Zoom in", "in", "Ctrl++"),
                ("Zoom out", "out", "Ctrl+-"),
                ("Reset zoom", "reset", "Ctrl+0"),
                ("Fullscreen", "fullscreen", "F11"),
                ("Developer tools", "inspect", "F12"),
            ]
            .iter(),
        ) {
            items.push(Item {
                kind: ResultType::Command,
                label: label.into(),
                detail: hint.into(),
                action: action.into(),
            });
        }
        let dialog = gtk::Window::builder()
            .transient_for(&self.window)
            .modal(true)
            .destroy_with_parent(true)
            .default_width(630)
            .default_height(480)
            .title("Quick Commands")
            .build();
        let container = gtk::Box::new(Vertical, 8);
        container.add_css_class("panel");
        let search = gtk::SearchEntry::builder()
            .placeholder_text("Search tabs, commands, bookmarks and history")
            .build();
        let results = gtk::Box::new(Vertical, 1);
        container.append(&search);
        container.append(&panels::scroll(&results));
        dialog.set_child(Some(&container));
        let render = glib::clone!(
            #[weak(rename_to=w)]
            self,
            #[weak]
            dialog,
            #[weak]
            results,
            move |entry: &gtk::SearchEntry| {
                clear(&results);
                for item in palette::search(&items, &entry.text(), &opts) {
                    let button = row(&item.label, &item.detail);
                    button.connect_clicked(glib::clone!(
                        #[weak]
                        w,
                        #[weak]
                        dialog,
                        move |_| {
                            dialog.close();
                            let action = item.action.as_str();
                            if let Some(id) =
                                action.strip_prefix("tab:").and_then(|s| s.parse().ok())
                            {
                                w.select(TabId(id));
                            } else if let Some(id) =
                                action.strip_prefix("space:").and_then(|s| s.parse().ok())
                            {
                                w.model
                                    .borrow_mut()
                                    .switch(crate::workspaces::WorkspaceId(id));
                                w.switch();
                            } else if let Some(url) =
                                action.strip_prefix("url:").and_then(engine::web_url)
                            {
                                if opts.palette_open_new_tab {
                                    w.new_tab(false)
                                }
                                w.navigate(url);
                            } else if let Some(text) = action.strip_prefix("copy:") {
                                w.window.clipboard().set_text(text);
                            } else {
                                w.action(action)
                            }
                        }
                    ));
                    results.append(&button);
                }
            }
        );
        render(&search);
        search.connect_changed(render);
        search.connect_activate(move |_| {
            if let Some(first) = results.first_child().and_downcast::<gtk::Button>() {
                first.emit_clicked()
            }
        });
        search.connect_stop_search(glib::clone!(
            #[weak]
            dialog,
            move |_| dialog.close()
        ));
        dialog.present();
        search.grab_focus();
    }
}
