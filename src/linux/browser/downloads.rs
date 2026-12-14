use super::*;
mod range;
use crate::{
    chrome_host::protocol::Command,
    downloads::{Action, BUBBLE_ROWS, DownloadEvent, EngineCommand, OpState},
};
pub(super) use range::Assembly;

// Match the desktop's MIME icon without opening or parsing the downloaded file.
pub(super) fn file_icon(key: &crate::file_icon::IconKey) -> Option<String> {
    use crate::file_icon::{IconKey, data_uri, extension};
    let ext = match key {
        IconKey::Type(ext) => ext.clone(),
        IconKey::File(path) => extension(path),
    };
    let (mime, _) = gio::content_type_guess(Some(format!("download.{ext}")), None);
    let theme = gtk::IconTheme::for_display(&gdk::Display::default()?);
    let img = theme.lookup_by_gicon(
        &gio::content_type_get_icon(&mime),
        32,
        1,
        gtk::TextDirection::None,
        gtk::IconLookupFlags::FORCE_REGULAR,
    );
    let stream = img.file()?.read(gio::Cancellable::NONE).ok()?;
    let pixbuf = gtk::gdk_pixbuf::Pixbuf::from_stream_at_scale(
        &stream,
        32,
        32,
        true,
        gio::Cancellable::NONE,
    )
    .ok()?;
    data_uri(&pixbuf.save_to_bufferv("png", &[]).ok()?)
}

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

// Only repeat a GET in its original NetworkSession. Without a safe prefix
// (e.g. no strong ETag), the transfer starts over at zero.
pub(super) struct Paused {
    network: NetworkSession,
    url: String,
    path: std::path::PathBuf,
    restarting: Option<webkit6::Download>,
    prefix: Option<range::Prefix>,
}

impl Shared {
    // download_uri has no first-party context. Retry a GET as a top-level
    // navigation so WebKit itself selects the right cookies, including on
    // redirects. Never display the response or run any page code.
    pub(super) fn download_again(
        self: &Rc<Self>,
        network: &NetworkSession,
        url: &str,
        resume: Option<u64>,
    ) {
        let view = WebView::builder().network_session(network).build();
        if let Some(settings) = WebViewExt::settings(&view) {
            settings.set_enable_javascript(false);
        }
        engine::restrict(&view, None, |_, _, _| {});
        view.connect_permission_request(|_, permission| {
            permission.deny();
            true
        });
        view.connect_decide_policy(glib::clone!(
            #[weak(rename_to=shared)]
            self,
            #[upgrade_or]
            false,
            move |v, decision, kind| {
                if kind != webkit6::PolicyDecisionType::Response {
                    return false;
                }
                if shared.pending_downloads.borrow().contains_key(v)
                    && let Some(response) =
                        decision.downcast_ref::<webkit6::ResponsePolicyDecision>()
                    && response.is_main_frame_main_resource()
                    && let Some(info) = response.response()
                    && (200..300).contains(&info.status_code())
                    && info
                        .uri()
                        .is_some_and(|uri| engine::web_url(&uri).is_some())
                {
                    let key = shared.pending_downloads.borrow().get(v).copied().flatten();
                    if info.status_code() == 206 {
                        let valid = key.is_some_and(|k| {
                            shared.paused.borrow().get(&k).is_some_and(|entry| {
                                entry
                                    .prefix
                                    .as_ref()
                                    .is_some_and(|p| p.matches(&info, &entry.url))
                            })
                        });
                        if !valid {
                            decision.ignore();
                            shared.restart_full(v);
                            return true;
                        }
                    }
                    decision.download();
                } else {
                    decision.ignore();
                    if decision
                        .downcast_ref::<webkit6::ResponsePolicyDecision>()
                        .and_then(|r| r.response())
                        .is_some_and(|r| r.status_code() == 416)
                    {
                        shared.restart_full(v);
                    } else {
                        shared.download_failed(v);
                    }
                }
                true
            }
        ));
        view.connect_load_failed(glib::clone!(
            #[weak(rename_to=shared)]
            self,
            #[upgrade_or]
            true,
            move |v, _, _, err| {
                if !err.matches(webkit6::PolicyError::FrameLoadInterruptedByPolicyChange) {
                    shared.download_failed(v);
                }
                true
            }
        ));
        view.connect_web_process_terminated(glib::clone!(
            #[weak(rename_to=shared)]
            self,
            move |v, _| shared.download_failed(v)
        ));
        self.pending_downloads
            .borrow_mut()
            .insert(view.clone(), resume);
        glib::timeout_add_seconds_local_once(
            90,
            glib::clone!(
                #[weak(rename_to=shared)]
                self,
                #[weak]
                view,
                move || shared.download_failed(&view)
            ),
        );
        let request = resume.and_then(|key| {
            self.paused
                .borrow()
                .get(&key)?
                .prefix
                .as_ref()?
                .request(url)
        });
        if let Some(request) = request {
            view.load_request(&request);
        } else {
            view.load_uri(url);
        }
    }

    // The entity changed or the server rejected the range. Retry only once
    // without a prefix, so a second partial response can never become a file.
    fn restart_full(self: &Rc<Self>, view: &WebView) {
        let key = self.pending_downloads.borrow().get(view).copied().flatten();
        let restart = key.and_then(|key| {
            let mut paused = self.paused.borrow_mut();
            let entry = paused.get_mut(&key)?;
            entry.prefix.take()?;
            Some((entry.network.clone(), entry.url.clone()))
        });
        if let Some((network, url)) = restart {
            self.pending_downloads.borrow_mut().remove(view);
            self.download_again(&network, &url, key);
        } else {
            self.download_failed(view);
        }
    }

    fn download_failed(&self, view: &WebView) {
        let Some(resume) = self.pending_downloads.borrow_mut().remove(view) else {
            return;
        };
        let message =
            "Could not restart this download. Try downloading again from the original site.";
        view.stop_loading();
        if let Some(key) = resume {
            self.paused.borrow_mut().remove(&key);
            let mut log = self.download_log.borrow_mut();
            log.on_event(
                DownloadEvent::State {
                    key,
                    state: OpState::Failed,
                    got: 0,
                    total: -1,
                    err: message.to_string(),
                    can_resume: false,
                },
                now_ms(),
            );
            log.take_released();
            drop(log);
            self.update_downloads();
        }
        for w in self.windows.borrow().iter() {
            w.message(message);
        }
    }

    pub(super) fn transfer_command(
        self: &Rc<Self>,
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
                let mut path = std::path::PathBuf::from(d.destination().ok_or(gone)?.as_str());
                if self.paused.borrow().contains_key(&key) {
                    return Ok(());
                }
                let log = self.download_log.borrow();
                let entry = log
                    .entries()
                    .iter()
                    .find(|e| e.op == Some(key))
                    .ok_or(gone)?;
                let network = match entry.app_id {
                    Some(app) => self.app_sessions.borrow().get(&app).cloned().ok_or(gone)?,
                    None => self.network.clone(),
                };
                drop(log);
                let previous = self.ranges.borrow_mut().get_mut(&key).and_then(|range| {
                    path = range.path.clone();
                    range.prefix.take()
                });
                let prefix = range::Prefix::capture(&d, url.as_str(), previous);
                self.paused.borrow_mut().insert(
                    key,
                    Paused {
                        network,
                        url: url.to_string(),
                        path,
                        prefix,
                        restarting: None,
                    },
                );
                d.cancel();
            }
            EngineCommand::Resume => {
                if active.is_some() {
                    return Ok(());
                }
                let (network, url) = {
                    let held = self.paused.borrow();
                    let entry = held.get(&key).ok_or(gone)?;
                    if entry.restarting.is_some()
                        || self
                            .pending_downloads
                            .borrow()
                            .values()
                            .any(|v| *v == Some(key))
                    {
                        return Ok(());
                    }
                    if entry.path.symlink_metadata().is_ok() {
                        return Err("Another file now uses this name. Move it before resuming.");
                    }
                    (entry.network.clone(), entry.url.clone())
                };
                self.download_again(&network, &url, Some(key));
            }
            EngineCommand::Cancel => {
                if let Some(cancel) = self.assembling.borrow().get(&key) {
                    cancel.cancel();
                    return Ok(());
                }
                let pending = self
                    .pending_downloads
                    .borrow()
                    .iter()
                    .find_map(|(v, &k)| (k == Some(key)).then(|| v.clone()));
                if let Some(view) = pending {
                    self.pending_downloads.borrow_mut().remove(&view);
                    view.stop_loading();
                }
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

    pub(super) fn connect_downloads(
        self: &Rc<Self>,
        network: &NetworkSession,
        app_id: Option<u32>,
    ) {
        network.connect_download_started(glib::clone!(
            #[weak(rename_to=shared)]
            self,
            move |_, d| {
                if let Some(original) = d
                    .web_view()
                    .and_then(|v| shared.pending_downloads.borrow_mut().remove(&v))
                    .flatten()
                {
                    let mut paused = shared.paused.borrow_mut();
                    let Some(held) = paused.get_mut(&original) else {
                        d.cancel();
                        return;
                    };
                    held.restarting = Some(d.clone());
                }
                let key = shared.next_download.get();
                shared.next_download.set(key + 1);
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
                            let partial = d.response().is_some_and(|r| r.status_code() == 206);
                            let mut target = None;
                            if path.symlink_metadata().is_err() {
                                if partial {
                                    let prefix = shared
                                        .paused
                                        .borrow_mut()
                                        .get_mut(&original)
                                        .and_then(|p| p.prefix.take());
                                    if let Some(prefix) = prefix
                                        && let Ok(range) = Assembly::new(path, prefix)
                                    {
                                        target = Some(range.tail());
                                        shared.ranges.borrow_mut().insert(original, range);
                                    }
                                } else {
                                    target = Some(path);
                                }
                            }
                            if let Some(name) = target.as_deref().and_then(Path::to_str) {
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
                                        || shared.ranges.borrow().values().any(|r| r.path == p)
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
                        let (got, total) = shared.progress(key, download);
                        let event = if shared.paused.borrow_mut().remove(&key).is_some() {
                            DownloadEvent::State {
                                key,
                                state: OpState::InProgress,
                                got,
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
                        shared
                            .download_log
                            .borrow_mut()
                            .on_event_from(event, now_ms(), app_id);
                        shared.download_changed();
                        if let Some(view) = download.web_view() {
                            for w in shared.windows.borrow().iter() {
                                if w.view().as_ref() == Some(&view) || w.panel_is(&view) {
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
                        let (got, total) = shared.progress(key, d);
                        shared
                            .download_log
                            .borrow_mut()
                            .on_event(DownloadEvent::Progress { key, got, total }, now);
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
                        let (got, _) = shared.progress(key, d);
                        let range = shared.ranges.borrow_mut().remove(&key);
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
                            let (done, total) = {
                                let mut paused = shared.paused.borrow_mut();
                                let entry = paused.get_mut(&key).unwrap();
                                entry.prefix = entry.prefix.take().filter(|p| p.detached());
                                entry.prefix.as_ref().map_or(
                                    (0, d.response().map_or(-1, |r| r.content_length() as i64)),
                                    |p| (p.got, p.total),
                                )
                            };
                            shared.download_log.borrow_mut().on_event(
                                DownloadEvent::State {
                                    key,
                                    state: OpState::Paused,
                                    got: done,
                                    total,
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
                        if let Some(range) = range
                            && state == OpState::Completed
                        {
                            return shared.assemble(key, range, got);
                        }
                        shared.finish_download(
                            key,
                            state,
                            got,
                            err,
                            &d.destination().unwrap_or_default(),
                        );
                    }
                ));
            }
        ));
    }

    fn finish_download(&self, key: u64, state: OpState, got: u64, err: String, path: &str) {
        let total = if state == OpState::Completed {
            got as i64
        } else {
            -1
        };
        let mut log = self.download_log.borrow_mut();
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
        self.update_downloads();
        let message = match state {
            OpState::Completed => {
                format!("Saved {path}")
            }
            OpState::Cancelled => "Download cancelled".to_owned(),
            _ => format!("Download failed: {err}"),
        };
        for window in self.windows.borrow().iter() {
            window.message(&message)
        }
    }
}
