use super::*;

fn requested_access(request: &webkit6::PermissionRequest) -> Option<&'static str> {
    if let Some(media) = request.downcast_ref::<webkit6::UserMediaPermissionRequest>() {
        if webkit6::functions::user_media_permission_is_for_display_device(media) {
            return None;
        }
        match (media.is_for_video_device(), media.is_for_audio_device()) {
            (true, true) => Some("your camera and microphone"),
            (true, false) => Some("your camera"),
            (false, true) => Some("your microphone"),
            _ => None,
        }
    } else if request.is::<webkit6::GeolocationPermissionRequest>() {
        Some("your location")
    } else if request.is::<webkit6::ClipboardPermissionRequest>() {
        Some("the contents of your clipboard")
    } else if request.is::<webkit6::NotificationPermissionRequest>() {
        Some("desktop notifications")
    } else if request.is::<webkit6::PointerLockPermissionRequest>() {
        Some("control of your pointer")
    } else {
        None
    }
}

impl Browser {
    // The GTK permission request does not identify the requesting frame. Ask for each
    // request in the active tab and never persist a grant against the top-level site.
    pub(super) fn permissions(self: &Rc<Self>, id: TabId, view: &WebView) {
        view.connect_permission_request(glib::clone!(
            #[weak(rename_to = w)]
            self,
            #[upgrade_or]
            false,
            move |view, request| {
                let uri = view.uri().unwrap_or_default();
                let Some((access, origin)) =
                    requested_access(request).zip(crate::permissions::origin_of(&uri))
                else {
                    request.deny();
                    return true;
                };
                if w.private(id)
                    || w.shared.profile.is_guest()
                    || w.view().as_ref() != Some(view)
                    || !w.window.is_active()
                {
                    request.deny();
                    return true;
                }
                let detail = format!(
                    "This request comes from the tab at {origin}. It may come from embedded content."
                );
                let dialog = gtk::MessageDialog::builder()
                    .transient_for(&w.window)
                    .modal(true)
                    .destroy_with_parent(true)
                    .text(format!("Allow access to {access}?"))
                    .secondary_text(detail)
                    .build();
                dialog.add_button("Deny", gtk::ResponseType::Cancel);
                dialog.add_button("Allow", gtk::ResponseType::Accept);
                dialog.set_default_response(gtk::ResponseType::Cancel);
                let request = request.clone();
                dialog.connect_response(glib::clone!(
                    #[weak]
                    w,
                    #[weak]
                    view,
                    move |dialog, response| {
                        if response == gtk::ResponseType::Accept
                            && w.view().as_ref() == Some(&view)
                            && view.uri().as_ref() == Some(&uri)
                        {
                            request.allow()
                        } else {
                            request.deny()
                        }
                        dialog.close();
                    }
                ));
                dialog.present();
                true
            }
        ));
    }

    pub(super) fn file_dialog(self: &Rc<Self>, save: bool) {
        let view = self.view();
        if save && (view.is_none() || self.private(self.active())) {
            self.message("Open a regular web page to save an archive.");
            return;
        }
        let (title, action, confirm) = if save {
            (
                "Save page as a web archive",
                gtk::FileChooserAction::Save,
                "Save",
            )
        } else {
            ("Open file", gtk::FileChooserAction::Open, "Open")
        };
        let dialog = gtk::FileChooserNative::new(
            Some(title),
            Some(&self.window),
            action,
            Some(confirm),
            Some("Cancel"),
        );
        if save {
            dialog.set_current_name("Page.mhtml")
        }
        glib::spawn_future_local(glib::clone!(
            #[weak(rename_to=w)]
            self,
            async move {
                if dialog.run_future().await != gtk::ResponseType::Accept {
                    return;
                }
                let Some(file) = dialog.file() else { return };
                if save && let Some(view) = view {
                    match view
                        .save_to_file_future(&file, webkit6::SaveMode::Mhtml)
                        .await
                    {
                        Ok(()) => w.message("Page saved"),
                        Err(error) => w.message(&format!("Cannot save page: {error}")),
                    }
                } else if let Some(url) =
                    file.path().and_then(|path| Url::from_file_path(path).ok())
                {
                    w.new_tab(w.private(w.active()));
                    w.navigate(url);
                }
            }
        ));
    }
}
