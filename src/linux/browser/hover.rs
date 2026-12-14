//! One browser-owned hover surface. Anchor rectangles come from the chrome,
//! and commands are valid only for the live card and the rows it displayed.
use super::*;
use crate::{
    chrome::{
        island_menu as island,
        tab_card::{self, Marker},
    },
    chrome_host::{
        self as host, assets,
        protocol::{self as wire, Command, HoverAction, HoverRect, HoverTarget},
    },
    linux::ui,
    tab_groups::TabGroupKey,
    thumbnail,
};

#[derive(Default)]
pub(super) struct Hover {
    view: RefCell<Option<WebView>>,
    ready: Cell<bool>,
    editing: Cell<bool>,
    inside: Cell<bool>,
    generation: Cell<u32>,
    card: RefCell<Option<Card>>,
    bounds: Cell<Option<gdk::Rectangle>>,
    anchor: Cell<(i32, i32, i32, i32)>,
    thumbs: RefCell<HashMap<TabId, Vec<u8>>>,
    markers: RefCell<HashMap<TabId, Marker>>,
    groups: RefCell<HashMap<TabGroupKey, Marker>>,
}

#[derive(Clone)]
enum Card {
    Tip(String),
    Tab(TabId, Option<u32>),
    Group(TabGroupKey, Vec<TabId>),
}

impl Hover {
    pub(super) fn forget(&self, id: TabId) {
        self.thumbs.borrow_mut().remove(&id);
    }

    pub(super) fn engaged(&self) -> bool {
        self.inside.get() || self.editing.get()
    }

    pub(super) fn clear_images(&self) {
        self.thumbs.borrow_mut().clear();
    }

    fn token(&self) -> u32 {
        let next = self.generation.get().wrapping_add(1).max(1);
        self.generation.set(next);
        next
    }

    pub(super) fn marker(&self, tab: TabId, group: Option<&TabGroupKey>) -> Option<Marker> {
        if let Some(key) = group {
            self.groups.borrow().get(key).copied()
        } else {
            self.markers.borrow().get(&tab).copied()
        }
    }

    pub(super) fn prune(&self, m: &Model) {
        self.markers
            .borrow_mut()
            .retain(|&id, _| m.tabs.get(id).is_some());
        self.thumbs
            .borrow_mut()
            .retain(|&id, _| m.tabs.get(id).is_some());
    }
}

impl Browser {
    pub(super) fn preview_later(self: &Rc<Self>, id: TabId, view: &WebView) {
        if !self.shared.settings.borrow().tab_preview_images
            || self.private(id)
            || self.shared.profile.is_guest()
        {
            return;
        }
        let Some(uri) = view.uri().filter(|u| engine::web_url(u).is_some()) else {
            return;
        };
        glib::spawn_future_local(glib::clone!(
            #[weak(rename_to=w)]
            self,
            #[weak]
            view,
            async move {
                glib::timeout_future(Duration::from_millis(450)).await;
                let valid = || {
                    w.shared.settings.borrow().tab_preview_images
                        && w.views.borrow().get(&id) == Some(&view)
                        && view.uri().as_ref() == Some(&uri)
                };
                if !valid() || !view.is_mapped() || view.is_loading() {
                    return;
                }
                let Some(data) = preview_image(&view).await else {
                    return;
                };
                if valid() {
                    w.hover.thumbs.borrow_mut().insert(id, data);
                }
            }
        ));
    }

    pub(super) fn marker_menu(&self, id: TabId) -> menu::Item {
        let current = self.hover.marker(id, self.group_for(id).as_ref());
        let values = tab_card::MARKERS
            .into_iter()
            .map(|marker| {
                menu::item(format!("mark-{}", marker.id()), marker.label(), "")
                    .checked(Some(marker) == current)
            })
            .collect();
        menu::submenu("Tab marker", "", values)
    }

    pub(super) fn mark_tab(&self, id: TabId, chosen: Marker) {
        let group = self.group_for(id);
        let current = self.hover.marker(id, group.as_ref());
        let marker = tab_card::toggle_marker(current, chosen);
        if let Some(key) = group {
            let mut entries = self.hover.groups.borrow_mut();
            entries.remove(&key);
            if let Some(marker) = marker {
                entries.insert(key, marker);
            }
        } else {
            let mut entries = self.hover.markers.borrow_mut();
            entries.remove(&id);
            if let Some(marker) = marker {
                entries.insert(id, marker);
            }
        }
        self.refresh_controls();
    }

    pub(super) fn hide_hover(&self) {
        self.hover.token();
        self.hover.card.take();
        self.hover.inside.set(false);
        self.hover.editing.set(false);
        if let Some(view) = self.hover.view.borrow().as_ref() {
            view.set_visible(false);
        }
    }

    fn leave_hover(self: &Rc<Self>) {
        let tok = self.hover.generation.get();
        glib::timeout_add_local_once(
            Duration::from_millis(180),
            self.callback(move |w| {
                let hover = &w.hover;
                if tok == hover.generation.get() && !hover.inside.get() && !hover.editing.get() {
                    w.hide_hover()
                }
            }),
        );
    }

    pub(super) fn hover_command(self: &Rc<Self>, surface: &WebView, command: Command) {
        // A group's handle advertises a plain tooltip too. The interactive
        // menu takes precedence while the pointer remains on that group.
        if matches!(command, Command::Tip { .. } | Command::TipOff)
            && matches!(
                *self.hover.card.borrow(),
                Some(Card::Group(..) | Card::Tab(..))
            )
        {
            return;
        }
        let (card, rect, delay) = match command {
            Command::Tip { text, rect } => (Card::Tip(text), rect, 120),
            Command::Hover(HoverTarget::Tab { id, rect }) => {
                let Some(tab) = host::tab_from_wire(id, &self.model.borrow().visible()) else {
                    return;
                };
                if tab == self.active() {
                    return self.hide_hover();
                }
                (Card::Tab(tab, None), rect, 400)
            }
            Command::Hover(HoverTarget::Ball { key, rect }) => {
                let Some(key) = self.key_by_wire(key) else {
                    return;
                };
                let rows = self.members(&key);
                (Card::Group(key, rows), rect, 300)
            }
            Command::Hover(HoverTarget::None) | Command::TipOff => return self.leave_hover(),
            _ => return,
        };
        if self.hover.editing.get() {
            return;
        }
        self.hide_hover();
        let Some(bounds) = surface.compute_bounds(&self.overlay) else {
            return;
        };
        let HoverRect { x, y, w, h } = rect;
        self.hover.anchor.set((
            bounds.x() as i32 + x as i32,
            bounds.y() as i32 + y as i32,
            w as i32,
            h as i32,
        ));
        let tok = self.hover.token();
        self.hover.card.replace(Some(card));
        glib::timeout_add_local_once(
            Duration::from_millis(delay),
            self.callback(move |w| {
                if w.hover.generation.get() != tok {
                    return;
                }
                if w.popup.borrow().is_some() || w.suggestions_visible() || !w.window.is_active() {
                    return w.hide_hover();
                }
                w.show_hover(tok);
            }),
        );
    }

    fn show_hover(self: &Rc<Self>, tok: u32) {
        let Some(ctx) = self.shared.ui.as_ref() else {
            return;
        };
        let existing = self.hover.view.borrow().clone();
        let view = if let Some(view) = existing {
            view
        } else {
            let view = ctx.view(
                assets::HOVER_START_URL,
                glib::clone!(
                    #[weak(rename_to=w)]
                    self,
                    move |v, cmd| w.hover_event(v, cmd)
                ),
            );
            // WebKit's natural size can lag the new document. Allocate only
            // the current measured bounds, including when the next card shrinks.
            self.overlay.connect_get_child_position(glib::clone!(
                #[weak(rename_to=w)]
                self,
                #[upgrade_or]
                None,
                move |_, child| {
                    if w.hover.view.borrow().as_ref().map(|v| v.upcast_ref()) == Some(child) {
                        w.hover.bounds.get()
                    } else {
                        None
                    }
                }
            ));
            view.add_css_class("browser-popup");
            self.hover
                .bounds
                .set(Some(gdk::Rectangle::new(0, 0, 288, 64)));
            let motion = gtk::EventControllerMotion::new();
            motion.connect_enter(glib::clone!(
                #[weak(rename_to=w)]
                self,
                move |_, _, _| w.hover.inside.set(true)
            ));
            motion.connect_leave(glib::clone!(
                #[weak(rename_to=w)]
                self,
                move |_| {
                    w.hover.inside.set(false);
                    w.leave_hover();
                }
            ));
            view.add_controller(motion);
            self.overlay.add_overlay(&view);
            self.hover.view.replace(Some(view.clone()));
            view
        };
        let card = self.hover.card.borrow().clone();
        view.set_can_target(matches!(card, Some(Card::Group(..))));
        view.set_opacity(0.);
        view.set_visible(true);
        if self.hover.ready.get() {
            self.render_hover(&view);
        }
        if let Some(Card::Tab(id, _)) = card
            && self.shared.settings.borrow().tab_preview_memory
            && !self.private(id)
            && !self.shared.profile.is_guest()
            && let Some(page) = self.views.borrow().get(&id).cloned()
        {
            glib::spawn_future_local(glib::clone!(
                #[weak(rename_to=w)]
                self,
                async move {
                    let Some(mb) = w.shared.pages.measure(&page).await else {
                        return;
                    };
                    if tok == w.hover.generation.get()
                        && w.views.borrow().get(&id) == Some(&page)
                        && w.shared.settings.borrow().tab_preview_memory
                    {
                        w.hover.card.replace(Some(Card::Tab(id, Some(mb))));
                        if w.hover.ready.get() {
                            w.render_hover(&view);
                        }
                    }
                }
            ));
        }
    }

    fn render_hover(&self, view: &WebView) {
        let tok = self.hover.generation.get();
        let m = self.model.borrow();
        let icons = self.icons.borrow();
        let active = m.tabs.active();
        let title = |id: TabId| {
            let Some(t) = m.tabs.get(id) else {
                return String::new();
            };
            let fallback = if t.title.is_empty() {
                t.url.as_deref().unwrap_or("New tab")
            } else {
                &t.title
            };
            m.extra
                .get(&id)
                .map_or(fallback, |e| e.display_title(fallback))
                .to_owned()
        };
        let json = match self.hover.card.borrow().as_ref() {
            Some(Card::Tip(text)) => wire::tooltip_json(tok, text),
            Some(Card::Tab(id, mb)) => {
                let Some(tab) = m.tabs.get(*id) else { return };
                let url = tab.url.as_deref().unwrap_or_default();
                let asleep = m.extra.get(id).is_some_and(|e| e.hibernated);
                let preview = !asleep
                    && self.shared.settings.borrow().tab_preview_images
                    && !self.private(*id)
                    && !self.shared.profile.is_guest()
                    && engine::web_url(url).is_some();
                let card = wire::HoverCard {
                    title: title(*id),
                    host: host::split::display_host(url),
                    marker: self
                        .hover
                        .marker(*id, self.group_for(*id).as_ref())
                        .map(Marker::id),
                    markers: theme::MARKER_COLOURS
                        .into_iter()
                        .map(host::css_colour)
                        .collect(),
                    png: icons.get(id).cloned(),
                    sleeping: asleep,
                    preview,
                    thumb: if preview {
                        self.hover.thumbs.borrow().get(id).cloned()
                    } else {
                        None
                    },
                    memory_mb: *mb,
                };
                wire::card_json(tok, &card)
            }
            Some(Card::Group(key, members)) => {
                let prefs = m.preferences();
                let rows = members
                    .iter()
                    .take(island::MAX_ROWS)
                    .map(|id| wire::HoverRow {
                        title: title(*id),
                        active: *id == active,
                        png: icons.get(id).cloned(),
                    })
                    .collect();
                let card = wire::HoverIsland {
                    name: prefs.group_name(key).unwrap_or_default().to_owned(),
                    hint: island::PLACEHOLDER.into(),
                    slot: island::swatch_slot(prefs.group_colour(key)),
                    swatches: std::iter::once(self.browser_palette().0.tab_group_accent)
                        .chain(theme::ISLAND_COLOURS)
                        .map(host::css_colour)
                        .collect(),
                    rows,
                    more: members.len().saturating_sub(island::MAX_ROWS),
                    close: island::close_label(members.len()),
                };
                wire::island_json(tok, &card, false)
            }
            None => return,
        };
        let mut theme = self.view_state().theme_only();
        theme.solid = false;
        ui::send(view, &[theme.to_json(), json]);
    }

    fn hover_event(self: &Rc<Self>, view: &WebView, cmd: Command) {
        if self.hover.view.borrow().as_ref() != Some(view) {
            return;
        }
        let token = self.hover.generation.get();
        match cmd {
            Command::Ready => {
                self.hover.ready.set(true);
                self.render_hover(view);
            }
            Command::PopupSize { tok, w, h, .. }
                if tok == token && self.hover.card.borrow().is_some() =>
            {
                let (x, y, width, height) = self.hover.anchor.get();
                let (w, h) = (i32::from(w), i32::from(h));
                let (x, y) = if self.tabs.orientation() == Vertical
                    && y >= 0
                    && width <= self.tab_host.width()
                {
                    let side = if x > self.overlay.width() / 2 {
                        x - w - 4
                    } else {
                        x + width + 4
                    };
                    (side, y)
                } else {
                    let at = if y + height + h + 4 > self.overlay.height() {
                        y - h - 4
                    } else {
                        y + height + 4
                    };
                    (x + (width - w) / 2, at)
                };
                let width = self.overlay.width().max(1);
                let height = self.overlay.height().max(1);
                let w = w.clamp(1, width);
                let h = h.clamp(1, height);
                self.hover.bounds.set(Some(gdk::Rectangle::new(
                    x.clamp(0, width - w),
                    y.clamp(0, height - h),
                    w,
                    h,
                )));
                self.overlay.queue_allocate();
                view.set_opacity(1.);
            }
            Command::HoverAct { tok, action } if tok == token => {
                let Some(Card::Group(key, rows)) = self.hover.card.borrow().clone() else {
                    return;
                };
                if self.members(&key) != rows {
                    return self.hide_hover();
                }
                match action {
                    HoverAction::Focus => {
                        self.hover.editing.set(true);
                        view.grab_focus();
                    }
                    HoverAction::Dismiss => {
                        self.hide_hover();
                        if let Some(page) = self.view() {
                            page.grab_focus();
                        }
                    }
                    HoverAction::Name(text) => {
                        self.change_groups(|m| {
                            let _ = m.groups.current.preferences.set_group_name(&key, &text);
                        });
                    }
                    HoverAction::Row(n) => {
                        if let Some(&id) = rows.get(usize::from(n)) {
                            self.select(id);
                        }
                    }
                    HoverAction::Swatch(n) if usize::from(n) < island::SWATCH_COUNT => {
                        let colour = island::swatch_colour(usize::from(n));
                        self.change_groups(|m| {
                            let _ = m.groups.current.preferences.set_group_colour(&key, colour);
                        });
                        self.render_hover(view);
                    }
                    HoverAction::CloseIsland => {
                        self.hide_hover();
                        self.close_tabs(rows);
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
}

async fn preview_image(view: &WebView) -> Option<Vec<u8>> {
    if i64::from(view.width()) * i64::from(view.height()) * i64::from(view.scale_factor()).pow(2)
        > 16_000_000
    {
        return None;
    }
    let texture = view
        .snapshot_future(
            webkit6::SnapshotRegion::Visible,
            webkit6::SnapshotOptions::empty(),
        )
        .await
        .ok()?;
    let bitmap = gdk::pixbuf_get_from_texture(&texture)?;
    let (width, height) = thumbnail::fit(
        bitmap.width() as u32,
        bitmap.height() as u32,
        thumbnail::THUMB_W,
        thumbnail::THUMB_H,
    );
    let thumb = bitmap.scale_simple(
        width as i32,
        height as i32,
        gtk::gdk_pixbuf::InterpType::Bilinear,
    )?;
    let bytes = thumb.save_to_bufferv("jpeg", &[("quality", "76")]).ok()?;
    thumbnail::sendable(&bytes).then_some(bytes)
}
