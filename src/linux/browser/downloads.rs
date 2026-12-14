use super::*;
use crate::{
    chrome_host::protocol::Command,
    downloads::{Action, BUBBLE_ROWS, DownloadEvent, EngineCommand, OpState},
};

fn now_ms() -> u64 {
    glib::real_time() as u64 / 1000
}

impl Browser {
    pub(super) fn downloads_bubble(self: &Rc<Self>, auto: bool) {
        if !self.html_controls() {
            if !auto {
                self.action("downloads");
            }
            return;
        }
        if self.bubble.upgrade().is_some() {
            if !auto {
                self.close_popup();
            }
            return;
        }
        if auto
            && (!self.window.is_active()
                || self.popup.borrow().is_some()
                || self.private(self.active())
                || self.chrome.page.get().is_some()
                || self
                    .stack
                    .visible_child()
                    .and_downcast::<WebView>()
                    .is_some_and(|v| {
                        v.uri().as_deref()
                            == Some(crate::chrome_host::assets::DOWNLOADS_PAGE_START_URL)
                    }))
        {
            return;
        }
        self.popup_at(360, 146, auto, move |w, v, cmd| {
            match cmd {
                Command::Ready => {
                    w.bubble.set(Some(v));
                    if !auto && w.shared.download_log.borrow_mut().mark_seen() {
                        w.refresh_controls();
                    }
                }
                Command::DownloadsAct {
                    tok: popup::TOKEN,
                    id,
                    n,
                } if w.bubble.upgrade().as_ref() == Some(v) => {
                    let Some(action) = Action::from_code(n) else {
                        return;
                    };
                    if matches!(
                        action,
                        Action::Open
                            | Action::Show
                            | Action::OpenPage
                            | Action::OpenFolder
                            | Action::Retry
                    ) {
                        if w.shared.download_log.borrow().allowed(id, action) {
                            w.close_popup();
                            w.download_action(id, action);
                        }
                        return;
                    }
                    w.download_action(id, action);
                }
                _ => return,
            }
            w.refresh_bubble();
        });
    }

    fn refresh_bubble(&self) {
        let Some(view) = self.bubble.upgrade() else {
            return;
        };
        let auto = self.passive_popup();
        let mut log = self.shared.download_log.borrow_mut();
        log.refresh_missing_if_stale(now_ms(), &Path::is_file);
        let json = log.snapshot_for_bubble(popup::TOKEN, auto, BUBBLE_ROWS, pages::now());
        drop(log);
        crate::linux::ui::send(&view, &[json]);
    }
}

// WebKitGTK has no suspend operation. Pause cancels the transfer. Keep only
// the selected destination and a repeatable GET, never a form or its body.
// On resume the same NetworkSession repeats that GET from byte zero.
pub(super) struct Paused {
    url: String,
    path: std::path::PathBuf,
    restarting: Option<webkit6::Download>,
}

impl Shared {
    pub(super) fn transfer_command(
        &self,
        key: u64,
        command: EngineCommand,
    ) -> Result<(), &'static str> {
        let active = self.active_downloads.borrow().get(&key).cloned();
        let gone = "The download has finished.";
        match command {
            EngineCommand::Pause => {
                let d = active.ok_or(gone)?;
                let request = d.request().ok_or(gone)?;
                let url = request.uri().and_then(|uri| engine::web_url(&uri));
                let Some(url) = url.filter(|_| request.http_method().as_deref() == Some("GET"))
                else {
                    return Err("Only HTTP and HTTPS GET downloads can be paused.");
                };
                let path = d.destination().ok_or(gone)?;
                if self.paused.borrow().contains_key(&key) {
                    return Ok(());
                }
                self.paused.borrow_mut().insert(
                    key,
                    Paused {
                        url: url.to_string(),
                        path: Path::new(&path).to_owned(),
                        restarting: None,
                    },
                );
                d.cancel();
            }
            EngineCommand::Resume => {
                if active.is_some() {
                    return Ok(());
                }
                let url = {
                    let held = self.paused.borrow();
                    let entry = held.get(&key).ok_or(gone)?;
                    if entry.restarting.is_some() {
                        return Ok(());
                    }
                    if entry.path.symlink_metadata().is_ok() {
                        return Err("Another file now uses this name. Move it before resuming.");
                    }
                    entry.url.clone()
                };
                let d = self
                    .network
                    .download_uri(&url)
                    .ok_or("Cannot restart this download.")?;
                self.paused
                    .borrow_mut()
                    .get_mut(&key)
                    .ok_or(gone)?
                    .restarting = Some(d);
            }
            EngineCommand::Cancel => {
                let held = self.paused.borrow_mut().remove(&key);
                if let Some(d) = active.or_else(|| held.as_ref().and_then(|p| p.restarting.clone()))
                {
                    d.cancel();
                }
                if held.is_some() {
                    self.download_log.borrow_mut().on_event(
                        DownloadEvent::State {
                            key,
                            state: OpState::Cancelled,
                            got: 0,
                            total: -1,
                            err: String::new(),
                            can_resume: false,
                        },
                        now_ms(),
                    );
                    self.update_downloads();
                }
            }
        }
        Ok(())
    }

    fn pending_restart(&self, d: &webkit6::Download) -> Option<u64> {
        self.paused
            .borrow()
            .iter()
            .find_map(|(&key, p)| (p.restarting.as_ref() == Some(d)).then_some(key))
    }

    pub(super) fn update_downloads(&self) {
        let log = self.download_log.borrow();
        let rows = log
            .entries()
            .iter()
            .rev()
            .filter(|entry| !entry.state.in_progress())
            .map(|entry| format!("{}   {}", entry.state_key(), entry.path.display()))
            .collect::<Vec<_>>();
        self.downloads.splice(
            0,
            self.downloads.n_items(),
            &rows.iter().map(String::as_str).collect::<Vec<_>>(),
        );
        drop(log);
        self.download_changed();
    }

    fn download_changed(&self) {
        for w in self.windows.borrow().iter() {
            w.refresh_controls();
            w.refresh_downloads();
            w.refresh_bubble();
        }
    }

    pub(super) fn download_dir(&self) -> std::io::Result<std::path::PathBuf> {
        let default = glib::user_special_dir(glib::UserDirectory::Downloads)
            .unwrap_or_else(|| glib::home_dir().join("Downloads"));
        crate::downloads::resolve_dir(&self.settings.borrow().download_dir, Some(&default))
    }

    pub(super) fn connect_downloads(self: &Rc<Self>) {
        self.update_downloads();
        let next = Cell::new(0u64);
        self.network.connect_download_started(glib::clone!(
            #[weak(rename_to=shared)]
            self,
            move |_, d| {
                let key = next.get();
                next.set(key + 1);
                shared.active_downloads.borrow_mut().insert(key, d.clone());
                d.set_allow_overwrite(false);
                let transfer = Rc::new(Cell::new(key));
                d.connect_decide_destination(glib::clone!(
                    #[strong]
                    transfer,
                    #[weak]
                    shared,
                    #[upgrade_or]
                    false,
                    move |d, name| {
                        if let Some(original) = shared.pending_restart(d) {
                            let path = shared.paused.borrow()[&original].path.clone();
                            transfer.set(original);
                            let mut active = shared.active_downloads.borrow_mut();
                            active.remove(&key);
                            active.insert(original, d.clone());
                            drop(active);
                            if let Some(name) = path.to_str()
                                && path.symlink_metadata().is_err()
                            {
                                d.set_destination(name);
                            } else {
                                d.cancel();
                            }
                            return true;
                        }
                        let name = crate::downloads::sanitize_file_name(name);
                        let path =
                            shared.download_dir().ok().and_then(|dir| {
                                crate::downloads::unique_path(&dir, &name, &|p| {
                                    p.symlink_metadata().is_ok()
                                        || shared
                                            .paused
                                            .borrow()
                                            .values()
                                            .any(|pinned| pinned.path == p)
                                        || shared.active_downloads.borrow().values().any(|other| {
                                            other.destination().as_deref() == p.to_str()
                                        })
                                })
                            });
                        let Some(path) = path else {
                            d.cancel();
                            return true;
                        };
                        if shared.settings.borrow().ask_download_location {
                            let parent = shared.windows.borrow().first().map(|w| w.window.clone());
                            let dialog = gtk::FileChooserNative::new(
                                Some("Save download"),
                                parent.as_ref(),
                                gtk::FileChooserAction::Save,
                                Some("Save"),
                                Some("Cancel"),
                            );
                            dialog.set_current_name(&name);
                            let _ = dialog.set_current_folder(
                                path.parent().map(gio::File::for_path).as_ref(),
                            );
                            let d = d.clone();
                            glib::spawn_future_local(async move {
                                if dialog.run_future().await == gtk::ResponseType::Accept
                                    && let Some(path) = dialog.file().and_then(|f| f.path())
                                    && let Some(path) = path.to_str()
                                {
                                    d.set_destination(path)
                                } else {
                                    d.cancel()
                                }
                            });
                        } else if let Some(path) = path.to_str() {
                            d.set_destination(path)
                        } else {
                            d.cancel()
                        }
                        true
                    }
                ));
                d.connect_created_destination(glib::clone!(
                    #[strong]
                    transfer,
                    #[weak]
                    shared,
                    move |download, path| {
                        let key = transfer.get();
                        let url = download
                            .request()
                            .filter(|r| r.http_method().as_deref() == Some("GET"))
                            .and_then(|r| r.uri())
                            .and_then(|url| engine::web_url(&url))
                            .map(String::from)
                            .unwrap_or_default();
                        let total = download
                            .response()
                            .map(|r| r.content_length() as i64)
                            .filter(|n| *n > 0)
                            .unwrap_or(-1);
                        let event = if shared.paused.borrow_mut().remove(&key).is_some() {
                            DownloadEvent::State {
                                key,
                                state: OpState::InProgress,
                                got: 0,
                                total,
                                err: String::new(),
                                can_resume: false,
                            }
                        } else {
                            DownloadEvent::Started {
                                key,
                                url,
                                path: path.into(),
                                total,
                            }
                        };
                        shared.download_log.borrow_mut().on_event(event, now_ms());
                        shared.download_changed();
                        if let Some(view) = download.web_view() {
                            for w in shared.windows.borrow().iter() {
                                if w.view() == Some(view.clone()) {
                                    w.downloads_bubble(true);
                                }
                            }
                        }
                    }
                ));
                let last = Cell::new(0);
                d.connect_received_data(glib::clone!(
                    #[strong]
                    transfer,
                    #[weak]
                    shared,
                    move |d, _| {
                        let key = transfer.get();
                        let now = now_ms();
                        if now.saturating_sub(last.get()) < 250 {
                            return;
                        }
                        last.set(now);
                        let total = d
                            .response()
                            .map(|r| r.content_length() as i64)
                            .filter(|&n| n > 0)
                            .unwrap_or(-1);
                        shared.download_log.borrow_mut().on_event(
                            DownloadEvent::Progress {
                                key,
                                got: d.received_data_length(),
                                total,
                            },
                            now,
                        );
                        shared.download_changed();
                    }
                ));
                let error = Rc::new(RefCell::new(None));
                d.connect_failed(glib::clone!(
                    #[strong]
                    error,
                    move |_, e| {
                        error.replace(Some(e.clone()));
                    }
                ));
                d.connect_finished(glib::clone!(
                    #[strong]
                    transfer,
                    #[weak]
                    shared,
                    move |d| {
                        shared.active_downloads.borrow_mut().remove(&transfer.get());
                        let key = shared.pending_restart(d).unwrap_or(transfer.get());
                        let error = error.take();
                        let state = match &error {
                            Some(e) if e.matches(webkit6::DownloadError::CancelledByUser) => {
                                OpState::Cancelled
                            }
                            Some(_) => OpState::Failed,
                            None => OpState::Completed,
                        };
                        if state == OpState::Cancelled
                            && shared
                                .paused
                                .borrow()
                                .get(&key)
                                .is_some_and(|held| held.restarting.is_none())
                        {
                            shared.download_log.borrow_mut().on_event(
                                DownloadEvent::State {
                                    key,
                                    state: OpState::Paused,
                                    got: 0,
                                    total: d.response().map_or(-1, |r| r.content_length() as i64),
                                    err: String::new(),
                                    can_resume: true,
                                },
                                now_ms(),
                            );
                            shared.update_downloads();
                            return;
                        }
                        shared.paused.borrow_mut().remove(&key);
                        let err = error.map(|e| e.to_string()).unwrap_or_default();
                        let got = d.received_data_length();
                        let total = if state == OpState::Completed {
                            got as i64
                        } else {
                            -1
                        };
                        let mut log = shared.download_log.borrow_mut();
                        log.on_event(
                            DownloadEvent::State {
                                key,
                                state,
                                got,
                                total,
                                err: err.clone(),
                                can_resume: false,
                            },
                            now_ms(),
                        );
                        log.take_released();
                        drop(log);
                        shared.update_downloads();
                        let message = match state {
                            OpState::Completed => {
                                format!("Saved {}", d.destination().unwrap_or_default())
                            }
                            OpState::Cancelled => "Download cancelled".to_owned(),
                            _ => format!("Download failed: {err}"),
                        };
                        for window in shared.windows.borrow().iter() {
                            window.message(&message)
                        }
                    }
                ));
            }
        ));
    }
}
