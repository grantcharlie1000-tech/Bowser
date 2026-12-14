//! WebKitGTK lacks the Chromium picture-in-picture API. Move the playing
//! view into a transient GTK window instead. The page gets no input while
//! detached, and navigating, pausing or closing returns it to the tab.
use super::*;

const SCRIPT: &str = include_str!("video.js");

pub(super) struct Player {
    id: TabId,
    view: WebView,
    window: gtk::Window,
}

async fn video_action(view: &WebView, action: &str) -> bool {
    view.evaluate_javascript_future(&format!("{SCRIPT}('{action}')"), Some(reading::WORLD), None)
        .await
        .is_ok_and(|v| v.to_boolean())
}

fn notify(view: &WebView, action: &str) {
    view.evaluate_javascript(
        &format!("{SCRIPT}('{action}')"),
        Some(reading::WORLD),
        None,
        None::<&gio::Cancellable>,
        |_| {},
    );
}

impl Browser {
    pub(super) fn tab_menu(self: &Rc<Self>, id: TabId) {
        let view = self.views.borrow().get(&id).cloned();
        if !self.shared.settings.borrow().page_tools.pip_menu || view.is_none() {
            return self.show_tab_menu(id, false);
        }
        glib::spawn_future_local(glib::clone!(
            #[weak(rename_to=w)]
            self,
            async move {
                let available = video_action(&view.unwrap(), "probe").await;
                if w.window.is_active() && w.popup.borrow().is_none() {
                    w.show_tab_menu(id, available)
                }
            }
        ));
    }

    pub(super) fn toggle_video(self: &Rc<Self>) {
        let id = self.active();
        if self.popout_for(id) {
            return self.stop_video();
        }
        let Some(view) = self.view() else {
            return self.message("Start a video on a web page first.");
        };
        if self.popup.borrow().is_some() {
            self.close_popup();
        }
        if self.window.is_fullscreen() {
            return self.message("Leave full screen first.");
        }
        let url = view.uri();
        self.stop_video();
        glib::spawn_future_local(glib::clone!(
            #[weak(rename_to=w)]
            self,
            async move {
                let ready = video_action(&view, "enter").await;
                if w.popout_for(id) {
                    return;
                }
                if w.view().as_ref() != Some(&view)
                    || url != view.uri()
                    || w.active() != id
                    || !w.window.is_visible()
                {
                    if ready {
                        notify(&view, "exit");
                    }
                    return;
                }
                if ready {
                    w.float_video(id, view);
                } else {
                    w.message("No playing video is available for picture in picture.");
                }
            }
        ));
    }

    pub(super) fn popout_for(&self, id: TabId) -> bool {
        self.player
            .borrow()
            .as_ref()
            .is_some_and(|player| player.id == id)
    }

    pub(super) fn stop_video(&self) {
        let Some(player) = self.player.take() else {
            return;
        };
        let Player { id, view, window } = player;
        gtk::prelude::GtkWindowExt::set_focus(&window, None::<&gtk::Widget>);
        window.set_child(None::<&gtk::Widget>);
        view.set_can_target(true);
        view.set_focusable(true);
        self.page_layer.add_overlay(&view);
        view.set_visible(self.active() == id);
        if self.active() == id {
            self.stack.set_visible_child_name("page");
            view.grab_focus();
        }
        if let Some(page) = self.stack.child_by_name("video") {
            self.stack.remove(&page);
        }
        window.destroy();
        notify(&view, "exit");
    }

    fn float_video(self: &Rc<Self>, id: TabId, view: WebView) {
        self.unsplit();
        let host = engine::web_url(&self.url())
            .and_then(|u| u.host_str().map(str::to_owned))
            .unwrap_or_default();
        let player = gtk::Window::builder()
            .title(format!("Picture in picture — {host}"))
            .transient_for(&self.window)
            .destroy_with_parent(true)
            .default_width(480)
            .default_height(270)
            .build();
        let header = gtk::HeaderBar::new();
        let back = button("view-restore-symbolic", "Return to tab");
        let pause = button("media-playback-pause-symbolic", "Pause and return");
        header.pack_start(&back);
        header.pack_start(&pause);
        player.set_titlebar(Some(&header));
        let message = gtk::Box::new(Vertical, 14);
        message.set_halign(gtk::Align::Center);
        message.set_valign(gtk::Align::Center);
        message.append(&gtk::Label::new(Some("Playing in picture in picture")));
        let restore = gtk::Button::with_label("Return video to tab");
        message.append(&restore);
        for b in [back, restore.clone()] {
            b.connect_clicked(glib::clone!(
                #[weak(rename_to=w)]
                self,
                move |_| {
                    w.stop_video();
                    w.select(id);
                    w.window.present();
                }
            ));
        }
        pause.connect_clicked(glib::clone!(
            #[weak(rename_to=w)]
            self,
            #[weak]
            view,
            move |_| {
                notify(&view, "pause");
                w.stop_video();
            }
        ));
        player.connect_close_request(glib::clone!(
            #[weak(rename_to=w)]
            self,
            #[upgrade_or]
            Propagation::Proceed,
            move |_| {
                w.stop_video();
                Propagation::Stop
            }
        ));
        let keys = gtk::EventControllerKey::new();
        keys.connect_key_pressed(glib::clone!(
            #[weak(rename_to=w)]
            self,
            #[upgrade_or]
            Propagation::Proceed,
            move |_, key, _, state| {
                if key == gdk::Key::Escape
                    || (key.to_lower() == gdk::Key::y
                        && state.contains(
                            gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::SHIFT_MASK,
                        ))
                {
                    w.stop_video();
                    Propagation::Stop
                } else {
                    Propagation::Proceed
                }
            }
        ));
        player.add_controller(keys);
        self.stack.add_named(&message, Some("video"));
        gtk::prelude::GtkWindowExt::set_focus(&self.window, None::<&gtk::Widget>);
        self.stack.set_visible_child(&message);
        restore.grab_focus();
        self.page_layer.remove_overlay(&view);
        self.display_pages(|_| false);
        gtk::prelude::GtkWindowExt::set_focus(&self.window, None::<&gtk::Widget>);
        view.set_focusable(false);
        view.set_can_target(false);
        player.set_child(Some(&view));
        self.player.replace(Some(Player {
            id,
            view: view.clone(),
            window: player.clone(),
        }));
        player.present();

        let weak = Rc::downgrade(self);
        let window = player.downgrade();
        glib::spawn_future_local(async move {
            loop {
                glib::timeout_future(Duration::from_millis(500)).await;
                let Some(player) = window.upgrade() else {
                    return;
                };
                if !player.is_visible() {
                    return;
                }
                if !video_action(&view, "playing").await {
                    if let Some(w) = weak.upgrade()
                        && w.player
                            .borrow()
                            .as_ref()
                            .is_some_and(|p| p.window == player)
                    {
                        w.stop_video();
                    }
                    return;
                }
            }
        });
    }
}
