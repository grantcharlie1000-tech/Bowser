use super::*;
use crate::{
    bookmark_extras::{self, Extras, metadata},
    bookmarks::BookmarkStore,
    chrome_host::address_page::{self, BookmarkDialog, DialogAction, DialogPage},
};

impl Browser {
    pub(in crate::linux::browser) fn bookmarks_changed(&self) {
        if let Ok(store) = BookmarkStore::load(self.shared.profile.root()) {
            self.shared.bookmarks.replace(store);
        }
        for w in self.shared.windows.borrow().iter() {
            w.pages.start.take();
            w.bookmark_bar.invalidate();
            w.redraw_bookmarks("");
            w.refresh_controls()
        }
    }

    fn remove_bookmark(&self, url: &str) -> Result<(), String> {
        let root = self.shared.profile.root();
        let mut store = BookmarkStore::load(root).map_err(|e| e.to_string())?;
        let Some(id) = store.find_url(url).map(|m| m.id) else {
            return Ok(());
        };
        let mut extras = Extras::load_for_change(root).map_err(|e| e.to_string())?;
        store.delete(id);
        extras.remove(id);
        store
            .save(root)
            .and_then(|()| extras.save(root))
            .map_err(|e| e.to_string())
    }

    pub(in crate::linux::browser) fn address_dialog(self: &Rc<Self>, qr: bool) {
        let url = self.url();
        let tab = self.active();
        if !qr
            && !self.shared.profile.is_guest()
            && self.shared.settings.borrow().address.fetch_metadata
            && self.shared.bookmarks.borrow().find_url(&url).is_none()
            && engine::web_url(&url).is_some()
            && let Some(view) = self.view()
            && view.uri().as_deref() == Some(&url)
        {
            glib::spawn_future_local(glib::clone!(
                #[weak(rename_to=w)]
                self,
                async move {
                    let meta = glib::future_with_timeout(
                        Duration::from_millis(1200),
                        view.evaluate_javascript_future(
                            metadata::SCRIPT,
                            Some(reading::WORLD),
                            None,
                        ),
                    )
                    .await
                    .ok()
                    .and_then(Result::ok)
                    .and_then(|value| value.to_json(0))
                    .and_then(|json| metadata::parse_metadata(&json));
                    if w.active() == tab && w.view() == Some(view) && w.url() == url {
                        w.bookmark_with_details(url, false, meta);
                    }
                }
            ));
        } else {
            self.bookmark_dialog(url, qr);
        }
    }

    pub(in crate::linux::browser) fn bookmark_dialog(self: &Rc<Self>, url: String, qr: bool) {
        self.bookmark_with_details(url, qr, None)
    }

    fn bookmark_with_details(
        self: &Rc<Self>,
        url: String,
        qr: bool,
        meta: Option<(String, String)>,
    ) {
        let Some(context) = &self.shared.ui else {
            return;
        };
        if engine::web_url(&url).is_none() {
            return self.message("Open a website first.");
        }
        if !qr && self.shared.profile.is_guest() {
            return self.message("Bookmarks are unavailable in a guest session.");
        }
        let (meta_title, description) = meta.unwrap_or_default();
        let title = {
            let model = self.model.borrow();
            let id = model.tabs.active();
            let name = model.extra.get(&id).and_then(|e| e.custom_title.as_deref());
            let title = model
                .tabs
                .get(id)
                .map(|t| t.title.as_str())
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(&url);
            metadata::bookmark_title(name, title, &meta_title, &url)
        };
        let added = !qr
            && !self.shared.settings.borrow().address.always_dialog
            && self.shared.bookmarks.borrow().find_url(&url).is_none();
        if added {
            let folder = self
                .shared
                .bookmarks
                .borrow()
                .last_folder()
                .unwrap_or_default();
            if let Err(e) = bookmark_extras::save_bookmark(&url, &title, folder, "", &description) {
                return self.message(&e);
            }
            self.bookmarks_changed();
        }
        let dialog = gtk::Window::builder()
            .transient_for(&self.window)
            .destroy_with_parent(true)
            .modal(true)
            .title(if qr { "QR code" } else { "Bookmark" })
            .default_width(if qr { 400 } else { 460 })
            .default_height(if qr { 490 } else { 445 })
            .build();
        let view = context.view(
            assets::ADDRESS_DIALOG_START_URL,
            glib::clone!(
                #[weak(rename_to=w)]
                self,
                #[weak]
                dialog,
                move |v, cmd| {
                    let error = match cmd {
                        Command::Ready => {
                            ui::send(v, &[w.view_state().theme_only().to_json()]);
                            String::new()
                        }
                        Command::Panel {
                            kind: wire::PanelType::Panel,
                            f,
                        } if f.a == "dismiss" => return dialog.close(),
                        Command::Panel {
                            kind: wire::PanelType::Address,
                            f,
                        } => {
                            let result = match address_page::dialog_command(&f) {
                                Some(DialogAction::QrCopy) if qr => {
                                    w.window.clipboard().set_text(&url);
                                    return;
                                }
                                Some(DialogAction::BookmarkSave {
                                    name,
                                    nickname,
                                    description,
                                    folder,
                                }) if !qr => bookmark_extras::save_bookmark(
                                    &url,
                                    &name,
                                    folder,
                                    &nickname,
                                    &description,
                                ),
                                Some(DialogAction::BookmarkRemove) if !qr => {
                                    w.remove_bookmark(&url)
                                }
                                _ => return,
                            };
                            w.bookmarks_changed();
                            match result {
                                Ok(()) => return dialog.close(),
                                Err(e) => e,
                            }
                        }
                        Command::Escape => return dialog.close(),
                        _ => return,
                    };
                    let store = w.shared.bookmarks.borrow();
                    let existing = store.find_url(&url);
                    let extras = Extras::load(w.shared.profile.root());
                    let details = existing
                        .and_then(|b| extras.get(b.id))
                        .cloned()
                        .unwrap_or_default();
                    let folders = address_page::dialog_folders(&store);
                    let page = if qr {
                        DialogPage::Qr { text: &url }
                    } else {
                        DialogPage::Bookmark(BookmarkDialog {
                            mode: if added {
                                "added"
                            } else if existing.is_some() {
                                "edit"
                            } else {
                                "add"
                            },
                            existing: existing.is_some(),
                            url: &url,
                            name: existing.map_or(&title, |b| &b.title),
                            folder: existing.map_or_else(
                                || store.last_folder().unwrap_or(0),
                                |b| b.parent.unwrap_or(0),
                            ),
                            nickname: &details.nickname,
                            description: if existing.is_some() {
                                &details.description
                            } else {
                                &description
                            },
                            folders: &folders,
                            error: &error,
                        })
                    };
                    ui::send(v, &[address_page::dialog_snapshot_json(&page)]);
                }
            ),
        );
        self.present_dialog(&dialog, &view)
    }
}
