//! Only the browser controls run here. Website views use another context, with no UI scheme or bridge.
use crate::chrome_host::{
    assets,
    protocol::{self, Command},
};
use webkit6::{
    NavigationPolicyDecision, NetworkSession, PolicyDecisionType, URISchemeResponse,
    UserContentInjectedFrames, UserContentManager, UserScript, UserScriptInjectionTime, WebContext,
    WebView, gio, glib, gtk, prelude::*, soup,
};

const BRIDGE: &str = r#"
(() => {
  if (location.protocol !== 'bowser-ui:' || location.host !== 'app' || top !== window) return;
  const messages = new EventTarget();
  const host = window.webkit.messageHandlers.bowser;
  const webview = Object.freeze({
    platform: 'linux',
    postMessage(text) { if (typeof text === 'string') host.postMessage(text); },
    addEventListener: messages.addEventListener.bind(messages),
    removeEventListener: messages.removeEventListener.bind(messages)
  });
  Object.defineProperty(window, 'chrome', {value: Object.freeze({webview})});
  Object.defineProperty(window, '__bowserReceive', {value: function(json) {
    for (const data of JSON.parse(json)) messages.dispatchEvent(new MessageEvent('message', {data}));
  }});
})();
"#;

pub struct Context {
    web: WebContext,
    session: NetworkSession,
}

impl Context {
    pub fn new() -> Self {
        let web = WebContext::new();
        if let Some(security) = web.security_manager() {
            security.register_uri_scheme_as_secure(assets::SCHEME);
            security.register_uri_scheme_as_display_isolated(assets::SCHEME);
            security.register_uri_scheme_as_cors_enabled(assets::SCHEME);
        }
        web.register_uri_scheme(assets::SCHEME, |req| {
            let uri = req.uri();
            let Some(asset) = uri
                .as_deref()
                .and_then(|uri| uri.strip_prefix("bowser-ui://app/"))
                .and_then(assets::lookup)
            else {
                req.finish_error(&mut glib::Error::new(
                    gio::IOErrorEnum::NotFound,
                    "Unknown Bowser resource",
                ));
                return;
            };
            let stream = gio::MemoryInputStream::from_bytes(&glib::Bytes::from_static(asset.bytes));
            let response = URISchemeResponse::new(&stream, asset.bytes.len() as i64);
            response.set_content_type(asset.mime.split(';').next().unwrap());
            let headers = soup::MessageHeaders::new(soup::MessageHeadersType::Response);
            headers.append("Content-Type", asset.mime);
            for line in assets::RESPONSE_HEADERS.lines() {
                if let Some((key, value)) = line.split_once(": ") {
                    headers.append(key, value);
                }
            }
            response.set_http_headers(headers);
            response.set_status(200, Some("OK"));
            req.finish_with_response(&response);
        });
        Self {
            web,
            session: NetworkSession::new_ephemeral(),
        }
    }

    pub fn view(
        &self,
        uri: &'static str,
        on_message: impl Fn(&WebView, Command) + 'static,
    ) -> WebView {
        let manager = UserContentManager::new();
        let view = WebView::builder()
            .web_context(&self.web)
            .network_session(&self.session)
            .user_content_manager(&manager)
            .build();
        super::engine::attach_accessibility(&view);
        view.set_background_color(&gtk::gdk::RGBA::TRANSPARENT);
        let weak = view.downgrade();
        manager.connect_script_message_received(Some("bowser"), move |_, value| {
            let Some(view) = weak.upgrade() else { return };
            if view.uri().as_deref() != Some(uri) || !value.is_string() {
                return;
            }
            if let Ok(message) = protocol::parse_command(&value.to_str()) {
                on_message(&view, message);
            }
        });
        manager.register_script_message_handler("bowser", None);
        manager.add_script(&UserScript::new(
            BRIDGE,
            UserContentInjectedFrames::TopFrame,
            UserScriptInjectionTime::Start,
            &[],
            &[],
        ));
        // WebKit exposes its own accessibility tree, even while the startup
        // toolbar accepts input. Wait for both control documents before enabling them.
        if matches!(uri, assets::START_URL | assets::TABS_START_URL) {
            manager.add_script(&UserScript::new(
                "document.documentElement.inert = true",
                UserContentInjectedFrames::TopFrame,
                UserScriptInjectionTime::End,
                &[],
                &[],
            ));
        }
        if let Some(prefs) = WebViewExt::settings(&view) {
            prefs.set_enable_html5_local_storage(false);
            prefs.set_enable_media(false);
            prefs.set_enable_webgl(false);
            prefs.set_enable_write_console_messages_to_stdout(
                cfg!(debug_assertions) && std::env::var_os("BOWSER_UI_DEBUG").is_some(),
            );
        }
        view.connect_decide_policy(move |_, decision, kind| {
            match kind {
                PolicyDecisionType::Response => return false,
                PolicyDecisionType::NavigationAction
                    if decision
                        .downcast_ref::<NavigationPolicyDecision>()
                        .and_then(|nav| nav.navigation_action())
                        .and_then(|mut a| a.request())
                        .and_then(|req| req.uri())
                        .as_deref()
                        == Some(uri) =>
                {
                    return false;
                }
                _ => {}
            }
            decision.ignore();
            true
        });
        view.connect_context_menu(|_, _, _| true);
        view.connect_permission_request(|_, request| {
            request.deny();
            true
        });
        view.load_uri(uri);
        view
    }
}

pub fn send(view: &WebView, messages: &[String]) {
    if messages.is_empty() {
        return;
    }
    let payload = format!("[{}]", messages.join(","));
    let quoted = serde_json::to_string(&payload).expect("a string is JSON");
    view.evaluate_javascript(
        &format!("window.__bowserReceive({quoted})"),
        None,
        None,
        gio::Cancellable::NONE,
        |_| {},
    );
}
