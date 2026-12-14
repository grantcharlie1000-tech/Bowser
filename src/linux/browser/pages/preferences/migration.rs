//! Only look at a source after the user chooses it. The file picker also
//! accepts password exports, which always go to the vault's review step.
use super::*;
use crate::{
    import::{self, Bookmark},
    navigation::SearchEngine,
};
use std::{fs, path::PathBuf};

struct Import {
    marks: Vec<Bookmark>,
    skipped: usize,
    engine: Option<SearchEngine>,
    unsupported: bool,
}

fn read(path: &Path, from_browser: bool) -> Result<Import, String> {
    let extension = path.extension().unwrap_or_default();
    let (marks, skipped) = if extension.eq_ignore_ascii_case("jsonlz4") {
        import::firefox::read_backup(path)?
    } else {
        import::store::read_bookmark_file(path)?
    };
    let (engine, unsupported) =
        if from_browser && path.file_name().is_some_and(|n| n == "Bookmarks") {
            path.parent()
                .map(|dir| dir.join("Preferences"))
                .filter(|file| {
                    fs::metadata(file).is_ok_and(|m| m.is_file() && m.len() <= 16 * 1024 * 1024)
                })
                .and_then(|file| fs::read_to_string(file).ok())
                .map(|text| import::chromium::parse_search_preference(&text))
                .unwrap_or_default()
        } else {
            (None, false)
        };
    Ok(Import {
        marks,
        skipped,
        engine,
        unsupported,
    })
}

fn bookmarks_for(key: &str) -> Result<PathBuf, String> {
    let &(_, names, name) = import::BROWSERS
        .iter()
        .find(|r| r.0 == key)
        .ok_or("Unknown browser.")?;
    let profiles = import::detect_browser_profiles();
    let found = if key == "firefox" {
        profiles
            .into_iter()
            .filter(|p| p.browser == "Firefox")
            .filter_map(|p| import::firefox::newest_backup(&p.root))
            .max_by_key(|path| fs::metadata(path).and_then(|m| m.modified()).ok())
    } else {
        profiles
            .into_iter()
            .filter(|p| names.contains(&p.browser))
            .find_map(|p| p.bookmarks)
    };
    found.ok_or_else(|| {
        format!("No {name} bookmarks were found. You can import an exported HTML file instead.")
    })
}

impl Browser {
    pub(super) fn start_import(
        self: &Rc<Self>,
        view: &WebView,
        vault: &Rc<passwords::Page>,
        browser: Option<&'static str>,
    ) {
        if self.shared.profile.is_guest() {
            return self.answer(view, Err("Choose a saved profile before importing.".into()));
        }
        glib::spawn_future_local(glib::clone!(
            #[weak(rename_to=w)]
            self,
            #[weak]
            view,
            #[strong]
            vault,
            async move {
                let mut selected = None;
                if browser.is_none() {
                    let picker = gtk::FileChooserNative::new(
                        Some("Import bookmarks or passwords"),
                        Some(&w.window),
                        gtk::FileChooserAction::Open,
                        Some("Import"),
                        Some("Cancel"),
                    );
                    if picker.run_future().await != gtk::ResponseType::Accept {
                        return w.settings_snapshot(&view, Ack::Note, "Import cancelled.");
                    }
                    if !w.showing(&view) {
                        return;
                    }
                    let Some(path) = picker.file().and_then(|f| f.path()) else {
                        return w.answer(&view, Err("Choose a local file.".into()));
                    };
                    if path
                        .extension()
                        .is_some_and(|suffix| suffix.eq_ignore_ascii_case("csv"))
                    {
                        let page = Some(Section::Passwords);
                        let url = InternalPage::Settings(page).url();
                        let id = w.active();
                        w.model.borrow_mut().tabs.set_url(id, Some(url.as_str()));
                        w.update(id, true);
                        w.changed();
                        ui::send(&view, &[wire::go_json(page)]);
                        return vault.import_file(&w, &view, path);
                    }
                    selected = Some(path);
                }
                let result = gio::spawn_blocking(move || {
                    let path = match (selected, browser) {
                        (Some(path), _) => path,
                        (None, Some(browser)) => bookmarks_for(browser)?,
                        _ => return Err("No file was selected.".to_owned()),
                    };
                    read(&path, browser.is_some())
                })
                .await
                .unwrap_or_else(|_| Err("Could not read the bookmarks.".to_owned()));
                if !w.showing(&view) {
                    return;
                }
                match result.and_then(|incoming| w.import_bookmarks(incoming)) {
                    Ok(summary) => w.settings_snapshot(&view, Ack::Note, &summary),
                    Err(message) => w.answer(&view, Err(message)),
                }
            }
        ));
    }

    fn import_bookmarks(self: &Rc<Self>, incoming: Import) -> Result<String, String> {
        let summary =
            import::store::import_bookmarks(&self.shared.profile.bookmarks_file(), incoming.marks)?;
        self.bookmarks_changed();
        let mut message = format!(
            "Imported {} bookmarks. Skipped {} duplicates and {} other entries.",
            summary.imported,
            summary.duplicates,
            summary.skipped + incoming.skipped
        );
        if let Some(engine) = incoming.engine {
            let id = crate::search_engines::id_of_legacy(engine);
            match self.change_address(address::Action::Engine(address::EngineOp::Default(
                id.into(),
            ))) {
                Ok(()) => message.push_str(&format!(" Search now uses {}.", engine.label())),
                Err(_) => message.push_str(" Could not apply the search preference."),
            }
        } else if incoming.unsupported {
            message.push_str(" Kept your existing search engine.");
        }
        Ok(message)
    }
}
