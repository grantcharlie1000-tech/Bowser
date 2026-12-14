//! Only the top frame in a separate WebKit script world can send a form event.
//! Recheck the active tab and origin both on receipt and when the user picks a value.
use super::*;
use crate::{
    autofill::{self, Address, Card, FieldKind, FillMode, Group, Wallet},
    passwords::{
        self, FieldRect, LoginMatch, LoginMessage, LoginMessageKind, PasswordError, PasswordStore,
    },
};
use webkit6::{UserContentInjectedFrames, UserContentManager, UserScript, UserScriptInjectionTime};
use zeroize::{Zeroize, Zeroizing};

const WORLD: &str = "org.bowser.forms";
const HANDLER: &str = "bowserForms";

pub(super) fn inject(content: &UserContentManager) {
    let script = format!(
        r#"(() => {{
        if (window !== top || !(location.protocol === 'https:' ||
          (location.protocol === 'http:' && location.hostname === 'localhost'))) return;
        const handler = window.webkit.messageHandlers.bowserForms;
        const source = location.origin;
        Object.defineProperty(window, 'chrome', {{value:{{webview:{{postMessage(value) {{
          handler.postMessage(source+'\n'+JSON.stringify(value));
        }}}}}}}});
        {}
    }})();"#,
        autofill::PAGE_SCRIPT
    );
    content.add_script(&UserScript::for_world(
        &script,
        UserContentInjectedFrames::TopFrame,
        UserScriptInjectionTime::Start,
        WORLD,
        &["https://*/*", "http://*/*"],
        &[],
    ));
}

enum Choice {
    Login(u64),
    Address(u64),
    Card(u64),
    Generate,
    Manage,
}

enum Save {
    Login { update: bool },
    Address(Box<Address>),
    Card(Card),
}

impl Browser {
    pub(super) fn connect_forms(
        self: &Rc<Self>,
        id: TabId,
        content: &UserContentManager,
        view: &WebView,
    ) {
        content.connect_script_message_received(
            Some(HANDLER),
            glib::clone!(
                #[weak(rename_to=w)]
                self,
                #[weak]
                view,
                move |_, value| {
                    if id != w.active() || !value.is_string() || w.view().as_ref() != Some(&view) {
                        return;
                    }
                    let text = Zeroizing::new(value.to_str().to_string());
                    let Some((source, json)) = text.split_once('\n') else {
                        return;
                    };
                    let Some(top) = view.uri() else { return };
                    let Some(msg) = passwords::validate_login_message(json, source, &top, true)
                    else {
                        return;
                    };
                    if !w.at_origin(id, &msg.origin) {
                        return;
                    }
                    match msg.kind {
                        LoginMessageKind::FormSeen => {}
                        LoginMessageKind::AutofillRequest => {
                            if let Some((kind, rect)) = msg.field {
                                w.form_choices(id, msg.origin, kind, rect);
                            }
                        }
                        LoginMessageKind::GeneratePassword => {
                            w.fill(id, msg.origin, Choice::Generate)
                        }
                        LoginMessageKind::Submitted | LoginMessageKind::AutofillSubmitted => {
                            w.save_form(id, msg)
                        }
                    }
                }
            ),
        );
        content.register_script_message_handler(HANDLER, Some(WORLD));
    }

    fn at_origin(&self, id: TabId, origin: &str) -> bool {
        if self.active() != id || self.private(id) || self.shared.profile.is_guest() {
            return false;
        }
        let Some(view) = self.view() else {
            return false;
        };
        let Some(url) = view.uri() else { return false };
        passwords::secure_origin(&url).as_deref() == Some(origin)
            && (!url.starts_with("https:") || view.tls_info().is_some_and(|(_, e)| e.is_empty()))
    }

    pub(super) fn request_fill(self: &Rc<Self>) {
        let id = self.active();
        if let Some(origin) = crate::permissions::origin_of(&self.url())
            && self.at_origin(id, &origin)
        {
            self.form_choices(
                id,
                origin,
                FieldKind::CurrentPassword,
                FieldRect {
                    x: 30,
                    y: 20,
                    w: 200,
                    h: 20,
                },
            );
        }
    }

    fn form_choices(self: &Rc<Self>, id: TabId, origin: String, kind: FieldKind, rect: FieldRect) {
        let source = origin.clone();
        glib::spawn_future_local(glib::clone!(
            #[weak(rename_to=w)]
            self,
            async move {
                let Ok(mut choices) = gio::spawn_blocking(move || suggestions(kind, &source)).await
                else {
                    return;
                };
                if !w.at_origin(id, &origin) {
                    return;
                }
                let Some(view) = w.view() else { return };
                if choices.is_empty() && kind.group() != Group::Login {
                    return;
                }
                choices.truncate(12);
                choices.push(("Manage passwords and autofill…".into(), Choice::Manage));
                let zoom = view.zoom_level();
                let pop = gtk::Popover::builder()
                    .has_arrow(false)
                    .position(gtk::PositionType::Bottom)
                    .build();
                let content = gtk::Box::new(Vertical, 3);
                content.append(&panels::title(&origin));
                for (label, choice) in choices {
                    let row = gtk::Button::with_label(&label);
                    row.add_css_class("flat");
                    let choice = Cell::new(Some(choice));
                    row.connect_clicked(glib::clone!(
                        #[weak]
                        w,
                        #[weak]
                        pop,
                        #[strong]
                        origin,
                        move |_| {
                            pop.popdown();
                            if let Some(choice) = choice.take() {
                                w.fill(id, origin.clone(), choice)
                            }
                        }
                    ));
                    content.append(&row);
                }
                pop.set_child(Some(&content));
                pop.set_parent(&view);
                let scale = |n: i32| (f64::from(n) * zoom).round() as i32;
                pop.set_pointing_to(Some(&gdk::Rectangle::new(
                    scale(rect.x),
                    scale(rect.y),
                    scale(rect.w).min(350),
                    scale(rect.h),
                )));
                pop.connect_closed(|p| p.unparent());
                pop.popup();
            }
        ));
    }

    fn fill(self: &Rc<Self>, id: TabId, origin: String, choice: Choice) {
        if !self.at_origin(id, &origin) {
            return;
        }
        if matches!(choice, Choice::Manage) {
            return self.open_link(
                internal_page::InternalPage::Settings(Some(internal_page::Section::Passwords))
                    .url(),
                true,
            );
        }
        let source = origin.clone();
        glib::spawn_future_local(glib::clone!(
            #[weak(rename_to=w)]
            self,
            async move {
                let result = gio::spawn_blocking(move || script_for(&source, choice)).await;
                if !w.at_origin(id, &origin) {
                    return;
                }
                match result {
                    Ok(Ok(script)) => {
                        if let Some(view) = w.view() {
                            view.grab_focus();
                            view.evaluate_javascript(
                                &script,
                                Some(WORLD),
                                None,
                                gio::Cancellable::NONE,
                                |_| {},
                            );
                        }
                    }
                    Ok(Err(e)) => w.message(&e.to_string()),
                    _ => w.message("Cannot fill that field."),
                }
            }
        ));
    }

    fn save_form(self: &Rc<Self>, id: TabId, msg: LoginMessage) {
        if self.prompt_open.replace(true) {
            return;
        }
        glib::spawn_future_local(glib::clone!(
            #[weak(rename_to=w)]
            self,
            async move {
                let request = gio::spawn_blocking(move || {
                    let offer = offer(&msg)?;
                    Some((msg, offer))
                })
                .await;
                if let Ok(Some((msg, offer))) = request
                    && w.at_origin(id, &msg.origin)
                {
                    let title = match &offer {
                        Save::Login { update } => passwords::save_prompt_header(
                            *update,
                            &msg.origin,
                            msg.username.as_deref().unwrap_or_default(),
                        ),
                        Save::Address(a) => {
                            format!("Save the address {} from {}?", a.summary(), msg.origin)
                        }
                        Save::Card(c) => format!("Save {} from {}?", c.summary(), msg.origin),
                    };
                    let dialog = gtk::MessageDialog::builder()
                        .transient_for(&w.window)
                        .modal(true)
                        .text(title)
                        .build();
                    dialog.add_button("Not now", gtk::ResponseType::Cancel);
                    if matches!(offer, Save::Login { .. }) {
                        dialog.add_button("Never for this site", gtk::ResponseType::Reject);
                    }
                    dialog.add_button("Save", gtk::ResponseType::Accept);
                    dialog.set_default_response(gtk::ResponseType::Cancel);
                    let answer = dialog.run_future().await;
                    dialog.close();
                    if matches!(
                        answer,
                        gtk::ResponseType::Accept | gtk::ResponseType::Reject
                    ) {
                        let result = gio::spawn_blocking(move || {
                            save(offer, msg, answer == gtk::ResponseType::Reject)
                        })
                        .await;
                        match result {
                            Ok(Ok(())) => w.message("Saved."),
                            Ok(Err(e)) => w.message(&e.to_string()),
                            _ => w.message("Could not save that form."),
                        }
                    }
                }
                w.prompt_open.set(false);
            }
        ));
    }
}

fn suggestions(kind: FieldKind, source: &str) -> Vec<(String, Choice)> {
    match kind.group() {
        Group::Login => {
            let mut rows = PasswordStore::open_default()
                .map(|v| v.get_for_origin(source))
                .unwrap_or_default()
                .into_iter()
                .map(|login| (login.username, Choice::Login(login.id.wire())))
                .collect::<Vec<_>>();
            if kind != FieldKind::Username || rows.is_empty() {
                rows.push(("Use a strong password".into(), Choice::Generate))
            }
            rows
        }
        group => {
            let Ok(w) = Wallet::open_default() else {
                return vec![];
            };
            match group {
                Group::Identity if w.prefs.addresses => w
                    .addresses()
                    .iter()
                    .map(|a| (a.summary(), Choice::Address(a.id)))
                    .collect(),
                Group::Card if w.prefs.cards => w
                    .cards()
                    .iter()
                    .map(|c| (c.summary(), Choice::Card(c.id)))
                    .collect(),
                _ => vec![],
            }
        }
    }
}

fn script_for(origin: &str, choice: Choice) -> Result<Zeroizing<String>, PasswordError> {
    use PasswordError::MissingEntry;
    Ok(match choice {
        Choice::Login(id) => {
            let v = PasswordStore::open_default()?;
            let login = v
                .get_for_origin(origin)
                .into_iter()
                .find(|l| l.id.wire() == id)
                .ok_or(MissingEntry)?;
            let pass = v.reveal(login.id)?;
            autofill::fill_script(
                origin,
                FillMode::Login,
                &[
                    (FieldKind::Username, &login.username),
                    (FieldKind::CurrentPassword, &pass),
                ],
            )
        }
        Choice::Generate => {
            let pass = passwords::generate_strong(Default::default())?;
            autofill::fill_script(
                origin,
                FillMode::Generated,
                &[(FieldKind::NewPassword, &pass)],
            )
        }
        Choice::Address(_) | Choice::Card(_) => {
            let wallet = Wallet::open_default()?;
            let values = FieldKind::ALL
                .into_iter()
                .filter_map(|k| {
                    let value = match choice {
                        Choice::Address(id) if wallet.prefs.addresses => {
                            wallet.address(id)?.value_for(k)
                        }
                        Choice::Card(id) if wallet.prefs.cards => wallet.card(id)?.value_for(k),
                        _ => None,
                    }?;
                    Some((k, Zeroizing::new(value)))
                })
                .collect::<Vec<_>>();
            let refs = values
                .iter()
                .map(|(k, s)| (*k, s.as_str()))
                .collect::<Vec<_>>();
            autofill::fill_script(origin, FillMode::Form, &refs)
        }
        Choice::Manage => return Err(MissingEntry),
    })
}

fn offer(msg: &LoginMessage) -> Option<Save> {
    let w = Wallet::open_default().ok()?;
    if msg.kind == LoginMessageKind::Submitted && w.prefs.offer_passwords {
        let v = PasswordStore::open_default().ok()?;
        if v.is_never_for_site(&msg.origin) {
            return None;
        }
        return match v.match_login(
            &msg.origin,
            msg.username.as_deref()?,
            msg.password.as_deref()?,
        ) {
            LoginMatch::Unchanged(_) => None,
            LoginMatch::Changed(_) => Some(Save::Login { update: true }),
            LoginMatch::Missing => Some(Save::Login { update: false }),
        };
    }
    let mut values = msg
        .values
        .iter()
        .map(|(k, v)| (*k, v.to_string()))
        .collect::<Vec<_>>();
    let card = Card::from_form(&values);
    let address = Address::from_form(&values);
    for (_, s) in &mut values {
        s.zeroize()
    }
    if w.prefs.cards
        && let Some(card) = card
        && !w.cards().iter().any(|c| c.number() == card.number())
    {
        Some(Save::Card(card))
    } else if w.prefs.addresses
        && address.worth_saving()
        && !w.addresses().iter().any(|a| a.same_as(&address))
    {
        Some(Save::Address(Box::new(address)))
    } else {
        None
    }
}

fn save(offer: Save, msg: LoginMessage, never: bool) -> Result<(), PasswordError> {
    match offer {
        Save::Login { update } => {
            let mut v = PasswordStore::open_default()?;
            if never {
                return v.mark_never_for_site(&msg.origin, true);
            }
            let user = msg.username.as_deref().ok_or(PasswordError::InvalidStore)?;
            let pass = msg.password.as_deref().ok_or(PasswordError::InvalidStore)?;
            match v.match_login(&msg.origin, user, pass) {
                LoginMatch::Changed(id) if update => {
                    v.update(id, &msg.origin, user, pass)?;
                }
                LoginMatch::Missing => {
                    v.add(&msg.origin, user, pass)?;
                }
                LoginMatch::Unchanged(_) => {}
                _ => return Err(PasswordError::Conflict),
            }
        }
        Save::Address(address) => {
            Wallet::open_default()?.save_address(*address)?;
        }
        Save::Card(card) => {
            Wallet::open_default()?.save_card(card)?;
        }
    }
    Ok(())
}
