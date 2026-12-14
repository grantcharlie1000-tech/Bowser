//! A split is two halves, each optionally divided along the other axis.
//! Keep each web view attached to one GTK surface. Reparenting can discard
//! WebKit's backing store until the next document change or window resize.
use super::*;
use crate::{
    split_view::{Direction, Orientation, SplitView},
    stacks::{self, TileMode},
};

mod chooser;
mod cutout;
mod dividers;
mod drag;

#[derive(Default)]
pub(super) struct Tiles {
    drag: drag::Drag,
    mounted: Cell<Option<SplitView>>,
    pub(super) updating: Cell<bool>,
    slots: RefCell<HashMap<WebView, gtk::Box>>,
    frames: RefCell<HashMap<TabId, gtk::Box>>,
    pub(super) pickers: RefCell<HashMap<TabId, WebView>>,
    cutouts: RefCell<std::collections::HashSet<TabId>>,
    titles: RefCell<HashMap<TabId, gtk::Label>>,
    dividers: RefCell<Vec<gtk::Paned>>,
    generation: Cell<u64>,
}

impl Tiles {
    pub(super) fn contains(&self, id: TabId) -> bool {
        self.mounted.get().is_some_and(|view| view.contains(id))
    }
}

fn axis(orientation: Orientation) -> gtk::Orientation {
    if orientation.is_stacked() {
        Vertical
    } else {
        Horizontal
    }
}

fn length(paned: &gtk::Paned) -> i32 {
    if paned.orientation() == Vertical {
        paned.height()
    } else {
        paned.width()
    }
}

fn same_panes(a: SplitView, b: SplitView) -> bool {
    a.left == b.left && a.right == b.right && a.trail == b.trail && a.orientation == b.orientation
}

impl Browser {
    pub(super) fn connect_page_layer(self: &Rc<Self>) {
        self.divider_input();
        self.page_layer.connect_get_child_position(glib::clone!(
            #[weak(rename_to=w)]
            self,
            #[upgrade_or]
            None,
            move |layer, child| {
                let slots = w.tiles.slots.borrow();
                let slot = slots.get(child.downcast_ref::<WebView>()?)?;
                let rect = slot.compute_bounds(layer)?;
                Some(gdk::Rectangle::new(
                    rect.x().round() as i32,
                    rect.y().round() as i32,
                    (rect.width().round() as i32).max(1),
                    (rect.height().round() as i32).max(1),
                ))
            }
        ));
    }

    pub(super) fn display_pages(&self, visible: impl Fn(TabId) -> bool) {
        for (&id, view) in self.views.borrow().iter() {
            if !self.popout_for(id) {
                view.set_visible(visible(id));
            }
        }
        self.page_layer.queue_allocate();
    }

    pub(super) fn connect_divider(self: &Rc<Self>, paned: &gtk::Paned, secondary: bool) {
        paned.connect_position_notify(glib::clone!(
            #[weak(rename_to=w)]
            self,
            move |divider| {
                w.page_layer.queue_allocate();
                if w.tiles.updating.get() || w.tiles.mounted.get().is_none() || !divider.is_mapped()
                {
                    return;
                }
                let len = length(divider);
                if len <= 1 {
                    return;
                }
                let ratio = ((100 * divider.position() + len / 2) / len).clamp(0, 100) as u8;
                let changed = {
                    let mut model = w.model.borrow_mut();
                    let Some(view) = &mut model.split else {
                        return;
                    };
                    let old = *view;
                    if secondary {
                        view.set_cross_ratio(ratio);
                    } else {
                        view.set_ratio(ratio);
                    }
                    old != *view
                };
                if changed {
                    if secondary {
                        w.tiles.updating.set(true);
                        for sibling in w.tiles.dividers.borrow().iter().filter(|s| *s != divider) {
                            sibling.set_position(divider.position());
                        }
                        w.tiles.updating.set(false);
                    }
                    w.changed();
                }
            }
        ));
    }

    pub(super) fn detach_tiles(&self) {
        if self.tiles.mounted.take().is_none() {
            return;
        }
        self.tiles.updating.set(true);
        self.tiles
            .generation
            .set(self.tiles.generation.get().wrapping_add(1));
        gtk::prelude::GtkWindowExt::set_focus(&self.window, None::<&gtk::Widget>);
        self.tiles.slots.borrow_mut().clear();
        self.tiles.frames.borrow_mut().clear();
        self.clear_cutouts();
        self.tiles.pickers.borrow_mut().clear();
        self.tiles.titles.borrow_mut().clear();
        self.tiles.dividers.borrow_mut().clear();
        self.split.set_end_child(None::<&gtk::Widget>);
        if let Some(left) = self.stack.child_by_name("tiles") {
            self.stack.remove(&left);
        }
        self.tiles.updating.set(false);
    }

    pub(super) fn tile_title(&self, id: TabId, title: &str) {
        if let Some(label) = self.tiles.titles.borrow().get(&id) {
            label.set_text(title);
        }
    }

    fn tile_frame(self: &Rc<Self>, id: TabId, view: &WebView, title: bool) -> gtk::Box {
        let frame = gtk::Box::new(Vertical, 0);
        frame.add_css_class("bowser-tile");
        if title {
            let line = gtk::Box::new(Horizontal, 2);
            line.add_css_class("bowser-tile-title");
            let label = gtk::Label::builder()
                .hexpand(true)
                .xalign(0.)
                .ellipsize(gtk::pango::EllipsizeMode::End)
                .build();
            let tab = gtk::Button::new();
            tab.set_child(Some(&label));
            tab.set_has_frame(false);
            tab.set_hexpand(true);
            tab.connect_clicked(glib::clone!(
                #[weak(rename_to=w)]
                self,
                move |_| w.select(id)
            ));
            let close = button("window-close-symbolic", "Close pane");
            close.set_has_frame(false);
            close.connect_clicked(glib::clone!(
                #[weak(rename_to=w)]
                self,
                move |_| w.close(id)
            ));
            line.append(&tab);
            line.append(&close);
            frame.append(&line);
            self.tiles.titles.borrow_mut().insert(id, label);
        }
        if self.tiles.pickers.borrow().contains_key(&id) {
            frame.append(view);
        } else {
            let slot = gtk::Box::new(Vertical, 0);
            slot.set_vexpand(true);
            slot.set_hexpand(true);
            frame.append(&slot);
            self.tiles.slots.borrow_mut().insert(view.clone(), slot);
        }
        self.tiles.frames.borrow_mut().insert(id, frame.clone());
        frame
    }

    fn half(self: &Rc<Self>, view: SplitView, half: usize, tight: bool) -> gtk::Widget {
        let frames = self.tiles.frames.borrow();
        let main = &frames[&[view.left, view.right][half]];
        let Some(other) = view.trail[half] else {
            return main.clone().upcast();
        };
        let divider = gtk::Paned::builder()
            .orientation(axis(view.orientation.other()))
            .wide_handle(!tight)
            .start_child(main)
            .end_child(&frames[&other])
            .build();
        self.connect_divider(&divider, true);
        self.tiles.dividers.borrow_mut().push(divider.clone());
        divider.upcast()
    }

    fn tile_focus(&self, focus: TabId) {
        for (&id, frame) in self.tiles.frames.borrow().iter() {
            if id == focus {
                frame.add_css_class("active");
            } else {
                frame.remove_css_class("active");
            }
        }
    }

    pub(super) fn pane_focus(self: &Rc<Self>, id: TabId) {
        if self.tiles.updating.get()
            || id == self.active()
            || !self.model.borrow().split.is_some_and(|s| s.contains(id))
        {
            return;
        }
        self.model.borrow_mut().select(id);
        self.tile_focus(id);
        self.audio_policy();
        self.sync();
        self.changed();
    }

    pub(super) fn show_tiles(self: &Rc<Self>, layout: SplitView) -> bool {
        if !self
            .tiles
            .mounted
            .get()
            .is_some_and(|old| same_panes(old, layout))
        {
            self.detach_tiles();
            let Some(views) = layout
                .tabs()
                .map(|id| {
                    if self.blank(id) {
                        self.chooser(id, layout).map(|v| (id, v))
                    } else {
                        self.ensure_view(id).map(|v| (id, v))
                    }
                })
                .collect::<Option<Vec<_>>>()
            else {
                return false;
            };
            self.tiles.updating.set(true);
            gtk::prelude::GtkWindowExt::set_focus(&self.window, None::<&gtk::Widget>);
            let (titles, tight) = {
                let s = self.shared.settings.borrow();
                (s.tabs.tile_titles, s.tabs.tile_tight)
            };
            for (id, v) in views {
                let empty = self.blank(id);
                if empty {
                    self.tiles.pickers.borrow_mut().insert(id, v.clone());
                }
                self.tile_frame(id, &v, titles && !empty);
                self.update(id, false);
            }
            self.split.set_orientation(axis(layout.orientation));
            self.split.set_wide_handle(!tight);
            let left = self.half(layout, 0, tight);
            let right = self.half(layout, 1, tight);
            self.stack.add_named(&left, Some("tiles"));
            self.stack.set_visible_child(&left);
            self.split.set_end_child(Some(&right));
            self.tiles.mounted.set(Some(layout));
            self.display_pages(|id| layout.contains(id));
            let generation = self.tiles.generation.get();
            // Wait for nested Paned widgets to receive their first allocation.
            self.split.add_tick_callback(glib::clone!(
                #[weak(rename_to=w)]
                self,
                #[upgrade_or]
                glib::ControlFlow::Break,
                move |divider, _| {
                    if w.tiles.generation.get() != generation {
                        return glib::ControlFlow::Break;
                    }
                    if length(divider) <= 1
                        || w.tiles.dividers.borrow().iter().any(|d| length(d) <= 1)
                    {
                        return glib::ControlFlow::Continue;
                    }
                    divider.set_position(length(divider) * i32::from(layout.ratio) / 100);
                    for d in w.tiles.dividers.borrow().iter() {
                        d.set_position(length(d) * i32::from(layout.cross_ratio) / 100);
                    }
                    w.tiles.updating.set(false);
                    glib::ControlFlow::Break
                }
            ));
        }
        let focus = layout.focused_tab();
        self.tile_focus(focus);
        if self.tiles.cutouts.borrow().contains(&focus) {
            self.restore_cut_out(focus);
        } else if let Some(view) = self.views.borrow().get(&focus) {
            view.grab_focus();
        } else if let Some(view) = self.tiles.pickers.borrow().get(&focus) {
            view.grab_focus();
        }
        true
    }

    pub(super) fn tile_commands(&self) -> menu::Item {
        use menu::{item, submenu};
        let tiled = self.model.borrow().split.is_some();
        submenu(
            "Tile tabs",
            "grid",
            vec![
                item("tile-vertical", "Side by side", "split-view"),
                item("tile-horizontal", "Top and bottom", "split-view"),
                item("tile-grid", "Grid", "grid"),
                item("turn-tiles", "Rotate layout", "").enabled(tiled),
                item("swap-tiles", "Swap sides", "").enabled(tiled),
                item("untile", "Untile", "").enabled(tiled),
            ],
        )
    }

    pub(super) fn tile_command(self: &Rc<Self>, command: &str) {
        let old = self.model.borrow().split;
        if command == "untile" || (command == "toggle-split" && old.is_some()) {
            self.unsplit();
            self.show_active();
            self.changed();
            return;
        }
        if command == "toggle-split" && self.shared.ui.is_some() {
            self.split_with(None);
            return;
        }
        if matches!(command, "turn-tiles" | "swap-tiles") {
            if let Some(mut layout) = old {
                if command == "turn-tiles" {
                    layout.turn();
                } else {
                    layout.swap();
                }
                self.display_layout(layout);
            }
            return;
        }
        let active = self.active();
        let mode = match command {
            "tile-horizontal" => TileMode::Horizontal,
            "tile-grid" => TileMode::Grid,
            _ => TileMode::Vertical,
        };
        let available = self
            .strip_rows()
            .into_iter()
            .map(|p| p.0)
            .filter(|&id| self.tileable(id))
            .collect::<Vec<_>>();
        let mut targets = stacks::tile_targets(&self.group_targets(), &self.stack_members(active));
        targets.retain(|id| available.contains(id));
        if targets.len() < 2 || command == "toggle-split" {
            let limit = if mode == TileMode::Grid { 4 } else { 2 };
            targets = available
                .iter()
                .copied()
                .filter(|&id| id != active)
                .take(limit - 1)
                .collect();
            if available.contains(&active) {
                targets.insert(0, active);
            }
        }
        if let Some(view) = stacks::tile_layout(&targets, mode, active) {
            self.display_layout(view);
        } else {
            self.message("Open two pages in this workspace to split the view.");
        }
    }

    pub(super) fn tileable(&self, id: TabId) -> bool {
        self.model
            .borrow()
            .tabs
            .get(id)
            .and_then(|t| t.url.as_deref())
            .is_some_and(|u| engine::web_url(u).is_some() || u.starts_with("file:"))
    }

    pub(super) fn display_layout(self: &Rc<Self>, layout: SplitView) {
        {
            let mut m = self.model.borrow_mut();
            m.parked = None;
            m.split = Some(layout);
        }
        self.select(layout.focused_tab());
    }

    pub(super) fn focus_neighbour(self: &Rc<Self>, command: &str) {
        let current = self.model.borrow().split;
        let direction = match command {
            "focus-split-left" => Direction::Left,
            "focus-split-up" => Direction::Up,
            "focus-split-down" => Direction::Down,
            _ => Direction::Right,
        };
        if let Some(view) = current
            && let Some(pane) = view.neighbour(direction)
        {
            self.select(view.tab(pane));
        }
    }
}
