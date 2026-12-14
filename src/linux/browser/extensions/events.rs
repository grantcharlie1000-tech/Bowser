//! Messages stay inside one installed extension. The sender's registered
//! WebKit world determines its identity. A website cannot choose a recipient.
use super::*;
use extensions::Background;
use serde_json::{Value, json};
use webkit6::javascriptcore;

pub(super) const LIMIT: usize = 1024 * 1024;
const UNAVAILABLE: &str = "Extension is unavailable.";

pub(super) struct Observer {
    pub id: String,
    view: glib::WeakRef<WebView>,
    world: Option<String>,
}

pub(super) async fn dispatch(
    view: &WebView,
    world: Option<&str>,
    id: &str,
    event: &str,
    data: &Value,
) -> Option<String> {
    let args = glib::VariantDict::new(None);
    args.insert("owner", id);
    args.insert("eventName", event);
    args.insert("payload", data.to_string());
    let result = glib::future_with_timeout(Duration::from_secs(10), async {
        if world.is_none() {
            while view.is_loading() {
                glib::timeout_future(Duration::from_millis(20)).await;
            }
        }
        view.call_async_javascript_function_future(
            "return await globalThis.__bowserExtensionEvent?.(owner,eventName,payload)",
            Some(&args.end()),
            world,
            None,
        )
        .await
    })
    .await
    .ok()?
    .ok()?;
    result.is_string().then(|| result.to_str().to_string())
}

pub(super) fn notify(
    view: &WebView,
    world: Option<String>,
    id: String,
    event: &'static str,
    data: Value,
) {
    let view = view.downgrade();
    glib::spawn_future_local(async move {
        if let Some(view) = view.upgrade() {
            dispatch(&view, world.as_deref(), &id, event, &data).await;
        }
    });
}

pub(super) fn answer(raw: &str) -> Result<Value, String> {
    if raw.is_empty() {
        return Ok(Value::Null);
    }
    if raw.len() > LIMIT {
        return Err("Extension reply exceeds 1 MiB.".into());
    }
    let mut answer: Value = serde_json::from_str(raw).map_err(|_| "Invalid extension reply.")?;
    Ok(answer["value"].take())
}

impl Runtime {
    pub(in crate::linux::browser) fn start_backgrounds(self: &Rc<Self>, installed: Option<&str>) {
        for p in self.catalog.borrow().active() {
            if p.permits("declarativeNetRequest") && self.load_filter(p, installed == Some(&p.id)) {
                continue;
            }
            let Some(background) = &p.background else {
                continue;
            };
            if self.backgrounds.borrow().contains_key(&p.id) {
                continue;
            }
            let (path, html) = match background {
                Background::Page(path) => (path.as_str(), None),
                Background::Scripts { .. } if p.manifest.manifest_version == 3 => (
                    page::GENERATED,
                    Some("<!doctype html><meta charset=utf-8>".into()),
                ),
                Background::Scripts { paths, module } => {
                    let ty = if *module { " type=\"module\"" } else { "" };
                    let mut html = String::from("<!doctype html><meta charset=utf-8>");
                    // Paths passed is_plain_page_path, which accepts no HTML delimiters.
                    for path in paths {
                        html.push_str(&format!("<script{ty} src=\"{path}\"></script>"));
                    }
                    (page::GENERATED, Some(html))
                }
            };
            let (view, url) = self.local_view(p, path, html);
            let install = installed == Some(&p.id);
            let id = p.id.clone();
            let sent = Cell::new(false);
            view.connect_load_changed(move |view, event| {
                if event == LoadEvent::Finished && !sent.replace(true) {
                    if install {
                        notify(
                            view,
                            None,
                            id.clone(),
                            "installed",
                            json!({"reason":"install"}),
                        );
                    } else {
                        notify(view, None, id.clone(), "startup", Value::Null);
                    }
                }
            });
            view.connect_script_dialog(|_, _| true);
            view.load_uri(&url);
            self.backgrounds.borrow_mut().insert(p.id.clone(), view);
        }
    }

    pub(in crate::linux::browser) fn shutdown(&self) {
        self.backgrounds.borrow_mut().clear();
        self.observers.borrow_mut().clear();
    }

    pub(super) fn click(&self, id: &str, tab: Value) -> bool {
        if !self
            .catalog
            .borrow()
            .active()
            .any(|p| p.id == id && p.popup.is_none() && p.action)
        {
            return false;
        }
        if let Some(view) = self.backgrounds.borrow().get(id) {
            notify(view, None, id.into(), "clicks", tab);
            return true;
        }
        false
    }

    fn observe(&self, id: &str, view: &WebView, world: Option<&str>) {
        self.observers
            .borrow_mut()
            .retain(|o| o.view.upgrade().is_some_and(|v| o.id != id || v != *view));
        self.observers.borrow_mut().push(Observer {
            id: id.into(),
            view: view.downgrade(),
            world: world.map(str::to_owned),
        });
    }

    fn changed(&self, id: &str, data: &Value) {
        self.observers.borrow_mut().retain(|o| {
            let Some(view) = o.view.upgrade() else {
                return false;
            };
            if o.id == id {
                notify(&view, o.world.clone(), id.into(), "changes", data.clone());
            }
            true
        });
    }

    pub(super) fn pages(&self, id: &str) -> Vec<WebView> {
        let mut pages = Vec::new();
        if let Some(view) = self.backgrounds.borrow().get(id) {
            pages.push(view.clone());
        }
        for (owner, weak) in self.windows.borrow().iter() {
            if owner == id
                && let Some(view) = weak
                    .upgrade()
                    .and_then(|w| w.child())
                    .and_downcast::<WebView>()
            {
                pages.push(view);
            }
        }
        pages
    }

    async fn message(
        &self,
        id: &str,
        sender: &WebView,
        mut data: Value,
        site: bool,
    ) -> Result<Value, String> {
        if !data.is_object() {
            return Err("Invalid message.".into());
        }
        data["tab"] = Value::Null;
        if site {
            data["tab"] = self.sender_tab(id, sender).ok_or("No such website tab.")?;
        }
        if !site || data["frameId"] == 0 {
            data["url"] = json!(sender.uri().as_deref());
        }
        let mut delivered = false;
        for view in self.pages(id) {
            if view == *sender || !self.catalog.borrow().active().any(|p| p.id == id) {
                continue;
            }
            let Some(raw) = dispatch(&view, None, id, "message", &data).await else {
                continue;
            };
            delivered = true;
            if raw.is_empty() {
                continue;
            }
            return answer(&raw);
        }
        if delivered {
            Ok(Value::Null)
        } else {
            Err("There is no extension page to receive this message.".into())
        }
    }

    pub(super) fn bind(
        self: &Rc<Self>,
        manager: &UserContentManager,
        view: &WebView,
        p: &Package,
        world: Option<&str>,
    ) {
        if !manager.register_script_message_handler_with_reply(&p.id, world) {
            return;
        }
        let id = p.id.clone();
        let world = world.map(str::to_owned);
        let runtime = Rc::downgrade(self);
        let sender = view.downgrade();
        manager.connect_script_message_with_reply_received(Some(&p.id), move |_, value, reply| {
            let (Some(state), Some(view), Some(ctx)) =
                (runtime.upgrade(), sender.upgrade(), value.context())
            else {
                reply.return_error_message(UNAVAILABLE);
                return true;
            };
            if !value.is_string() || !state.catalog.borrow().active().any(|p| p.id == id) {
                reply.return_error_message(UNAVAILABLE);
                return true;
            }
            let raw = value.to_str();
            let Some(mut request) = (raw.len() <= LIMIT)
                .then(|| serde_json::from_str::<Value>(&raw).ok())
                .flatten()
            else {
                reply.return_error_message("Invalid extension message or size above 1 MiB.");
                return true;
            };
            if !request.is_object() {
                reply.return_error_message("Invalid extension message.");
                return true;
            }
            let reply = reply.clone();
            let complete = move |result: Result<Value, String>| match result {
                Ok(data) => reply.return_value(&javascriptcore::Value::new_string(
                    &ctx,
                    Some(&data.to_string()),
                )),
                Err(error) => reply.return_error_message(&error),
            };
            match request["op"].as_str() {
                Some("observe") => {
                    state.observe(&id, &view, world.as_deref());
                    complete(Ok(Value::Null));
                }
                Some(
                    op @ ("message" | "query" | "getTab" | "sendTab" | "executeScript" | "network"),
                ) => {
                    let site = world.is_some();
                    if site && op != "message" {
                        complete(Err("Privileged extension page required.".into()));
                        return true;
                    }
                    if state.pending.get() >= 64 {
                        complete(Err("Too many pending extension messages.".into()));
                        return true;
                    }
                    state.pending.set(state.pending.get() + 1);
                    let id = id.clone();
                    let op = op.to_owned();
                    let arg = request["arg"].take();
                    glib::spawn_future_local(async move {
                        let result = if op == "message" {
                            state.message(&id, &view, arg, site).await
                        } else if op == "network" {
                            state.network_request(&id, &arg).await
                        } else {
                            state.tab_request(&id, &op, &arg).await
                        };
                        state.pending.set(state.pending.get() - 1);
                        complete(result);
                    });
                }
                op => {
                    let mut result = state.catalog.borrow().storage_request(&id, &raw);
                    if matches!(op, Some("set" | "remove" | "clear"))
                        && let Ok(changes) = &mut result
                    {
                        if changes.as_object().is_some_and(|o| !o.is_empty()) {
                            state.changed(&id, changes);
                        }
                        *changes = Value::Null;
                    }
                    complete(result);
                }
            }
            true
        });
    }
}
