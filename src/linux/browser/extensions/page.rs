//! Each popup, options page or background page gets its own context and network session.
//! There is no Bowser UI scheme, privileged bridge, or website storage here.
use super::*;
use webkit6::{NavigationPolicyDecision, PolicyDecisionType, URISchemeResponse, WebContext, soup};

const SCHEME: &str = "bowser-extension";
const CSP: &str = "default-src 'none'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; font-src 'self'; connect-src 'self'; object-src 'none'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'";

pub(super) const GENERATED: &str = "@background.html";

const CHANNEL: &str = include_str!("worker.js");

// MV3 scripts run in an actual dedicated Worker so importScripts, relative
// module imports and worker globals resolve against the packaged script.
// The host document and its message handler stay in the extension's context.
struct Worker {
    path: String,
    code: String,
    host: String,
}

impl Worker {
    fn for_background(p: &Package) -> Option<Self> {
        let extensions::Background::Scripts { paths, module } = p.background.as_ref()? else {
            return None;
        };
        if p.manifest.manifest_version != 3 {
            return None;
        }
        let entry = paths.first()?;
        let path = format!("{entry}@worker.js");
        let kind = if *module { "module" } else { "classic" };
        let host = format!(
            "{}('{}','{}','{}',{CHANNEL});",
            include_str!("worker-host.js"),
            p.id,
            path,
            kind
        );
        let load = if *module {
            format!("await import('/{entry}');")
        } else {
            format!("importScripts('/{entry}');")
        };
        let code = format!(
            r#"(() => {{
                const postMessage = {CHANNEL}(self, args => self.__bowserExtensionEvent(...args));
                {}
            }})();
            {load}
            self.postMessage('ready');"#,
            bootstrap(p, true, "{postMessage}"),
        );
        Some(Self { path, code, host })
    }
}

fn context(
    package: Arc<Package>,
    base: String,
    html: Option<String>,
    worker: Option<Worker>,
) -> WebContext {
    let web = WebContext::new();
    if let Some(security) = web.security_manager() {
        security.register_uri_scheme_as_secure(SCHEME);
        security.register_uri_scheme_as_display_isolated(SCHEME);
        security.register_uri_scheme_as_cors_enabled(SCHEME);
    }
    web.register_uri_scheme(SCHEME, move |request| {
        let uri = request.uri();
        let asset = uri
            .as_deref()
            .and_then(|u| u.strip_prefix(&base))
            .and_then(|name| {
                if let Some(worker) = worker.as_ref().filter(|w| w.path == name) {
                    Some(("text/javascript", worker.code.as_bytes()))
                } else if name == GENERATED {
                    Some(("text/html", html.as_ref()?.as_bytes()))
                } else {
                    Some((
                        extensions::asset_type(name)?,
                        package.files.get(name)?.as_slice(),
                    ))
                }
            });
        let Some((mime, bytes)) = asset else {
            return request.finish_error(&mut glib::Error::new(
                gio::IOErrorEnum::NotFound,
                "Unknown extension resource",
            ));
        };
        let input = gio::MemoryInputStream::from_bytes(&glib::Bytes::from(bytes));
        let response = URISchemeResponse::new(&input, bytes.len() as i64);
        response.set_content_type(mime);
        let headers = soup::MessageHeaders::new(soup::MessageHeadersType::Response);
        headers.append("Content-Type", mime);
        headers.append("Content-Security-Policy", CSP);
        headers.append("X-Content-Type-Options", "nosniff");
        headers.append("Cache-Control", "no-store");
        response.set_http_headers(headers);
        request.finish_with_response(&response);
    });
    web
}

impl Browser {
    pub(super) fn extension_page(&self, id: &str, options: bool) -> Result<(), String> {
        if self.private(self.active()) || self.shared.profile.is_guest() {
            return Err("Extensions are off in private tabs and guest windows.".into());
        }
        let runtime = &self.shared.extensions;
        let p = runtime
            .catalog
            .borrow()
            .active()
            .find(|p| p.id == id)
            .cloned()
            .ok_or("Turn the extension on first.")?;
        let path = if options { &p.options } else { &p.popup }
            .as_deref()
            .ok_or("This extension has no such page.")?;
        let (view, url) = runtime.local_view(&p, path, None);
        let name = if options { "Options" } else { "Extension" };
        let win = gtk::Window::builder()
            .transient_for(&self.window)
            .destroy_with_parent(true)
            .title(format!("{name} — {}", p.manifest.name))
            .default_width(if options { 760 } else { 420 })
            .default_height(if options { 540 } else { 440 })
            .child(&view)
            .build();
        let key = gtk::EventControllerKey::new();
        key.set_propagation_phase(gtk::PropagationPhase::Capture);
        key.connect_key_pressed(glib::clone!(
            #[weak]
            win,
            #[upgrade_or]
            Propagation::Proceed,
            move |_, key, _, _| if key == gdk::Key::Escape {
                win.close();
                Propagation::Stop
            } else {
                Propagation::Proceed
            }
        ));
        win.add_controller(key);
        runtime
            .windows
            .borrow_mut()
            .retain(|(_, w)| w.upgrade().is_some());
        runtime
            .windows
            .borrow_mut()
            .push((id.to_owned(), win.downgrade()));
        view.load_uri(&url);
        win.present();
        Ok(())
    }
}

impl Runtime {
    pub(super) fn local_view(
        self: &Rc<Self>,
        p: &Arc<Package>,
        path: &str,
        html: Option<String>,
    ) -> (WebView, String) {
        let id = &p.id;
        let base = format!("{SCHEME}://{id}/");
        let url = format!("{base}{path}");
        let manager = UserContentManager::new();
        let network = NetworkSession::new_ephemeral();
        network.connect_download_started(|_, d| d.cancel());
        let worker = if path == GENERATED {
            Worker::for_background(p)
        } else {
            None
        };
        let init = worker
            .as_ref()
            .map_or_else(|| bootstrap(p, true, "undefined"), |w| w.host.clone());
        manager.add_script(&UserScript::new(
            &init,
            Frames::TopFrame,
            When::Start,
            &[],
            &[],
        ));
        let view = WebView::builder()
            .web_context(&context(p.clone(), base, html, worker))
            .network_session(&network)
            .user_content_manager(&manager)
            .build();
        crate::linux::engine::attach_accessibility(&view);
        self.bind(&manager, &view, p, None);
        if let Some(prefs) = WebViewExt::settings(&view) {
            prefs.set_allow_file_access_from_file_urls(false);
            prefs.set_allow_universal_access_from_file_urls(false);
            prefs.set_enable_webgl(false);
            prefs.set_enable_media(false);
            prefs.set_enable_html5_local_storage(false);
        }
        view.connect_permission_request(|_, request| {
            request.deny();
            true
        });
        let uri = url.clone();
        view.connect_decide_policy(move |_, decision, kind| {
            if kind == PolicyDecisionType::Response {
                return false;
            }
            if kind == PolicyDecisionType::NavigationAction
                && decision
                    .downcast_ref::<NavigationPolicyDecision>()
                    .and_then(|nav| nav.navigation_action())
                    .and_then(|mut a| a.request())
                    .and_then(|r| r.uri())
                    .is_some_and(|s| s.split('#').next() == Some(&uri))
            {
                return false;
            }
            decision.ignore();
            true
        });
        (view, url)
    }
}
