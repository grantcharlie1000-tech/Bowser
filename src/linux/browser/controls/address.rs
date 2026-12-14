use super::*;
use crate::{
    address_input::{self, Destination, Options, Outcome},
    address_runtime,
    bookmark_extras::Extras,
    bookmarks::BookmarkKind,
    chrome_host::address_page::{self, ToolbarAction},
    search_engines::SearchRequest,
};

/// WebKitGTK's URIRequest has no body setter. Submit from a one-use opaque document
/// with no referrer, no external resources, and no unescaped engine or query text.
fn post_form(url: &Url, data: &str) -> String {
    let escape = glib::markup_escape_text;
    let mut html = format!(
        r#"<!doctype html><meta charset="utf-8"><meta name="referrer" content="no-referrer"><meta http-equiv="Content-Security-Policy" content="default-src 'none'; script-src 'unsafe-inline'; form-action https: http:"><form method="post" action="{}">"#,
        escape(url.as_str())
    );
    for (name, value) in url::form_urlencoded::parse(data.as_bytes()) {
        html.push_str(&format!(
            r#"<input type="hidden" name="{}" value="{}">"#,
            escape(&name),
            escape(&value)
        ));
    }
    html.push_str(
        "</form><script>HTMLFormElement.prototype.submit.call(document.forms[0])</script>",
    );
    html
}

impl Browser {
    pub(in crate::linux::browser) fn submit_text(
        self: &Rc<Self>,
        input: &str,
        mut opts: Options<'_>,
    ) {
        let text = input.trim();
        if let Some(c) = self.controls.get() {
            c.editing.set(false)
        }
        self.hide_suggestions();
        opts.private = self.private(self.active());
        if !opts.from_search_field {
            if let Some(page) = internal_page::parse_input(text) {
                let target = if page.is_store() {
                    Url::parse(crate::crx_fetch::BROWSE_URL).expect("store address")
                } else {
                    page.url()
                };
                self.open_link(target, opts.new_tab);
                return;
            }
            if !opts.private
                && !self.shared.profile.is_guest()
                && !text.contains(char::is_whitespace)
                && let Some(id) = Extras::load(self.shared.profile.root()).owner_of(text, None)
            {
                let link = self
                    .shared
                    .bookmarks
                    .borrow()
                    .items()
                    .iter()
                    .find(|b| b.id == id)
                    .and_then(|b| match &b.kind {
                        BookmarkKind::Link { url, .. } => engine::web_url(url),
                        _ => None,
                    });
                if let Some(url) = link {
                    self.open_link(url, opts.new_tab);
                    return;
                }
            }
        }
        let outcome = address_input::resolve(
            text,
            &self.shared.settings.borrow().address,
            &self.shared.engines.borrow(),
            opts,
        );
        match outcome {
            Outcome::Open {
                destination,
                new_tab,
            } => {
                let search = matches!(destination, Destination::Search { .. });
                if let Some(typed) = opts.typed_text(text) {
                    address_runtime::record_typed(typed, search, opts.private);
                }
                if new_tab {
                    self.new_tab(opts.private)
                }
                match destination {
                    Destination::Navigate { url, .. } => self.navigate(url),
                    Destination::Search { request, .. } => self.search_request(request),
                }
            }
            Outcome::Scoped { .. } => {
                if let Some(row) = self.address_rows(text, false, &[]).into_iter().next() {
                    self.run_target(row.target);
                } else {
                    self.message("No matching pages.")
                }
            }
            Outcome::Empty => {}
            Outcome::Refused(reason) => self.message(&reason),
        }
    }

    pub(in crate::linux::browser) fn search_request(self: &Rc<Self>, request: SearchRequest) {
        if engine::web_url(request.url.as_str()).is_none() {
            self.message("This search address is invalid.");
            return;
        }
        if let Some(body) = request.post {
            self.pending_post
                .replace(Some(post_form(&request.url, &body)));
        }
        self.navigate(request.url);
        self.pending_post.take();
    }

    pub(super) fn toolbar_address(self: &Rc<Self>, a: ToolbarAction) {
        match a {
            ToolbarAction::Submit { text, how } => self.submit_text(
                &text,
                Options {
                    new_tab: how == 1,
                    expand: how == 2,
                    ..Default::default()
                },
            ),
            ToolbarAction::Typed { seq } => self.suggest(seq, String::new(), true, true, None),
            ToolbarAction::Suggest { text, seq } => self.suggest(seq, text, true, false, None),
            ToolbarAction::Qr => self.address_dialog(true),
            ToolbarAction::Search {
                text,
                engine,
                new_tab,
            } => {
                let chosen = self
                    .shared
                    .engines
                    .borrow()
                    .engines()
                    .get(engine)
                    .map(|e| e.id.clone());
                self.submit_text(
                    &text,
                    Options {
                        new_tab,
                        from_search_field: true,
                        engine: chosen.as_deref(),
                        ..Default::default()
                    },
                )
            }
            ToolbarAction::SearchEdit { text, engine, seq } => {
                self.suggest(seq, text, true, false, Some(engine))
            }
            ToolbarAction::Engines { .. } => {
                let pop = gtk::Popover::new();
                let list = gtk::Box::new(Vertical, 2);
                for (index, engine) in self.shared.engines.borrow().engines().iter().enumerate() {
                    let button = gtk::Button::with_label(&engine.name);
                    button.add_css_class("flat");
                    button.connect_clicked(glib::clone!(
                        #[weak(rename_to=w)]
                        self,
                        #[weak]
                        pop,
                        move |_| {
                            pop.popdown();
                            let Some(c) = w.controls.get() else { return };
                            let store = w.shared.engines.borrow();
                            let Some(engine) = store.engines().get(index) else {
                                return;
                            };
                            let id = engine.id.clone();
                            let s = w.shared.settings.borrow();
                            let persist = s.address.keep_engine
                                && !w.private(w.active())
                                && !w.shared.profile.is_guest();
                            c.engine.replace(Some(id.clone()));
                            ui::send(
                                &c.toolbar.view,
                                &[address_page::sfield_json(&s.address, &store, index)],
                            );
                            drop(s);
                            drop(store);
                            if persist {
                                w.change_setting(move |s| s.address.last_engine = id);
                            }
                        }
                    ));
                    list.append(&button);
                }
                let scrolled = panels::scroll(&list);
                scrolled.set_size_request(240, 300);
                pop.set_child(Some(&scrolled));
                self.popover(&pop);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn post_fields_cannot_inject_tags_or_replace_the_submit_function() {
        let html = super::post_form(
            &url::Url::parse("https://search.test/query").unwrap(),
            "q=%22%3E%3Cscript%3E&submit=1&x=a+b",
        );
        assert_eq!(html.matches("<script>").count(), 1);
        assert!(html.contains("&quot;&gt;&lt;script&gt;"));
        assert!(html.contains(r#"name="x" value="a b""#));
        assert!(html.contains("prototype.submit.call"));
    }
}
