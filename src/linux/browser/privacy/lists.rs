use super::*;
use blocker::{fetch, sources::SourceKind};
use std::{io::Read, path::PathBuf};

impl Browser {
    pub(super) fn list_action(self: &Rc<Self>, view: &WebView, action: Action) {
        if self.shared.source_busy.replace(true) {
            return;
        }
        self.send_privacy(view);
        let root = self.shared.profile.root().to_owned();
        glib::spawn_future_local(glib::clone!(
            #[weak(rename_to=w)]
            self,
            #[strong]
            view,
            async move {
                let file = if matches!(action, Action::SourceAddFile { .. }) {
                    let dialog = gtk::FileChooserNative::new(
                        Some("Add filter list"),
                        Some(&w.window),
                        gtk::FileChooserAction::Open,
                        Some("Add"),
                        Some("Cancel"),
                    );
                    if dialog.run_future().await == gtk::ResponseType::Accept {
                        dialog.file().and_then(|f| f.path())
                    } else {
                        None
                    }
                } else {
                    None
                };
                let result = gio::spawn_blocking(move || change_source(&root, action, file))
                    .await
                    .unwrap_or_else(|_| Err("Could not read this list.".into()));
                glib::idle_add_local_once(move || {
                    let result = result.and_then(|()| {
                        let mut b = blocker::BlockerState::load(
                            w.shared.profile.root(),
                            &w.shared.settings.borrow().blocker_allow,
                        );
                        b.apply_settings(&w.shared.settings.borrow());
                        let filters =
                            blocker::webkit::Filters::compile(w.shared.profile.root(), &b)?;
                        w.shared.filters.replace(filters);
                        w.shared.blocker.replace(b);
                        w.shared.refresh_protection();
                        Ok("Filters updated. Reload open pages to apply them.".into())
                    });
                    w.shared.source_busy.set(false);
                    w.shared.record_result(result);
                    w.send_privacy(&view);
                });
            }
        ));
    }
}

fn change_source(root: &Path, action: Action, file: Option<PathBuf>) -> Result<(), String> {
    let mut registry = Registry::load(root);
    let (name, kind, origin, bytes) = match action {
        Action::SourceToggle { id, on } => {
            if !registry.set_enabled(&id, on) {
                return Err("Unknown filter list.".into());
            }
            return registry.save(root).map_err(|e| e.to_string());
        }
        Action::SourceRemove(id) => {
            return registry
                .remove(root, &id)
                .map(|_| ())
                .map_err(|e| e.to_string());
        }
        Action::SourceAddFile { kind } => {
            let Some(path) = file else { return Ok(()) };
            let file = std::fs::File::open(&path).map_err(|e| e.to_string())?;
            if !file.metadata().is_ok_and(|m| m.is_file()) {
                return Err("Choose a text file.".into());
            }
            let mut data = Vec::new();
            file.take(fetch::MAX_LIST_BYTES as u64 + 1)
                .read_to_end(&mut data)
                .map_err(|e| e.to_string())?;
            (
                path.file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned(),
                kind,
                Origin::File,
                data,
            )
        }
        Action::SourceAddUrl { url, kind } => download(&url, kind)?,
        Action::SourceUpdate(id) => {
            let src = registry.get(&id).ok_or("Unknown filter list.")?;
            let Origin::Url(url) = &src.origin else {
                return Err("This list has no web address.".into());
            };
            download(url, src.kind)?
        }
        _ => return Err("Unknown filter option.".into()),
    };
    let text =
        fetch::validate_list(&bytes, kind == SourceKind::Cookies).map_err(|e| e.to_string())?;
    registry
        .add(root, &name, kind, origin, &text)
        .map(|_| ())
        .map_err(|e| e.to_string())
}

fn download(url: &str, kind: SourceKind) -> Result<(String, SourceKind, Origin, Vec<u8>), String> {
    let url = fetch::parse_https_url(url).map_err(|e| e.to_string())?;
    let bytes =
        crate::linux::fetch::get(url.as_str(), fetch::MAX_LIST_BYTES).map_err(|e| e.to_string())?;
    Ok((
        url.host_str().unwrap_or_default().to_string(),
        kind,
        Origin::Url(url.into()),
        bytes,
    ))
}
