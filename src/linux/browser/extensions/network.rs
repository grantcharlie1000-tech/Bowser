//! Compile a replacement before saving settings or touching active web views.
//! Initial profile startup waits for the filters before loading restored tabs.
use super::*;
use extensions::network_rules::State;
use serde_json::{Value, json};
use std::collections::HashSet;
use webkit6::{UserContentFilter, UserContentFilterStore};

pub(super) struct Network {
    directory: std::path::PathBuf,
    filters: RefCell<HashMap<String, Result<Compiled, String>>>,
    busy: RefCell<HashSet<String>>,
}

struct Compiled {
    state: State,
    filter: Option<UserContentFilter>,
}

impl Network {
    pub(super) fn new(profile: &Profile) -> Self {
        Self {
            directory: profile.root().join("Cache/Filters"),
            filters: RefCell::default(),
            busy: RefCell::default(),
        }
    }

    pub(super) fn attach(&self, manager: &UserContentManager, id: &str) {
        if let Some(Ok(compiled)) = self.filters.borrow().get(id)
            && let Some(filter) = &compiled.filter
        {
            manager.add_filter(filter);
        }
    }

    pub(super) fn error(&self, id: &str) -> Option<String> {
        self.filters.borrow().get(id)?.as_ref().err().cloned()
    }

    pub(super) fn remove(&self, id: &str) {
        self.filters.borrow_mut().remove(id);
    }

    async fn compile(&self, p: &Package, state: State) -> Result<Compiled, String> {
        let filter = if let Some(data) = state.compile(p)? {
            let path = self.directory.to_str().ok_or("Invalid filter path.")?;
            let store = UserContentFilterStore::new(path);
            let filter = store
                .save_future(&p.id, &glib::Bytes::from_owned(data))
                .await
                .map_err(|e| format!("Cannot compile network rules: {e}"))?;
            // WebKit retains the compiled mapping. Only the validated source
            // rules in the extension profile are needed after restart.
            let _ = store.remove_future(&p.id).await;
            Some(filter)
        } else {
            None
        };
        Ok(Compiled { state, filter })
    }
}

impl Runtime {
    fn refresh_filters(&self) {
        if let Some(shared) = self.profile.get().and_then(std::rc::Weak::upgrade) {
            for w in shared.windows.borrow().iter() {
                for (&id, view) in w.views.borrow().iter() {
                    if !w.private(id)
                        && let Some(manager) = view.user_content_manager()
                    {
                        shared.configure_site(&manager, false, &view.uri().unwrap_or_default());
                    }
                }
            }
        }
    }

    async fn initial_filter(&self, p: &Package) -> Result<Compiled, String> {
        let state = self.catalog.borrow().load_rules(p)?;
        self.network.compile(p, state).await
    }

    pub(in crate::linux::browser) fn load_filters(&self) {
        for p in self
            .catalog
            .borrow()
            .active()
            .filter(|p| p.permits("declarativeNetRequest"))
        {
            let result = glib::MainContext::default().block_on(self.initial_filter(p));
            self.network
                .filters
                .borrow_mut()
                .insert(p.id.clone(), result);
        }
    }

    pub(super) fn load_filter(self: &Rc<Self>, p: &Arc<Package>, install: bool) -> bool {
        if self.network.filters.borrow().contains_key(&p.id) {
            return false;
        }
        if self.network.busy.borrow_mut().insert(p.id.clone()) {
            let runtime = self.clone();
            let p = p.clone();
            glib::spawn_future_local(async move {
                let result = runtime.initial_filter(&p).await;
                runtime.network.busy.borrow_mut().remove(&p.id);
                if runtime
                    .catalog
                    .borrow()
                    .active()
                    .any(|a| Arc::ptr_eq(a, &p))
                {
                    runtime
                        .network
                        .filters
                        .borrow_mut()
                        .insert(p.id.clone(), result);
                    runtime.refresh_filters();
                }
                runtime.start_backgrounds(install.then_some(&p.id));
            });
        }
        true
    }

    pub(super) async fn network_request(
        self: &Rc<Self>,
        id: &str,
        arg: &Value,
    ) -> Result<Value, String> {
        let p = self
            .catalog
            .borrow()
            .active()
            .find(|p| p.id == id && p.permits("declarativeNetRequest"))
            .cloned()
            .ok_or("No network permission.")?;
        let op = arg["op"].as_str().ok_or("Missing network rule command.")?;
        let next = {
            let filters = self.network.filters.borrow();
            let state = &filters
                .get(id)
                .ok_or("No network rules loaded.")?
                .as_ref()
                .map_err(Clone::clone)?
                .state;
            match op {
                "getDynamicRules" => return Ok(json!(state.dynamic)),
                "getEnabledRulesets" => return Ok(json!(state.enabled)),
                _ => {}
            }
            let next = state.update(&p, op, &arg["details"])?;
            if next == *state {
                return Ok(Value::Null);
            }
            next
        };
        if !self.network.busy.borrow_mut().insert(id.to_owned()) {
            return Err("A rule update is in progress.".into());
        }
        let compiled = self.network.compile(&p, next).await;
        self.network.busy.borrow_mut().remove(id);
        if !self.network.filters.borrow().contains_key(id)
            || !self.catalog.borrow().active().any(|a| Arc::ptr_eq(a, &p))
        {
            self.start_backgrounds(None);
            return Err("Extension disabled during update.".into());
        }
        let compiled = compiled?;
        self.catalog.borrow().save_rules(&p, &compiled.state)?;
        self.network
            .filters
            .borrow_mut()
            .insert(id.to_owned(), Ok(compiled));
        self.refresh_filters();
        Ok(Value::Null)
    }
}
