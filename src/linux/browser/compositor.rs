//! Track whether the desktop can draw a translucent window. GTK can keep the
//! old value on X11 if the compositor exits without releasing its selection.
use super::*;
use glib::{ControlFlow, IOCondition};
use std::os::fd::AsRawFd;
use x11rb::{
    connection::Connection,
    protocol::{
        Event,
        xfixes::{ConnectionExt as _, SelectionEvent, SelectionEventMask as Mask},
        xproto::ConnectionExt as _,
    },
    rust_connection::RustConnection,
};

#[derive(Default)]
pub(super) struct Compositor {
    x11: Cell<Option<bool>>,
    source: Cell<Option<glib::SourceId>>,
}

impl Drop for Compositor {
    fn drop(&mut self) {
        if let Some(source) = self.source.take() {
            source.remove();
        }
    }
}

impl Shared {
    pub(super) fn composited(&self, display: &gdk::Display) -> bool {
        display.is_rgba()
            && self
                .appearance
                .compositor
                .x11
                .get()
                .unwrap_or_else(|| display.is_composited())
    }

    fn refresh_material(&self, display: &gdk::Display) {
        for w in self.windows.borrow().iter() {
            if !self.composited(display) {
                w.restore_opaque_panes();
            }
            w.refresh_controls();
            w.refresh_page_theme();
        }
    }

    pub(super) fn watch_compositor(self: &Rc<Self>, display: gdk::Display) {
        if display.type_().name() == "GdkX11Display" && self.watch_x11(&display).is_ok() {
            return;
        }
        display.connect_composited_notify(glib::clone!(
            #[weak(rename_to=shared)]
            self,
            move |display| shared.refresh_material(display)
        ));
    }

    fn watch_x11(
        self: &Rc<Self>,
        display: &gdk::Display,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let (connection, screen) = RustConnection::connect(Some(&display.name()))?;
        let root = connection.setup().roots[screen].root;
        connection.xfixes_query_version(2, 0)?.reply()?;
        let name = format!("_NET_WM_CM_S{screen}");
        let selection = connection
            .intern_atom(false, name.as_bytes())?
            .reply()?
            .atom;
        connection
            .xfixes_select_selection_input(
                root,
                selection,
                Mask::SET_SELECTION_OWNER
                    | Mask::SELECTION_WINDOW_DESTROY
                    | Mask::SELECTION_CLIENT_CLOSE,
            )?
            .check()?;
        let active = connection.get_selection_owner(selection)?.reply()?.owner != x11rb::NONE;
        let watch = &self.appearance.compositor;
        watch.x11.set(Some(active));
        let fd = connection.stream().as_raw_fd();
        let display = display.clone();
        let weak = Rc::downgrade(self);
        let source = glib::source::unix_fd_add_local(
            fd,
            IOCondition::IN | IOCondition::ERR | IOCondition::HUP,
            move |_, cond| {
                let Some(shared) = weak.upgrade() else {
                    return ControlFlow::Break;
                };
                let watch = &shared.appearance.compositor;
                if cond == IOCondition::IN {
                    loop {
                        match connection.poll_for_event() {
                            Ok(Some(Event::XfixesSelectionNotify(event)))
                                if event.selection == selection =>
                            {
                                let active = event.subtype == SelectionEvent::SET_SELECTION_OWNER
                                    && event.owner != x11rb::NONE;
                                if watch.x11.replace(Some(active)) != Some(active) {
                                    shared.refresh_material(&display);
                                }
                            }
                            Ok(Some(_)) => (),
                            Ok(None) => return ControlFlow::Continue,
                            Err(_) => break,
                        }
                    }
                }
                watch.source.take();
                watch.x11.set(Some(false));
                shared.refresh_material(&display);
                ControlFlow::Break
            },
        );
        watch.source.set(Some(source));
        Ok(())
    }
}
