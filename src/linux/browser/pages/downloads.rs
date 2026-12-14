use super::*;
use crate::downloads::{Ack, Action as Row, Outcome};
use host::downloads_page::{self as wire, Action};

impl Browser {
    pub(in crate::linux::browser) fn refresh_downloads(&self) {
        if let Some(view) = self.stack.visible_child().and_downcast::<WebView>()
            && view.uri().as_deref() == Some(assets::DOWNLOADS_PAGE_START_URL)
        {
            self.downloads_snapshot(&view, Ack::None);
        }
    }

    fn downloads_snapshot(&self, view: &WebView, ack: Ack) {
        let mut log = self.shared.download_log.borrow_mut();
        log.refresh_missing_if_stale(glib::real_time() as u64 / 1000, &Path::is_file);
        let page = log.snapshot_for_page(&self.pages.downloads_query.borrow(), ack, now());
        ui::send(view, &[page]);
    }

    fn launch_file(&self, path: &Path) {
        if let Err(error) = gio::AppInfo::launch_default_for_uri(
            &gio::File::for_path(path).uri(),
            None::<&gio::AppLaunchContext>,
        ) {
            self.message(&format!("Could not open this file or folder: {error}"))
        }
    }

    fn show_in_folder(self: &Rc<Self>, path: std::path::PathBuf) {
        glib::spawn_future_local(glib::clone!(
            #[weak(rename_to=w)]
            self,
            async move {
                const SERVICE: &str = "org.freedesktop.FileManager1";
                let uri = gio::File::for_path(&path).uri();
                if let Ok(bus) = gio::bus_get_future(gio::BusType::Session).await
                    && bus
                        .call_future(
                            Some(SERVICE),
                            "/org/freedesktop/FileManager1",
                            SERVICE,
                            "ShowItems",
                            Some(&(vec![uri.as_str()], "").to_variant()),
                            None,
                            gio::DBusCallFlags::NONE,
                            3000,
                        )
                        .await
                        .is_ok()
                {
                    return;
                }
                if let Some(dir) = path.parent() {
                    w.launch_file(dir)
                }
            }
        ));
    }

    pub(in crate::linux::browser) fn download_action(self: &Rc<Self>, id: u32, action: Row) -> Ack {
        let outcome = self.shared.download_log.borrow_mut().act(id, action);
        match outcome {
            Outcome::Changed => {
                self.shared.update_downloads();
                return if action == Row::ClearAll {
                    Ack::Cleared
                } else {
                    Ack::Removed
                };
            }
            Outcome::Engine { key, command } => {
                if let Err(e) = self.shared.transfer_command(key, command) {
                    self.message(e);
                    return Ack::Failed;
                }
            }
            Outcome::OpenFile(path) => {
                let prompt = gtk::MessageDialog::builder()
                    .transient_for(&self.window)
                    .modal(true)
                    .text("Open this download?")
                    .secondary_text(path.display().to_string())
                    .build();
                prompt.add_button("Cancel", gtk::ResponseType::Cancel);
                prompt.add_button("Open", gtk::ResponseType::Accept);
                prompt.set_default_response(gtk::ResponseType::Cancel);
                prompt.connect_response(glib::clone!(
                    #[weak(rename_to=w)]
                    self,
                    move |dialog, res| {
                        dialog.close();
                        if res == gtk::ResponseType::Accept && path.is_file() {
                            w.launch_file(&path)
                        }
                    }
                ));
                prompt.present();
            }
            Outcome::ShowInFolder(path) => self.show_in_folder(path),
            Outcome::OpenFolder => {
                if let Ok(dir) = self.shared.download_dir() {
                    self.launch_file(&dir)
                }
            }
            Outcome::OpenPage => self.action("downloads"),
            Outcome::CopyLink(text) => self.window.clipboard().set_text(&text),
            Outcome::Retry(text) => {
                let Some(url) = engine::web_url(&text) else {
                    return Ack::Failed;
                };
                let app = self
                    .shared
                    .download_log
                    .borrow()
                    .get(id)
                    .and_then(|e| e.app_id);
                let session = match app {
                    Some(app) => {
                        if !self.pinned_apps().iter().any(|a| a.id == app) {
                            self.message("The web app that started this download was removed.");
                            return Ack::Failed;
                        }
                        match self.app_session(app) {
                            Ok(session) => session,
                            Err(e) => {
                                self.message(&e);
                                return Ack::Failed;
                            }
                        }
                    }
                    None => self.shared.network.clone(),
                };
                self.shared.download_again(&session, url.as_str(), None);
            }
            _ => return Ack::Failed,
        }
        Ack::None
    }

    pub(super) fn downloads_command(self: &Rc<Self>, view: &WebView, cmd: Command) {
        let action = match cmd {
            Command::Ready => {
                if self.shared.download_log.borrow_mut().mark_seen() {
                    self.refresh_controls()
                }
                Action::Refresh
            }
            Command::Panel {
                kind: PanelType::DownloadsPage,
                f,
            } => match wire::map_command(&f) {
                Some(a) => a,
                None => return,
            },
            _ => return,
        };
        let ack = match action {
            Action::Refresh => Ack::None,
            Action::Search(query) => {
                self.pages.downloads_query.replace(query);
                Ack::None
            }
            Action::Undo => {
                let count = self.shared.download_log.borrow_mut().undo();
                self.shared.update_downloads();
                if count > 0 {
                    Ack::Restored
                } else {
                    Ack::Failed
                }
            }
            Action::Settings => {
                return self
                    .open_link(InternalPage::Settings(Some(Section::Downloads)).url(), true);
            }
            Action::List(action) => self.download_action(0, action),
            Action::Row { id, action } => self.download_action(id, action),
        };
        self.downloads_snapshot(view, ack)
    }
}
