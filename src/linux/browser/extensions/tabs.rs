//! Only ordinary web tabs are addressable. The IDs exposed to an extension
//! are unique across the profile's windows, whose own tab IDs can overlap.
use super::*;
use serde_json::{Value, json};
use std::collections::BTreeMap;

type Key = (u32, TabId);

#[derive(Default)]
pub(super) struct State {
    ids: RefCell<HashMap<Key, u32>>,
    next: Cell<u32>,
    focused: Cell<u32>,
    previous: RefCell<HashMap<String, BTreeMap<u32, Value>>>,
    grants: RefCell<HashMap<String, (u32, Url)>>,
    scheduled: Cell<bool>,
}

struct Tab {
    id: u32,
    window: u32,
    url: Url,
    info: Value,
    view: Option<WebView>,
}

impl State {
    pub(super) fn forget(&self, id: &str) {
        self.previous.borrow_mut().remove(id);
        self.grants.borrow_mut().remove(id);
    }
    fn access(&self, p: &Package, id: u32, url: &Url) -> bool {
        p.grants_host(url)
            || self
                .grants
                .borrow()
                .get(&p.id)
                .is_some_and(|(tab, site)| *tab == id && site.origin() == url.origin())
    }
}

impl Runtime {
    fn tabs(&self, p: &Package) -> Vec<Tab> {
        let mut out = Vec::new();
        let Some(shared) = self.profile.get().and_then(std::rc::Weak::upgrade) else {
            return out;
        };
        let mut ids = self.tabs.ids.borrow_mut();
        let mut open = std::collections::HashSet::new();
        for w in shared.windows.borrow().iter() {
            let window = w.window.id();
            let m = w.model.borrow();
            let views = w.views.borrow();
            for tab in m.tabs.iter() {
                if m.private.contains(&tab.id) {
                    continue;
                }
                let view = views.get(&tab.id);
                let address = view.and_then(WebViewExt::uri);
                let Some(url) = address
                    .as_deref()
                    .or(tab.url.as_deref())
                    .and_then(engine::web_url)
                else {
                    continue;
                };
                let key = (window, tab.id);
                open.insert(key);
                let id = *ids.entry(key).or_insert_with(|| {
                    let id = self.tabs.next.get() + 1;
                    self.tabs.next.set(id);
                    id
                });
                let loading = view.is_some_and(WebViewExt::is_loading);
                let active = tab.id == m.tabs.active();
                let mut info = json!({"id": id, "windowId": window, "active": active,
                    "highlighted": active, "pinned": tab.pinned, "incognito":false,
                    "discarded":view.is_none(), "status":if loading {"loading"} else {"complete"}});
                if p.permits("tabs") || self.tabs.access(p, id, &url) {
                    info["url"] = json!(url.as_str());
                    // The old document title can linger until navigation commits.
                    if !loading && tab.url.as_deref() == Some(url.as_str()) {
                        info["title"] = json!(tab.title);
                    }
                }
                out.push(Tab {
                    id,
                    window,
                    url,
                    info,
                    view: view.cloned(),
                });
            }
        }
        ids.retain(|key, _| open.contains(key));
        self.tabs.grants.borrow_mut().retain(|_, (id, url)| {
            out.iter()
                .any(|t| t.id == *id && t.url.origin() == url.origin())
        });
        out
    }

    pub(in crate::linux::browser) fn focus(&self, w: &gtk::ApplicationWindow) {
        if w.is_active() {
            self.tabs.focused.set(w.id());
        }
    }

    pub(super) fn clicked_tab(&self, id: &str, window: u32) -> Value {
        self.tabs.focused.set(window);
        let catalog = self.catalog.borrow();
        let Some(p) = catalog.active().find(|p| p.id == id) else {
            return Value::Null;
        };
        let Some(mut tab) = self
            .tabs(p)
            .into_iter()
            .find(|t| t.window == window && t.info["active"] == true)
        else {
            return Value::Null;
        };
        if p.permits("activeTab") {
            tab.info["url"] = json!(tab.url.as_str());
            self.tabs
                .grants
                .borrow_mut()
                .insert(id.into(), (tab.id, tab.url));
        }
        tab.info
    }

    pub(super) fn sender_tab(&self, id: &str, view: &WebView) -> Option<Value> {
        let catalog = self.catalog.borrow();
        let p = catalog.active().find(|p| p.id == id)?;
        self.tabs(p)
            .into_iter()
            .find(|t| t.view.as_ref() == Some(view))
            .map(|t| t.info)
    }

    pub(in crate::linux::browser) fn tabs_changed(self: &Rc<Self>) {
        if self.catalog.borrow().active().next().is_none() || self.tabs.scheduled.replace(true) {
            return;
        }
        let weak = Rc::downgrade(self);
        glib::idle_add_local_once(move || {
            let Some(runtime) = weak.upgrade() else {
                return;
            };
            runtime.tabs.scheduled.set(false);
            for p in runtime.catalog.borrow().active() {
                runtime.tab_events(p);
            }
        });
    }

    fn tab_events(&self, p: &Package) {
        let pages = self.pages(&p.id);
        let send = |event: &'static str, args: Value| {
            for view in &pages {
                events::notify(view, None, p.id.clone(), event, args.clone());
            }
        };
        let mut previous = self.tabs.previous.borrow_mut();
        let last = previous.entry(p.id.clone()).or_default();
        let mut next = BTreeMap::new();
        for tab in self.tabs(p) {
            let (id, info) = (tab.id, tab.info);
            let old = last.remove(&id).unwrap_or_default();
            if old.is_null() {
                send("created", json!([info]));
            }
            if info["active"] == true && old["active"] != true {
                send("activated", json!([{"tabId":id, "windowId":tab.window}]));
            }
            let mut changes = json!({});
            for key in ["status", "url", "title", "pinned", "discarded"] {
                if info[key] != old[key] && !info[key].is_null() {
                    changes[key] = info[key].clone();
                }
            }
            if changes != json!({}) {
                send("updated", json!([id, changes, info]));
            }
            next.insert(id, info);
        }
        for (&id, tab) in last.iter() {
            send(
                "removed",
                json!([id, {"windowId":tab["windowId"],"isWindowClosing":false}]),
            );
        }
        *last = next;
    }

    pub(super) async fn tab_request(
        &self,
        id: &str,
        op: &str,
        arg: &Value,
    ) -> Result<Value, String> {
        let p = self
            .catalog
            .borrow()
            .active()
            .find(|p| p.id == id)
            .cloned()
            .ok_or("Extension disabled.")?;
        let tabs = self.tabs(&p);
        if op == "query" {
            let window = self.tabs.focused.get();
            let mut result = Vec::new();
            for tab in tabs {
                let include = match arg.as_object() {
                    Some(query) => query.iter().all(|(k, v)| match k.as_str() {
                        "lastFocusedWindow" | "currentWindow" => *v == (window == tab.window),
                        "windowId" if *v == -2 => window == tab.window,
                        "active" | "highlighted" | "pinned" | "status" | "windowId"
                        | "discarded" => tab.info[k] == *v,
                        _ => false,
                    }),
                    None => arg.is_null(),
                };
                if include {
                    result.push(tab.info);
                }
            }
            return Ok(Value::Array(result));
        }
        let target = if op == "executeScript" {
            &arg["target"]
        } else {
            arg
        };
        let tab = tabs
            .into_iter()
            .find(|t| t.id == target["tabId"])
            .ok_or("No such website tab.")?;
        if op == "getTab" {
            return Ok(tab.info);
        }
        let view = tab.view.ok_or("The website is suspended.")?;
        let world = format!("org.bowser.extension.{id}");
        if op == "sendTab" {
            if !arg["options"].is_null()
                && arg["options"] != json!({})
                && arg["options"] != json!({"frameId":0})
            {
                return Err("Only the main frame can receive a message.".into());
            }
            let data = json!({"data":arg["data"], "url":format!("bowser-extension://{id}/")});
            let raw = events::dispatch(&view, Some(&world), id, "message", &data)
                .await
                .ok_or("No content script is listening.")?;
            return events::answer(&raw);
        }
        if !self.tabs.access(&p, tab.id, &tab.url) {
            return Err("The extension has no access to this site.".into());
        }
        if arg.as_object().is_none_or(|m| {
            m.keys()
                .any(|k| !matches!(k.as_str(), "files" | "target" | "world"))
        }) || !matches!(arg["world"].as_str(), None | Some("ISOLATED"))
            || target.as_object().is_none_or(|m| {
                m.keys()
                    .any(|k| !matches!(k.as_str(), "tabId" | "frameIds" | "allFrames"))
            })
            || !matches!(target["allFrames"], Value::Null | Value::Bool(false))
            || !(target["frameIds"].is_null() || target["frameIds"] == json!([0]))
        {
            return Err(
                "Only packaged scripts in the main frame's isolated world are supported.".into(),
            );
        }
        let source = p.injection(
            arg["files"]
                .as_array()
                .ok_or("Expected packaged scripts.")?,
        )?;
        // Pass code as data. A script cannot close a wrapper or hoist a
        // declaration over the second URL check after a racing navigation.
        let args = glib::VariantDict::new(None);
        args.insert("expected", tab.url.as_str());
        args.insert("code", source);
        let result = view.call_async_javascript_function_future(
            "if (location.href !== expected) throw Error('Navigation changed'); return (0,eval)(code);",
            Some(&args.end()), Some(&world), None
        ).await.map_err(|e| e.to_string())?;
        let value = result
            .to_json(1)
            .filter(|s| s.len() <= events::LIMIT)
            .and_then(|s| serde_json::from_str::<Value>(&s).ok());
        Ok(json!([{"frameId":0,"result":value}]))
    }
}
