//! Bowser menus, command palette and keyboard reference.
use super::*;
use crate::commands::{
    behaviour::{self, LinkOpen, NotePick},
    palette::{self, Item},
    store::ResultType,
};

use crate::{
    chrome_host::{self as host, assets, command_palette as model, protocol::Command},
    commands as registry,
    linux::ui,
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

    fn command_data(&self, live: &registry::Live) -> model::PaletteData {
        let profile = &self.shared.profile;
        let private = self.private(self.active());
        let m = self.model.borrow();
        let mut data = model::PaletteData {
            tabs: m
                .tabs
                .iter()
                .filter(|t| m.private.contains(&t.id) == private)
                .map(|t| (t.id.0, t.title.clone(), t.url.clone().unwrap_or_default()))
                .collect(),
            workspaces: m
                .spaces
                .all()
                .iter()
                .map(|space| {
                    (
                        space.id().0,
                        space.name().to_owned(),
                        space
                            .tabs()
                            .iter()
                            .filter(|id| m.private.contains(id) == private)
                            .count(),
                    )
                })
                .collect(),
            commands: registry::palette_commands(live),
            ..Default::default()
        };
        if !private && !profile.is_guest() {
            data.closed = m
                .closed
                .iter()
                .rev()
                .map(|url| (String::new(), url.clone()))
                .collect();
            data.bookmarks = productivity::read_bookmarks(&profile.bookmarks_file());
            let extras = crate::bookmark_extras::Extras::load(profile.root());
            for mark in self.shared.bookmarks.borrow().items() {
                if let crate::bookmarks::BookmarkKind::Link { url, .. } = &mark.kind {
                    let nick = extras.nickname(mark.id);
                    if !nick.is_empty() {
                        data.nicknames.push((url.clone(), nick.to_owned()));
                    }
                }
            }
            if profile.history_enabled() {
                data.history = productivity::read_history(&profile.history_file());
            }
            data.notes = productivity::read_note_list(&profile.notes_file())
                .into_iter()
                .map(|n| (n.id, n.title, n.body))
                .collect();
        }
        data
    }

    fn run_result(self: &Rc<Self>, action: &str) {
        let live = registry::live();
        let options = &live.store.options;
        if let Some(id) = action.strip_prefix("tab:").and_then(|s| s.parse().ok()) {
            self.select(TabId(id))
        } else if let Some(id) = action
            .strip_prefix("workspace:")
            .and_then(|s| s.parse().ok())
        {
            self.model
                .borrow_mut()
                .switch(crate::workspaces::WorkspaceId(id));
            self.switch();
        } else if let Some(url) = action
            .strip_prefix("url:")
            .or_else(|| action.strip_prefix("reopen:"))
            .and_then(engine::web_url)
        {
            self.open_link(
                url,
                behaviour::link_open(options, action) == Some(LinkOpen::NewTab),
            );
        } else if let Some(id) = action
            .strip_prefix("note:")
            .and_then(|s| s.parse::<u64>().ok())
        {
            if behaviour::note_pick(options) == NotePick::OpenPanel {
                self.action("notes");
            } else if let Ok(book) = self.book()
                && let Some(n) = book.notes.iter().find(|n| n.id == id)
            {
                let text = if n.title.trim().is_empty() {
                    n.body.clone()
                } else {
                    format!("{}\n{}", n.title, n.body)
                };
                self.window.clipboard().set_text(text.trim_end());
            }
        } else if let Some(text) = action.strip_prefix("copy:") {
            self.window.clipboard().set_text(text)
        } else {
            self.dispatch(action);
        }
    }

    pub(super) fn commands(self: &Rc<Self>) {
        let live = registry::live();
        if self.shared.ui.is_some() {
            return self.palette(false);
        }
        let items = self.command_data(&live).items();
        let opts = live.store.options.clone();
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
                            w.run_result(&item.action);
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

// The page owns the last query while the user has "keep" on. Never reuse the
// document in a private tab, or let an earlier pick address a different list.
#[derive(Default)]
pub(super) struct Palette {
    cached: RefCell<Option<WebView>>,
    token: Cell<u32>,
    pending: RefCell<Option<Request>>,
}
struct Request {
    json: String,
    actions: Vec<String>,
    keep: bool,
}

impl Palette {
    pub(super) fn close(&self) {
        if let Some(req) = self.pending.take()
            && !req.keep
        {
            self.cached.take();
        }
    }
}

impl Browser {
    pub(super) fn palette(self: &Rc<Self>, sheet: bool) {
        let Some(context) = &self.shared.ui else {
            return;
        };
        self.close_popup();
        let live = registry::live();
        let mut options = live.store.options.clone();
        options.palette_keep_last &=
            !self.private(self.active()) && !self.shared.profile.is_guest();
        let rows = if sheet {
            model::shortcuts_items(&live)
        } else {
            model::html_items_with_favicons(
                &self.command_data(&live),
                &options,
                |id| self.icons.borrow().get(&TabId(id)).cloned(),
                |host| {
                    if self.private(self.active()) {
                        None
                    } else {
                        crate::favicon::load_favicon_bytes(host).ok().flatten()
                    }
                },
            )
        };
        let token = self.palette.token.get().wrapping_add(1);
        self.palette.token.set(token);
        let json = host::json::Json::object(|out| {
            out.int("v", 1);
            out.uint("tok", token.into());
            out.string("kind", "palette");
            out.string("t", "palette");
            if sheet {
                model::write_shortcuts(out, &rows, options.shortcuts_enabled);
            } else {
                model::write_palette(out, &rows, &options);
            }
        });
        let actions = if sheet {
            vec![]
        } else {
            rows.into_iter().map(|item| item.action).collect()
        };
        let keep = options.palette_keep_last;
        self.palette.pending.replace(Some(Request {
            json,
            actions,
            keep,
        }));
        let pop = self.popup_backdrop();
        if !keep {
            self.palette.cached.take();
        }
        let previous = self.palette.cached.take();
        let loaded = previous.is_some();
        let view = previous.unwrap_or_else(|| {
            context.view(
                assets::POPUP_START_URL,
                glib::clone!(
                    #[weak(rename_to=w)]
                    self,
                    move |view, cmd| {
                        if !w
                            .popup
                            .borrow()
                            .as_ref()
                            .is_some_and(|pop| view.parent().as_ref() == Some(pop.upcast_ref()))
                        {
                            return;
                        }
                        let current = w.palette.token.get();
                        match cmd {
                            Command::Ready => w.send_palette(view),
                            Command::PopupSize {
                                tok,
                                w: width,
                                h: height,
                                ..
                            } if tok == current => {
                                w.position_popup(
                                    view,
                                    (w.overlay.width() - i32::from(width)) / 2,
                                    w.overlay.height() / 20,
                                    i32::from(width),
                                    i32::from(height),
                                );
                            }
                            Command::PopupDismiss { tok } if tok == current => w.close_popup(),
                            Command::PopupPick { tok, id } if tok == current => {
                                let picked = w
                                    .palette
                                    .pending
                                    .borrow()
                                    .as_ref()
                                    .and_then(|p| p.actions.get(id as usize))
                                    .cloned();
                                if let Some(action) = picked {
                                    w.close_popup();
                                    w.run_result(&action);
                                }
                            }
                            _ => {}
                        }
                    }
                ),
            )
        });
        self.show_popup(
            pop,
            &view,
            (self.overlay.width() - 560) / 2,
            self.overlay.height() / 20,
            560,
            400,
        );
        if loaded {
            self.send_palette(&view);
        }
    }

    fn send_palette(&self, view: &WebView) {
        if let Some(req) = self.palette.pending.borrow().as_ref() {
            if req.keep {
                self.palette.cached.replace(Some(view.clone()));
            }
            ui::send(
                view,
                &[self.view_state().theme_only().to_json(), req.json.clone()],
            );
        }
    }
}
