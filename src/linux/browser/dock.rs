//! Browser-owned panels share a dock on the edge opposite any vertical tab strip.
use super::*;
use crate::{
    bookmarks::{BookmarkStore, Removed},
    chrome_host::{
        assets,
        panels::{bookmarks as marks, customize as customize_page, history},
        protocol::{self, Command, PanelFields, PanelType},
    },
    history_model,
    linux::ui,
    sidebar::SidebarConfig,
};
use std::collections::HashSet;

mod apps;
mod bookmarks;
mod customize;
mod history_panel;

#[derive(Clone)]
struct Panel {
    kind: &'static str,
    view: WebView,
    frame: gtk::Box,
    body: gtk::Box,
    edge: gtk::Box,
    app: Option<apps::PanelApp>,
}

#[derive(Default)]
pub(super) struct Dock {
    current: RefCell<Option<Panel>>,
    drag_width: Cell<Option<u16>>,
    marks_query: RefCell<String>,
    expanded: RefCell<HashSet<u64>>,
    undo: RefCell<Option<Removed>>,
    history: RefCell<history_model::Model>,
    revision: Cell<u64>,
}

impl Browser {
    pub(super) fn confirm(
        self: &Rc<Self>,
        question: &str,
        accept: &str,
        run: impl Fn(&Rc<Self>) + 'static,
    ) {
        let dialog = gtk::MessageDialog::builder()
            .transient_for(&self.window)
            .destroy_with_parent(true)
            .modal(true)
            .text(question)
            .build();
        dialog.add_button("Cancel", gtk::ResponseType::Cancel);
        dialog.add_button(accept, gtk::ResponseType::Accept);
        dialog.set_default_response(gtk::ResponseType::Cancel);
        dialog.connect_response(glib::clone!(
            #[weak(rename_to=w)]
            self,
            move |d, r| {
                d.close();
                if r == gtk::ResponseType::Accept {
                    run(&w)
                }
            }
        ));
        dialog.present();
    }

    pub(super) fn panel_is(&self, view: &WebView) -> bool {
        self.dock
            .current
            .borrow()
            .as_ref()
            .is_some_and(|p| p.view == *view)
    }

    fn dock_view(&self, page: &str) -> Option<WebView> {
        self.dock
            .current
            .borrow()
            .as_ref()
            .filter(|p| p.kind == page)
            .map(|p| p.view.clone())
    }

    pub(super) fn panel_focused(&self) -> bool {
        self.dock
            .current
            .borrow()
            .as_ref()
            .is_some_and(|p| p.view.has_focus())
    }

    pub(super) fn close_focused_panel(&self) -> bool {
        let focused = self.panel_focused();
        if focused {
            self.close_dock()
        }
        focused
    }

    pub(super) fn close_dock(&self) {
        if let Some(panel) = self.dock.current.take() {
            self.viewport.remove_overlay(&panel.frame);
            self.page_layer.set_margin_start(0);
            self.page_layer.set_margin_end(0);
            self.refresh_controls();
        }
    }

    pub(super) fn panel_clicks(self: &Rc<Self>) {
        let clicks = gtk::GestureClick::builder()
            .button(0)
            .propagation_phase(gtk::PropagationPhase::Capture)
            .build();
        clicks.connect_pressed(glib::clone!(
            #[weak(rename_to=w)]
            self,
            move |_, _, _, _| {
                if w.dock.current.borrow().is_some()
                    && w.floating_panel()
                    && w.shared.settings.borrow().window.panel_auto_close
                {
                    w.close_dock();
                }
            }
        ));
        self.page_layer.add_controller(clicks);
    }

    fn mount_panel(
        self: &Rc<Self>,
        kind: &'static str,
        view: WebView,
        app: Option<apps::PanelApp>,
    ) {
        let frame = gtk::Box::new(Horizontal, 0);
        frame.add_css_class("bowser-panel");
        let body = gtk::Box::new(Vertical, 0);
        if let Some(app) = &app {
            body.append(&app.header);
        }
        view.set_hexpand(true);
        view.set_vexpand(true);
        body.append(&view);
        frame.append(&body);
        let edge = gtk::Box::new(Horizontal, 0);
        edge.set_width_request(5);
        edge.set_cursor_from_name(Some("col-resize"));
        edge.add_css_class("bowser-panel-edge");
        frame.append(&edge);
        let drag = gtk::GestureDrag::new();
        let left = Rc::new(Cell::new(true));
        drag.connect_drag_begin(glib::clone!(
            #[weak(rename_to=w)]
            self,
            #[weak]
            frame,
            #[strong]
            left,
            move |_, _, _| {
                left.set(frame.halign() == gtk::Align::Start);
                w.dock.drag_width.set(None);
            }
        ));
        drag.connect_drag_update(glib::clone!(
            #[weak(rename_to=w)]
            self,
            #[weak]
            edge,
            #[strong]
            left,
            move |gesture, dx, _| {
                let Some((start, _)) = gesture.start_point() else {
                    return;
                };
                let Some((x, _)) = edge.translate_coordinates(&w.viewport, start + dx, 0.) else {
                    return;
                };
                let width = if left.get() {
                    x
                } else {
                    f64::from(w.viewport.width()) - x
                };
                let width = (width.round() as u16).clamp(
                    settings::MIN_SIDE_PANEL_WIDTH,
                    settings::MAX_SIDE_PANEL_WIDTH,
                );
                w.dock.drag_width.set(Some(width));
                w.panel_layout();
            }
        ));
        drag.connect_drag_end(glib::clone!(
            #[weak(rename_to=w)]
            self,
            move |_, _, _| {
                let Some(width) = w.dock.drag_width.take() else {
                    return;
                };
                if let Some(id) = w.panel_app_id() {
                    w.set_app_options(id, |p| p.width = Some(width));
                } else {
                    w.change_setting(|s| s.side_panel_width = width);
                }
                w.panel_layout();
            }
        ));
        edge.add_controller(drag);
        self.viewport.add_overlay(&frame);
        self.dock.drag_width.set(None);
        self.dock.current.replace(Some(Panel {
            kind,
            view: view.clone(),
            frame,
            body,
            edge,
            app,
        }));
        self.panel_layout();
        view.grab_focus();
    }

    pub(super) fn panel_layout(&self) {
        let Some(p) = self.dock.current.borrow().clone() else {
            return;
        };
        let s = self.shared.settings.borrow();
        let position = settings::SidePanelPosition::placed(
            s.side_panel_position,
            s.tab_layout,
            s.tab_bar_visible,
        );
        let left = position == settings::SidePanelPosition::Left;
        let custom = p.app.as_ref().and_then(|app| app.prefs.get().width);
        let preferred = self
            .dock
            .drag_width
            .get()
            .or(custom)
            .unwrap_or(s.side_panel_width);
        let width = i32::from(preferred).min((self.viewport.width() / 2).max(320));
        let show = self.chrome.page.get().is_none();
        let reserve = if !show || self.floating_panel() {
            0
        } else {
            width
        };
        let align = if left {
            gtk::Align::Start
        } else {
            gtk::Align::End
        };
        if p.frame.halign() != align {
            p.frame
                .reorder_child_after(&p.edge, left.then_some(&p.body));
            p.frame.set_halign(align);
        }
        p.frame.set_visible(show);
        p.frame.set_size_request(width, -1);
        self.page_layer
            .set_margin_start(if left { reserve } else { 0 });
        self.page_layer
            .set_margin_end(if left { 0 } else { reserve });
        if let Some(app) = p.app {
            app.close.set_visible(s.window.panel_close_button)
        } else if self.dock.drag_width.get().is_none() {
            ui::send(&p.view, &[self.view_state().theme_only().to_json()]);
        }
    }

    pub(super) fn dock_panel(self: &Rc<Self>, key: &str) {
        let Some(context) = &self.shared.ui else {
            return;
        };
        if self.shared.profile.is_guest() {
            return self.message("This panel uses a saved profile.");
        }
        let kind = match key {
            "side-history" => "history",
            "bookmarks" => "bookmarks",
            "customize" => "customize",
            "toolbar" => "toolbar",
            _ => return,
        };
        let toggle = self.dock_view(kind).is_some();
        self.close_dock();
        if toggle {
            return;
        }
        let view = context.view(
            if kind == "toolbar" {
                assets::TOOLBAR_DIALOG_START_URL
            } else {
                assets::PANEL_START_URL
            },
            glib::clone!(
                #[weak(rename_to=w)]
                self,
                move |v, cmd| {
                    if !w.panel_is(v) {
                        return;
                    }
                    match cmd {
                        Command::Ready => {
                            ui::send(
                                v,
                                &[
                                    w.view_state().theme_only().to_json(),
                                    protocol::panelshow_json(kind).unwrap(),
                                ],
                            );
                            match kind {
                                "bookmarks" => w.redraw_bookmarks(""),
                                "history" => w.dock_history(),
                                "toolbar" => w.toolbar_panel(v, None),
                                "customize" => w.redraw_customize(),
                                _ => {}
                            }
                        }
                        Command::Panel {
                            kind: PanelType::Panel,
                            f,
                        } if f.a == "dismiss" => w.close_dock(),
                        Command::Escape => w.close_dock(),
                        Command::Panel {
                            kind: PanelType::Toolbar,
                            f,
                        } if kind == "toolbar" => w.toolbar_panel(v, Some(f)),
                        Command::Panel {
                            kind: PanelType::Bookmarks,
                            f,
                        } if kind == "bookmarks" => w.dock_bookmarks(f),
                        Command::Panel {
                            kind: PanelType::History,
                            f,
                        } if kind == "history" => w.history_panel_action(f),
                        Command::Panel {
                            kind: PanelType::Customize,
                            f,
                        } if kind == "customize" => w.customize_action(f),
                        Command::ComposerOpen { mode, id, .. } if kind == "customize" => {
                            w.compose(mode, id)
                        }
                        _ => {}
                    }
                }
            ),
        );
        self.mount_panel(kind, view, None);
    }

    fn toolbar_panel(self: &Rc<Self>, view: &WebView, fields: Option<PanelFields>) {
        use crate::chrome_host::panels::toolbar;
        if let Some(toolbar::Action::Set(text)) = fields.as_ref().and_then(toolbar::action_of) {
            if let Err(e) = self.save_settings(|s| crate::toolbar_prefs::apply_assignment(s, &text))
            {
                self.message(&e)
            }
            self.refresh_settings();
        }
        if let Some(snapshot) = toolbar::snapshot_json(&self.shared.settings.borrow()) {
            ui::send(view, &[snapshot])
        }
    }

    fn open_from_panel(self: &Rc<Self>, url: &str, new: bool) {
        if let Some(url) = engine::web_url(url) {
            if self.shared.settings.borrow().window.panel_auto_close {
                self.close_dock()
            }
            self.open_link(url, new);
        }
    }
}

fn favicon(host: &str) -> Option<Vec<u8>> {
    crate::favicon::load_favicon_bytes(host).ok().flatten()
}
