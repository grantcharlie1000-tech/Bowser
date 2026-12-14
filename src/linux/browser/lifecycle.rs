//! Time-based tab behaviour. WebKit's session state stays in memory only.
//! Closing a sleeping tab drops its back/forward list just like a live view.
use super::*;
use crate::{
    efficiency, tab_options as opts,
    tab_state::{self, PeriodicReload},
};
use std::{collections::HashSet, time::Instant};

pub(super) async fn may_unload(view: &WebView) -> bool {
    // Never collect form text. Keep an edited form, an active media
    // element, or a document we could not inspect alive.
    view.evaluate_javascript_future(r#"(() => {
                if (window[Symbol.for('bowser.edited')]) return false;
                for (const m of document.querySelectorAll('video,audio')) if (!m.paused && !m.ended) return false;
                for (const e of document.querySelectorAll('input,textarea,select')) {
                    if (e.type === 'hidden') continue;
                    if (e.type === 'select-one' || e.type === 'select-multiple') {
                        if (Array.from(e.options).some(o=>o.selected!==o.defaultSelected)) return false;
                    } else if (e.value!==e.defaultValue || e.checked!==e.defaultChecked) return false;
                }
                return true;
            })()"#,Some(reading::WORLD),None).await.is_ok_and(|v|v.to_boolean())
}

#[derive(Default)]
pub(super) struct Lifecycle {
    hidden: RefCell<HashMap<TabId, Instant>>,
    dormant: RefCell<HashMap<TabId, webkit6::WebViewSessionState>>,
    checking: RefCell<HashSet<TabId>>,
    power: Cell<Option<(Instant, efficiency::PowerState)>>,
    monitor: OnceCell<gio::MemoryMonitor>,
}

impl Lifecycle {
    pub(super) fn forget(&self, id: TabId) {
        self.dormant.borrow_mut().remove(&id);
        self.hidden.borrow_mut().remove(&id);
        self.checking.borrow_mut().remove(&id);
    }

    pub(super) fn wake(&self, id: TabId, view: &WebView) -> bool {
        if let Some(state) = self.dormant.borrow_mut().remove(&id) {
            view.restore_session_state(&state);
            if let Some(item) = view.back_forward_list().and_then(|l| l.current_item()) {
                view.go_to_back_forward_list_item(&item);
                return true;
            }
        }
        false
    }
}

impl Browser {
    pub(super) fn monitor_tabs(self: &Rc<Self>, safe: bool) {
        if !safe {
            let tabs = {
                let m = self.model.borrow();
                let s = self.shared.settings.borrow();
                m.tabs
                    .iter()
                    .filter(|t| {
                        t.id != m.tabs.active() && opts::loads_at_restore(&s.tabs, t.pinned)
                    })
                    .map(|t| t.id)
                    .collect::<Vec<_>>()
            };
            // Stagger eager restore so a large session doesn't block the UI.
            glib::spawn_future_local(glib::clone!(
                #[weak(rename_to=w)]
                self,
                async move {
                    for id in tabs {
                        glib::timeout_future(Duration::from_millis(150)).await;
                        if !w.window.is_visible() {
                            break;
                        }
                        if !w.lifecycle.dormant.borrow().contains_key(&id) {
                            w.ensure_view(id);
                        }
                    }
                }
            ));
        }
        let monitor = gio::MemoryMonitor::dup_default();
        monitor.connect_low_memory_warning(glib::clone!(
            #[weak(rename_to=w)]
            self,
            move |_, _| w.check_sleep(true)
        ));
        let _ = self.lifecycle.monitor.set(monitor);
        glib::timeout_add_seconds_local(
            1,
            glib::clone!(
                #[weak(rename_to=w)]
                self,
                #[upgrade_or]
                glib::ControlFlow::Break,
                move || {
                    w.poll_reloads();
                    w.poll_icons();
                    w.check_sleep(w.shared.benchmark_pressure);
                    glib::ControlFlow::Continue
                }
            ),
        );
    }

    pub(super) fn in_sight(&self, id: TabId) -> bool {
        let m = self.model.borrow();
        m.tabs.active() == id
            || m.split.is_some_and(|view| view.contains(id))
            || self.popout_for(id)
    }

    pub(super) fn audio_policy(&self) {
        let mode = self.shared.settings.borrow().tabs.mute_mode;
        let audible = self
            .view()
            .is_some_and(|v| v.is_playing_audio() && !v.is_muted());
        let active = self.active();
        let changes = {
            let mut m = self.model.borrow_mut();
            let mut changes = vec![];
            for (&id, view) in self.views.borrow().iter() {
                let extra = m.extra.entry(id).or_default();
                let mute = !opts::tab_may_play(mode, id == active, audible);
                if extra.auto_muted && !mute {
                    extra.auto_muted = false;
                    changes.push((view.clone(), false));
                } else if !view.is_muted() && mute {
                    extra.auto_muted = true;
                    changes.push((view.clone(), true));
                }
            }
            changes
        };
        for (v, mute) in changes {
            v.set_is_muted(mute);
        }
        self.refresh_controls();
    }

    pub(super) fn toggle_mute(self: &Rc<Self>, id: TabId) {
        if let Some(view) = self.ensure_view(id) {
            self.model
                .borrow_mut()
                .extra
                .entry(id)
                .or_default()
                .auto_muted = false;
            view.set_is_muted(!view.is_muted());
            self.audio_policy();
        }
    }

    fn can_sleep(&self, id: TabId, v: &WebView, force_pinned: bool) -> bool {
        use webkit6::MediaCaptureState::None as Inactive;
        if self.in_sight(id)
            || self.private(id)
            || v.is_loading()
            || v.is_playing_audio()
            || v.camera_capture_state() != Inactive
            || v.microphone_capture_state() != Inactive
            || v.display_capture_state() != Inactive
            || v.uri().as_deref().and_then(engine::web_url).is_none()
            || self
                .shared
                .active_downloads
                .borrow()
                .values()
                .any(|d| d.web_view().as_ref() == Some(v))
        {
            return false;
        }
        let m = self.model.borrow();
        m.tabs.get(id).is_some_and(|t| !t.pinned || force_pinned)
            && m.extra
                .get(&id)
                .is_none_or(|e| !e.keep_awake && e.reload.is_none())
    }

    pub(super) fn efficiency_active(&self, mode: settings::EfficiencyMode) -> bool {
        let power = match self.lifecycle.power.get() {
            Some((at, p)) if at.elapsed() < Duration::from_secs(60) => p,
            _ => {
                let p = efficiency::current_power();
                self.lifecycle.power.set(Some((Instant::now(), p)));
                p
            }
        };
        efficiency::efficiency_active(mode, power)
    }

    fn check_sleep(self: &Rc<Self>, pressure: bool) {
        let policy = {
            let s = self.shared.settings.borrow();
            if !pressure && !s.sleep_enabled {
                return;
            }
            efficiency::background_policy(
                self.efficiency_active(s.efficiency_mode),
                s.sleep_enabled,
                s.sleep_after_secs,
            )
        };
        let Some(delay) = (if pressure {
            Some(policy.suspend_after)
        } else {
            policy.sleep_after
        }) else {
            return;
        };
        for (&id, view) in self.views.borrow().iter() {
            if self.in_sight(id) {
                self.lifecycle.hidden.borrow_mut().remove(&id);
                continue;
            }
            let hidden = *self
                .lifecycle
                .hidden
                .borrow_mut()
                .entry(id)
                .or_insert_with(Instant::now);
            if hidden.elapsed() >= delay && self.can_sleep(id, view, false) {
                self.try_sleep(id, view, false);
            }
        }
    }

    fn try_sleep(self: &Rc<Self>, id: TabId, view: &WebView, manual: bool) {
        if !self.lifecycle.checking.borrow_mut().insert(id) {
            return;
        }
        let url = view.uri();
        glib::spawn_future_local(glib::clone!(
            #[weak(rename_to=w)]
            self,
            #[strong]
            view,
            async move {
                let safe = may_unload(&view).await;
                w.lifecycle.checking.borrow_mut().remove(&id);
                if w.views.borrow().get(&id) != Some(&view) || view.uri() != url {
                    return;
                }
                if safe
                    && w.can_sleep(id, &view, manual)
                    && let Some(state) = view.session_state()
                {
                    let icon = w.icons.borrow().get(&id).cloned();
                    w.remove_view(id);
                    w.lifecycle.dormant.borrow_mut().insert(id, state);
                    if let Some(bytes) = icon {
                        w.icons.borrow_mut().insert(id, bytes);
                    }
                    w.model.borrow_mut().extra.entry(id).or_default().hibernated = true;
                    w.refresh_controls();
                    if manual {
                        w.message("Tab hibernated. Select it to wake it.");
                    }
                } else {
                    w.lifecycle.hidden.borrow_mut().insert(id, Instant::now());
                    if manual {
                        w.message("This tab is busy or has unsaved changes. It stayed open.");
                    }
                }
            }
        ));
    }

    pub(super) fn hibernate(self: &Rc<Self>, id: TabId) {
        let Some(view) = self.views.borrow().get(&id).cloned() else {
            return;
        };
        if self.private(id) {
            return self.message("Private tabs stay in memory until closed.");
        }
        self.unsplit();
        if self.active() == id {
            let other = {
                let m = self.model.borrow();
                m.recent
                    .iter()
                    .rev()
                    .copied()
                    .find(|&t| t != id && m.spaces.active().tabs().contains(&t))
            };
            if let Some(other) = other {
                self.select(other);
            } else {
                self.new_tab(false);
            }
        }
        self.try_sleep(id, &view, true);
    }

    fn poll_reloads(&self) {
        let now = Instant::now();
        let mut due = vec![];
        let mut refresh = false;
        for (&id, state) in &mut self.model.borrow_mut().extra {
            if let Some(timer) = state.reload {
                refresh = true;
                if timer.due(now) {
                    state.reload = Some(timer.fired(now));
                    due.push(id);
                }
            }
        }
        for id in due {
            let v = self.views.borrow().get(&id).cloned();
            if let Some(v) = v.filter(|v| {
                !v.is_loading() && v.uri().as_deref().and_then(engine::web_url).is_some()
            }) {
                v.reload();
            }
        }
        if refresh {
            self.refresh_controls();
        }
    }

    pub(super) fn reload_rows(&self, id: TabId) -> Vec<menu::Item> {
        let secs = self
            .model
            .borrow()
            .extra
            .get(&id)
            .and_then(|s| s.reload)
            .map_or(0, |r| r.secs());
        let mut rows = vec![menu::item("interval-0", "Off", "").checked(secs == 0)];
        for seconds in tab_state::RELOAD_PRESETS {
            rows.push(
                menu::item(
                    format!("interval-{seconds}"),
                    &tab_state::interval_label(seconds),
                    "",
                )
                .checked(secs == seconds),
            );
        }
        rows.push(menu::item("interval-custom", "Custom interval…", ""));
        rows.push(menu::item("stop-all-reloads", "Stop all timers", "timer"));
        rows
    }

    pub(super) fn set_interval(&self, id: TabId, seconds: u32) {
        if seconds > 0
            && self
                .model
                .borrow()
                .tabs
                .get(id)
                .and_then(|t| t.url.as_deref())
                .and_then(engine::web_url)
                .is_none()
        {
            return self.message("Open a website first.");
        }
        let reload = PeriodicReload::new(seconds, Instant::now());
        if seconds > 0 && reload.is_none() {
            return self.message("Use a reload interval from 5 to 86400 seconds.");
        }
        if let Some(e) = self.model.borrow_mut().extra.get_mut(&id) {
            e.reload = reload;
        }
        self.refresh_controls();
    }

    pub(super) fn stop_timers(&self) {
        for state in self.model.borrow_mut().extra.values_mut() {
            state.reload = None;
        }
        self.refresh_controls();
    }

    pub(super) fn keep_awake(self: &Rc<Self>, id: TabId) {
        let mut model = self.model.borrow_mut();
        let e = model.extra.entry(id).or_default();
        e.keep_awake = !e.keep_awake;
        drop(model);
        self.changed();
        self.refresh_controls();
    }
}

impl Browser {
    pub(super) fn title_prompt(self: &Rc<Self>, id: TabId) {
        let m = self.model.borrow();
        let Some(t) = m.tabs.get(id) else {
            return;
        };
        let text = m
            .extra
            .get(&id)
            .map_or(t.title.as_str(), |e| e.display_title(&t.title));
        self.prompt_text("Tab name", text, 150, move |w, value| {
            if let Some(e) = w.model.borrow_mut().extra.get_mut(&id) {
                e.custom_title = (!value.is_empty()).then(|| value.to_owned());
            }
            w.update(id, false);
        })
    }

    pub(super) fn tab_clicked(self: &Rc<Self>, id: TabId) {
        if self.active() == id && self.shared.settings.borrow().tabs.minimise_active {
            let m = self.model.borrow();
            let prev = m
                .recent
                .iter()
                .rev()
                .copied()
                .find(|&old| old != id && m.spaces.active().tabs().contains(&old));
            drop(m);
            if let Some(prev) = prev {
                return self.select(prev);
            }
        }
        self.select(id);
    }

    pub(super) fn opening_tab(self: &Rc<Self>, private: bool) {
        let (target, focus) = {
            let s = self.shared.settings.borrow();
            (
                opts::new_tab_address(&s.tabs, s.start.home_target()),
                s.tabs.focus_page,
            )
        };
        self.new_tab(private);
        if !private && let opts::NewTabTarget::Page(url) = target {
            self.navigate(url);
            if !focus {
                self.focus_address();
            }
        }
    }

    pub(super) fn interval_prompt(self: &Rc<Self>, id: TabId) {
        let previous = self
            .model
            .borrow()
            .extra
            .get(&id)
            .and_then(|s| s.reload)
            .map_or(60, |r| r.secs());
        self.prompt_text(
            "Reload interval in seconds (5–86400)",
            &previous.to_string(),
            5,
            move |w, value| {
                w.set_interval(id, value.parse().unwrap_or(1));
            },
        );
    }
}
