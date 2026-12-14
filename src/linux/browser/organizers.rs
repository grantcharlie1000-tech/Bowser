//! The notes book, tasks and saved sessions use the same wire and files on both desktops.
use super::*;
use crate::{
    chrome_host::{
        assets,
        panels::{
            notes::{self, Edit},
            sessions,
        },
        protocol::{Command, PanelFields, PanelType},
    },
    linux::ui,
    notes_book::{self, Book, FileKind, Scope},
    productivity::{self as data, SavedSession},
};
use std::io::{self, Read};

fn clock() -> (u64, u64) {
    let us = glib::real_time() as u64;
    (us / 1_000_000, us)
}

fn read_text(path: &Path, max: u64) -> io::Result<String> {
    let mut text = String::new();
    let file = std::fs::File::open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::other("Select a regular file."));
    }
    file.take(max + 1).read_to_string(&mut text)?;
    if text.len() as u64 > max {
        return Err(io::Error::other("This file is too large."));
    }
    Ok(text)
}
fn read_existing(path: &Path) -> io::Result<String> {
    match read_text(path, data::MAX_NOTES_BYTES as u64) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(String::new()),
        r => r,
    }
}

impl Browser {
    pub(super) fn panel_dialog(
        self: &Rc<Self>,
        uri: &'static str,
        title: &str,
        size: (i32, i32),
        kind: PanelType,
        handle: impl Fn(&Rc<Self>, &gtk::Window, &WebView, Option<PanelFields>) + 'static,
    ) {
        let Some(context) = &self.shared.ui else {
            return;
        };
        let view = context.view(
            uri,
            glib::clone!(
                #[weak(rename_to=w)]
                self,
                move |v, cmd| {
                    let Some(dialog) = v.root().and_downcast::<gtk::Window>() else {
                        return;
                    };
                    match cmd {
                        Command::Ready => {
                            ui::send(v, &[w.view_state().theme_only().to_json()]);
                            handle(&w, &dialog, v, None)
                        }
                        Command::Panel {
                            kind: PanelType::Panel,
                            f,
                        } if f.a == "dismiss" => w.dismiss_panel(&dialog),
                        Command::Panel { kind: k, f } if k == kind => {
                            handle(&w, &dialog, v, Some(f))
                        }
                        Command::Escape => w.dismiss_panel(&dialog),
                        _ => {}
                    }
                }
            ),
        );
        self.present_dialog(title, size, &view);
    }

    pub(super) fn organizer(self: &Rc<Self>, notes: bool) {
        if notes {
            self.panel_dialog(
                assets::NOTES_DIALOG_START_URL,
                "Notes",
                (760, 600),
                PanelType::Notes,
                |w, d, v, f| {
                    if let Err(e) = w.note_action(d, v, f) {
                        w.dialog_error(d, &e)
                    }
                },
            )
        } else {
            self.panel_dialog(
                assets::SESSIONS_DIALOG_START_URL,
                "Saved sessions",
                (600, 570),
                PanelType::Sessions,
                |w, d, v, f| {
                    if let Err(e) = w.session_action(d, v, f) {
                        w.dialog_error(d, &e)
                    }
                },
            )
        }
    }
    pub(super) fn dialog_error(&self, parent: &gtk::Window, text: &str) {
        let error = gtk::MessageDialog::builder()
            .transient_for(parent)
            .modal(true)
            .destroy_with_parent(true)
            .text(text)
            .buttons(gtk::ButtonsType::Close)
            .build();
        error.connect_response(|d, _| d.close());
        error.present();
    }

    fn session_links(&self, selected: bool) -> (Vec<String>, usize) {
        let model = self.model.borrow();
        let picked = self.selected.borrow();
        let mut urls = vec![];
        let mut active = 0;
        for t in model.tabs.iter() {
            if model.private.contains(&t.id) || selected && !picked.contains(&t.id) {
                continue;
            }
            if let Some(url) = t
                .url
                .as_deref()
                .and_then(engine::web_url)
                .as_ref()
                .and_then(session::persistable_url)
            {
                if t.id == model.tabs.active() {
                    active = urls.len()
                }
                urls.push(url);
            }
        }
        (urls, active)
    }

    fn save_session(&self, name: String, urls: Vec<String>, active: usize) -> Result<(), String> {
        if urls.is_empty() {
            return Err("Open a regular web page first.".into());
        }
        if name.is_empty() || name.chars().any(char::is_control) {
            return Err("Enter a session name.".into());
        }
        data::save_session(
            &self.shared.profile.saved_sessions_file(),
            SavedSession { name, urls, active },
        )
        .map_err(|e| e.to_string())
    }

    pub(super) fn save_tabs_prompt(self: &Rc<Self>) {
        if !data::profile_allows_productivity(&self.shared.profile) {
            return self.message("A guest window does not keep sessions.");
        }
        self.prompt_text(
            "Save tabs as session",
            "",
            sessions::MAX_NAME_CHARS as i32,
            |w, name| {
                let (urls, active) = w.session_links(false);
                if let Err(e) = w.save_session(name.to_owned(), urls, active) {
                    w.dialog_error(w.window.upcast_ref(), &e);
                }
            },
        );
    }

    pub(super) fn saved_session_menu(self: &Rc<Self>) {
        if !data::profile_allows_productivity(&self.shared.profile) {
            return self.message("A guest window does not keep sessions.");
        }
        let path = self.shared.profile.saved_sessions_file();
        let saved = data::read_sessions(&path);
        let mut rows: Vec<_> = saved
            .iter()
            .enumerate()
            .map(|(i, session)| {
                let label = format!("{} ({})", session.name, session.urls.len());
                menu::item(i.to_string(), &label, "folder")
            })
            .collect();
        if rows.is_empty() {
            rows.push(menu::item("", "No saved sessions", "folder").enabled(false));
        }
        self.menu_list("sessions", rows, move |w, index| {
            let Some(pick) = index.parse::<usize>().ok().and_then(|i| saved.get(i)) else {
                return;
            };
            if data::read_sessions(&path).contains(pick) {
                w.open_session(pick, false);
            } else {
                w.message("This session has changed.");
            }
        });
    }

    fn session_action(
        self: &Rc<Self>,
        dialog: &gtk::Window,
        view: &WebView,
        f: Option<PanelFields>,
    ) -> Result<(), String> {
        let p = &self.shared.profile;
        let file = p.saved_sessions_file();
        let allowed = data::profile_allows_productivity(p);
        let (urls, active) = self.session_links(false);
        let (selection, sel_active) = self.session_links(true);
        let count = urls.len();
        let sel = selection.len();
        if allowed && let Some(action) = f.as_ref().and_then(sessions::map_command) {
            match action {
                sessions::Action::Save { name, selected } => {
                    let (urls, active) = if selected {
                        (selection, sel_active)
                    } else {
                        (urls, active)
                    };
                    self.save_session(name, urls, active)?;
                }
                sessions::Action::Open { name, replace } => {
                    let saved = data::read_sessions(&file)
                        .into_iter()
                        .find(|s| s.name == name)
                        .ok_or("This session has changed.")?;
                    self.dismiss_panel(dialog);
                    if replace {
                        self.confirm(
                            "Replace the open regular tabs with this saved session?",
                            "Replace",
                            move |w| w.open_session(&saved, true),
                        )
                    } else {
                        self.open_session(&saved, false)
                    }
                    return Ok(());
                }
                sessions::Action::Delete { name } => {
                    data::delete_session(&file, &name).map_err(|e| e.to_string())?;
                }
            }
        }
        let saved = if allowed {
            data::read_sessions(&file)
        } else {
            vec![]
        };
        ui::send(
            view,
            &[sessions::snapshot_json(allowed, count, sel, &saved)],
        );
        Ok(())
    }

    fn open_session(self: &Rc<Self>, saved: &SavedSession, replace: bool) {
        let urls = saved
            .urls
            .iter()
            .filter_map(|u| engine::web_url(u))
            .collect::<Vec<_>>();
        if urls.is_empty() {
            return;
        }
        self.unsplit();
        let mut model = self.model.borrow_mut();
        let old = model
            .tabs
            .iter()
            .filter(|t| replace && !model.private.contains(&t.id))
            .map(|t| t.id)
            .collect::<Vec<_>>();
        let mut ids = vec![];
        for url in urls {
            let id = model.add(false, false);
            model.tabs.set_url(id, Some(url.as_str()));
            ids.push(id);
        }
        for &id in &old {
            model.close(id)
        }
        model.select(ids[saved.active.min(ids.len() - 1)]);
        drop(model);
        for id in old {
            self.remove_view(id)
        }
        self.switch()
    }

    pub(super) fn book(&self) -> Result<Book, String> {
        let path = self.shared.profile.notes_file();
        let body = read_existing(&path).map_err(|e| e.to_string())?;
        let meta =
            read_existing(&path.with_file_name("notes-meta.txt")).map_err(|e| e.to_string())?;
        Ok(Book::from_parts(data::parse_notes(&body), &meta))
    }

    pub(super) fn save_book(&self, book: &Book) -> Result<(), String> {
        let path = self.shared.profile.notes_file();
        data::write_note_list(&path, &book.notes)
            .and_then(|()| {
                data::atomic_write(
                    &path.with_file_name("notes-meta.txt"),
                    book.meta_text().as_bytes(),
                )
            })
            .map_err(|e| e.to_string())
    }

    fn note_action(
        self: &Rc<Self>,
        dialog: &gtk::Window,
        view: &WebView,
        f: Option<PanelFields>,
    ) -> Result<(), String> {
        let mut book = self.book()?;
        let path = self.shared.profile.tasks_file();
        let mut tasks = data::read_tasks_for_change(&path).map_err(|e| e.to_string())?;
        if let Some(f) = f {
            match notes::edit(&mut book, &mut tasks, f, clock())? {
                Edit::Book => self.save_book(&book)?,
                Edit::Tasks => data::write_tasks(&path, &tasks).map_err(|e| e.to_string())?,
                Edit::Import => self.notes_file(dialog, view, None),
                Edit::Export(scope, kind) => self.notes_file(dialog, view, Some((scope, kind))),
                Edit::Ignore => return Ok(()),
            }
        }
        ui::send(
            view,
            &[notes::snapshot(&book, &tasks).ok_or("Notes are too large to display.")?],
        );
        Ok(())
    }

    fn notes_file(
        self: &Rc<Self>,
        parent: &gtk::Window,
        view: &WebView,
        export: Option<(Scope, FileKind)>,
    ) {
        let action = if export.is_some() {
            gtk::FileChooserAction::Save
        } else {
            gtk::FileChooserAction::Open
        };
        let chooser = gtk::FileChooserNative::new(
            Some(if export.is_some() {
                "Export notes"
            } else {
                "Import notes"
            }),
            Some(parent),
            action,
            None,
            Some("Cancel"),
        );
        if let Some((_, kind)) = export {
            chooser.set_current_name(&format!("Notes.{}", kind.extension()))
        }
        let filter = gtk::FileFilter::new();
        filter.set_name(Some("Markdown and plain text"));
        for ext in ["*.md", "*.markdown", "*.txt"] {
            filter.add_pattern(ext)
        }
        chooser.add_filter(&filter);
        glib::spawn_future_local(glib::clone!(
            #[weak(rename_to=w)]
            self,
            #[weak]
            parent,
            #[weak]
            view,
            async move {
                if chooser.run_future().await != gtk::ResponseType::Accept {
                    return;
                }
                let Some(path) = chooser.file().and_then(|f| f.path()) else {
                    return;
                };
                if let Err(e) = w
                    .use_notes_file(&path, export)
                    .and_then(|()| w.note_action(&parent, &view, None))
                {
                    w.dialog_error(&parent, &e)
                }
            }
        ));
    }

    fn use_notes_file(&self, path: &Path, export: Option<(Scope, FileKind)>) -> Result<(), String> {
        let mut book = self.book()?;
        if let Some((scope, kind)) = export {
            let kind = FileKind::of_path(path).unwrap_or(kind);
            let contents = book.export(scope, kind);
            return data::atomic_write(path, contents.as_bytes()).map_err(|e| e.to_string());
        }
        let kind = FileKind::of_path(path).ok_or("Choose a Markdown or text file.")?;
        let text = read_text(path, notes_book::MAX_IMPORT_BYTES).map_err(|e| e.to_string())?;
        let name = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("Imported note");
        let (seconds, micros) = clock();
        let (n, skipped) =
            book.import(notes_book::parse_import(&text, kind, name), seconds, micros);
        self.save_book(&book)?;
        if skipped > 0 {
            self.message(&format!(
                "{n} notes imported. {skipped} exceeded the note limit."
            ))
        }
        Ok(())
    }
}

impl Browser {
    pub(super) fn selection_note(self: &Rc<Self>, append: bool) {
        let Some(view) = self.view() else { return };
        let id = self.active();
        let url = self.url();
        glib::spawn_future_local(glib::clone!(
            #[weak(rename_to=w)]
            self,
            async move {
                let text = view
                    .evaluate_javascript_future(
                        "String(getSelection()||'').slice(0,16384)",
                        Some("org.bowser.selection"),
                        None,
                    )
                    .await
                    .ok()
                    .map(|v| v.to_str().to_string())
                    .unwrap_or_default();
                if id != w.active() || w.url() != url || w.view().as_ref() != Some(&view) {
                    return;
                }
                if text.trim().is_empty() {
                    if append {
                        w.message("Select text on a page first.")
                    } else {
                        w.extract_text()
                    }
                    return;
                }
                let mut book = match w.book() {
                    Ok(b) => b,
                    Err(e) => return w.message(&e),
                };
                let (title, body) =
                    notes_book::from_selection(&text, &view.title().unwrap_or_default());
                let (secs, us) = clock();
                if append && !book.notes.is_empty() {
                    let pop = gtk::Popover::new();
                    let list = gtk::Box::new(Vertical, 2);
                    for note in book.ordered(book.sort) {
                        let note_id = note.id;
                        let button = gtk::Button::with_label(&note.title);
                        button.connect_clicked(glib::clone!(
                            #[weak]
                            w,
                            #[weak]
                            pop,
                            #[strong]
                            text,
                            move |_| {
                                pop.popdown();
                                let result = w.book().and_then(|mut b| {
                                    b.append(note_id, &text).map_err(|e| e.to_string())?;
                                    w.save_book(&b)
                                });
                                if let Err(e) = result {
                                    w.message(&e)
                                } else {
                                    w.message("Selection added to note.")
                                }
                            }
                        ));
                        list.append(&button);
                    }
                    let scroll = panels::scroll(&list);
                    scroll.set_size_request(300, 260);
                    pop.set_child(Some(&scroll));
                    w.popover(&pop);
                } else {
                    let source = if w.private(id) { "" } else { &url };
                    let result = book
                        .add(&title, &body, source, 0, secs, us)
                        .map_err(|e| e.to_string())
                        .and_then(|_| w.save_book(&book));
                    if let Err(e) = result {
                        w.message(&e)
                    } else {
                        w.message("Selection saved to Notes.")
                    }
                }
            }
        ));
    }
}
