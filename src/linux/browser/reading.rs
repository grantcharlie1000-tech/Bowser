//! Reader and translation share the language probe. Each script runs in an
//! isolated WebKit world and each reply is tied to one view and navigation.
use super::*;
use crate::{
    site_prefs::SiteTranslate,
    translate::{self as tr, Offer, OfferInput, ReplyCode, google},
};

pub(super) const WORLD: &str = "org.bowser.reading";

pub(super) fn inject(content: &webkit6::UserContentManager, spatial: bool) {
    // A named world created just for evaluate_javascript may be released
    // between calls. Keep the script world (and its document expandos) alive
    // for collect/apply/restore and for entering/leaving Reader.
    let mut script = String::from(
        "addEventListener('input',e=>{if(e.isTrusted) window[Symbol.for('bowser.edited')]=true;},true);\n",
    );
    if spatial {
        script.push_str(crate::page_tools::SPATIAL_SCRIPT);
    }
    content.add_script(&webkit6::UserScript::for_world(
        &script,
        webkit6::UserContentInjectedFrames::TopFrame,
        webkit6::UserScriptInjectionTime::Start,
        WORLD,
        &["https://*/*", "http://*/*"],
        &[],
    ));
}

#[derive(Default, Clone, Copy)]
pub(super) struct Page {
    meta: Option<theme::Rgba>,
    icon: Option<theme::Rgba>,
    reader: reader::TabState,
    translation: tr::TabState,
}

impl Page {
    pub(super) fn reset(&mut self) {
        self.meta = None;
        self.icon = None;
        self.reader.reset();
        self.translation.reset();
    }
}

struct Document {
    id: TabId,
    view: WebView,
    url: Url,
    epoch: u32,
}

impl Document {
    fn new(w: &Browser, id: TabId) -> Option<Self> {
        let view = w.views.borrow().get(&id)?.clone();
        let url = engine::web_url(view.uri()?.as_str())?;
        let epoch = w
            .reading
            .borrow_mut()
            .entry(id)
            .or_default()
            .translation
            .epoch;
        Some(Self {
            id,
            view,
            url,
            epoch,
        })
    }

    fn current(&self, w: &Browser) -> bool {
        w.views.borrow().get(&self.id) == Some(&self.view)
            // A hash change or history.replaceState keeps the document.
            // Even same-URL reloads change the epoch at LoadEvent::Started.
            && self.view.uri().and_then(|uri| engine::web_url(&uri))
                .is_some_and(|uri| uri.origin() == self.url.origin())
            && w.reading
                .borrow()
                .get(&self.id)
                .is_some_and(|p| p.translation.is_current(self.epoch))
    }

    async fn translation_script(
        &self,
        w: &Browser,
        action: tr::Action<'_>,
    ) -> Result<tr::Reply, &'static str> {
        if !self.current(w) {
            return Err("The page changed.");
        }
        let script = tr::invocation(&action);
        let value = self
            .view
            .evaluate_javascript_future(&script, Some(WORLD), None)
            .await
            .map_err(|_| "Could not run translation on this page.")?;
        if !self.current(w) {
            return Err("The page changed.");
        }
        value
            .to_json(0)
            .as_deref()
            .and_then(tr::parse_reply)
            .ok_or("The page returned an invalid translation response.")
    }

    async fn translate(
        &self,
        w: &Browser,
        source: &'static str,
        target: String,
    ) -> Result<(), &'static str> {
        let mut batch = self.translation_script(w, tr::Action::Collect).await?;
        match batch.code {
            ReplyCode::On => return Ok(()),
            ReplyCode::None => return Err("No text to translate on this page."),
            ReplyCode::Ok if batch.next == 0 && !batch.token.is_empty() => {}
            _ => return Err("The page could not be translated."),
        }
        for _ in 0..tr::MAX_BATCHES {
            if batch.strings.is_empty() {
                break;
            }
            let language = target.clone();
            let strings = batch.strings;
            let end = batch.next + strings.len();
            // The validated text nodes go directly to the translation service.
            // Neither the page URL nor cookies are part of the request.
            let translated =
                gio::spawn_blocking(move || google::translate(source, &language, &strings))
                    .await
                    .map_err(|_| "Could not start translation.")?
                    .map_err(|e| match e {
                        google::GoogleError::Network => "Could not reach Google Translate.",
                        google::GoogleError::Limited => {
                            "Google Translate is limiting requests. Try again later."
                        }
                        google::GoogleError::Bad => {
                            "Google Translate did not return a valid translation."
                        }
                    })?;
            let next = self
                .translation_script(
                    w,
                    tr::Action::Apply {
                        token: &batch.token,
                        index: batch.next,
                        strings: &translated,
                    },
                )
                .await?;
            if next.code != ReplyCode::Ok
                || next.token != batch.token
                || next.total != batch.total
                || next.next != end
            {
                return Err("The page changed during translation.");
            }
            if next.next == next.total {
                return Ok(());
            }
            batch = next;
        }
        Err("The page is too large to translate.")
    }

    async fn restore(&self, w: &Browser) -> Result<(), &'static str> {
        if self.translation_script(w, tr::Action::Restore).await?.code == ReplyCode::Ok {
            Ok(())
        } else {
            Err("Could not restore the original page.")
        }
    }
}

impl Browser {
    fn reading_state(&self, id: TabId) -> Page {
        self.reading.borrow().get(&id).copied().unwrap_or_default()
    }
    pub(super) fn page_colour(&self, id: TabId) -> Option<theme::Rgba> {
        let page = self.reading_state(id);
        page.meta.or(page.icon)
    }

    pub(super) fn icon_colour(&self, id: TabId, icon: Option<&gtk::gdk_pixbuf::Pixbuf>) {
        let colour = icon.and_then(|image| {
            // The toolbar already scaled this icon to 32x32.
            let mut bgra = [0; 32 * 32 * 4];
            gdk::Texture::for_pixbuf(image).download(&mut bgra, 32 * 4);
            theme::dominant_colour(&bgra)
        });
        self.reading.borrow_mut().entry(id).or_default().icon = colour;
    }

    pub(super) fn sample_page_colour(self: &Rc<Self>, id: TabId) {
        if !self.shared.settings.borrow().themes.accent_from_page {
            return;
        }
        let Some(doc) = Document::new(self, id) else {
            return;
        };
        doc.view.clone().evaluate_javascript(
            crate::theme_custom::PAGE_COLOUR_SCRIPT,
            Some(WORLD),
            None,
            gio::Cancellable::NONE,
            glib::clone!(
                #[weak(rename_to=w)]
                self,
                move |result| {
                    if !doc.current(&w) {
                        return;
                    }
                    let meta = result
                        .ok()
                        .and_then(|v| v.to_json(0))
                        .as_deref()
                        .and_then(crate::theme_custom::parse_page_colour);
                    w.reading.borrow_mut().entry(id).or_default().meta = meta;
                    if w.active() == id {
                        w.refresh_controls();
                        w.panel_layout();
                    }
                }
            ),
        );
    }

    fn target_language(&self) -> String {
        tr::target_language(&self.shared.settings.borrow().translate_target)
    }
    fn translation_site(&self, id: TabId) -> Option<String> {
        if self.private(id) || self.shared.profile.is_guest() {
            return None;
        }
        let model = self.model.borrow();
        crate::permissions::origin_of(model.tabs.get(id)?.url.as_deref()?)
    }
    fn offer(&self, id: TabId, lang: tr::Lang) -> Offer {
        let s = self.shared.settings.borrow();
        let site = self
            .translation_site(id)
            .and_then(|origin| self.shared.sites.borrow().translate(&origin));
        tr::should_offer(&OfferInput {
            page_lang: lang,
            target: &self.target_language(),
            offer_on: s.translate_offer,
            auto_on: s.translate_auto,
            site,
            private: self.private(id) || self.shared.profile.is_guest(),
        })
    }
    pub(super) fn reading_buttons(&self) -> (reader::Pill, tr::Pill) {
        let id = self.active();
        let page = self.reading_state(id);
        let translate = page
            .translation
            .pill(self.offer(id, page.translation.page_lang) != Offer::No);
        (page.reader.pill(), translate)
    }

    pub(super) fn exit_reader(self: &Rc<Self>) -> bool {
        let id = self.active();
        if self.reading_state(id).reader.active == reader::Active::Off
            || !self.view().is_some_and(|v| v.has_focus())
        {
            return false;
        }
        self.reader_action(id, reader::Action::Exit);
        true
    }

    pub(super) fn reader_action(self: &Rc<Self>, id: TabId, action: reader::Action) {
        let probe = action == reader::Action::Probe;
        let Some(doc) = Document::new(self, id) else {
            if !probe {
                self.message("Open a website first.")
            }
            return;
        };
        {
            let mut pages = self.reading.borrow_mut();
            let state = &mut pages.entry(id).or_default().reader;
            if state.busy {
                return;
            }
            state.busy = !probe;
        }
        let (palette, appearance) = self.browser_palette();
        let script = {
            let s = self.shared.settings.borrow();
            reader::invocation_with(
                action,
                s.page_tools.reader_prefs(),
                s.page_tools.reader(),
                appearance == theme::Appearance::Dark,
                &reader::Colours::from_palette(&palette),
            )
        };
        glib::spawn_future_local(glib::clone!(
            #[weak(rename_to=w)]
            self,
            async move {
                let outcome = doc
                    .view
                    .call_async_javascript_function_future(
                        &format!("return await {script}"),
                        None,
                        Some(WORLD),
                        None,
                    )
                    .await
                    .ok()
                    .and_then(|v| v.to_json(0))
                    .as_deref()
                    .and_then(reader::parse_result);
                if !doc.current(&w) {
                    return;
                }
                let message = {
                    let mut pages = w.reading.borrow_mut();
                    let page = pages.entry(id).or_default();
                    if probe && page.reader.busy {
                        return;
                    }
                    page.reader.busy = false;
                    if let Some(result) = outcome {
                        page.translation.page_lang = result.lang;
                        if probe {
                            page.reader.apply_probe(&result)
                        } else {
                            page.reader.apply_toggle(&result)
                        }
                        match result.code {
                            reader::Code::Ok => "",
                            reader::Code::None => "Bowser could not find an article on this page.",
                            reader::Code::Failed => "Could not change Reader view.",
                        }
                    } else {
                        "Could not read the page."
                    }
                };
                w.refresh_controls();
                if probe {
                    if let Some(result) = outcome
                        && w.offer(id, result.lang) == Offer::Auto
                    {
                        w.translate_page(id, false)
                    }
                } else if w.active() == id {
                    w.message(message)
                }
            }
        ));
    }
    pub(super) fn translate_menu(&self) -> menu::Item {
        let id = self.active();
        let origin = self.translation_site(id);
        let mode = origin
            .as_deref()
            .and_then(|s| self.shared.sites.borrow().translate(s));
        let active = self.reading_state(id).translation.active;
        let label = tr::command_label(&self.target_language(), active);
        let web = engine::web_url(&self.url()).is_some();
        menu::submenu(
            "Translate",
            "translate",
            vec![
                menu::item("translate", &label, "translate"),
                menu::item("translate-always", "Always translate this site", "")
                    .checked(mode == Some(SiteTranslate::Always))
                    .enabled(origin.is_some()),
                menu::item("translate-never", "Never offer to translate this site", "")
                    .checked(mode == Some(SiteTranslate::Never))
                    .enabled(origin.is_some()),
            ],
        )
        .enabled(web)
    }

    pub(super) fn translate_choice(self: &Rc<Self>, always: bool) {
        let id = self.active();
        let Some(origin) = self.translation_site(id) else {
            return;
        };
        let choice = if always {
            SiteTranslate::Always
        } else {
            SiteTranslate::Never
        };
        let new = (self.shared.sites.borrow().translate(&origin) != Some(choice)).then_some(choice);
        if self
            .shared
            .sites
            .borrow_mut()
            .set_translate(&origin, new)
            .is_err()
        {
            return self.message("Could not save the site preference.");
        }
        self.refresh_controls();
        if new == Some(SiteTranslate::Always) && !self.reading_state(id).translation.active {
            self.translate_page(id, false)
        }
    }

    pub(super) fn translate_page(self: &Rc<Self>, id: TabId, confirmed: bool) {
        let Some(doc) = Document::new(self, id) else {
            return self.message("Open a website first.");
        };
        let state = self.reading_state(id).translation;
        if state.busy {
            return self.message("Translation is already in progress.");
        }
        let target = self.target_language();
        if !state.active {
            if state.page_lang.as_str() == target {
                return self.message("This page is already in your selected language.");
            }
            if (self.private(id) || self.shared.profile.is_guest()) && !confirmed {
                return self.confirm(
                    "Send the text of this private page to Google Translate?",
                    "Translate",
                    move |w| {
                        if doc.current(w) && w.active() == id {
                            w.translate_page(id, true)
                        }
                    },
                );
            }
        }
        self.reading
            .borrow_mut()
            .entry(id)
            .or_default()
            .translation
            .busy = true;
        if id == self.active() {
            self.message(if state.active {
                "Restoring the original page…"
            } else {
                "Translating with Google…"
            })
        }
        glib::spawn_future_local(glib::clone!(
            #[weak(rename_to=w)]
            self,
            async move {
                let result = if state.active {
                    doc.restore(&w).await
                } else {
                    doc.translate(&w, tr::source_for(state.page_lang), target)
                        .await
                };
                if !doc.current(&w) {
                    return;
                }
                if result.is_err() && !state.active {
                    let _ = doc.restore(&w).await;
                    if !doc.current(&w) {
                        return;
                    }
                }
                {
                    let mut pages = w.reading.borrow_mut();
                    let entry = &mut pages.entry(id).or_default().translation;
                    entry.busy = false;
                    if result.is_ok() {
                        entry.active = !state.active;
                    }
                }
                if id == w.active() {
                    w.message(result.err().unwrap_or_default())
                }
                w.refresh_controls();
            }
        ));
    }
}
