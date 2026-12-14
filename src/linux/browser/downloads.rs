use super::*;
use crate::downloads::{DownloadEvent, OpState};

fn now_ms() -> u64 {
    glib::real_time() as u64 / 1000
}

impl Shared {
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
                d.connect_decide_destination(glib::clone!(
                    #[weak]
                    shared,
                    #[upgrade_or]
                    false,
                    move |d, name| {
                        let name = crate::downloads::sanitize_file_name(name);
                        let path =
                            shared.download_dir().ok().and_then(|dir| {
                                crate::downloads::unique_path(&dir, &name, &|p| {
                                    p.symlink_metadata().is_ok()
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
                    #[weak]
                    shared,
                    move |download, path| {
                        let url = download
                            .request()
                            .and_then(|r| r.uri())
                            .map(String::from)
                            .unwrap_or_default();
                        let total = download
                            .response()
                            .map(|r| r.content_length() as i64)
                            .filter(|n| *n > 0)
                            .unwrap_or(-1);
                        shared.download_log.borrow_mut().on_event(
                            DownloadEvent::Started {
                                key,
                                url,
                                path: path.into(),
                                total,
                            },
                            now_ms(),
                        );
                        shared.download_changed();
                    }
                ));
                let last = Cell::new(0);
                d.connect_received_data(glib::clone!(
                    #[weak]
                    shared,
                    move |d, _| {
                        let now = now_ms();
                        if now.saturating_sub(last.get()) < 200 {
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
                    #[weak]
                    shared,
                    move |d| {
                        shared.active_downloads.borrow_mut().remove(&key);
                        let error = error.take();
                        let state = match &error {
                            Some(e) if e.matches(webkit6::DownloadError::CancelledByUser) => {
                                OpState::Cancelled
                            }
                            Some(_) => OpState::Failed,
                            None => OpState::Completed,
                        };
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
