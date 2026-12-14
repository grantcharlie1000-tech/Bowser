use super::*;
use crate::crx_fetch::{self, StoreSource};
use gtk::ResponseType;
use std::sync::atomic::{AtomicBool, Ordering};
use wire::Ack;

enum Origin<'a> {
    Folder,
    File,
    Store(StoreSource, &'a str),
}

async fn review(window: &gtk::ApplicationWindow, package: &Package, origin: Origin<'_>) -> bool {
    let dialog = gtk::Dialog::builder()
        .title("Review extension")
        .transient_for(window)
        .modal(true)
        .destroy_with_parent(true)
        .default_width(520)
        .default_height(420)
        .build();
    dialog.add_button("Cancel", ResponseType::Cancel);
    dialog.add_button("Install extension", ResponseType::Accept);
    dialog.set_default_response(ResponseType::Cancel);
    let content = gtk::Box::new(Vertical, 12);
    content.set_margin_top(18);
    content.set_margin_bottom(18);
    content.set_margin_start(20);
    content.set_margin_end(20);
    let line = |s: &str, heading: bool| {
        let label = gtk::Label::builder()
            .label(s)
            .xalign(0.)
            .selectable(true)
            .wrap(true)
            .wrap_mode(gtk::pango::WrapMode::WordChar)
            .max_width_chars(56)
            .build();
        if heading {
            label.add_css_class("heading");
        }
        content.append(&label);
    };
    let manifest = &package.manifest;
    line(&format!("{}  {}", manifest.name, manifest.version), true);
    match origin {
        Origin::Store(store, id) => {
            let name = match store {
                StoreSource::Chrome => "Chrome Web Store",
                StoreSource::Edge => "Edge Add-ons",
            };
            line(&format!("{name} · {id}"), true);
            line(
                "The signing key matches this listing. Install only if you trust the author.",
                false,
            );
        }
        Origin::File => line(
            "The package signature is valid. Install only if you trust the author.",
            false,
        ),
        Origin::Folder => line(
            "This is a local folder. Install only if you trust the author.",
            false,
        ),
    }
    if !package.scripts.is_empty() {
        line(
            "This extension can read and change matching websites, including text you enter.",
            false,
        );
        for (index, s) in package.scripts.iter().enumerate() {
            line(
                &format!(
                    "Website access {} · {}",
                    index + 1,
                    if s.frames {
                        "all matching frames"
                    } else {
                        "main pages only"
                    }
                ),
                true,
            );
            line(&s.allow.join("\n"), false);
            if !s.block.is_empty() {
                line(&format!("Except\n{}", s.block.join("\n")), false)
            }
            line(
                &format!(
                    "Files\n{}",
                    s.js.iter()
                        .chain(&s.css)
                        .cloned()
                        .collect::<Vec<_>>()
                        .join("\n")
                ),
                false,
            );
        }
    }
    if let Some(background) = &package.background {
        line(
            "Runs local scripts in the background while Bowser is open.",
            false,
        );
        match background {
            extensions::Background::Page(path) => line(path, false),
            extensions::Background::Scripts { paths, .. } => line(&paths.join("\n"), false),
        }
    }
    if package.storage {
        line(
            "Can save up to 1 MiB of its own data in this profile.",
            false,
        )
    }
    for (label, page) in [
        ("Toolbar popup", &package.popup),
        ("Options", &package.options),
    ] {
        if let Some(path) = page {
            line(&format!("{label} · {path}"), false)
        }
    }
    line(
        "Extensions are off in private tabs. Reload open websites after installation.",
        false,
    );
    let scroll = gtk::ScrolledWindow::builder()
        .child(&content)
        .vexpand(true)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .build();
    dialog.content_area().append(&scroll);
    let accepted = dialog.run_future().await == ResponseType::Accept;
    dialog.close();
    accepted
}

impl Browser {
    pub(super) fn choose_extension(self: &Rc<Self>, view: &WebView, crx: bool) {
        if let Some(err) = &self.shared.extensions.catalog.borrow().error {
            return self.send_extensions(view, Ack::Failed, err);
        }
        let chooser = gtk::FileChooserNative::new(
            Some(if crx {
                "Choose a CRX package"
            } else {
                "Choose an extension folder"
            }),
            Some(&self.window),
            if crx {
                gtk::FileChooserAction::Open
            } else {
                gtk::FileChooserAction::SelectFolder
            },
            Some("Review"),
            Some("Cancel"),
        );
        if crx {
            let filter = gtk::FileFilter::new();
            filter.add_pattern("*.crx");
            filter.add_pattern("*.CRX");
            filter.set_name(Some("Chrome extensions"));
            chooser.add_filter(&filter);
        }
        glib::spawn_future_local(glib::clone!(
            #[weak(rename_to=w)]
            self,
            #[weak]
            view,
            async move {
                if chooser.run_future().await != ResponseType::Accept || !w.showing(&view) {
                    if w.showing(&view) {
                        w.send_extensions(&view, Ack::None, "")
                    }
                    return;
                }
                let Some(path) = chooser.file().and_then(|f| f.path()) else {
                    return w.send_extensions(&view, Ack::Failed, "Choose a local extension.");
                };
                let root = w.shared.profile.root().to_owned();
                let result = gio::spawn_blocking(move || Package::prepare(&root, &path, crx))
                    .await
                    .unwrap_or_else(|_| Err("Could not inspect this extension.".into()));
                if !w.showing(&view) {
                    return;
                }
                let package = match result {
                    Ok(package) => package,
                    Err(e) => return w.send_extensions(&view, Ack::Failed, &e),
                };
                let origin = if crx { Origin::File } else { Origin::Folder };
                if !review(&w.window, &package, origin).await || !w.showing(&view) {
                    if w.showing(&view) {
                        w.send_extensions(&view, Ack::None, "")
                    }
                    return;
                }
                let installed_id = package.id.clone();
                let result = w.shared.extensions.catalog.borrow_mut().install(package);
                if result.is_ok() {
                    w.shared.extensions.start_backgrounds(Some(&installed_id));
                }
                match result {
                    Ok(()) => w.changed_extensions(&view, Ack::Installed),
                    Err(e) => w.send_extensions(&view, Ack::Failed, &e),
                }
            }
        ));
    }
}

impl Browser {
    pub(super) fn store_install(self: &Rc<Self>, view: &WebView, store: StoreSource, id: String) {
        if self.shared.profile.is_guest()
            || self.private(self.active())
            || self.shared.extensions.catalog.borrow().error.is_some()
        {
            return;
        }
        let dialog = gtk::MessageDialog::builder()
            .transient_for(&self.window)
            .modal(true)
            .destroy_with_parent(true)
            .text("Checking this extension…")
            .secondary_text("Bowser will verify the package signature and show its permissions before you install it.")
            .buttons(gtk::ButtonsType::Cancel)
            .build();
        let cancelled = Arc::new(AtomicBool::new(false));
        let cancel = cancelled.clone();
        dialog.connect_response(move |dialog, _| {
            cancel.store(true, Ordering::Release);
            dialog.close();
        });
        dialog.present();
        let profile = self.shared.profile.root().to_owned();
        glib::spawn_future_local(glib::clone!(
            #[weak(rename_to=w)]
            self,
            #[weak]
            view,
            async move {
                let current = || {
                    w.view().as_ref() == Some(&view)
                        && view
                            .uri()
                            .as_deref()
                            .and_then(|u| crx_fetch::parse_listing_url(u).ok())
                            .is_some_and(|(source, listing)| store == source && id == listing)
                };
                let request = id.clone();
                let flag = cancelled.clone();
                let package = gio::spawn_blocking(move || {
                    let installed = crx_fetch::installed_chromium_version();
                    let data = crx_fetch::download_crx_cancellable(
                        store,
                        &request,
                        installed.as_deref().unwrap_or(env!("CARGO_PKG_VERSION")),
                        &flag,
                    )
                    .map_err(|e| match e {
                        crx_fetch::FetchError::NoUpdate if installed.is_none() =>
                            "The store offered no package for Bowser. Install Chromium to check for a compatible package or import a signed CRX file.".to_string(),
                        _ => e.to_string(),
                    })?;
                    if flag.load(Ordering::Acquire) {
                        return Err("Cancelled".into());
                    }
                    Package::from_store(&profile, &request, &data)
                })
                .await
                .unwrap_or_else(|_| Err("Could not check this extension.".into()));
                if cancelled.load(Ordering::Acquire) {
                    return;
                }
                dialog.destroy();
                if !current() {
                    return;
                }
                let package = match package {
                    Ok(p) => p,
                    Err(error) => return w.dialog_error(w.window.upcast_ref(), &error),
                };
                if !review(&w.window, &package, Origin::Store(store, &id)).await || !current() {
                    return;
                }
                let installed_id = package.id.clone();
                let result = w.shared.extensions.catalog.borrow_mut().install(package);
                if result.is_ok() {
                    w.shared.extensions.start_backgrounds(Some(&installed_id));
                }
                match result {
                    Ok(()) => {
                        w.changed_extensions(&view, Ack::Installed);
                        w.message("Extension installed. Reload open websites to use it.");
                    }
                    Err(error) => w.dialog_error(w.window.upcast_ref(), &error),
                }
            }
        ));
    }
}
