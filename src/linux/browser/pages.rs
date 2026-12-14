//! Browser-owned documents. Only the visible page can act for its tab.
use super::*;
use crate::{
    chrome_host::{
        self as host, assets,
        protocol::{Command, PanelType, SplitCommand},
    },
    internal_page::{InternalPage, Section},
    linux::ui,
};

mod downloads;
mod history;
mod preferences;
mod start;

pub(super) fn now() -> crate::downloads::Time {
    let offset_secs = glib::DateTime::now_local()
        .map(|d| d.utc_offset().as_seconds())
        .unwrap_or(0);
    crate::downloads::Time {
        now: glib::real_time() as u64 / 1_000_000,
        offset_secs,
    }
}

#[derive(Default)]
pub(super) struct Pages {
    folder: Cell<Option<u64>>,
    pub(super) start: RefCell<Option<start_page::service::Page>>,
    failed: Cell<bool>,
    history_query: RefCell<String>,
    history_serial: Cell<u64>,
    removed: RefCell<Option<(u64, productivity::HistoryEntry)>>,
    downloads_query: RefCell<String>,
}

impl Browser {
    pub(super) fn internal_page(self: &Rc<Self>, page: Option<InternalPage>) -> gtk::Widget {
        if page.is_none()
            && !self.private(self.active())
            && !crate::tab_options::start_page_shown(&self.shared.settings.borrow().tabs)
        {
            return gtk::Box::new(Vertical, 0).upcast();
        }
        let Some(ui) = &self.shared.ui else {
            return self.panel(page).upcast();
        };
        if self.pages.failed.get() {
            return self.panel(page).upcast();
        }
        let uri = match page {
            None => assets::SPLIT_START_URL,
            Some(InternalPage::Settings(_) | InternalPage::Store) => assets::SETTINGS_START_URL,
            Some(InternalPage::History) => assets::HISTORY_PAGE_START_URL,
            Some(InternalPage::Downloads) => assets::DOWNLOADS_PAGE_START_URL,
        };
        let id = self.active();
        let weak = Rc::downgrade(self);
        let ready = Rc::new(Cell::new(false));
        let vault = Rc::new(preferences::passwords::Page::default());
        let view = ui.view(
            uri,
            glib::clone!(
                #[strong]
                ready,
                move |view, cmd| {
                    let Some(w) = weak.upgrade() else { return };
                    if w.active() != id || !w.showing(view) {
                        return;
                    }
                    if cmd == Command::Ready {
                        ready.set(true);
                        ui::send(view, &[w.view_state().theme_only().to_json()]);
                    } else if !ready.get() {
                        return;
                    }
                    match page {
                        None => w.start_command(view, cmd),
                        Some(InternalPage::Settings(section)) => {
                            w.settings_command(view, cmd, section, &vault)
                        }
                        Some(InternalPage::Store) if w.reviews.borrow().contains_key(&id) => {
                            w.review_command(view, cmd)
                        }
                        Some(InternalPage::Store) => {
                            w.settings_command(view, cmd, Some(Section::Extensions), &vault)
                        }
                        Some(InternalPage::History) => w.history_command(view, cmd),
                        Some(InternalPage::Downloads) => w.downloads_command(view, cmd),
                    }
                }
            ),
        );
        view.set_hexpand(true);
        view.set_vexpand(true);
        view.connect_web_process_terminated(glib::clone!(
            #[weak(rename_to=w)]
            self,
            move |view, _| w.page_failed(view)
        ));
        glib::timeout_add_local_once(
            Duration::from_secs(12),
            glib::clone!(
                #[weak(rename_to=w)]
                self,
                #[weak]
                view,
                move || {
                    if !ready.get() {
                        w.page_failed(&view)
                    }
                }
            ),
        );
        view.upcast()
    }

    pub(super) fn showing(&self, view: &WebView) -> bool {
        self.stack.visible_child().as_ref() == Some(view.upcast_ref())
    }

    fn page_failed(self: &Rc<Self>, view: &WebView) {
        if self.showing(view) {
            self.pages.failed.set(true);
            self.show_active();
            self.message("The browser page stopped. Using the native controls.");
        }
    }

    pub(super) fn open_link(self: &Rc<Self>, url: Url, new_tab: bool) {
        if new_tab {
            self.new_tab(self.private(self.active()))
        }
        self.navigate(url);
    }
}
