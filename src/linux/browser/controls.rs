//! The same document handshake and wire types as the Windows chrome host. Until the
//! renderer acknowledges its initial state the original GTK controls keep working.
use super::*;
use crate::{
    chrome_host::{
        self as host, assets,
        handshake::{ChromeView, Session, StateIdentity},
        protocol::{self as wire, Command},
    },
    linux::ui,
};
use std::rc::Weak;

mod actions;
mod address;
mod bookmarks;
mod state;
mod suggestions;

struct Surface {
    view: WebView,
    session: RefCell<Session>,
    last: RefCell<Vec<String>>,
}

// Keep the GTK window buttons and margins in the active tab's palette.
// Different windows can show different site colours and private themes.
struct Caption {
    scope: String,
    provider: gtk::CssProvider,
    display: gdk::Display,
    last: Cell<Option<(theme::Rgba, theme::Rgba)>>,
}

impl Caption {
    fn new(window: &gtk::ApplicationWindow) -> Self {
        let scope = format!("bowser-{}", session::new_slot_id());
        window.add_css_class(&scope);
        let display = gtk::prelude::WidgetExt::display(window);
        let provider = gtk::CssProvider::new();
        gtk::style_context_add_provider_for_display(
            &display,
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION + 1,
        );
        Self {
            scope,
            provider,
            display,
            last: Cell::default(),
        }
    }

    fn paint(&self, palette: &theme::Palette) {
        let pair = (palette.window, palette.caption_glyph);
        if self.last.replace(Some(pair)) == Some(pair) {
            return;
        }
        let scope = &self.scope;
        let bg = host::css_colour(pair.0);
        let fg = host::css_colour(pair.1);
        // Tint the window once. A bar that floats over a website needs
        // its own opaque background so page text cannot show through.
        let opaque = host::css_colour(theme::Rgba { a: 255, ..pair.0 });
        self.provider.load_from_data(&format!(
            "window.{scope}:not(.bowser-cutouts) {{ background: {bg}; color: {fg}; }}
            .{scope} .bowser-header, .{scope} .bowser-floating {{ background: transparent; color: {fg}; }}
            .{scope}.bowser-cutouts .bowser-floating, .{scope}.bowser-cutouts .bowser-header,
            .{scope} .bowser-raised {{ background: {opaque}; }}
            .{scope} .bowser-header button, .{scope} .bowser-floating button {{ color: {fg}; }}
            .{scope} .bowser-header button:hover, .{scope} .bowser-floating button:hover {{ background: alpha({fg}, .1); }}
            .{scope} .bowser-header button.close:hover {{ background: #cf3341; color: white; }}"
        ));
    }
}

impl Drop for Caption {
    fn drop(&mut self) {
        gtk::style_context_remove_provider_for_display(&self.display, &self.provider);
    }
}

pub(super) struct Controls {
    caption: Caption,
    engine: RefCell<Option<String>>,
    toolbar: Surface,
    suggestions: suggestions::Suggestions,
    add: gtk::Button,
    tabs: Surface,
    window: Weak<Browser>,
    pending: Cell<bool>,
    presented: Cell<bool>,
    editing: Cell<bool>,
    active: Cell<Option<TabId>>,
}

impl Controls {
    fn surface(&self, kind: ChromeView) -> Option<&Surface> {
        match kind {
            ChromeView::Toolbar => Some(&self.toolbar),
            ChromeView::Tabs => Some(&self.tabs),
            ChromeView::Rail => None,
        }
    }
    fn live(&self) -> bool {
        self.presented.get() && self.ready()
    }
    fn ready(&self) -> bool {
        self.toolbar.session.borrow().live() && self.tabs.session.borrow().live()
    }
}

impl Surface {
    fn new(
        w: &Rc<Browser>,
        context: &ui::Context,
        kind: ChromeView,
        uri: &'static str,
        parent: &gtk::Overlay,
    ) -> Self {
        let weak = Rc::downgrade(w);
        let view = context.view(uri, move |view, cmd| {
            if let Some(w) = weak.upgrade() {
                w.control_message(kind, view, cmd);
            }
        });
        view.set_can_target(false);
        view.set_opacity(0.01);
        view.set_hexpand(false);
        view.set_vexpand(false);
        if kind == ChromeView::Toolbar {
            view.set_valign(gtk::Align::Center);
            view.set_height_request(30);
            view.set_margin_start(10);
        }
        parent.add_overlay(&view);
        view.set_can_focus(false);
        let weak = Rc::downgrade(w);
        view.connect_web_process_terminated(move |_, _| {
            if let Some(w) = weak.upgrade() {
                w.native_controls()
            }
        });
        let mut session = Session::new(kind);
        session.navigate();
        Self {
            view,
            session: RefCell::new(session),
            last: RefCell::default(),
        }
    }

    fn initial(&self, parts: Vec<String>) {
        let mut s = self.session.borrow_mut();
        if s.begin().is_none() {
            return;
        }
        for part in &parts {
            if s.capture(part) != Some(true) {
                return;
            }
        }
        let Some((id, batch)) = s.finish() else {
            return;
        };
        drop(s);
        self.last.replace(parts);
        ui::send(&self.view, &id.frames(batch));
    }

    fn refresh(&self, parts: Vec<String>) {
        if !self.session.borrow().live() {
            return;
        }
        let mut last = self.last.borrow_mut();
        if *last == parts {
            return;
        }
        let changed = parts
            .iter()
            .enumerate()
            .filter(|(i, p)| last.get(*i) != Some(p))
            .map(|(_, p)| p.clone())
            .collect::<Vec<_>>();
        *last = parts;
        drop(last);
        ui::send(&self.view, &changed);
    }
}

impl Browser {
    pub(super) fn connect_controls(self: &Rc<Self>) {
        let Some(context) = &self.shared.ui else {
            return;
        };
        self.title_clicks();
        self.address_host.set_height_request(30);
        let add = button("list-add-symbolic", "New tab (Ctrl+T)");
        add.set_halign(gtk::Align::End);
        add.set_valign(gtk::Align::Center);
        add.set_visible(false);
        let open = self.callback(|w| w.action("new"));
        add.connect_clicked(move |_| open());
        let chrome = Controls {
            caption: Caption::new(&self.window),
            add: add.clone(),
            engine: RefCell::default(),
            suggestions: Default::default(),
            toolbar: Surface::new(
                self,
                context,
                ChromeView::Toolbar,
                assets::START_URL,
                &self.address_host,
            ),
            tabs: Surface::new(
                self,
                context,
                ChromeView::Tabs,
                assets::TABS_START_URL,
                &self.tab_host,
            ),
            window: Rc::downgrade(self),
            pending: Cell::default(),
            presented: Cell::default(),
            editing: Cell::default(),
            active: Cell::default(),
        };
        self.tab_host.add_overlay(&add);
        let _ = self.controls.set(chrome);
        glib::timeout_add_local_once(
            Duration::from_secs(12),
            self.callback(|w| {
                if !w.controls.get().is_some_and(Controls::ready) {
                    w.native_controls();
                }
            }),
        );
    }

    pub(super) fn html_controls(&self) -> bool {
        self.controls.get().is_some_and(Controls::live)
    }

    pub(super) fn loading_controls(&self) -> bool {
        self.controls.get().is_some_and(|c| !c.presented.get())
    }

    fn native_controls(&self) {
        let Some(c) = self.controls.get() else { return };
        for surface in [&c.toolbar, &c.tabs] {
            surface.session.borrow_mut().fail();
            surface.view.set_visible(false);
        }
        c.presented.set(true);
        c.add.set_visible(false);
        self.toolbar.set_visible(true);
        self.strip.set_visible(true);
        self.chrome_layout(false);
        eprintln!("Bowser: using native GTK controls because the HTML controls are unavailable.");
    }

    fn control_message(self: &Rc<Self>, kind: ChromeView, view: &WebView, cmd: Command) {
        let Some(c) = self.controls.get() else { return };
        let Some(surface) = c.surface(kind) else {
            return;
        };
        match cmd {
            Command::ChromeReady {
                view: source,
                document,
            } if kind == source => {
                let weak = Rc::downgrade(self);
                let epoch = surface.session.borrow().epoch();
                view.evaluate_javascript(
                    "window.__bowserChromeDocument",
                    None,
                    None,
                    gio::Cancellable::NONE,
                    move |value| {
                        let Some(w) = weak.upgrade() else { return };
                        if value.is_ok_and(|v| v.to_str() == document.wire())
                            && let Some(s) = w.controls.get().and_then(|c| c.surface(kind))
                            && s.session.borrow_mut().ready(epoch, document)
                        {
                            s.initial(w.control_state(kind));
                        }
                    },
                );
            }
            Command::ChromeApplied(id) if id.view == kind => self.reveal(surface, &id),
            Command::ChromeFailed(id)
                if id.view == kind && surface.session.borrow().accepts_failure(&id) =>
            {
                self.native_controls()
            }
            Command::ChromeAction {
                view: source,
                document,
                command,
            } if source == kind
                && c.live()
                && surface.session.borrow().document_current(&document) =>
            {
                self.control_action(kind, *command)
            }
            _ => {}
        }
    }

    fn reveal(self: &Rc<Self>, surface: &Surface, id: &StateIdentity) {
        let mut session = surface.session.borrow_mut();
        if !session.acknowledge(id) {
            return;
        }
        if session.needs_refresh(id) {
            drop(session);
            surface.initial(self.control_state(id.view));
            return;
        }
        if !session.revealed(id) {
            return;
        }
        drop(session);
        self.show_controls(None);
    }

    fn show_controls(self: &Rc<Self>, last: Option<glib::GString>) {
        let Some(c) = self.controls.get().filter(|c| c.ready() && !c.live()) else {
            return;
        };
        let edit = gtk::prelude::GtkWindowExt::focus(&self.window)
            .is_some_and(|f| f.is_ancestor(&self.address));
        let typed = self.address.text();
        if edit && !typed.is_empty() && typed != self.url() && last.as_ref() != Some(&typed) {
            glib::timeout_add_local_once(
                Duration::from_millis(400),
                glib::clone!(
                    #[weak(rename_to=w)]
                    self,
                    move || w.show_controls(Some(typed))
                ),
            );
            return;
        }
        c.presented.set(true);
        c.editing.set(edit);
        c.active.set(Some(self.active()));
        for surface in [&c.toolbar, &c.tabs] {
            surface.view.set_opacity(1.);
            surface.view.set_can_target(true);
            surface.view.set_can_focus(true);
        }
        self.layout_controls();
        self.toolbar.set_visible(false);
        self.strip.set_visible(false);
        self.chrome_layout(false);
        for surface in [&c.toolbar, &c.tabs] {
            surface.view.evaluate_javascript(
                "document.documentElement.inert = false",
                None,
                None,
                gio::Cancellable::NONE,
                |_| {},
            );
        }
        self.refresh_controls();
        // Preserve typing when GTK has already accepted the first keystrokes.
        if edit {
            self.reveal_address();
            c.toolbar.view.grab_focus();
            let len = typed.encode_utf16().count();
            let (start, end) = self
                .address
                .selection_bounds()
                .map_or((len, len), |(a, b)| (a as usize, b as usize));
            ui::send(
                &c.toolbar.view,
                &[
                    wire::native_text_json(&typed, start, end),
                    wire::focus_native_json(start, end),
                ],
            );
        }
        if cfg!(debug_assertions) && std::env::var_os("BOWSER_UI_DEBUG").is_some() {
            eprintln!("Bowser: HTML controls ready");
        }
        self.shared.trace.event("html_chrome_ready");
    }

    pub(super) fn stack_toolbar(&self, zen: bool) {
        if let Some(c) = self.controls.get() {
            c.toolbar.view.set_height_request(if zen { 76 } else { 30 });
            c.toolbar.view.set_margin_end(if zen { 10 } else { 0 });
        }
    }

    pub(super) fn layout_controls(&self) {
        if let Some(c) = self.controls.get().filter(|c| c.live()) {
            let strip = self.tabs.orientation() == Horizontal;
            c.add.set_visible(strip);
            c.tabs.view.set_margin_end(if strip { 38 } else { 0 });
        }
    }

    pub(super) fn refresh_controls(&self) {
        let Some(c) = self.controls.get() else { return };
        if c.pending.replace(true) {
            return;
        }
        let weak = c.window.clone();
        glib::idle_add_local_once(move || {
            let Some(w) = weak.upgrade() else { return };
            let Some(c) = w.controls.get() else { return };
            c.pending.set(false);
            if !c.live() {
                return;
            }
            let switched = c.active.replace(Some(w.active())) != Some(w.active());
            if switched {
                w.hide_suggestions();
                c.editing.set(false)
            }
            c.caption.paint(&w.browser_palette().0);
            w.sync_bookmark_bar();
            c.tabs.refresh(w.control_state(ChromeView::Tabs));
            c.toolbar.refresh(w.control_state(ChromeView::Toolbar));
            if switched {
                w.show_address(false)
            }
        });
    }

    pub(super) fn navigation_started(&self) {
        // A programmatic launch may have just opened and focused a blank tab.
        if let Some(c) = self.controls.get()
            && c.editing.replace(false)
        {
            self.show_address(false);
        }
    }

    fn address_message(&self, url: &str, select: bool) -> String {
        let s = self.shared.settings.borrow();
        if !s.address.show_full
            && let Some(url) = engine::web_url(url)
        {
            let full = crate::omnibox::display_form(&url);
            let shown = if s.minimal_url {
                crate::omnibox::minimal_display_form(&url)
            } else {
                full.clone()
            };
            wire::set_text_full_json(&shown, &full, select)
        } else {
            wire::set_text_full_json(url, url, select)
        }
    }

    fn show_address(&self, select: bool) {
        if let Some(c) = self.controls.get()
            && c.live()
        {
            let url = self.url();
            ui::send(&c.toolbar.view, &[self.address_message(&url, select)]);
        }
    }

    pub(super) fn editing_text(&self) -> bool {
        self.controls.get().is_some_and(|c| c.editing.get())
            || gtk::prelude::GtkWindowExt::focus(&self.window)
                .is_some_and(|f| f.is_ancestor(&self.address) || f.is_ancestor(&self.find))
    }

    pub(super) fn focus_controls(&self) -> bool {
        let Some(c) = self.controls.get().filter(|c| c.live()) else {
            return false;
        };
        c.active.set(Some(self.active()));
        c.editing.set(true);
        c.toolbar.view.grab_focus();
        let url = self.url();
        ui::send(
            &c.toolbar.view,
            &[self.address_message(&url, true), wire::focus_json(true)],
        );
        true
    }
}
