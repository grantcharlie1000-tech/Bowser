//! Discovery reads link tags in an isolated world. Only an explicit action or
//! opening the feed reader can start a network request.
use super::*;
use crate::{
    chrome_host::{
        assets,
        panels::feeds::{self as wire, Action, Preview},
        protocol::PanelType,
    },
    feeds::{
        self as reader, Outcome,
        discover::{self, FeedLink, PageFeeds},
        parse::{self, ParsedFeed},
        store::{AddError, Store},
    },
    linux::ui,
};
use std::{io::Read, path::PathBuf};

#[derive(Default)]
struct Reader {
    path: Option<PathBuf>,
    store: Store,
    page: Vec<FeedLink>,
    preview: Option<Preview>,
    selected: u32,
    minutes: u32,
    busy: bool,
    status: String,
    error: String,
}

impl Browser {
    pub(super) fn feed_probe(self: &Rc<Self>, id: TabId, view: &WebView) {
        if !self.shared.settings.borrow().feeds_detect
            || self.shared.ui.is_none()
            || self.private(id)
            || self.shared.profile.is_guest()
        {
            return;
        }
        let Some(url) = view.uri().as_deref().and_then(engine::web_url) else {
            return;
        };
        view.evaluate_javascript(
            discover::FEED_SCRIPT,
            Some("bowser-feed-links"),
            None,
            None::<&gio::Cancellable>,
            glib::clone!(
                #[weak(rename_to=w)]
                self,
                #[weak]
                view,
                move |answer| {
                    if w.views.borrow().get(&id) != Some(&view)
                        || view.uri().as_deref() != Some(url.as_str())
                        || !w.shared.settings.borrow().feeds_detect
                    {
                        return;
                    }
                    let Some(json) = answer
                        .ok()
                        .and_then(|v| v.to_json(0))
                        .filter(|s| s.len() <= discover::MAX_FEED_ANSWER_BYTES)
                    else {
                        return;
                    };
                    let links = discover::links_from_answer(&url, &json);
                    if !links.is_empty() {
                        w.feeds.borrow_mut().insert(
                            id,
                            PageFeeds {
                                url: url.into(),
                                links,
                            },
                        );
                        w.refresh_controls();
                    }
                }
            ),
        );
    }

    pub(super) fn page_feeds(&self) -> Vec<FeedLink> {
        if !self.shared.settings.borrow().feeds_detect {
            return Vec::new();
        }
        self.feeds
            .borrow()
            .get(&self.active())
            .filter(|p| p.url == self.url())
            .map(|p| p.links.clone())
            .unwrap_or_default()
    }

    pub(super) fn show_feeds(self: &Rc<Self>) {
        if self.shared.ui.is_none() {
            return self.message("Feeds need Bowser's HTML interface.");
        }
        if let Some(dialog) = self
            .shared
            .feed_dialog
            .upgrade()
            .and_then(|v| v.root())
            .and_downcast::<gtk::Window>()
            .filter(|d| d.is_visible())
        {
            dialog.present();
            return;
        }
        let mut initial = Reader {
            page: self.page_feeds(),
            minutes: self.shared.settings.borrow().feeds_refresh_minutes,
            ..Reader::default()
        };
        if !self.shared.profile.is_guest() && !self.private(self.active()) {
            let path = self.shared.profile.root().join("feeds.txt");
            match Store::load(&path) {
                Ok(store) => {
                    initial.path = Some(path);
                    initial.store = store;
                }
                Err(e) => return self.message(&format!("Cannot read subscriptions. {e}")),
            }
        }
        let reader = Rc::new(RefCell::new(initial));
        self.panel_dialog(
            assets::FEEDS_DIALOG_START_URL,
            "Feeds",
            (840, 620),
            PanelType::Feeds,
            move |w, d, v, f| {
                let mut r = reader.borrow_mut();
                let action = match f {
                    None => {
                        w.shared.feed_dialog.set(Some(v));
                        r.send(v);
                        if r.path.is_some() {
                            let ids = r.store.stale(pages::now().now, r.minutes);
                            if !ids.is_empty() {
                                drop(r);
                                refresh(&reader, v, ids);
                            }
                        }
                        return;
                    }
                    Some(fields) => wire::map_command(&fields),
                };
                let Some(action) = action.filter(|_| r.path.is_some()) else {
                    return;
                };
                r.error.clear();
                match action {
                    Action::Select(id) => {
                        r.selected = id;
                        r.status.clear();
                    }
                    Action::ClosePreview => {
                        r.preview = None;
                        r.status.clear();
                    }
                    Action::Read { feed, item, read } => {
                        if r.store.mark(feed, item, read) {
                            r.save();
                        }
                    }
                    Action::ReadAll(id) => {
                        if r.store.mark_all(id) > 0 {
                            r.save();
                        }
                    }
                    Action::Unsubscribe(id) => {
                        if r.store.remove(id) {
                            if r.selected == id {
                                r.selected = 0
                            }
                            r.status = "Unsubscribed.".into();
                            r.save();
                        }
                    }
                    Action::Open { feed, item } | Action::Play { feed, item } => {
                        let play = matches!(action, Action::Play { .. });
                        if let Some(url) = r.target(feed, item, play) {
                            r.store.mark(feed, item, true);
                            r.save();
                            w.dismiss_panel(d);
                            w.open_link(url, true);
                            return;
                        }
                        r.error = "No address is available for this item.".into();
                    }
                    _ if r.busy => r.status = "Wait for the current request to finish.".into(),
                    Action::Refresh(id) => {
                        let ids = id
                            .map(|id| vec![id])
                            .unwrap_or_else(|| r.store.feeds.iter().map(|f| f.id).collect());
                        drop(r);
                        return refresh(&reader, v, ids);
                    }
                    Action::Import => {
                        drop(r);
                        return import_file(&reader, v, d);
                    }
                    Action::Preview(text) => {
                        drop(r);
                        return look(&reader, v, text, false);
                    }
                    Action::Subscribe(text) => {
                        if let Some(p) = r
                            .preview
                            .as_ref()
                            .filter(|p| p.candidates.is_empty() && same_address(&p.url, &text))
                            .cloned()
                        {
                            r.add(
                                &p.url,
                                ParsedFeed {
                                    title: p.title,
                                    site: p.site,
                                    items: p.items,
                                },
                            )
                        } else {
                            drop(r);
                            return look(&reader, v, text, true);
                        }
                    }
                }
                r.send(v);
            },
        )
    }
}

fn same_address(a: &str, b: &str) -> bool {
    matches!((reader::fetch::parse_url(a),reader::fetch::parse_url(b)),(Ok(a),Ok(b)) if a==b)
}

impl Reader {
    fn send(&self, view: &WebView) {
        let data = wire::snapshot_json(&wire::View {
            allowed: self.path.is_some(),
            busy: self.busy,
            refresh_minutes: self.minutes,
            selected: self.selected,
            store: &self.store,
            preview: self.preview.as_ref(),
            page: &self.page,
            status: &self.status,
            error: &self.error,
        });
        ui::send(view, &[data]);
    }
    fn target(&self, id: u32, hash: u32, play: bool) -> Option<Url> {
        let f = self.store.feed(id)?;
        let item = f.items.iter().find(|i| i.hash == hash)?;
        let target = if play {
            reader::play_target(item)
        } else {
            reader::open_target(&f.url, item)
        }?;
        engine::web_url(&target)
    }
    fn save(&mut self) {
        if let Some(path) = &self.path
            && let Err(e) = self.store.save(path)
        {
            self.error = format!("Could not save subscriptions. {e}");
            self.status.clear();
        }
    }
    fn add(&mut self, url: &str, parsed: ParsedFeed) {
        match self.store.add(url, &parsed.title) {
            Ok(id) => {
                self.store.merge(id, &parsed, pages::now().now);
                self.selected = id;
                self.preview = None;
                self.status = "Subscribed.".into();
                self.save();
            }
            Err(AddError::Duplicate(id)) => {
                self.selected = id;
                self.status = "Already subscribed.".into();
            }
            Err(AddError::TooMany) => self.error = "Bowser holds up to 100 subscriptions.".into(),
        }
    }
}

fn look(reader: &Rc<RefCell<Reader>>, view: &WebView, text: String, subscribe: bool) {
    {
        let mut r = reader.borrow_mut();
        r.busy = true;
        r.status = "Looking for feeds…".into();
        r.send(view);
    }
    let reader = Rc::clone(reader);
    let weak = view.downgrade();
    glib::spawn_future_local(async move {
        let result = gio::spawn_blocking(move || reader::look_at(&text)).await;
        let Some(view) = weak.upgrade().filter(|view| view.root().is_some()) else {
            return;
        };
        let mut r = reader.borrow_mut();
        r.status.clear();
        r.busy = false;
        match result {
            Ok(Ok(Outcome::Feed { url, parsed })) if subscribe => r.add(&url, parsed),
            Ok(Ok(Outcome::Feed { url, parsed })) => {
                r.preview = Some(Preview {
                    url,
                    title: parsed.title,
                    site: parsed.site,
                    items: parsed.items,
                    candidates: vec![],
                })
            }
            Ok(Ok(Outcome::Candidates(candidates))) => {
                r.preview = Some(Preview {
                    candidates,
                    ..Preview::default()
                })
            }
            Ok(Err(e)) => r.error = e,
            Err(_) => r.error = "Could not load the feed.".into(),
        }
        r.send(&view);
    });
}

fn refresh(reader: &Rc<RefCell<Reader>>, view: &WebView, ids: Vec<u32>) {
    let jobs = {
        let mut r = reader.borrow_mut();
        let jobs = ids
            .into_iter()
            .filter_map(|id| Some((id, r.store.feed(id)?.url.clone())))
            .collect::<Vec<_>>();
        if jobs.is_empty() {
            return;
        }
        r.busy = true;
        r.status = "Refreshing…".into();
        r.send(view);
        jobs
    };
    let reader = Rc::clone(reader);
    let weak = view.downgrade();
    glib::spawn_future_local(async move {
        let count = jobs.len();
        for (index, (id, url)) in jobs.into_iter().enumerate() {
            let (source, result) = match gio::spawn_blocking(move || {
                let result = reader::refresh_one(&url);
                (url, result)
            })
            .await
            {
                Ok(pair) => pair,
                Err(_) => continue,
            };
            let Some(view) = weak.upgrade().filter(|view| view.root().is_some()) else {
                return;
            };
            let mut r = reader.borrow_mut();
            if r.store.feed(id).is_some_and(|f| f.url == source) {
                match result {
                    Ok(parsed) => r.store.merge(id, &parsed, pages::now().now),
                    Err(error) => r.store.set_error(id, &error),
                }
                r.status = format!("Refreshed {} of {count}.", index + 1);
                r.save();
                r.send(&view);
            }
        }
        let Some(view) = weak.upgrade() else { return };
        let mut r = reader.borrow_mut();
        r.busy = false;
        r.send(&view);
    });
}

fn read_opml(path: &Path) -> Result<Vec<parse::OpmlFeed>, String> {
    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let max = reader::xml::MAX_DOCUMENT_BYTES as u64;
    if !file.metadata().is_ok_and(|m| m.is_file() && m.len() <= max) {
        return Err("Choose an OPML file no larger than 3 MB.".into());
    }
    let mut bytes = Vec::new();
    file.take(max + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    parse::parse_opml(&bytes).map_err(|_| "Could not read the OPML file.".to_owned())
}

fn import_file(reader: &Rc<RefCell<Reader>>, view: &WebView, dialog: &gtk::Window) {
    let picker = gtk::FileChooserNative::new(
        Some("Import OPML"),
        Some(dialog),
        gtk::FileChooserAction::Open,
        Some("Import"),
        Some("Cancel"),
    );
    glib::spawn_future_local(glib::clone!(
        #[strong]
        reader,
        #[weak]
        view,
        async move {
            if picker.run_future().await != gtk::ResponseType::Accept {
                return;
            }
            let Some(path) = picker.file().and_then(|f| f.path()) else {
                return;
            };
            let list = gio::spawn_blocking(move || read_opml(&path)).await;
            if view.root().is_none() {
                return;
            }
            let mut r = reader.borrow_mut();
            let mut added = Vec::new();
            match list {
                Ok(Ok(entries)) => {
                    let count = entries.len();
                    for feed in entries {
                        if let Ok(url) = reader::fetch::parse_url(&feed.url)
                            && let Ok(id) = r.store.add(url.as_str(), &feed.title)
                        {
                            added.push(id)
                        }
                    }
                    r.status = format!(
                        "Added {} feeds. Skipped {}.",
                        added.len(),
                        count - added.len()
                    );
                    if !added.is_empty() {
                        r.save();
                    }
                }
                Ok(Err(e)) => r.error = e,
                Err(_) => r.error = "Could not import OPML.".into(),
            }
            r.send(&view);
            drop(r);
            if !added.is_empty() {
                refresh(&reader, &view, added);
            }
        }
    ));
}
