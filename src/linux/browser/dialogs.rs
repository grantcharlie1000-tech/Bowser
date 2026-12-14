use super::*;
use crate::permissions::{self, Decision, Permission};

fn request_kinds(request: &webkit6::PermissionRequest) -> &'static [Permission] {
    use Permission::*;
    if let Some(media) = request.downcast_ref::<webkit6::UserMediaPermissionRequest>() {
        return match (media.is_for_video_device(), media.is_for_audio_device()) {
            (true, true) => &[Camera, Microphone],
            (true, false) => &[Camera],
            (false, true) => &[Microphone],
            _ => &[],
        };
    }
    if request.is::<webkit6::GeolocationPermissionRequest>() {
        &[Geolocation]
    } else if request.is::<webkit6::NotificationPermissionRequest>() {
        &[Notifications]
    } else {
        &[]
    }
}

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
    fn record_denial(&self, origin: &str, kinds: &[Permission]) {
        for &kind in kinds {
            self.shared
                .denied
                .borrow_mut()
                .record(origin, kind, permissions::now_secs());
        }
        self.refresh_controls();
    }

    pub(super) fn denied_here(&self) -> bool {
        !self.private(self.active())
            && permissions::origin_of(&self.url()).is_some_and(|origin| {
                self.shared
                    .denied
                    .borrow()
                    .recent()
                    .any(|r| r.origin == origin)
            })
    }

    pub(super) fn popup_allowed(&self, id: TabId, view: &WebView) -> bool {
        let Some(origin) = view.uri().as_deref().and_then(permissions::origin_of) else {
            return false;
        };
        if self.private(id) || self.shared.profile.is_guest() || self.view().as_ref() != Some(view)
        {
            return false;
        }
        if self
            .shared
            .permissions
            .borrow()
            .allows(&origin, Permission::Popups)
        {
            return true;
        }
        self.record_denial(&origin, &[Permission::Popups]);
        false
    }

    // The GTK permission request does not identify the requesting frame. Ask for each
    // request in the active tab and never persist a grant against the top-level site.
    pub(super) fn permissions(self: &Rc<Self>, id: TabId, view: &WebView) {
        view.connect_query_permission_state(glib::clone!(
            #[weak(rename_to=w)]
            self,
            #[upgrade_or]
            false,
            move |v, q| {
                let Some(kind) = q.name().as_deref().and_then(Permission::from_name) else {
                    return false;
                };
                let origin = q.security_origin().map(|o| o.to_str().to_string());
                let blocked = w.private(id)
                    || w.shared.profile.is_guest()
                    || origin.is_none()
                    || origin != v.uri().as_deref().and_then(permissions::origin_of)
                    || w.shared
                        .permissions
                        .borrow()
                        .decision(&origin.unwrap_or_default(), kind)
                        == Some(Decision::Block);
                // A state query reports an origin, the subsequent request may not.
                if blocked {
                    q.finish(webkit6::PermissionState::Denied);
                    true
                } else {
                    false
                }
            }
        ));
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
                let kinds=request_kinds(request);
                if kinds.iter().any(|&k|w.shared.permissions.borrow().decision(&origin,k)==Some(Decision::Block)) {
                    w.record_denial(&origin,kinds);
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
                if !kinds.is_empty() {
                    dialog.add_button("Always block",gtk::ResponseType::Reject);
                }
                dialog.add_button("Deny", gtk::ResponseType::Cancel);
                dialog.add_button("Allow once", gtk::ResponseType::Accept);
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
                            w.record_denial(&origin,kinds);
                            if response==gtk::ResponseType::Reject {
                                for &kind in kinds {
                                    if let Err(e)=w.shared.permissions.borrow_mut().set(&origin,kind,Some(Decision::Block)){
                                        w.message(&e.to_string());
                                    }
                                }
                            }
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

impl Browser {
    pub(super) fn prompt_text(
        self: &Rc<Self>,
        label: &str,
        initial: &str,
        limit: i32,
        save: impl Fn(&Rc<Self>, &str) + 'static,
    ) {
        let dialog = gtk::MessageDialog::builder()
            .transient_for(&self.window)
            .destroy_with_parent(true)
            .modal(true)
            .text(label)
            .build();
        let entry = gtk::Entry::builder()
            .text(initial)
            .max_length(limit)
            .width_chars(32)
            .activates_default(true)
            .build();
        entry.update_property(&[gtk::accessible::Property::Label(label)]);
        dialog
            .message_area()
            .downcast::<gtk::Box>()
            .unwrap()
            .append(&entry);
        dialog.add_button("Cancel", gtk::ResponseType::Cancel);
        dialog.add_button("Save", gtk::ResponseType::Accept);
        dialog.set_default_response(gtk::ResponseType::Accept);
        dialog.connect_response(glib::clone!(
            #[weak(rename_to=w)]
            self,
            #[strong]
            entry,
            move |d, response| {
                d.close();
                if response == gtk::ResponseType::Accept {
                    save(&w, entry.text().trim())
                }
            }
        ));
        dialog.present();
        entry.grab_focus();
        entry.select_region(0, -1);
    }
}
