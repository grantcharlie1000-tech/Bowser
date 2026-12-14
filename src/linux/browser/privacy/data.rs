use super::*;
use crate::browsing_data::{self, DataKind, Progress, Range, Selection};
use webkit6::WebsiteDataTypes as Types;

impl Browser {
    pub(super) fn delete_data(
        self: &Rc<Self>,
        view: &WebView,
        selection: Selection,
        range: Range,
        confirmed: bool,
    ) {
        let plan = match browsing_data::plan(selection, range, confirmed) {
            Ok(p) => p,
            Err(e) => {
                self.shared.record_result(Err(e.to_string()));
                return self.send_privacy(view);
            }
        };
        if self.shared.source_busy.replace(true) {
            return;
        }
        self.send_privacy(view);
        glib::spawn_future_local(glib::clone!(
            #[weak(rename_to=w)]
            self,
            #[strong]
            view,
            async move {
                let mut progress = Progress::default();
                for kind in selection.kinds() {
                    match w.remove_data(kind, range).await {
                        Ok(()) => progress.done.push(kind),
                        Err(error) => progress.problems.push(error),
                    }
                }
                let report = browsing_data::report(&plan, &progress);
                w.shared.source_busy.set(false);
                w.shared.record_result(if report.ok {
                    Ok(report.text)
                } else {
                    Err(report.text)
                });
                w.send_privacy(&view);
            }
        ));
    }

    async fn remove_data(self: &Rc<Self>, kind: DataKind, range: Range) -> Result<(), String> {
        let profile = &self.shared.profile;
        let types = match kind {
            DataKind::History => {
                self.shared
                    .history_generation
                    .set(self.shared.history_generation.get() + 1);
                let path = profile.history_file();
                self.shared.recent.take();
                crate::address_runtime::clear_typed_in(profile.root())
                    .map_err(|e| e.to_string())?;
                return gio::spawn_blocking(move || {
                    if let Some(seconds) = range.seconds() {
                        let now = permissions::now_secs();
                        productivity::delete_history_range(
                            &path,
                            now.saturating_sub(seconds),
                            now,
                        )?;
                    } else {
                        productivity::clear_history(&path)?;
                    }
                    Ok::<_, std::io::Error>(())
                })
                .await
                .map_err(|_| "Could not clear history.")?
                .map_err(|e| e.to_string());
            }
            DataKind::Cookies => {
                if let Some(seconds) = range.seconds() {
                    let dates = self
                        .shared
                        .cookie_dates
                        .as_ref()
                        .ok_or("Choose Everything to clear cookies in this session.")?;
                    let manager = self
                        .shared
                        .network
                        .cookie_manager()
                        .ok_or("Cannot access cookies.")?;
                    return dates.remove_recent(&manager, seconds).await;
                }
                Types::COOKIES
            }
            DataKind::Storage => {
                Types::LOCAL_STORAGE
                    | Types::SESSION_STORAGE
                    | Types::INDEXEDDB_DATABASES
                    | Types::DOM_CACHE
                    | Types::SERVICE_WORKER_REGISTRATIONS
                    | Types::OFFLINE_APPLICATION_CACHE
            }
            DataKind::Cache => Types::DISK_CACHE | Types::MEMORY_CACHE,
            DataKind::Passwords => {
                return gio::spawn_blocking(|| {
                    crate::passwords::PasswordStore::open_default()?.delete_all()
                })
                .await
                .map_err(|_| "Could not clear passwords.")?
                .map(|_| ())
                .map_err(|e| e.to_string());
            }
            DataKind::Autofill => {
                if range.seconds().is_some() {
                    return Err("Choose all time to delete saved addresses and cards.".into());
                }
                return gio::spawn_blocking(|| {
                    crate::autofill::Wallet::open_default()?.delete_all()
                })
                .await
                .map_err(|_| "Could not clear autofill data.")?
                .map(|_| ())
                .map_err(|e| e.to_string());
            }
            DataKind::SiteSettings => {
                if range.seconds().is_some() {
                    return Err("Choose all time to clear saved site settings.".into());
                }
                self.shared
                    .permissions
                    .borrow_mut()
                    .reset_all()
                    .map_err(|e| e.to_string())?;
                self.shared
                    .sites
                    .borrow_mut()
                    .clear_all()
                    .map_err(|e| e.to_string())?;
                self.shared.denied.borrow_mut().clear();
                let rules = self.shared.blocker.borrow().site_rules();
                for (site, _) in rules {
                    self.shared
                        .blocker
                        .borrow_mut()
                        .remove_site_rule(&site)
                        .map_err(|e| e.to_string())?;
                }
                self.shared.refresh_protection();
                Types::DEVICE_ID_HASH_SALT | Types::ITP | Types::HSTS_CACHE
            }
        };
        let manager = self
            .shared
            .network
            .website_data_manager()
            .ok_or("Cannot reach website data.")?;
        let age = glib::TimeSpan::from_seconds(range.seconds().unwrap_or_default() as i64);
        engine::clear(&manager, types, age).await?;
        if kind == DataKind::Cookies
            && let Some(dates) = &self.shared.cookie_dates
        {
            dates.cleared();
        }
        Ok(())
    }
}
