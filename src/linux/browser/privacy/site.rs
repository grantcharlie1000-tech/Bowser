use super::*;
use crate::linux::browser::popup::TOKEN;
use serde_json::json;

impl Browser {
    pub(super) fn page_blocks(&self) -> u64 {
        self.blocks
            .borrow()
            .get(&self.active())
            .copied()
            .unwrap_or_default()
    }

    pub(in crate::linux::browser) fn observe_blocks(self: &Rc<Self>, id: TabId, view: &WebView) {
        if self.private(id) || self.shared.profile.is_guest() {
            return;
        }
        view.connect_resource_load_started(glib::clone!(
            #[weak(rename_to=w)]
            self,
            move |view, resource, request| {
                let Some(uri) = request.uri() else { return };
                let Some(host) = view
                    .uri()
                    .as_deref()
                    .and_then(engine::web_url)
                    .and_then(|u| u.host_str().map(str::to_owned))
                else {
                    return;
                };
                if !w.shared.blocker.borrow().should_block(&uri, &host) {
                    return;
                }
                resource.connect_failed(glib::clone!(
                    #[weak]
                    w,
                    #[weak]
                    view,
                    move |_, error| {
                        if error.matches(webkit6::NetworkError::Cancelled)
                            || w.views.borrow().get(&id) != Some(&view)
                        {
                            return;
                        }
                        w.shared
                            .blocked
                            .set(w.shared.blocked.get().saturating_add(1));
                        *w.blocks.borrow_mut().entry(id).or_default() += 1;
                        let mut stats = w.shared.stats.borrow_mut();
                        stats.record_blocked(&crate::privacy_stats::today_utc(), &host);
                        stats.save_in_background(&w.shared.profile.privacy_stats_file());
                    }
                ));
            }
        ));
    }

    fn site_message(&self, url: &Url, cookies: Option<usize>) -> String {
        let origin = url.origin().ascii_serialization();
        let host = url.host_str().unwrap_or_default();
        let private = self.private(self.active()) || self.shared.profile.is_guest();
        let store = self.shared.permissions.borrow();
        let mut perms = vec![];
        let mut reset = false;
        if !private {
            for (i, p) in Permission::ALL.into_iter().enumerate() {
                let decision = store.decision(&origin, p);
                let key = if p == Permission::Microphone {
                    "mic"
                } else {
                    p.wire_name()
                };
                reset |= decision.is_some();
                perms.push(json!({"id":i+1,"k":key,"label":p.label(),"state":decision.map_or("default",Decision::name)}))
            }
        }
        let state = self.view_state();
        let b = self.shared.blocker.borrow();
        let mut msg = json!({
            "v":1,"t":"siteinfo","tok":TOKEN,"kind":"site-info",
            "host":host,"origin":origin,"security":state.security.as_str(),"summary":state.label,
            "perms":perms,"reset":reset,"blockedHere":self.denied_here(),
            "cookies":{"state":if cookies.is_some(){"count"}else{"unavailable"},"n":cookies.unwrap_or(0),"clear":cookies.unwrap_or(0)>0},
            "blocker":{"state":if b.is_blocking(host,private){"on"}else{"off"},"n":self.page_blocks(),"level":b.level_for(host,private).key(),"notices":b.cookie_notices_for(host,private)},
            "tracking":if private{"strict"}else{self.shared.settings.borrow().tracking_prevention.key()},"zoom":state.zoom
        });
        if private {
            msg["private"] = true.into()
        }
        msg.to_string()
    }

    pub(in crate::linux::browser) fn site_info(self: &Rc<Self>) {
        let Some(url) = engine::web_url(&self.url()) else {
            self.message(&self.view_state().label);
            return;
        };
        let id = self.active();
        let Some(manager) = self
            .view()
            .and_then(|v| v.network_session())
            .and_then(|s| s.cookie_manager())
        else {
            return;
        };
        let serial = Rc::new(Cell::new(0_u64));
        self.popup(320, 420, move |w, view, cmd| {
            if w.active() != id || w.url() != url.as_str() {
                w.close_popup();
                return;
            }
            let mut clear = false;
            match cmd {
                Command::Ready => {}
                Command::PopupAct {
                    tok: TOKEN,
                    id: 10,
                    n: 0,
                } => clear = true,
                Command::PopupAct {
                    tok: TOKEN,
                    id: 13,
                    n: 0,
                } => w.action("reset"),
                Command::PopupAct {
                    tok: TOKEN,
                    id: row,
                    n,
                } if !w.private(id) && !w.shared.profile.is_guest() => {
                    let origin = url.origin().ascii_serialization();
                    let host = url.host_str().unwrap_or_default();
                    let result = match (row, n) {
                        (1..=5, 0..=2) => w
                            .shared
                            .permissions
                            .borrow_mut()
                            .set(
                                &origin,
                                Permission::ALL[row as usize - 1],
                                [Some(Decision::Allow), Some(Decision::Block), None][n as usize],
                            )
                            .map_err(|e| e.to_string()),
                        (11, 0..=2) => w
                            .site_level(
                                host,
                                Some(
                                    [
                                        blocker::Level::None,
                                        blocker::Level::Trackers,
                                        blocker::Level::Ads,
                                    ][n as usize],
                                ),
                            )
                            .map(|_| ()),
                        (12, 0) => w
                            .shared
                            .permissions
                            .borrow_mut()
                            .reset_site(&origin)
                            .map(|_| ())
                            .map_err(|e| e.to_string()),
                        (14, 0..=1) => w
                            .shared
                            .blocker
                            .borrow_mut()
                            .set_site_cookies(host, Some(n != 0))
                            .map(|_| ())
                            .map_err(|e| e.to_string()),
                        _ => return,
                    };
                    if let Err(e) = result {
                        w.message(&e)
                    }
                    w.shared.refresh_protection();
                }
                _ => return,
            }
            let q = serial.get() + 1;
            serial.set(q);
            glib::spawn_future_local(glib::clone!(
                #[weak]
                w,
                #[weak]
                view,
                #[strong]
                manager,
                #[strong]
                url,
                #[strong]
                serial,
                async move {
                    let mut cookies = manager.cookies_future(url.as_str()).await;
                    if clear && let Ok(list) = cookies {
                        for cookie in list {
                            if let Err(e) = manager.delete_cookie_future(&cookie).await {
                                w.message(&e.to_string());
                                break;
                            }
                        }
                        cookies = manager.cookies_future(url.as_str()).await;
                    }
                    if serial.get() == q && w.active() == id && w.url() == url.as_str() {
                        ui::send(
                            &view,
                            &[w.site_message(&url, cookies.ok().map(|c| c.len()))],
                        );
                    }
                }
            ));
        });
    }
}
