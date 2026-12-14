//! Native containers for Bowser's privileged popup and dialog documents.
use super::*;
use crate::{
    chrome_host::{assets, protocol::Command},
    linux::ui,
};

// Each popover owns exactly one document and is destroyed on dismissal.
pub(super) const TOKEN: u32 = 1;
impl Browser {
    pub(super) fn dismiss_panel(&self, parent: &gtk::Window) {
        if parent == self.window.upcast_ref::<gtk::Window>() {
            self.close_popup();
        } else {
            parent.close();
        }
    }

    pub(super) fn present_dialog(
        self: &Rc<Self>,
        title: &str,
        (width, height): (i32, i32),
        view: &WebView,
    ) {
        // Some Wayland compositors leave the keyboard without a target after a
        // transient window closes. Keep the dialog in the same keyboard surface.
        if self
            .window
            .surface()
            .is_some_and(|s| s.is::<gdk4_wayland::WaylandToplevel>())
        {
            self.close_popup();
            let pop = self.popup_backdrop();
            pop.add_css_class("bowser-dialog");
            pop.set_accessible_role(gtk::AccessibleRole::Dialog);
            pop.update_property(&[
                gtk::accessible::Property::Label(title),
                gtk::accessible::Property::Modal(true),
            ]);
            // Keep the site under the dialog from showing through its controls.
            let bg = self.browser_palette().0.window;
            view.set_background_color(&gdk::RGBA::new(
                bg.r as f32 / 255.,
                bg.g as f32 / 255.,
                bg.b as f32 / 255.,
                1.,
            ));
            let width = width.min((self.overlay.width() - 24).max(160));
            let height = height.min((self.overlay.height() - 24).max(128));
            self.show_popup(pop, view, 0, 0, width, height);
            view.set_halign(gtk::Align::Center);
            view.set_valign(gtk::Align::Center);
            return;
        }
        let dialog = gtk::Window::builder()
            .transient_for(&self.window)
            .destroy_with_parent(true)
            .modal(true)
            .title(title)
            .default_width(width)
            .default_height(height)
            .build();
        let controller = gtk::EventControllerKey::new();
        controller.set_propagation_phase(gtk::PropagationPhase::Capture);
        controller.connect_key_pressed(glib::clone!(
            #[weak]
            dialog,
            #[upgrade_or]
            Propagation::Proceed,
            move |_, k, _, _| {
                if k == gdk::Key::Escape {
                    dialog.close();
                    Propagation::Stop
                } else {
                    Propagation::Proceed
                }
            }
        ));
        dialog.add_controller(controller);
        dialog.set_child(Some(view));
        dialog.present();
        view.grab_focus();
    }
    pub(super) fn passive_popup(&self) -> bool {
        self.popup.borrow().as_ref().is_some_and(|p| {
            p.has_css_class("bowser-passive")
                && !self.bubble.upgrade().is_some_and(|v| v.has_focus())
        })
    }
    pub(super) fn close_popup(&self) {
        self.bubble.set(None);
        self.hide_hover();
        if let Some(pop) = self.popup.take() {
            self.palette.close();
            self.overlay.remove_overlay(&pop)
        }
    }
    pub(super) fn position_popup(&self, view: &WebView, x: i32, y: i32, width: i32, height: i32) {
        let parent_w = self.overlay.width().max(160);
        let parent_h = self.overlay.height().max(128);
        let w = width.clamp(80, parent_w);
        let h = height.clamp(32, parent_h);
        view.set_size_request(w, h);
        view.set_margin_start(x.clamp(0, parent_w - w));
        view.set_margin_top(y.clamp(0, parent_h - h));
    }
    pub(super) fn popup(
        self: &Rc<Self>,
        width: i32,
        height: i32,
        handle: impl Fn(&Rc<Self>, &WebView, Command) + 'static,
    ) {
        self.popup_at(width, height, false, handle);
    }

    pub(super) fn popup_at(
        self: &Rc<Self>,
        width: i32,
        height: i32,
        passive: bool,
        handle: impl Fn(&Rc<Self>, &WebView, Command) + 'static,
    ) {
        let Some(context) = &self.shared.ui else {
            return;
        };
        self.close_popup();
        let (x, y, pop) = if passive {
            let pop = gtk::Overlay::new();
            pop.add_css_class("bowser-passive");
            pop.set_halign(gtk::Align::Start);
            pop.set_valign(gtk::Align::Start);
            (self.overlay.width() - width - 12, 44, pop)
        } else {
            let (x, y) = self
                .pointer()
                .map_or((0, 0), |(_, _, x, y)| (x as i32 - width / 2, y as i32));
            (x, y, self.popup_backdrop())
        };
        let view = context.view(
            assets::POPUP_START_URL,
            glib::clone!(
                #[weak(rename_to=w)]
                self,
                #[weak]
                pop,
                move |v, cmd| {
                    if w.popup.borrow().as_ref() != Some(&pop) {
                        return;
                    }
                    match cmd {
                        Command::Ready => {
                            ui::send(v, &[w.view_state().theme_only().to_json()]);
                            handle(&w, v, cmd);
                        }
                        Command::PopupSize {
                            tok: TOKEN,
                            w: width,
                            h: height,
                            ..
                        } => {
                            w.position_popup(v, x, y, i32::from(width), i32::from(height));
                        }
                        Command::Escape | Command::PopupDismiss { tok: TOKEN } => w.close_popup(),
                        _ => handle(&w, v, cmd),
                    }
                }
            ),
        );
        self.show_popup(pop, &view, x, y, width, height);
    }

    pub(super) fn popup_backdrop(self: &Rc<Self>) -> gtk::Overlay {
        let backdrop = gtk::Box::new(Vertical, 0);
        let click = gtk::GestureClick::builder().button(0).build();
        click.connect_pressed(glib::clone!(
            #[weak(rename_to=w)]
            self,
            move |_, _, _, _| w.close_popup()
        ));
        backdrop.add_controller(click);
        let pop = gtk::Overlay::builder().child(&backdrop).build();
        // GTK otherwise moves focus to the toolbar when the popup disappears.
        if let Some(focus) = gtk::prelude::GtkWindowExt::focus(&self.window) {
            let previous = focus.downgrade();
            pop.connect_unmap(move |_| {
                if let Some(widget) = previous.upgrade().filter(|w| w.is_mapped()) {
                    widget.grab_focus();
                }
            });
        }
        pop
    }

    pub(super) fn show_popup(
        &self,
        pop: gtk::Overlay,
        view: &WebView,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
    ) {
        view.set_valign(gtk::Align::Start);
        view.set_halign(gtk::Align::Start);
        view.add_css_class("browser-popup");
        self.position_popup(view, x, y, width, height);
        pop.add_overlay(view);
        let passive = pop.has_css_class("bowser-passive");
        if passive {
            pop.set_measure_overlay(view, true);
        }
        self.overlay.add_overlay(&pop);
        self.popup.replace(Some(pop));
        if !passive {
            view.grab_focus();
        }
    }
}
