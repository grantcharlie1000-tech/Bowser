//! Only an empty pane can send chooser commands, and a picker can fill only
//! its own slot. Closed-page indexes refer to the list sent to that picker.
use super::*;
use crate::{
    chrome_host::{
        self as host, assets,
        protocol::{Command, SplitCommand},
        split as wire,
    },
    linux::ui,
    split_view::{DropZone, Pane},
};

impl Browser {
    pub(in crate::linux::browser) fn split_with(self: &Rc<Self>, other: Option<TabId>) {
        let id = self.active();
        if !self.tileable(id) && !self.blank(id) {
            self.message("Open a web page to use split view.");
            return;
        }
        let target = if let Some(other) = other {
            if !self.tileable(other) || !self.model.borrow().visible().contains(&other) {
                return;
            }
            other
        } else {
            let private = self.private(id);
            self.model.borrow_mut().add(private, true)
        };
        if let Some(view) = SplitView::new(id, target, Pane::Right) {
            self.display_layout(view);
        }
    }

    pub(super) fn blank(&self, id: TabId) -> bool {
        self.model
            .borrow()
            .tabs
            .get(id)
            .is_some_and(|t| t.url.is_none())
    }

    fn picker_content(&self, layout: SplitView, zone: DropZone, closed: &[String]) -> String {
        let m = self.model.borrow();
        let icons = self.icons.borrow();
        let entries = m
            .visible()
            .into_iter()
            .filter(|&id| !layout.contains(id) && self.tileable(id))
            .filter_map(|id| {
                let t = m.tabs.get(id)?;
                let url = t.url.as_deref()?;
                let title = if t.title.is_empty() { url } else { &t.title };
                let title = m.extra.get(&id).map_or(title, |e| e.display_title(title));
                Some((id, title, wire::display_host(url)))
            })
            .collect::<Vec<_>>();
        let tabs = entries
            .iter()
            .filter_map(|(id, title, host)| {
                Some(wire::PickTab {
                    id: host::tab_to_wire(*id)?,
                    title,
                    host,
                    private: m.private.contains(id),
                    png: icons.get(id).map(Vec::as_slice),
                })
            })
            .collect::<Vec<_>>();
        let hosts = closed
            .iter()
            .map(|u| wire::display_host(u))
            .collect::<Vec<_>>();
        let pages = closed
            .iter()
            .zip(&hosts)
            .map(|(title, host)| wire::PickClosed { title, host })
            .collect::<Vec<_>>();
        wire::pick_json(zone, &tabs, &pages)
    }

    pub(super) fn chooser(self: &Rc<Self>, id: TabId, layout: SplitView) -> Option<WebView> {
        let context = self.shared.ui.as_ref()?;
        let zone = layout.zone_of(layout.pane_for(id)?);
        let closed = if self.private(id) {
            Vec::new()
        } else {
            self.model
                .borrow()
                .closed
                .iter()
                .rev()
                .filter(|url| engine::web_url(url).is_some())
                .cloned()
                .collect()
        };
        let ready = Cell::new(false);
        let weak = Rc::downgrade(self);
        let picker = context.view(assets::SPLIT_START_URL, move |view, cmd| {
            let Some(w) = weak.upgrade() else { return };
            if w.tiles.pickers.borrow().get(&id) != Some(view) || !w.blank(id) {
                return;
            }
            let Some(layout) = w.model.borrow().split.filter(|v| v.contains(id)) else {
                return;
            };
            match cmd {
                Command::Ready => {
                    ready.set(true);
                    ui::send(
                        view,
                        &[
                            w.view_state().theme_only().to_json(),
                            w.picker_content(layout, zone, &closed),
                        ],
                    );
                }
                Command::Split(action) if ready.get() => w.pick(id, layout, &closed, action),
                _ => {}
            }
        });
        picker.set_hexpand(true);
        picker.set_vexpand(true);
        picker.connect_web_process_terminated(glib::clone!(
            #[weak(rename_to=w)]
            self,
            move |view, _| {
                if w.tiles.pickers.borrow().get(&id) == Some(view) {
                    w.close(id);
                    w.message("The split chooser stopped. Reopen split view to try again.");
                }
            }
        ));
        Some(picker)
    }

    fn pick(
        self: &Rc<Self>,
        empty: TabId,
        mut layout: SplitView,
        closed: &[String],
        action: SplitCommand,
    ) {
        match action {
            SplitCommand::Pick { id } => {
                let Some(tab) = host::tab_from_wire(id, &self.model.borrow().visible()) else {
                    return;
                };
                if !self.tileable(tab) || !layout.fill_empty(empty, tab) {
                    return;
                }
                self.detach_tiles();
                {
                    let mut m = self.model.borrow_mut();
                    m.split = Some(layout);
                    m.select(tab);
                    m.close(empty);
                }
                self.switch();
            }
            SplitCommand::Reopen { n } => {
                if let Some(url) = closed.get(usize::from(n)).and_then(|u| engine::web_url(u)) {
                    self.select(empty);
                    self.navigate(url);
                }
            }
            SplitCommand::Go(text) => {
                self.select(empty);
                self.submit_text(&text, Default::default());
            }
            SplitCommand::Close => self.close(empty),
            SplitCommand::Focus => self.pane_focus(empty),
            SplitCommand::CutOut => self.cut_out(empty),
            _ => {}
        }
    }

    pub(in crate::linux::browser) fn split_options(self: &Rc<Self>) {
        use menu::item;
        let Some(view) = self.model.borrow().split else {
            return self.tile_command("toggle-split");
        };
        let mut rows = vec![
            item("untile", "Separate views", "unsplit"),
            item("swap-tiles", "Swap sides", "swap"),
            item(
                "turn-tiles",
                if view.orientation.is_stacked() {
                    "Side by side"
                } else {
                    "Top and bottom"
                },
                "split-stacked",
            ),
        ];
        for (pane, id) in view.panes() {
            let edge = match view.zone_of(pane) {
                DropZone::Left => "left",
                DropZone::Right => "right",
                DropZone::Top => "top",
                DropZone::Bottom => "bottom",
                DropZone::TopLeft => "top left",
                DropZone::TopRight => "top right",
                DropZone::BottomLeft => "bottom left",
                DropZone::BottomRight => "bottom right",
            };
            if self.tiles.cutouts.borrow().contains(&id) {
                rows.push(item(
                    format!("restore-{}", id.0),
                    &format!("Restore {edge} pane"),
                    "plus",
                ));
            }
            rows.push(item(
                format!("close-{}", id.0),
                &format!("Close {edge} pane"),
                "tab-close",
            ));
        }
        self.menu_list("split", rows, move |w, action| {
            if w.model.borrow().split.is_none_or(|v| !same_panes(view, v)) {
                return;
            }
            if let Some((kind, id)) = action.split_once('-')
                && let Ok(id) = id.parse::<u32>()
                && view.contains(TabId(id))
            {
                if kind == "close" {
                    w.close(TabId(id))
                } else {
                    w.restore_cut_out(TabId(id))
                }
            } else {
                w.tile_command(action)
            }
        });
    }
}
