//! The hover document takes pointer events but never takes the keyboard from the address field.
use super::*;
use crate::{
    address_input::Options,
    address_runtime, address_suggest,
    bookmarks::BookmarkKind,
    chrome_host::suggest::{self, Row, Target},
    omnibox,
};

#[derive(Default)]
pub(super) struct Suggestions {
    view: OnceCell<WebView>,
    ready: Cell<bool>,
    current: Cell<Option<u32>>,
    rows: RefCell<Vec<Row>>,
    payload: RefCell<String>,
    generation: Cell<u64>,
    field: Cell<bool>,
}

impl Browser {
    pub(in crate::linux::browser) fn suggestions_visible(&self) -> bool {
        self.controls
            .get()
            .is_some_and(|c| c.suggestions.current.get().is_some())
    }
    fn suggestion_width(&self) -> i32 {
        (self.address_host.width() - 110).clamp(240, 624)
    }

    fn suggestion_view(self: &Rc<Self>, state: &Suggestions) {
        let Some(context) = self.shared.ui.as_ref() else {
            return;
        };
        if state.view.get().is_some() {
            return;
        }
        let view = context.view(
            assets::HOVER_START_URL,
            glib::clone!(
                #[weak(rename_to=w)]
                self,
                move |v, cmd| {
                    let Some(c) = w.controls.get() else { return };
                    let s = &c.suggestions;
                    match cmd {
                        Command::Ready => {
                            s.ready.set(true);
                            if s.current.get().is_some() {
                                ui::send(
                                    v,
                                    &[
                                        w.view_state().theme_only().to_json(),
                                        s.payload.borrow().clone(),
                                    ],
                                );
                            }
                        }
                        Command::PopupSize {
                            tok: 1,
                            w: width,
                            h,
                            ..
                        } if s.current.get().is_some() => {
                            let width = i32::from(width).clamp(80, w.overlay.width().max(80));
                            let left = if s.field.get() {
                                w.address_host.width() - width - 50
                            } else {
                                (w.address_host.width() - width) / 2
                            };
                            let Some(anchor) = w.address_host.compute_bounds(&w.overlay) else {
                                return;
                            };
                            let bottom = anchor.y() as i32 > w.overlay.height() / 2;
                            let edge = if bottom {
                                w.overlay.height() - anchor.y() as i32
                            } else {
                                (anchor.y() + anchor.height()).ceil() as i32
                            };
                            v.set_valign(if bottom {
                                gtk::Align::End
                            } else {
                                gtk::Align::Start
                            });
                            v.set_margin_top(if bottom { 0 } else { edge.max(0) });
                            v.set_margin_bottom(if bottom { edge.max(0) } else { 0 });
                            v.set_margin_start(
                                (left + anchor.x() as i32)
                                    .clamp(0, (w.overlay.width() - width).max(0)),
                            );
                            v.set_size_request(
                                width,
                                i32::from(h).clamp(1, (w.overlay.height() - edge - 8).max(80)),
                            );
                            v.set_can_target(true);
                            v.set_opacity(1.);
                        }
                        Command::SuggestPick { seq, i } => w.pick_suggestion(seq, i),
                        _ => {}
                    }
                }
            ),
        );
        view.set_can_target(false);
        view.set_focusable(false);
        view.set_opacity(0.01);
        view.set_halign(gtk::Align::Start);
        view.set_valign(gtk::Align::Start);
        view.set_size_request(self.suggestion_width(), 1);
        view.add_css_class("browser-popup");
        self.overlay.add_overlay(&view);
        let _ = state.view.set(view);
    }

    pub(in crate::linux::browser) fn hide_suggestions(&self) {
        let Some(c) = self.controls.get() else { return };
        let state = &c.suggestions;
        state.generation.set(state.generation.get().wrapping_add(1));
        let Some(seq) = state.current.take() else {
            return;
        };
        state.rows.borrow_mut().clear();
        state.payload.borrow_mut().clear();
        if let Some(v) = state.view.get() {
            v.set_can_target(false);
            v.set_visible(false);
            ui::send(v, &[wire::hover_hide_json()]);
        }
        ui::send(
            &c.toolbar.view,
            &[
                wire::suggest_json(0, seq, 0, 0, "", &[]),
                wire::suggest_open_json(false),
            ],
        );
    }

    pub(super) fn suggestion_blur(self: &Rc<Self>) {
        let Some(c) = self.controls.get() else { return };
        let generation = c.suggestions.generation.get();
        glib::timeout_add_local_once(
            Duration::from_millis(175),
            self.callback(move |w| {
                if let Some(c) = w.controls.get()
                    && !c.editing.get()
                    && c.suggestions.generation.get() == generation
                {
                    w.hide_suggestions()
                }
            }),
        );
    }

    pub(super) fn preview_suggestion(&self, seq: u32, i: u8) {
        let Some(c) = self.controls.get() else { return };
        let state = &c.suggestions;
        if state.current.get() == Some(seq)
            && usize::from(i) < state.rows.borrow().len()
            && let Some(v) = state.view.get()
        {
            ui::send(v, &[wire::suggest_sel_json(seq, i as usize)])
        }
    }

    pub(super) fn pick_suggestion(self: &Rc<Self>, seq: u32, i: u8) {
        let Some(c) = self.controls.get() else { return };
        let state = &c.suggestions;
        if state.current.get() != Some(seq) {
            return;
        }
        let target = state
            .rows
            .borrow()
            .get(i as usize)
            .map(|r| r.target.clone());
        if let Some(target) = target {
            self.hide_suggestions();
            self.run_target(target)
        }
    }
    pub(super) fn run_target(self: &Rc<Self>, target: Target) {
        match target {
            Target::Navigate(url) => self.submit_text(&url, Options::picked(false)),
            Target::Search(q) => self.submit_text(&q, Default::default()),
            Target::EngineSearch { engine, query } => self.submit_text(
                &query,
                Options {
                    from_search_field: true,
                    engine: Some(&engine),
                    ..Default::default()
                },
            ),
            Target::Tab(id) => {
                let eligible = self.model.borrow().tabs.get(id).is_some()
                    && self.private(id) == self.private(self.active());
                if eligible {
                    self.select(id)
                }
            }
            Target::Fill(text) => {
                if let Some(c) = self.controls.get() {
                    c.editing.set(true);
                    c.toolbar.view.grab_focus();
                    ui::send(
                        &c.toolbar.view,
                        &[wire::set_text_json(&text, true), wire::focus_json(true)],
                    );
                }
            }
        }
    }

    fn local_history(&self) -> bool {
        !self.private(self.active())
            && !self.shared.profile.is_guest()
            && self.shared.profile.history_enabled()
    }

    pub(super) fn address_rows(
        &self,
        typed: &str,
        history_list: bool,
        remote: &[String],
    ) -> Vec<Row> {
        let allow = self.local_history();
        let history = allow.then(address_runtime::typed).unwrap_or_default();
        let settings = self.shared.settings.borrow();
        let a = &settings.address;
        if history_list {
            return suggest::typed_rows(&history, a);
        }
        let private = self.private(self.active());
        let model = self.model.borrow();
        let tabs = model
            .tabs
            .iter()
            .filter(|tab| {
                tab.id != model.tabs.active() && model.private.contains(&tab.id) == private
            })
            .filter_map(|tab| Some((tab.id, tab.url.clone()?, tab.title.clone())))
            .collect::<Vec<_>>();
        let mut marks = vec![];
        if allow {
            let extras = crate::bookmark_extras::Extras::load(self.shared.profile.root());
            for item in self.shared.bookmarks.borrow().items() {
                if let BookmarkKind::Link { url, .. } = &item.kind {
                    marks.push((
                        url.clone(),
                        item.title.clone(),
                        extras.nickname(item.id).to_owned(),
                    ))
                }
            }
        }
        let engines = self.shared.engines.borrow();
        let env = suggest::Env {
            settings: a,
            engines: &engines,
            typed_history: &history,
            engine_suggestions: remote,
            private,
        };
        let empty = omnibox::History::default();
        let stored = self.shared.recent.borrow();
        let recent = if allow { &*stored } else { &empty };
        let completion = omnibox::inline_completion(recent, typed, a.autocomplete);
        let url = crate::navigation::web_address(typed);
        let mut rows = suggest::rows_for(
            recent,
            completion.as_ref(),
            typed,
            url.as_ref(),
            &tabs,
            &marks,
            &env,
        );
        for row in &mut rows {
            row.item.png = suggest::tab_with_host(&tabs, &row.fav_url)
                .and_then(|id| self.icons.borrow().get(&id).cloned());
        }
        rows
    }

    fn show_suggestions(self: &Rc<Self>, seq: u32, text: &str, rows: Vec<Row>, field: bool) {
        let Some(c) = self.controls.get() else { return };
        let state = &c.suggestions;
        if rows.is_empty() {
            self.hide_suggestions();
            return;
        }
        state.current.set(Some(seq));
        state.field.set(field);
        self.suggestion_view(state);
        let Some(v) = state.view.get() else { return };
        v.set_visible(true);
        let items = rows.iter().map(|r| r.item.clone()).collect::<Vec<_>>();
        let width = if field {
            self.suggestion_width().min(380)
        } else {
            self.suggestion_width()
        };
        state
            .payload
            .replace(wire::suggest_json(1, seq, width as u32, 0, text, &items));
        state.rows.replace(rows);
        if state.ready.get() {
            ui::send(
                v,
                &[
                    self.view_state().theme_only().to_json(),
                    state.payload.borrow().clone(),
                ],
            );
        }
        ui::send(
            &c.toolbar.view,
            &[
                wire::suggest_json(0, seq, 0, 0, "", &items),
                wire::suggest_open_json(true),
            ],
        );
    }

    fn engine_rows(&self, engine: usize, text: &str, remote: &[String]) -> Vec<Row> {
        let store = self.shared.engines.borrow();
        let Some(engine) = store.engines().get(engine) else {
            return vec![];
        };
        std::iter::once(text)
            .chain(remote.iter().map(String::as_str))
            .filter(|s| !s.is_empty())
            .take(10)
            .map(|q| Row {
                item: wire::SuggestItem {
                    kind: "search".into(),
                    text: q.to_owned(),
                    title: engine.name.clone(),
                    url: String::new(),
                    png: None,
                    badge: false,
                },
                target: Target::EngineSearch {
                    engine: engine.id.clone(),
                    query: q.to_owned(),
                },
                fav_url: String::new(),
            })
            .collect()
    }

    pub(super) fn suggest(
        self: &Rc<Self>,
        seq: u32,
        text: String,
        force: bool,
        typed: bool,
        engine: Option<usize>,
    ) {
        let Some(c) = self.controls.get() else { return };
        let settings = self.shared.settings.borrow();
        let a = &settings.address;
        if engine.is_none() && !c.editing.get() {
            return;
        }
        if !force {
            let completed = omnibox::inline_completion(
                &self.shared.recent.borrow(),
                &text,
                a.autocomplete && self.local_history(),
            );
            ui::send(
                &c.toolbar.view,
                &[wire::completion_json(
                    seq,
                    completed
                        .as_ref()
                        .map_or("", |r| r.completed_suffix.as_str()),
                )],
            );
        }
        if (!typed && text.trim().is_empty())
            || (!force && !a.dropdown_while_typing)
            || (typed && (!a.typed_history || !self.local_history()))
        {
            self.hide_suggestions();
            return;
        }
        let engines = self.shared.engines.borrow();
        let remote = if self.private(self.active()) || self.shared.profile.is_guest() {
            None
        } else if let Some(index) = engine {
            (a.suggest_in_field && a.search_suggestions && text.chars().count() <= 128)
                .then(|| engines.engines().get(index)?.suggest_url(text.trim()))
                .flatten()
        } else {
            address_suggest::remote_query(&text, a, &engines, false)
                .and_then(|(engine, query)| engine.suggest_url(query))
        };
        drop(settings);
        drop(engines);
        let rows = if let Some(index) = engine {
            self.engine_rows(index, &text, &[])
        } else {
            self.address_rows(&text, typed, &[])
        };
        self.show_suggestions(seq, &text, rows, engine.is_some());
        let generation = c.suggestions.generation.get().wrapping_add(1);
        c.suggestions.generation.set(generation);
        let Some(url) = remote else { return };
        glib::spawn_future_local(glib::clone!(
            #[weak(rename_to=w)]
            self,
            async move {
                glib::timeout_future(Duration::from_millis(240)).await;
                let Some(c) = w.controls.get() else { return };
                let current = || {
                    c.suggestions.generation.get() == generation
                        && c.suggestions.current.get() == Some(seq)
                        && !w.private(w.active())
                        && w.shared.settings.borrow().address.search_suggestions
                };
                if !current() {
                    return;
                }
                let Ok(Ok(bytes)) =
                    gio::spawn_blocking(move || crate::linux::fetch::get(url.as_str(), 96 * 1024))
                        .await
                else {
                    return;
                };
                if !current() {
                    return;
                }
                let remote =
                    address_suggest::parse_suggestions(&address_suggest::decode_answer(bytes), 9);
                if remote.is_empty() {
                    return;
                }
                let rows = if let Some(i) = engine {
                    w.engine_rows(i, &text, &remote)
                } else {
                    w.address_rows(&text, false, &remote)
                };
                w.show_suggestions(seq, &text, rows, engine.is_some());
            }
        ));
    }
}
