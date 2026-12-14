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

mod bookmarks;
mod customize;
mod history_panel;

#[derive(Default)]
pub(super) struct Dock {
    current: RefCell<Option<(&'static str, WebView)>>,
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

    fn panel_is(&self, view: &WebView) -> bool {
        self.dock
            .current
            .borrow()
            .as_ref()
            .is_some_and(|(_, v)| v == view)
    }
    fn dock_view(&self, page: &str) -> Option<WebView> {
        self.dock
            .current
            .borrow()
            .as_ref()
            .filter(|(p, _)| *p == page)
            .map(|(_, v)| v.clone())
    }
    pub(super) fn panel_focused(&self) -> bool {
        self.dock
            .current
            .borrow()
            .as_ref()
            .is_some_and(|(_, v)| v.has_focus())
    }
    pub(super) fn close_focused_panel(&self) -> bool {
        let focused = self
            .dock
            .current
            .borrow()
            .as_ref()
            .is_some_and(|(_, v)| v.has_focus());
        if focused {
            self.close_dock()
        }
        focused
    }
    fn close_dock(&self) {
        if let Some((_, view)) = self.dock.current.take() {
            self.viewport.remove_overlay(&view);
            self.page_layer.set_margin_start(0);
            self.page_layer.set_margin_end(0);
            self.refresh_controls();
        }
    }

    pub(super) fn panel_layout(&self) {
        let Some((_, view)) = self.dock.current.borrow().clone() else {
            return;
        };
        let s = self.shared.settings.borrow();
        let position = settings::SidePanelPosition::placed(
            s.side_panel_position,
            s.tab_layout,
            s.tab_bar_visible,
        );
        let left = position == settings::SidePanelPosition::Left;
        let width = i32::from(s.side_panel_width).clamp(260, (self.window.width() / 2).max(320));
        let reserve = if self.floating_panel() { 0 } else { width };
        view.set_visible(self.chrome.page.get().is_none());
        view.set_size_request(width, -1);
        view.set_halign(if left {
            gtk::Align::Start
        } else {
            gtk::Align::End
        });
        self.page_layer
            .set_margin_start(if left { reserve } else { 0 });
        self.page_layer
            .set_margin_end(if left { 0 } else { reserve });
        view.set_hexpand(false);
        view.set_vexpand(true);
        if self.dock_view("app").is_none() {
            ui::send(&view, &[self.view_state().theme_only().to_json()]);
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
        self.viewport.add_overlay(&view);
        self.dock.current.replace(Some((kind, view.clone())));
        self.panel_layout();
        view.grab_focus();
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
