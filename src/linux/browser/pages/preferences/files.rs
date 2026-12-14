use super::*;
use crate::{
    backup::{self, CookieRecord, store},
    theme_custom,
};
use std::path::PathBuf;
use webkit6::soup::{Cookie, SameSitePolicy};

impl Browser {
    pub(super) fn settings_file(self: &Rc<Self>, view: &WebView, action: Action) {
        use gtk::FileChooserAction::{Open, Save, SelectFolder};
        let (kind, title, filename) = match action {
            Action::ThemeExport => (Save, "Export theme", "Bowser.theme".to_owned()),
            Action::ThemeImport => (Open, "Import theme", String::new()),
            Action::DownloadFolder => (SelectFolder, "Choose the downloads folder", String::new()),
            Action::BackupExport(_) => (
                Save,
                "Export encrypted backup",
                backup::default_file_name(&crate::history_model::civil_date(
                    (now().now / 86400) as i64,
                )),
            ),
            Action::BackupImport(_) => (Open, "Restore encrypted backup", String::new()),
            _ => return,
        };
        let picker = gtk::FileChooserNative::new(
            Some(title),
            Some(&self.window),
            kind,
            Some(if kind == Save { "Save" } else { "Choose" }),
            Some("Cancel"),
        );
        if !filename.is_empty() {
            picker.set_current_name(&filename)
        }
        if kind == SelectFolder
            && let Ok(dir) = self.shared.download_dir()
        {
            let _ = picker.set_current_folder(Some(&gio::File::for_path(dir)));
        }
        glib::spawn_future_local(glib::clone!(
            #[weak(rename_to=w)]
            self,
            #[weak]
            view,
            async move {
                if picker.run_future().await != gtk::ResponseType::Accept || !w.showing(&view) {
                    if w.showing(&view) {
                        w.settings_snapshot(&view, Ack::None, "");
                    }
                    return;
                }
                let Some(path) = picker.file().and_then(|f| f.path()) else {
                    return w.answer(&view, Err("Choose a local file.".into()));
                };
                let result = w.use_settings_file(action, path).await;
                if w.showing(&view) {
                    match result {
                        Ok(message) => w.settings_snapshot(&view, Ack::Note, &message),
                        Err(error) => w.answer(&view, Err(error)),
                    }
                }
            }
        ));
    }

    async fn use_settings_file(
        self: &Rc<Self>,
        action: Action,
        path: PathBuf,
    ) -> Result<String, String> {
        let profile = &self.shared.profile;
        match action {
            Action::DownloadFolder => {
                let dir = path
                    .to_str()
                    .and_then(settings::parse_download_dir)
                    .ok_or("Invalid downloads folder.")?;
                self.save_settings(|s| {
                    s.download_dir = dir;
                    true
                })?;
                Ok("Downloads folder changed.".into())
            }
            Action::ThemeExport => {
                let data = theme_custom::export_text(&self.shared.settings.borrow());
                productivity::atomic_write(&path, data.as_bytes()).map_err(|e| e.to_string())?;
                Ok("Theme exported.".into())
            }
            Action::ThemeImport => {
                if !path
                    .metadata()
                    .is_ok_and(|m| m.is_file() && m.len() <= 1024 * 1024)
                {
                    return Err("Choose a small theme file.".into());
                }
                let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
                let file = theme_custom::parse_theme_file(&bytes).map_err(|e| e.to_string())?;
                self.save_settings(|s| {
                    theme_custom::apply_theme_file(s, &file);
                    true
                })?;
                Ok("Theme imported.".into())
            }
            Action::BackupExport(password) if !profile.is_guest() => {
                let cookies = self
                    .shared
                    .network
                    .cookie_manager()
                    .ok_or("Cannot access cookies.")?
                    .all_cookies_future()
                    .await
                    .map_err(|e| e.to_string())?;
                let cookies = cookies.into_iter().filter_map(cookie_record).collect();
                let root = profile.root().to_owned();
                let summary = gio::spawn_blocking(move || {
                    productivity::flush_pending_history();
                    store::write_backup(&root, &path, &password, cookies)
                })
                .await
                .map_err(|_| "Backup stopped.")??;
                Ok(format!(
                    "Exported {} files, {} passwords and {} cookies.",
                    summary.files,
                    summary.passwords,
                    summary.cookies.unwrap_or_default()
                ))
            }
            Action::BackupImport(password) if !profile.is_guest() => {
                let entries = gio::spawn_blocking(move || {
                    let bytes = store::read_backup_file(&path)?;
                    backup::open(password.as_str(), &bytes).map_err(|e| e.to_string())
                })
                .await
                .map_err(|_| "Restore stopped.")??;
                if self.shared.windows.borrow().len() != 1 {
                    return Err("Close the other windows for this profile before restoring.".into());
                }
                self.can_restart()?;
                let prompt=gtk::MessageDialog::builder()
                    .title("Restore this backup?")
                    .transient_for(&self.window)
                    .destroy_with_parent(true)
                    .modal(true)
                    .text("Restore this backup and restart Bowser?")
                    .secondary_text("Bowser will add passwords and cookies, replace this profile’s backed-up files and restart. Save your work first.")
                    .build();
                prompt.add_button("Cancel", gtk::ResponseType::Cancel);
                prompt.add_button("Restore and restart", gtk::ResponseType::Accept);
                prompt.set_default_response(gtk::ResponseType::Cancel);
                let res = prompt.run_future().await;
                prompt.close();
                if res != gtk::ResponseType::Accept {
                    return Ok("Restore cancelled.".into());
                }
                let app = self.can_restart()?;
                let manager = self
                    .shared
                    .network
                    .cookie_manager()
                    .ok_or("Cannot access cookies.")?;
                let mut count = 0;
                if let Some(data) = entries.iter().find(|e| e.name == backup::COOKIES_ENTRY) {
                    for cookie in backup::decode_cookies(&data.data)
                        .into_iter()
                        .filter_map(restore_cookie)
                    {
                        if manager.add_cookie_future(&cookie).await.is_ok() {
                            count += 1
                        }
                    }
                }
                let root = profile.root().to_owned();
                let summary =
                    gio::spawn_blocking(move || store::restore_rest(&root, &entries, count))
                        .await
                        .map_err(|_| "Restore stopped.")??;
                self.restart(&app);
                Ok(format!(
                    "Restored {} passwords and {count} cookies. Restarting Bowser to restore {} files.",
                    summary.passwords, summary.files
                ))
            }
            _ => Err("Backups need a regular profile.".into()),
        }
    }
}

fn cookie_record(mut c: Cookie) -> Option<CookieRecord> {
    let expires = c.expires();
    Some(CookieRecord {
        name: c.name()?.to_string(),
        value: c.value()?.to_string(),
        domain: c.domain()?.to_string(),
        path: c.path()?.to_string(),
        expires: expires.as_ref().map_or(-1., |d| d.to_unix() as f64),
        http_only: c.is_http_only(),
        secure: c.is_secure(),
        same_site: match c.same_site_policy() {
            SameSitePolicy::None => 0,
            SameSitePolicy::Strict => 2,
            _ => 1,
        },
        session: expires.is_none(),
    })
}

fn restore_cookie(r: CookieRecord) -> Option<Cookie> {
    if !backup::cookie_alive(&r, store::now_secs() as f64)
        || [&r.name, &r.value, &r.domain, &r.path]
            .iter()
            .any(|s| s.chars().any(char::is_control))
    {
        return None;
    }
    let mut c = Cookie::new(&r.name, &r.value, &r.domain, &r.path, -1);
    if !r.session {
        c.set_expires(&glib::DateTime::from_unix_utc(r.expires as i64).ok()?)
    }
    c.set_secure(r.secure);
    c.set_http_only(r.http_only);
    c.set_same_site_policy(match r.same_site {
        0 => SameSitePolicy::None,
        2 => SameSitePolicy::Strict,
        _ => SameSitePolicy::Lax,
    });
    Some(c)
}
