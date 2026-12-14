//! Convert the strip's CSS coordinates to the visible page. Use the same
//! edge-entry threshold, corner rules and geometry as the Windows host.
use super::*;
use crate::{
    chrome_host::{
        self as host, assets,
        protocol::{Command, SplitCommand},
        split as wire,
    },
    drop_intent::{self, DropIntent},
    linux::ui,
    split_view::{self as split, DropPlan, DropZone},
};

#[derive(Default)]
pub(super) struct Drag {
    current: Cell<Option<(TabId, Option<DropZone>, DropIntent)>>,
    preview: RefCell<Option<WebView>>,
    message: RefCell<String>,
}

impl Browser {
    fn plan_drop(&self, tab: TabId, zone: DropZone) -> Option<DropPlan> {
        let m = self.model.borrow();
        if !self.tileable(tab) || (!self.tileable(self.active()) && !self.blank(self.active())) {
            return None;
        }
        let blank = m
            .split
            .and_then(|view| view.tabs().find(|&id| self.blank(id)));
        split::plan_drop(m.split, blank, self.active(), tab, zone)
    }

    fn apply_drop(self: &Rc<Self>, plan: DropPlan) {
        let (view, remove) = match plan {
            DropPlan::WithEmpty { tab, zone } => {
                let private = self.private(tab);
                let empty = self.model.borrow_mut().add(private, true);
                let Some(mut layout) = SplitView::at_edge(tab, empty, zone) else {
                    return;
                };
                layout.focus(zone.pane().other());
                (layout, [None, None])
            }
            DropPlan::Pair { view, leaving } => (view, [leaving, None]),
            DropPlan::Layout { view, leaving } => (view, leaving),
        };
        self.display_layout(view);
        for tab in remove.into_iter().flatten() {
            if !view.contains(tab) && self.blank(tab) {
                self.close(tab);
            }
        }
    }

    fn preview_drop(
        self: &Rc<Self>,
        tab: TabId,
        zone: DropZone,
        plan: DropPlan,
        page: split::Bounds,
    ) {
        let Some(context) = self.shared.ui.as_ref() else {
            return;
        };
        let title = self
            .model
            .borrow()
            .tabs
            .get(tab)
            .map(|t| t.title.clone())
            .unwrap_or_default();
        let edge = split::drop_target_zone(plan, tab, zone);
        let message = wire::drop_json(edge, &title);
        let drag = &self.tiles.drag;
        drag.message.replace(message.clone());
        let current = drag.preview.borrow().clone();
        let view = if let Some(view) = current {
            ui::send(&view, &[message]);
            view
        } else {
            let view = context.view(
                assets::SPLIT_START_URL,
                glib::clone!(
                    #[weak(rename_to=w)]
                    self,
                    move |view, cmd| {
                        if cmd == Command::Ready
                            && w.tiles.drag.preview.borrow().as_ref() == Some(view)
                        {
                            let mut theme = w.view_state().theme_only();
                            theme.solid = false;
                            ui::send(
                                view,
                                &[theme.to_json(), w.tiles.drag.message.borrow().clone()],
                            )
                        }
                    }
                ),
            );
            view.set_can_target(false);
            view.set_focusable(false);
            view.set_halign(gtk::Align::Start);
            view.set_valign(gtk::Align::Start);
            self.overlay.add_overlay(&view);
            self.raise_ghost(&view);
            drag.preview.replace(Some(view.clone()));
            view
        };
        let (l, t, r, b) = split::drop_target_rect(
            plan,
            tab,
            zone,
            page,
            split::MIN_PANE_DIP,
            split::MIN_PANE_HEIGHT_DIP,
            5,
        );
        view.set_margin_start(l.max(0));
        view.set_margin_top(t.max(0));
        view.set_size_request((r - l).max(1), (b - t).max(1));
        view.set_visible(true);
    }

    pub(in crate::linux::browser) fn end_drop(&self) {
        let drag = &self.tiles.drag;
        drag.current.take();
        if let Some(view) = drag.preview.take() {
            self.overlay.remove_overlay(&view);
        }
    }

    pub(in crate::linux::browser) fn drag_tile(
        self: &Rc<Self>,
        strip: &WebView,
        command: SplitCommand,
    ) {
        let drag = &self.tiles.drag;
        let tab = |raw| host::tab_from_wire(raw, &self.model.borrow().visible());
        if let SplitCommand::DragOver { id, x, y } = command {
            self.track_drop(strip, id, x, y);
        }
        if !self.shared.settings.borrow().split_edge_drop {
            return self.end_drop();
        }
        match command {
            SplitCommand::DragOver { id, x, y } => {
                let (Some(tab), Some(origin), Some(bounds)) = (
                    tab(id),
                    strip.compute_bounds(&self.overlay),
                    self.split.compute_bounds(&self.overlay),
                ) else {
                    return self.end_drop();
                };
                let page = (
                    bounds.x() as i32,
                    bounds.y() as i32,
                    (bounds.x() + bounds.width()) as i32,
                    (bounds.y() + bounds.height()) as i32,
                );
                let (x, y) = wire::css_to_screen(
                    (origin.x() as i32, origin.y() as i32),
                    strip.zoom_level() as f32,
                    x,
                    y,
                );
                let (_, previous, mut intent) = drag
                    .current
                    .get()
                    .filter(|&(t, _, _)| t == tab)
                    .unwrap_or((tab, None, DropIntent::default()));
                let corners = split::corners_allowed(self.model.borrow().split, tab);
                let target = drop_intent::intent_zone(page, x, y, previous, corners, &mut intent)
                    .and_then(|zone| self.plan_drop(tab, zone).map(|plan| (zone, plan)));
                let zone = target.map(|(zone, _)| zone);
                let old = drag.current.replace(Some((tab, zone, intent)));
                if old.is_some_and(|(t, z, _)| t == tab && z == zone) {
                    return;
                }
                if let Some((zone, plan)) = target {
                    self.preview_drop(tab, zone, plan, page)
                } else if let Some(view) = drag.preview.borrow().as_ref() {
                    view.set_visible(false)
                }
            }
            SplitCommand::Drop { id } => {
                let last = drag.current.get();
                self.end_drop();
                if let Some((dragged, Some(zone), _)) = last
                    && tab(id) == Some(dragged)
                    && let Some(plan) = self.plan_drop(dragged, zone)
                {
                    self.accept_drop(id);
                    self.apply_drop(plan);
                }
            }
            SplitCommand::DragEnd { .. } => self.end_drop(),
            _ => {}
        }
    }
}
