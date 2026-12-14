//! Follow a held tab inside its window. GTK gives the compositor the final
//! position of any new window, including on Wayland.
use super::*;
use crate::chrome_host::{
    self as host,
    tab_drag::{self as drag, GhostEnd, GhostKind, GhostSignal, TabDragCommand as Action},
};
use std::time::Instant;

type Point = (i32, i32);

#[derive(Clone, Copy)]
struct Landing {
    from: Point,
    target: Option<Point>,
    start: Instant,
}

pub(super) struct Ghost {
    raw: u32,
    tab: TabId,
    strip: WebView,
    card: gtk::Box,
    grab: (u32, u32),
    size: Point,
    position: Cell<Point>,
    pointer: Cell<Option<Point>>,
    last: Cell<Instant>,
    up: Cell<Option<Instant>>,
    landing: Cell<Option<Landing>>,
    accepted: Cell<bool>,
}

fn elapsed(at: Instant) -> u32 {
    at.elapsed().as_millis().min(u32::MAX as u128) as u32
}

impl Ghost {
    fn signal(&self, signal: GhostSignal) {
        super::super::ui::send(&self.strip, &[drag::ghost_json(signal, self.raw)]);
    }

    fn place(&self, layer: &gtk::Overlay, at: Point) {
        if self.position.replace(at) != at {
            layer.queue_allocate();
        }
    }
}

impl Browser {
    pub(super) fn connect_ghost(self: &Rc<Self>) {
        // Device::modifier_state only includes keyboard modifiers on some
        // backends. Observe the actual release, including after pointer capture.
        let release = gtk::EventControllerLegacy::new();
        release.set_propagation_phase(gtk::PropagationPhase::Capture);
        release.connect_event(glib::clone!(
            #[weak(rename_to=w)]
            self,
            #[upgrade_or]
            Propagation::Proceed,
            move |_, event| {
                if event.event_type() == gdk::EventType::ButtonRelease
                    && let Some(g) = w.dragging.borrow().as_ref()
                {
                    g.up.set(Some(Instant::now()));
                }
                Propagation::Proceed
            }
        ));
        self.window.add_controller(release);
        self.overlay.connect_get_child_position(glib::clone!(
            #[weak(rename_to=w)]
            self,
            #[upgrade_or]
            None,
            move |_, child| {
                let slot = w.dragging.borrow();
                let g = slot.as_ref()?;
                if child != &g.card {
                    return None;
                }
                let (x, y) = g.position.get();
                Some(gdk::Rectangle::new(x, y, g.size.0, g.size.1))
            }
        ));
    }

    pub(super) fn raise_ghost(&self, above: &WebView) {
        if let Some(g) = self.dragging.borrow().as_ref() {
            g.card.insert_after(&self.overlay, Some(above));
        }
    }

    fn cursor(&self) -> Option<Point> {
        let (_, _, x, y) = self.pointer()?;
        let (dx, dy) = self.window.surface_transform();
        Some(((x - dx).round() as i32, (y - dy).round() as i32))
    }

    pub(super) fn track_drop(&self, strip: &WebView, id: u32, x: i32, y: i32) {
        if let Some(g) = self.dragging.borrow().as_ref().filter(|g| g.raw == id)
            && let Some(origin) = strip.compute_bounds(&self.overlay)
        {
            let at = host::split::css_to_screen(
                (origin.x() as i32, origin.y() as i32),
                strip.zoom_level() as f32,
                x,
                y,
            );
            g.pointer.set(Some(at));
        }
    }

    pub(super) fn accept_drop(&self, id: u32) {
        if let Some(g) = self.dragging.borrow().as_ref().filter(|g| g.raw == id) {
            g.accepted.set(true);
        }
    }

    fn remove_ghost(&self, signal: GhostSignal) {
        if let Some(g) = self.dragging.take() {
            self.overlay.remove_overlay(&g.card);
            g.signal(signal);
        }
    }

    fn move_ghost(&self, g: &Ghost) -> glib::ControlFlow {
        if !self
            .dragging
            .borrow()
            .as_ref()
            .is_some_and(|held| held.card == g.card)
        {
            return glib::ControlFlow::Break;
        }
        if let Some(land) = g.landing.get() {
            let ms = elapsed(land.start);
            let done = match land.target {
                Some(to) => {
                    let t = drag::ease_out((ms as f32 / drag::GLIDE_MS as f32).min(1.));
                    g.place(&self.overlay, drag::lerp_point(land.from, to, t));
                    ms >= drag::GLIDE_MS + drag::LAND_HOLD_MS
                }
                None => {
                    g.card
                        .set_opacity((1. - f64::from(ms) / f64::from(drag::FADE_MS)).max(0.));
                    ms >= drag::FADE_MS
                }
            };
            if done {
                self.remove_ghost(GhostSignal::Land);
                return glib::ControlFlow::Break;
            }
        } else {
            if drag::watchdog(
                elapsed(g.last.get()),
                g.up.get().map_or(0, elapsed),
                self.window.is_visible() && self.model.borrow().tabs.get(g.tab).is_some(),
            ) == drag::Watch::Abort
            {
                self.remove_ghost(GhostSignal::Gone);
                self.end_drop();
                return glib::ControlFlow::Break;
            }
            if let Some(at) = self.cursor().or(g.pointer.get()) {
                g.place(&self.overlay, drag::body_origin(at, g.grab, 1.));
            }
        }
        glib::ControlFlow::Continue
    }

    pub(super) fn tab_drag(self: &Rc<Self>, strip: &WebView, action: Action) {
        let id = action.id();
        if let Action::Start {
            kind,
            w,
            h,
            gx,
            gy,
            close,
            ..
        } = action
        {
            self.remove_ghost(GhostSignal::Gone);
            let Some(tab) = host::tab_from_wire(id, &self.model.borrow().visible()) else {
                return;
            };
            let Some(at) = self.cursor() else { return };
            let grab = (gx, gy);
            let size = drag::body_size(w, h, 1.);
            let card = gtk::Box::new(Horizontal, 6);
            card.set_can_target(false);
            card.set_focusable(false);
            card.add_css_class("bowser-ghost");
            let icon = gtk::Image::from_icon_name("web-browser-symbolic");
            if let Some(texture) = self.views.borrow().get(&tab).and_then(|v| v.favicon()) {
                icon.set_paintable(Some(&texture));
            }
            icon.set_pixel_size(16);
            icon.set_hexpand(true);
            card.append(&icon);
            if kind != GhostKind::Tile && w >= 65 {
                let Some(tab) = self.model.borrow().tabs.get(tab).cloned() else {
                    return;
                };
                let title = if tab.title.is_empty() {
                    tab.url.as_deref().unwrap_or("New tab")
                } else {
                    &tab.title
                };
                icon.set_hexpand(false);
                let label = gtk::Label::builder()
                    .label(title)
                    .hexpand(true)
                    .xalign(0.)
                    .ellipsize(gtk::pango::EllipsizeMode::End)
                    .build();
                card.append(&label);
                if close && w > 95 {
                    let x = gtk::Image::from_icon_name("window-close-symbolic");
                    if self.shared.settings.borrow().tabs.close_button_left {
                        card.prepend(&x)
                    } else {
                        card.append(&x)
                    }
                }
            }
            let ghost = Rc::new(Ghost {
                raw: id,
                tab,
                card,
                strip: strip.clone(),
                grab,
                size,
                position: Cell::new(drag::body_origin(at, grab, 1.)),
                pointer: Cell::default(),
                last: Cell::new(Instant::now()),
                up: Cell::default(),
                accepted: Cell::default(),
                landing: Cell::default(),
            });
            self.dragging.replace(Some(ghost.clone()));
            self.overlay.add_overlay(&ghost.card);
            ghost.signal(GhostSignal::Shown);
            self.overlay.add_tick_callback(glib::clone!(
                #[weak(rename_to=w)]
                self,
                #[weak]
                ghost,
                #[upgrade_or]
                glib::ControlFlow::Break,
                move |_, _| w.move_ghost(&ghost)
            ));
            return;
        }
        let Some(g) = self.dragging.borrow().clone().filter(|g| g.raw == id) else {
            return;
        };
        g.last.set(Instant::now());
        match action {
            Action::Move { floating, .. } => g.card.set_opacity(if floating {
                f64::from(drag::FLOAT_ALPHA) / 255.
            } else {
                1.
            }),
            Action::End { end, .. } => {
                let (x, y) = match end {
                    GhostEnd::None => return self.remove_ghost(GhostSignal::Land),
                    GhostEnd::Settle { x, y } | GhostEnd::Drop { x, y } => (x, y),
                };
                let accepted =
                    g.accepted.get() || (matches!(end, GhostEnd::Drop { .. }) && self.tear_off(&g));
                let target = strip
                    .compute_bounds(&self.overlay)
                    .filter(|_| !accepted)
                    .map(|r| drag::slot_origin((r.x() as i32, r.y() as i32), 1., x, y));
                g.landing.set(Some(Landing {
                    from: g.position.get(),
                    target,
                    start: Instant::now(),
                }));
                self.end_drop();
            }
            Action::Start { .. } => {}
        }
    }

    fn movable_url(&self, id: TabId) -> Option<Url> {
        let m = self.model.borrow();
        let tab = m.tabs.get(id)?;
        if m.private.contains(&id) || tab.pinned || self.popout_for(id) {
            return None;
        }
        let url = Url::parse(tab.url.as_deref()?).ok()?;
        if !profile::can_open_in_new_window(&url) {
            return None;
        }
        if let Some(view) = self.views.borrow().get(&id) {
            use webkit6::MediaCaptureState::None as Inactive;
            if view.is_loading()
                || view.is_playing_audio()
                || view.camera_capture_state() != Inactive
                || view.microphone_capture_state() != Inactive
                || view.display_capture_state() != Inactive
                || self
                    .shared
                    .active_downloads
                    .borrow()
                    .values()
                    .any(|d| d.web_view().as_ref() == Some(view))
            {
                return None;
            }
        }
        Some(url)
    }

    pub(super) fn can_detach(&self, id: TabId) -> bool {
        self.model.borrow().tabs.len() > 1 && self.movable_url(id).is_some()
    }

    fn tear_off(self: &Rc<Self>, g: &Ghost) -> bool {
        let surface = self
            .overlay
            .display()
            .default_seat()
            .and_then(|s| s.pointer())
            .and_then(|d| d.surface_at_position().0);
        let destination = surface.as_ref().and_then(|surface| {
            self.shared
                .windows
                .borrow()
                .iter()
                .find(|w| {
                    w.window != self.window
                        && w.window.is_visible()
                        && w.window.surface().as_ref() == Some(surface)
                })
                .cloned()
        });
        if destination.is_none() {
            let Some((x, y)) = self.cursor().or(g.pointer.get()) else {
                return false;
            };
            let point = gtk::graphene::Point::new(x as f32, y as f32);
            if [
                g.strip.compute_bounds(&self.overlay),
                self.viewport.compute_bounds(&self.overlay),
            ]
            .into_iter()
            .any(|bounds| bounds.is_none_or(|r| r.contains_point(&point)))
                || !self.can_detach(g.tab)
            {
                return false;
            }
        }
        if self.movable_url(g.tab).is_none() {
            return false;
        }
        self.transfer_tab(g.tab, destination);
        true
    }

    // A window owns its WebKit signal handlers. As on Windows the destination
    // reloads the committed address. Keep the source open if it has edits.
    pub(super) fn transfer_tab(self: &Rc<Self>, id: TabId, target: Option<Rc<Browser>>) {
        let Some(url) = self.movable_url(id) else {
            return;
        };
        let source = self.views.borrow().get(&id).cloned();
        glib::spawn_future_local(glib::clone!(
            #[weak(rename_to=w)]
            self,
            async move {
                if let Some(view) = &source
                    && !lifecycle::may_unload(view).await
                {
                    w.message("This tab is busy or has unsaved changes. It stayed open.");
                    return;
                }
                if !w.window.is_visible()
                    || w.views.borrow().get(&id) != source.as_ref()
                    || w.movable_url(id).as_ref() != Some(&url)
                {
                    return;
                }
                let only = w.model.borrow().tabs.len() == 1;
                if let Some(other) = target {
                    if other.window == w.window || !other.window.is_visible() {
                        return;
                    }
                    other.launch(vec![url]);
                    other.window.present();
                } else {
                    if only {
                        return;
                    }
                    let Some(app) = w.window.application() else {
                        return;
                    };
                    if let Err(error) = w.shared.window(&app, vec![url], None) {
                        return w.message(&error);
                    }
                }
                if only { w.window.close() } else { w.close(id) }
            }
        ));
    }
}
