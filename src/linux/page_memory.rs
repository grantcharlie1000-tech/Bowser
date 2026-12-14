//! WebKitGTK gives the browser a page ID, not a process ID. Ask the page's
//! own web process for its resident memory without exposing it to JavaScript.
use std::{
    cell::RefCell,
    fs,
    io::Write,
    path::{Path, PathBuf},
};
use webkit6::{UserMessage, WebContext, WebView, glib, prelude::*};

const MODULE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/page-memory.so"));
const MEASURE: &str = "bowser.page_memory";

pub struct PageContext {
    pub web: WebContext,
    module: RefCell<Option<Module>>,
}

// WebKit loads every module in its extension directory. Use a fresh, private
// directory for each run, never a user-supplied extensions folder.
struct Module(PathBuf);
impl Module {
    fn prepare(profile: &Path) -> Option<Self> {
        let dir = Self(glib::mkdtemp(profile.join("WebProcess-XXXXXX"))?);
        let mut file = fs::File::create_new(dir.0.join("page-memory.so")).ok()?;
        file.write_all(MODULE).ok()?;
        Some(dir)
    }
}
impl Drop for Module {
    fn drop(&mut self) {
        let _ = fs::remove_file(self.0.join("page-memory.so"));
        let _ = fs::remove_dir(&self.0);
    }
}

impl PageContext {
    pub fn new(profile: &Path) -> Self {
        let web = WebContext::new();
        let module = Module::prepare(profile);
        if let Some(dir) = module.as_ref().and_then(|m| m.0.to_str()) {
            web.set_web_process_extensions_directory(dir);
        }
        Self {
            web,
            module: RefCell::new(module),
        }
    }

    pub fn shutdown(&self) {
        // Pending WebKit callbacks can outlive the GTK application loop.
        self.module.take();
    }

    pub async fn measure(&self, view: &WebView) -> Option<u32> {
        self.module.borrow().as_ref()?;
        let request = UserMessage::new(MEASURE, None);
        let reply = glib::future_with_timeout(
            std::time::Duration::from_secs(1),
            view.send_message_to_page_future(&request),
        )
        .await
        .ok()?
        .ok()?;
        if reply.name().as_deref() != Some(MEASURE) {
            return None;
        }
        let bytes = reply.parameters()?.get::<u64>()?;
        (bytes != 0).then(|| ((bytes.saturating_add(1 << 19) >> 20).clamp(1, 99_999)) as u32)
    }
}
