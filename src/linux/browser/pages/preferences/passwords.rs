//! The page owns its import preview and generated secret. Run keyring prompts
//! off the GTK thread, in the order the person requested changes.
use super::*;
use crate::{
    autofill::Wallet,
    chrome_host::passwords_page::{self as pw, Ack, Action, ImportView},
    passwords::{
        self as vault, Classification, ImportPlan, PasswordError, PasswordStore, SecretString,
    },
};
use std::{collections::VecDeque, path::PathBuf};
use zeroize::Zeroizing;

#[derive(Default)]
pub(in crate::linux::browser::pages) struct Page {
    state: RefCell<State>,
    pending: RefCell<VecDeque<(Action, Option<PathBuf>)>>,
    busy: Cell<bool>,
}

#[derive(Default)]
struct State {
    query: String,
    generated: Option<SecretString>,
    plan: Option<ImportPlan>,
}

#[derive(Default)]
struct Response {
    ack: Ack,
    copy: Option<Zeroizing<String>>,
    reveal: Option<(u64, SecretString)>,
    generated: bool,
    import: Option<ImportView>,
}

impl Page {
    pub(super) fn refresh(self: &Rc<Self>, w: &Rc<Browser>, view: &WebView) {
        self.command(w, view, Action::Refresh)
    }

    pub(super) fn command(self: &Rc<Self>, w: &Rc<Browser>, view: &WebView, action: Action) {
        self.enqueue(w, view, action, None)
    }

    pub(super) fn import_file(self: &Rc<Self>, w: &Rc<Browser>, view: &WebView, path: PathBuf) {
        self.enqueue(w, view, Action::Import, Some(path))
    }

    fn enqueue(
        self: &Rc<Self>,
        w: &Rc<Browser>,
        view: &WebView,
        action: Action,
        path: Option<PathBuf>,
    ) {
        if self.pending.borrow().len() >= 32 {
            return;
        }
        self.pending.borrow_mut().push_back((action, path));
        if self.busy.replace(true) {
            return;
        }
        glib::spawn_future_local(glib::clone!(
            #[weak]
            w,
            #[weak]
            view,
            #[strong(rename_to=page)]
            self,
            async move {
                loop {
                    if !w.showing(&view) {
                        break;
                    }
                    let item = page.pending.borrow_mut().pop_front();
                    let Some((action, picked)) = item else { break };
                    let guest = w.shared.profile.is_guest();
                    let file = if picked.is_some() {
                        picked
                    } else if !guest && matches!(action, Action::Import | Action::Export) {
                        let Some(path) = csv_path(&w, matches!(action, Action::Export)).await
                        else {
                            continue;
                        };
                        if !w.showing(&view) {
                            break;
                        }
                        Some(path)
                    } else {
                        None
                    };
                    let mut state = page.state.take();
                    let result = gio::spawn_blocking(move || {
                        let (json, copy) = state.run(action, file, guest);
                        (state, json, copy)
                    })
                    .await;
                    let Ok((state, json, copy)) = result else {
                        w.message("Cannot read the password vault.");
                        break;
                    };
                    page.state.replace(state);
                    if w.showing(&view) {
                        if let Some(value) = copy {
                            w.copy_secret(&value)
                        }
                        ui::send(&view, &[json]);
                    }
                }
                page.busy.set(false);
            }
        ));
    }
}

impl Browser {
    pub(in crate::linux::browser) fn copy_secret(&self, text: &str) {
        let clipboard = self.window.clipboard();
        clipboard.set_text(text);
        if let Some(content) = clipboard.content() {
            glib::timeout_add_local_once(Duration::from_secs(60), move || {
                if clipboard.content().as_ref() == Some(&content) {
                    let _ = clipboard.set_content(None::<&gdk::ContentProvider>);
                }
            });
        }
    }
}

async fn csv_path(w: &Browser, save: bool) -> Option<PathBuf> {
    if save {
        let confirm = gtk::MessageDialog::builder()
            .modal(true)
            .transient_for(&w.window)
            .text("Export passwords without encryption?")
            .secondary_text(
                "Anyone with access to the CSV file will be able to read your passwords.",
            )
            .build();
        confirm.add_button("Cancel", gtk::ResponseType::Cancel);
        confirm.add_button("Export passwords", gtk::ResponseType::Accept);
        confirm.set_default_response(gtk::ResponseType::Cancel);
        let answer = confirm.run_future().await;
        confirm.close();
        if answer != gtk::ResponseType::Accept {
            return None;
        }
    }
    let dialog = gtk::FileChooserNative::new(
        Some(if save {
            "Export passwords"
        } else {
            "Import passwords"
        }),
        Some(&w.window),
        if save {
            gtk::FileChooserAction::Save
        } else {
            gtk::FileChooserAction::Open
        },
        Some(if save { "Export" } else { "Preview" }),
        Some("Cancel"),
    );
    if save {
        dialog.set_current_name("Bowser passwords.csv")
    }
    if dialog.run_future().await == gtk::ResponseType::Accept {
        dialog.file()?.path()
    } else {
        None
    }
}

impl State {
    fn run(
        &mut self,
        action: Action,
        path: Option<PathBuf>,
        guest: bool,
    ) -> (String, Option<Zeroizing<String>>) {
        let mut vault = PasswordStore::open_default();
        let mut wallet = Wallet::open_default();
        let mut response = Response::default();
        let result = match (&mut vault, &mut wallet) {
            (Ok(v), Ok(w)) if !guest => self.apply(v, w, action, path, &mut response),
            _ if guest => Ok(Ack::None),
            _ => Err(PasswordError::Protection),
        };
        let error = match result {
            Ok(ack) => {
                response.ack = ack;
                String::new()
            }
            Err(e) => {
                response.ack = Ack::Failed;
                e.to_string()
            }
        };
        let logins = vault
            .as_ref()
            .map(|v| v.search(&self.query))
            .unwrap_or_default();
        let snapshot = pw::snapshot_json(&pw::View {
            available: !guest && vault.is_ok() && wallet.is_ok(),
            guest,
            prefs: wallet.as_ref().map(|w| w.prefs).unwrap_or_default(),
            logins: &logins,
            total: vault.as_ref().map_or(0, PasswordStore::len),
            query: &self.query,
            never: vault.as_ref().map_or(&[], PasswordStore::never_sites),
            addresses: wallet.as_ref().map_or(&[], Wallet::addresses),
            cards: wallet.as_ref().map_or(&[], Wallet::cards),
            import: response.import.or_else(|| self.plan.as_ref().map(preview)),
            ack: response.ack,
            error: &error,
            reveal: response
                .reveal
                .as_ref()
                .map(|(id, value)| (*id, value.as_ref())),
            generated: if response.generated {
                self.generated.as_deref()
            } else {
                None
            },
        });
        (snapshot, response.copy)
    }

    fn apply(
        &mut self,
        v: &mut PasswordStore,
        w: &mut Wallet,
        action: Action,
        file: Option<PathBuf>,
        out: &mut Response,
    ) -> Result<Ack, PasswordError> {
        use PasswordError::{InvalidStore, MissingEntry};
        match action {
            Action::Refresh => return Ok(Ack::None),
            Action::Search(query) => {
                self.query = query;
                return Ok(Ack::None);
            }
            Action::Reveal(id) => {
                out.reveal = Some((id, v.reveal(v.find_wire(id).ok_or(MissingEntry)?)?));
                return Ok(Ack::None);
            }
            Action::Copy(id, password) => {
                let id = v.find_wire(id).ok_or(MissingEntry)?;
                out.copy = Some(Zeroizing::new(if password {
                    v.reveal(id)?.to_string()
                } else {
                    v.list()
                        .into_iter()
                        .find(|r| r.id == id)
                        .ok_or(MissingEntry)?
                        .username
                }));
                return Ok(Ack::Copied);
            }
            Action::SaveLogin(id, origin, user, pass) => {
                let pass = Zeroizing::new(pass);
                if let Some(id) = id {
                    v.update(v.find_wire(id).ok_or(MissingEntry)?, &origin, &user, &pass)?;
                } else {
                    v.add(&origin, &user, &pass)?;
                }
            }
            Action::DeleteLogin(id) => {
                v.delete(v.find_wire(id).ok_or(MissingEntry)?)?;
                return Ok(Ack::Deleted);
            }
            Action::Generate(options) => {
                self.generated = Some(vault::generate_strong(
                    vault::GeneratorOptions::parse(&options)
                        .ok_or(PasswordError::InvalidGenerator)?,
                )?);
                out.generated = true;
                return Ok(Ack::None);
            }
            Action::CopyGenerated => {
                out.copy = Some(Zeroizing::new(
                    self.generated.as_ref().ok_or(MissingEntry)?.to_string(),
                ));
                return Ok(Ack::Copied);
            }
            Action::ForgetNever(origin) => v.mark_never_for_site(&origin, false)?,
            Action::Pref(key, on) => {
                let mut prefs = w.prefs;
                if !prefs.set(&key, on) {
                    return Err(InvalidStore);
                }
                w.set_prefs(prefs)?
            }
            Action::SaveAddress(id, text) => {
                w.save_address(pw::parse_address(id.unwrap_or(0), &text).ok_or(InvalidStore)?)?;
            }
            Action::DeleteAddress(id) => {
                w.delete_address(id)?;
                return Ok(Ack::Deleted);
            }
            Action::SaveCard(id, text) => {
                let text = Zeroizing::new(text);
                let mut card = pw::card_from(
                    pw::parse_card(&text).ok_or(InvalidStore)?,
                    id.and_then(|id| w.card(id)),
                )
                .ok_or(InvalidStore)?;
                card.id = id.unwrap_or_default();
                w.save_card(card)?;
            }
            Action::DeleteCard(id) => {
                w.delete_card(id)?;
                return Ok(Ack::Deleted);
            }
            Action::Import => {
                use std::io::Read;
                let input = std::fs::File::open(file.ok_or(PasswordError::Io)?)?;
                if !input.metadata()?.is_file() {
                    return Err(PasswordError::InvalidCsv);
                }
                let mut bytes = Zeroizing::new(Vec::new());
                input
                    .take(vault::MAX_IMPORT_BYTES as u64 + 1)
                    .read_to_end(&mut bytes)?;
                self.plan = Some(v.preview_csv(&bytes)?);
                return Ok(Ack::None);
            }
            Action::ImportConfirm => {
                let plan = self.plan.take().ok_or(MissingEntry)?;
                let count = plan.rows().len();
                let failed = plan
                    .rows()
                    .iter()
                    .filter(|r| r.classification == Classification::Reject)
                    .count();
                let added = v.commit(plan)?;
                out.import = Some(ImportView::Done {
                    added,
                    skipped: count.saturating_sub(added + failed),
                    failed,
                });
                return Ok(Ack::Imported);
            }
            Action::ImportCancel => {
                self.plan.take();
                return Ok(Ack::None);
            }
            Action::Export => {
                use std::io::Write;
                use std::os::unix::fs::OpenOptionsExt;
                let mut file = std::fs::OpenOptions::new()
                    .create_new(true)
                    .write(true)
                    .mode(0o600)
                    .open(file.ok_or(PasswordError::Io)?)?;
                file.write_all(v.export_csv().as_bytes())?;
                file.sync_all()?;
                return Ok(Ack::Exported);
            }
        }
        Ok(Ack::Saved)
    }
}

fn preview(plan: &ImportPlan) -> ImportView {
    let count = |kind| {
        plan.rows()
            .iter()
            .filter(|row| row.classification == kind)
            .count()
    };
    ImportView::Preview {
        provider: plan.provider().label,
        new: count(Classification::New),
        duplicates: count(Classification::ExactDuplicate),
        conflicts: count(Classification::Conflict),
        rejected: count(Classification::Reject),
    }
}
