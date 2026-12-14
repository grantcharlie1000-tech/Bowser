use super::*;
use crate::linux::updates::{REVISION, Status};

impl Shared {
    pub(super) fn schedule_updates(self: &Rc<Self>) {
        if self.channel.is_none() {
            return;
        }
        glib::timeout_add_local_once(
            Duration::from_secs(45),
            glib::clone!(
                #[weak(rename_to=shared)]
                self,
                move || {
                    shared.check_updates(true);
                    glib::timeout_add_local(
                        Duration::from_secs(3600),
                        glib::clone!(
                            #[weak]
                            shared,
                            #[upgrade_or]
                            glib::ControlFlow::Break,
                            move || {
                                shared.check_updates(true);
                                glib::ControlFlow::Continue
                            }
                        ),
                    );
                }
            ),
        );
    }

    pub(super) fn check_updates(self: &Rc<Self>, automatic: bool) {
        let Some(channel) = self.channel.clone() else {
            return;
        };
        if self.checking.replace(true) {
            return;
        }
        if !automatic {
            for w in self.windows.borrow().iter() {
                w.message("Checking for Linux updates…")
            }
        }
        glib::spawn_future_local(glib::clone!(
            #[weak(rename_to=shared)]
            self,
            async move {
                let result = gio::spawn_blocking(move || channel.check(automatic))
                    .await
                    .unwrap_or_else(|_| Err("Update check stopped.".into()));
                shared.checking.set(false);
                shared.check_result.set(match &result {
                    Ok(Status::Skipped) => return,
                    Ok(Status::Ready(_)) => "staged",
                    Ok(Status::Latest) => "uptodate",
                    Err(_) => "failed",
                });
                for w in shared.windows.borrow().iter() {
                    w.refresh_settings();
                }
                let message = match result {
                    Ok(Status::Ready(text)) => text,
                    Ok(Status::Latest) if !automatic => "This version is up to date.".into(),
                    Err(error) if !automatic => error,
                    _ => return,
                };
                for w in shared.windows.borrow().iter() {
                    w.message(&message)
                }
            }
        ));
    }
}

impl Browser {
    pub(super) fn update_options(self: &Rc<Self>, content: &gtk::Box) {
        let version = format!(
            "Bowser {}-{} · WebKitGTK · {}",
            env!("CARGO_PKG_VERSION"),
            REVISION.trim(),
            std::env::consts::ARCH
        );
        content.append(&gtk::Label::builder().label(version).xalign(0.0).build());
        let Some(channel) = self.shared.channel.clone() else {
            content.append(
                &gtk::Label::builder()
                    .label("Updates are available in an installed copy using a regular profile.")
                    .wrap(true)
                    .xalign(0.0)
                    .build(),
            );
            return;
        };
        let automatic = gtk::CheckButton::builder()
            .label("Download and install updates automatically")
            .active(channel.enabled())
            .build();
        automatic.connect_toggled(glib::clone!(
            #[weak(rename_to=w)]
            self,
            move |b| {
                match channel.enable(b.is_active()) {
                    Ok(()) if b.is_active() => w.shared.check_updates(true),
                    Ok(()) => w.message("Automatic updates are off."),
                    Err(error) => w.message(&error),
                }
            }
        ));
        content.append(&automatic);
        content.append(&gtk::Label::builder().label("Checks GitHub hourly while Bowser is open. Verified updates apply to this Linux user after you close all windows and reopen Bowser.").wrap(true).max_width_chars(52).xalign(0.0).build());
        let check = gtk::Button::with_label("Check and install now");
        let cb = self.callback(|w| w.shared.check_updates(false));
        check.connect_clicked(move |_| cb());
        content.append(&check);
    }
}
