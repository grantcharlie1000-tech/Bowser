use super::*;
use host::start_page::{self as wire, Ack};
use start_page::service::{self, Effect, Paths};

impl Browser {
    fn start_paths(&self) -> Paths {
        Paths::in_dir(self.shared.profile.root())
    }

    pub(in crate::linux::browser) fn start_snapshot(&self, view: &WebView, error: Option<&str>) {
        if !self.showing(view) {
            return;
        }
        if self.private(self.active()) {
            if let Some(id) = host::tab_to_wire(self.active()) {
                ui::send(
                    view,
                    &[host::split::private_json(
                        id,
                        self.model.borrow().private.len(),
                    )],
                );
            }
            return;
        }
        let guest = self.shared.profile.is_guest();
        let paths = (!guest).then(|| self.start_paths());
        let folder = self.pages.folder.get();
        let mut cache = self.pages.start.borrow_mut();
        if cache
            .as_ref()
            .is_none_or(|page| !page.shows(folder) || !page.inputs_current(paths.as_ref(), false))
        {
            *cache = Some(service::page(
                paths.as_ref(),
                guest,
                &self.shared.settings.borrow().start,
                folder,
                Ack::None,
            ));
        }
        let page = cache.as_ref().unwrap();
        if !guest && !page.missing_icons.is_empty() {
            crate::bookmark_icons::fetch_missing(0, page.missing_icons.iter().map(String::as_str));
        }
        ui::send(view, &[page.json_with_ack(error)]);
        ui::send(view, &page.thumbs);
    }

    pub(in crate::linux::browser) fn close_private(self: &Rc<Self>) {
        let ids = self.model.borrow().private.clone();
        self.unsplit();
        for id in ids {
            self.remove_view(id);
            self.model.borrow_mut().close(id);
        }
        self.switch();
    }

    pub(super) fn start_command(self: &Rc<Self>, view: &WebView, cmd: Command) {
        if cmd == Command::Ready {
            return self.start_snapshot(view, None);
        }
        if self.private(self.active()) {
            if cmd == Command::Split(SplitCommand::ClosePrivate) {
                self.close_private()
            }
            return;
        }
        let Command::Panel {
            kind: PanelType::StartPage,
            f,
        } = cmd
        else {
            return;
        };
        let Some(action) = wire::map_command(&f) else {
            return;
        };
        if self.shared.profile.is_guest()
            && !matches!(
                action,
                wire::Action::Search(_) | wire::Action::Settings | wire::Action::OpenUrl { .. }
            )
        {
            return;
        }
        let mut folder = self.pages.folder.get();
        let result = service::apply(&self.start_paths(), &mut folder, action);
        self.pages.folder.set(folder);
        match result {
            Ok(Effect::Open { url, new_tab }) => return self.open_link(url, new_tab),
            Ok(Effect::Search(text)) => {
                self.address.set_text(&text);
                return self.submit();
            }
            Ok(Effect::Settings) => {
                return self
                    .open_link(InternalPage::Settings(Some(Section::StartPage)).url(), true);
            }
            Ok(Effect::Set { key, value }) => {
                let mut start = self.shared.settings.borrow().start.clone();
                if start.apply_strict(&key, &value) != Some(true) {
                    return self.start_snapshot(view, Some("Invalid start page setting."));
                }
                self.change_setting(|s| s.start = start);
            }
            Ok(Effect::PickWallpaper) => return self.start_image(view, None),
            Ok(Effect::PickThumb(id)) => return self.start_image(view, Some(id)),
            Ok(Effect::None) => {
                if let Ok(store) = crate::bookmarks::BookmarkStore::load(self.shared.profile.root())
                {
                    self.shared.bookmarks.replace(store);
                    self.refresh_controls();
                }
            }
            Err(message) => return self.start_snapshot(view, Some(&message)),
        }
        self.pages.start.take();
        self.start_snapshot(view, None);
    }

    fn start_image(self: &Rc<Self>, view: &WebView, id: Option<u64>) {
        let picker = gtk::FileChooserNative::new(
            Some("Choose a picture"),
            Some(&self.window),
            gtk::FileChooserAction::Open,
            Some("Choose"),
            Some("Cancel"),
        );
        let filter = gtk::FileFilter::new();
        for mime in ["image/png", "image/jpeg", "image/webp"] {
            filter.add_mime_type(mime)
        }
        picker.add_filter(&filter);
        glib::spawn_future_local(glib::clone!(
            #[weak(rename_to=w)]
            self,
            #[weak]
            view,
            async move {
                let file = if picker.run_future().await == gtk::ResponseType::Accept {
                    picker.file().and_then(|f| f.path())
                } else {
                    None
                };
                let Some(path) = file else {
                    return w.start_snapshot(&view, None);
                };
                let image = gio::spawn_blocking(move || jpeg(&path, id.is_some())).await;
                if !w.showing(&view) {
                    return;
                }
                let result = match image {
                    Ok(Some(bytes)) => match id {
                        Some(id) => service::set_thumbnail(&w.start_paths(), id, &bytes),
                        None => service::set_wallpaper(&w.start_paths(), &bytes)
                            .map(|()| w.change_setting(|s| s.start.wallpaper = "custom".into())),
                    },
                    _ => Err(
                        "Cannot use that picture. Choose a smaller PNG or JPEG file.".to_owned(),
                    ),
                };
                w.pages.start.take();
                w.start_snapshot(&view, result.as_ref().err().map(String::as_str));
            }
        ));
    }
}

fn jpeg(path: &Path, thumb: bool) -> Option<Vec<u8>> {
    use gtk::gdk_pixbuf::Pixbuf;
    let meta = path.metadata().ok()?;
    if !meta.is_file() || meta.len() > 32 * 1024 * 1024 {
        return None;
    }
    let (format, w, h) = Pixbuf::file_info(path)?;
    if !matches!(format.name()?.as_str(), "jpeg" | "png" | "webp")
        || i64::from(w) * i64::from(h) > 80_000_000
    {
        return None;
    }
    let (side, limit) = if thumb {
        (480, start_page::MAX_THUMB_BYTES)
    } else {
        (2560, start_page::MAX_WALLPAPER_BYTES)
    };
    let side = side.min(w.max(h));
    let img = Pixbuf::from_file_at_scale(path, side, side, true)
        .ok()?
        .apply_embedded_orientation()?;
    ["88", "72", "54", "36"].into_iter().find_map(|q| {
        img.save_to_bufferv("jpeg", &[("quality", q)])
            .ok()
            .filter(|bytes| bytes.len() <= limit)
    })
}
