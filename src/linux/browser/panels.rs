use super::*;
use crate::{internal_page::InternalPage, navigation::SearchEngine};

fn title(text: &str) -> gtk::Label {
    gtk::Label::builder()
        .label(text)
        .xalign(0.0)
        .css_classes(["heading"])
        .build()
}

fn choice(text: &str, run: impl Fn() + 'static) -> gtk::Button {
    let label = gtk::Label::builder()
        .label(text)
        .xalign(0.0)
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .max_width_chars(65)
        .build();
    let button = gtk::Button::builder().child(&label).hexpand(true).build();
    button.connect_clicked(move |_| run());
    button
}

pub(super) fn scroll(content: &gtk::Box) -> gtk::ScrolledWindow {
    gtk::ScrolledWindow::builder()
        .child(content)
        .hexpand(true)
        .vexpand(true)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .build()
}

impl Browser {
    pub(super) fn panel(self: &Rc<Self>, page: Option<InternalPage>) -> gtk::ScrolledWindow {
        let content = gtk::Box::new(Vertical, 8);
        content.add_css_class("panel");
        content.set_halign(gtk::Align::Center);
        content.set_size_request(440, -1);
        match page {
            Some(InternalPage::Settings(_)) => self.settings_panel(&content),
            Some(InternalPage::History) => {
                content.append(&title("History"));
                self.links(&content, true, 500);
            }
            Some(InternalPage::Downloads) => {
                content.append(&title("Downloads"));
                let shared = &self.shared;
                content.append(&choice(
                    "Open downloads folder",
                    self.callback(|w| {
                        if let Ok(dir) = w.shared.download_dir() {
                            let _ = gio::AppInfo::launch_default_for_uri(
                                &gio::File::for_path(dir).uri(),
                                None::<&gio::AppLaunchContext>,
                            );
                        }
                    }),
                ));
                content.append(&choice(
                    "Clear finished downloads from this list",
                    self.callback(|w| {
                        w.shared.download_log.borrow_mut().clear_finished();
                        w.shared.update_downloads();
                    }),
                ));
                for d in shared.active_downloads.borrow().iter() {
                    let row = gtk::Box::new(Horizontal, 6);
                    let progress = gtk::ProgressBar::builder()
                        .hexpand(true)
                        .show_text(true)
                        .fraction(d.estimated_progress())
                        .build();
                    d.connect_estimated_progress_notify(glib::clone!(
                        #[weak]
                        progress,
                        move |d| progress.set_fraction(d.estimated_progress())
                    ));
                    row.append(&progress);
                    row.append(&choice(
                        "Cancel",
                        glib::clone!(
                            #[weak]
                            d,
                            move || d.cancel()
                        ),
                    ));
                    d.connect_finished(glib::clone!(
                        #[weak]
                        row,
                        move |_| row.set_visible(false)
                    ));
                    content.append(&row);
                }
                let list = gtk::ListBox::new();
                list.bind_model(Some(&shared.downloads), |object| {
                    let text = object.downcast_ref::<gtk::StringObject>().unwrap().string();
                    gtk::Label::builder()
                        .label(text)
                        .xalign(0.0)
                        .selectable(true)
                        .wrap(true)
                        .max_width_chars(64)
                        .build()
                        .upcast()
                });
                content.append(&list);
            }
            _ => {
                content.set_valign(gtk::Align::Center);
                if self.private(self.active()) {
                    content.append(&title("Private tab"));
                    content.append(&gtk::Label::new(Some(
                        "Close all private tabs to clear their site data.",
                    )));
                } else {
                    content.append(&title(if self.shared.profile.is_guest() {
                        "Guest window"
                    } else {
                        "Bowser"
                    }));
                    for (label, key) in [
                        ("Bookmarks", "bookmarks"),
                        ("History", "history"),
                        ("Workspaces", "workspaces"),
                        ("Settings", "settings"),
                    ] {
                        content.append(&choice(label, self.callback(move |w| w.action(key))));
                    }
                    self.links(&content, false, 6);
                }
            }
        }
        scroll(&content)
    }

    fn links(self: &Rc<Self>, content: &gtk::Box, history: bool, limit: usize) {
        let profile = &self.shared.profile;
        let links: Vec<(String, String)> = if history {
            productivity::read_history(&profile.history_file())
                .into_iter()
                .map(|(_, url, title)| (title, url))
                .collect()
        } else {
            productivity::read_bookmarks(&profile.bookmarks_file())
                .into_iter()
                .map(|(title, url, _)| (title, url))
                .collect()
        };
        let filter = gtk::SearchEntry::builder()
            .placeholder_text("Search by title or address")
            .build();
        if limit > 6 {
            content.append(&filter)
        }
        for (title, url) in links.into_iter().take(limit) {
            let Some(target) = engine::web_url(&url) else {
                continue;
            };
            let row = gtk::Box::new(Horizontal, 4);
            let text = if title.is_empty() {
                url.clone()
            } else {
                format!("{title}   {url}")
            };
            let link = choice(&text, self.callback(move |w| w.navigate(target.clone())));
            link.connect_clicked(|button| {
                if let Some(dialog) = button.root().and_downcast::<gtk::Window>()
                    && dialog.transient_for().is_some()
                {
                    dialog.close()
                }
            });
            row.append(&link);
            if limit > 6 {
                let remove = button("user-trash-symbolic", "Remove");
                let path = if history {
                    profile.history_file()
                } else {
                    profile.bookmarks_file()
                };
                remove.connect_clicked(glib::clone!(
                    #[weak]
                    row,
                    move |_| {
                        let result = if history {
                            productivity::delete_history_entry(&path, &url)
                        } else {
                            productivity::remove_bookmark(&path, &url)
                        };
                        if matches!(result, Ok(true)) {
                            row.unparent()
                        }
                    }
                ));
                row.append(&remove);
                let lower = text.to_lowercase();
                filter.connect_search_changed(glib::clone!(
                    #[weak]
                    row,
                    move |entry| row.set_visible(lower.contains(&entry.text().to_lowercase()))
                ));
            }
            content.append(&row);
        }
    }

    pub(super) fn change_setting(self: &Rc<Self>, edit: impl FnOnce(&mut Settings)) {
        let mut s = self.shared.settings.borrow().clone();
        edit(&mut s);
        let blocker = s.blocker_enabled != self.shared.settings.borrow().blocker_enabled;
        let filter = if blocker {
            match crate::blocker::webkit::compile(self.shared.profile.root(), &s, false) {
                Ok(filter) => filter,
                Err(e) => {
                    self.message(&e);
                    return;
                }
            }
        } else {
            None
        };
        if let Err(e) = settings::save(&self.shared.profile.settings_file(), &s) {
            self.message(&format!("Cannot save settings: {e}"));
            return;
        }
        if blocker {
            self.shared.filters.borrow_mut()[0] = filter;
        }
        self.shared.settings.replace(s);
        for w in self.shared.windows.borrow().iter() {
            w.layout();
            w.sync();
            for (&id, view) in w.views.borrow().iter() {
                if let Some(manager) = view.user_content_manager() {
                    self.shared.configure_content(&manager, w.private(id))
                }
            }
        }
        self.message("Settings saved. Reload open pages to apply content changes.");
    }

    fn settings_panel(self: &Rc<Self>, content: &gtk::Box) {
        content.append(&title("Settings"));
        let settings = self.shared.settings.borrow();
        let engines = SearchEngine::ALL;
        let select = gtk::DropDown::from_strings(&engines.map(|e| e.label()));
        select.set_selected(
            engines
                .iter()
                .position(|e| Some(*e) == settings.search_engine)
                .unwrap_or_default() as u32,
        );
        select.connect_selected_notify(glib::clone!(
            #[weak(rename_to=w)]
            self,
            move |select| {
                w.change_setting(|s| {
                    s.search_engine = engines.get(select.selected() as usize).copied()
                });
            }
        ));
        content.append(
            &gtk::Label::builder()
                .label("Search engine")
                .xalign(0.0)
                .build(),
        );
        content.append(&select);
        let toggle = |text: &str, value: bool, edit: fn(&mut Settings, bool)| {
            let check = gtk::CheckButton::builder()
                .label(text)
                .active(value)
                .build();
            check.connect_toggled(glib::clone!(
                #[weak(rename_to=w)]
                self,
                move |b| w.change_setting(|s| edit(s, b.is_active()))
            ));
            content.append(&check);
        };
        toggle(
            "Vertical tabs",
            settings.tab_layout == settings::TabLayout::Vertical,
            |s, on| {
                s.tab_layout = if on {
                    settings::TabLayout::Vertical
                } else {
                    settings::TabLayout::ToolbarTop
                }
            },
        );
        toggle(
            "Open new tabs next to the active tab",
            settings.new_tab_beside_active,
            |s, on| s.new_tab_beside_active = on,
        );
        toggle(
            "Block ads and trackers",
            settings.blocker_enabled,
            |s, on| s.blocker_enabled = on,
        );
        toggle("Spoiler protection", settings.spoiler.enabled, |s, on| {
            s.spoiler.enabled = on
        });
        toggle(
            "Ask where to save downloads",
            settings.ask_download_location,
            |s, on| s.ask_download_location = on,
        );
        let history = gtk::CheckButton::builder()
            .label("Remember browsing history")
            .active(self.shared.profile.history_enabled())
            .build();
        history.connect_toggled(glib::clone!(
            #[weak(rename_to=w)]
            self,
            move |b| {
                if let Err(e) = w.shared.profile.set_history_enabled(b.is_active()) {
                    w.message(&e.to_string())
                }
            }
        ));
        content.append(&history);
        content.append(&choice(
            "Clear history, cookies and website data…",
            self.callback(|w| {
                let dialog = gtk::MessageDialog::builder()
                    .transient_for(&w.window)
                    .modal(true)
                    .text("Clear this profile’s browsing history, cookies and website data?")
                    .secondary_text("This signs you out of websites.")
                    .buttons(gtk::ButtonsType::OkCancel)
                    .build();
                dialog.connect_response(glib::clone!(
                    #[weak]
                    w,
                    move |dialog, response| {
                        dialog.close();
                        if response != gtk::ResponseType::Ok {
                            return;
                        }
                        w.shared
                            .history_generation
                            .set(w.shared.history_generation.get() + 1);
                        if let Err(e) =
                            productivity::clear_history(&w.shared.profile.history_file())
                        {
                            w.message(&e.to_string());
                            return;
                        }
                        if let Some(data) = w.shared.network.website_data_manager() {
                            let status: glib::SendWeakRef<gtk::Label> = w.status.downgrade().into();
                            data.clear(
                                webkit6::WebsiteDataTypes::all(),
                                glib::TimeSpan::from_seconds(0),
                                None::<&gio::Cancellable>,
                                move |result| {
                                    if let Some(label) = status.upgrade() {
                                        label.set_label(if result.is_ok() {
                                            "Browsing data cleared"
                                        } else {
                                            "Could not clear all website data"
                                        });
                                        label.set_visible(true);
                                    }
                                },
                            );
                        }
                    }
                ));
                dialog.present();
            }),
        ));
        if !self.shared.profile.is_guest() {
            content.append(&title("Profiles"));
            let root = profile::app_data_dir().unwrap();
            for id in profile::list(&root) {
                let Ok(p) = Profile::for_listed_name(&root, &id) else {
                    continue;
                };
                let b = choice(
                    &p.display_name(),
                    self.callback(move |w| {
                        if !profile::spawn_window(&p) {
                            w.message("Cannot open profile")
                        }
                    }),
                );
                b.set_sensitive(!self.shared.profile.is_listed_as(&id));
                content.append(&b);
            }
            let entry = gtk::Entry::builder()
                .placeholder_text("New profile name, then Enter")
                .build();
            entry.connect_activate(glib::clone!(
                #[weak(rename_to=w)]
                self,
                move |entry| {
                    match profile::create_with_display_name(&root, &entry.text()) {
                        Ok(p) => {
                            profile::spawn_window(&p);
                            entry.set_text("");
                        }
                        Err(e) => w.message(&e.to_string()),
                    }
                }
            ));
            content.append(&entry);
            content.append(&choice(
                "Open guest window",
                self.callback(|w| {
                    if !profile::spawn_guest_window() {
                        w.message("Cannot open a guest window")
                    }
                }),
            ));
        }
        content.append(&gtk::Label::new(Some(concat!(
            "Bowser ",
            env!("CARGO_PKG_VERSION"),
            " · WebKitGTK"
        ))));
    }

    pub(super) fn library(self: &Rc<Self>, key: &str) {
        let dialog = gtk::Window::builder()
            .transient_for(&self.window)
            .destroy_with_parent(true)
            .default_width(560)
            .default_height(520)
            .title("Bowser")
            .build();
        let box_ = gtk::Box::new(Vertical, 6);
        box_.add_css_class("panel");
        dialog.set_child(Some(&scroll(&box_)));
        let entry = gtk::Entry::new();
        let profile = &self.shared.profile;
        match key {
            "workspaces" => {
                box_.append(&title("Workspaces"));
                for space in self.model.borrow().spaces.all() {
                    let id = space.id();
                    let cb = self.callback(move |w| {
                        w.model.borrow_mut().switch(id);
                        w.switch()
                    });
                    box_.append(&choice(
                        space.name(),
                        glib::clone!(
                            #[weak]
                            dialog,
                            move || {
                                cb();
                                dialog.close()
                            }
                        ),
                    ));
                }
                entry.set_placeholder_text(Some("New workspace name, then Enter"));
                entry.connect_activate(glib::clone!(
                    #[weak(rename_to=w)]
                    self,
                    #[weak]
                    dialog,
                    move |entry| {
                        let added = w.model.borrow_mut().new_space(&entry.text()).is_some();
                        if added {
                            dialog.close();
                            w.switch()
                        } else {
                            entry.set_placeholder_text(Some("Choose a unique workspace name"));
                            entry.set_text("")
                        }
                    }
                ));
                box_.append(&entry);
            }
            "sessions" => {
                box_.append(&title("Saved sessions"));
                let path = profile.saved_sessions_file();
                for saved in productivity::read_sessions(&path) {
                    let cb = self.callback(move |w| {
                        w.launch(
                            saved
                                .urls
                                .iter()
                                .filter_map(|url| engine::web_url(url))
                                .collect(),
                        )
                    });
                    box_.append(&choice(
                        &saved.name,
                        glib::clone!(
                            #[weak]
                            dialog,
                            move || {
                                cb();
                                dialog.close()
                            }
                        ),
                    ));
                }
                entry.set_placeholder_text(Some("Save open tabs under a name, then Enter"));
                entry.connect_activate(glib::clone!(
                    #[weak(rename_to=w)]
                    self,
                    #[weak]
                    dialog,
                    move |entry| {
                        let snapshot = w.model.borrow().snapshot().0;
                        let urls = snapshot
                            .tabs
                            .into_iter()
                            .filter(|t| engine::web_url(&t.url).is_some())
                            .map(|t| t.url)
                            .collect::<Vec<_>>();
                        let name = entry.text().trim().to_owned();
                        if urls.is_empty() || name.is_empty() {
                            return;
                        }
                        let saved = productivity::SavedSession {
                            name,
                            urls,
                            active: snapshot.active,
                        };
                        if let Err(e) = productivity::save_session(&path, saved) {
                            w.message(&e.to_string())
                        }
                        dialog.close();
                    }
                ));
                box_.append(&entry);
            }
            "notes" => {
                box_.append(&title("Notes"));
                let path = profile.notes_file();
                let notes = productivity::read_note_list(&path);
                let text = gtk::TextView::builder()
                    .height_request(150)
                    .wrap_mode(gtk::WrapMode::WordChar)
                    .build();
                let selected = Rc::new(Cell::new(None));
                for note in &notes {
                    let note = note.clone();
                    box_.append(&choice(
                        &note.title.clone(),
                        glib::clone!(
                            #[strong]
                            selected,
                            #[weak]
                            text,
                            #[weak]
                            entry,
                            move || {
                                selected.set(Some(note.id));
                                entry.set_text(&note.title);
                                text.buffer().set_text(&note.body);
                            }
                        ),
                    ));
                }
                entry.set_placeholder_text(Some("Note title"));
                box_.append(&entry);
                box_.append(&text);
                box_.append(&choice(
                    "Save note",
                    glib::clone!(
                        #[weak(rename_to=w)]
                        self,
                        #[weak]
                        dialog,
                        move || {
                            let title = entry.text().to_string();
                            if title.trim().is_empty() {
                                return;
                            }
                            let buffer = text.buffer();
                            let (start, end) = buffer.bounds();
                            let body = buffer.text(&start, &end, false).to_string();
                            let result = if let Some(id) = selected.get() {
                                productivity::edit_note(&path, id, title, body).map(|_| ())
                            } else {
                                productivity::add_note(
                                    &path,
                                    productivity::Note {
                                        id: glib::real_time() as u64,
                                        title,
                                        body,
                                    },
                                )
                            };
                            if let Err(e) = result {
                                w.message(&e.to_string())
                            }
                            dialog.close();
                        }
                    ),
                ));
            }
            _ => {
                box_.append(&title("Bookmarks"));
                self.links(&box_, false, 1000)
            }
        }
        dialog.present();
    }
}
