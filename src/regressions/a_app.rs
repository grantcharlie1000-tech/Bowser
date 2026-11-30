//! App-level regressions (range A), run on the App test harness with a fake engine (no WebView2).
//! Each test names the commit whose fix it guards.

use crate::app::tests::app_with_pending;
use crate::app::{test_show_page, App, AppRef};
use crate::engine::{EngineAdapter, MemoryTargetApply, MemoryUsageTarget};
use crate::tabs::TabId;
use proptest::prelude::*;
use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;
use windows::Win32::Foundation::RECT;

fn rect(right: i32, bottom: i32) -> RECT {
    RECT { left: 0, top: 36, right, bottom }
}

/// Whether `id` is in a group under the projection the strip draws (`App::tab_group_inputs` and
/// `tab_groups::group_keys`, as `win32::window` reads them).
fn grouped(app: &AppRef, id: TabId) -> bool {
    let inputs = App::tab_group_inputs(app);
    let keys = crate::tab_groups::group_keys(&inputs, &App::tab_group_preferences(app));
    inputs.iter().position(|input| input.id == id).is_some_and(|index| keys[index].is_some())
}

/// The WebView2 engine's tab bookkeeping: only registered, visible tabs can be navigated.
#[derive(Default)]
struct Engine {
    known: Rc<RefCell<HashSet<TabId>>>,
    visible: Rc<RefCell<HashSet<TabId>>>,
    navigated: Rc<RefCell<Vec<TabId>>>,
}

impl EngineAdapter for Engine {
    fn navigate(&mut self, _url: &url::Url) -> windows::core::Result<()> {
        Ok(())
    }
    fn navigate_tab(&mut self, tab: TabId, _url: &url::Url) -> windows::core::Result<()> {
        self.navigated.borrow_mut().push(tab);
        Ok(())
    }
    fn can_go_back(&self) -> bool {
        false
    }
    fn go_back(&mut self) -> windows::core::Result<()> {
        Ok(())
    }
    fn can_go_forward(&self) -> bool {
        false
    }
    fn go_forward(&mut self) -> windows::core::Result<()> {
        Ok(())
    }
    fn resize(&mut self, _bounds: RECT) -> windows::core::Result<()> {
        Ok(())
    }
    fn select_tab(&mut self, tab: TabId) -> windows::core::Result<()> {
        self.known.borrow_mut().insert(tab);
        let mut visible = self.visible.borrow_mut();
        visible.clear();
        visible.insert(tab);
        Ok(())
    }
    fn set_visible_tabs(&mut self, panes: &[(TabId, RECT)], _active: TabId) -> windows::core::Result<()> {
        let mut visible = self.visible.borrow_mut();
        visible.clear();
        for (tab, _) in panes {
            self.known.borrow_mut().insert(*tab);
            visible.insert(*tab);
        }
        Ok(())
    }
    fn close_tab(&mut self, tab: TabId) -> windows::core::Result<()> {
        self.known.borrow_mut().remove(&tab);
        self.visible.borrow_mut().remove(&tab);
        Ok(())
    }
    fn set_memory_usage_target(&mut self, _target: MemoryUsageTarget) -> windows::core::Result<MemoryTargetApply> {
        Ok(MemoryTargetApply::Applied)
    }
    fn close(&mut self) -> windows::core::Result<()> {
        Ok(())
    }
}

/// Opens `count` more tabs in the active workspace, each on a page of `example.com`.
fn open_site_tabs(app: &AppRef, first: Option<TabId>, count: usize) -> Vec<TabId> {
    let mut ids: Vec<TabId> = first.into_iter().collect();
    while ids.len() < count {
        ids.push(App::new_tab(app));
    }
    for (n, id) in ids.iter().enumerate() {
        test_show_page(app, *id, &format!("https://s{n}.example.com/page"));
    }
    ids
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(24))]

    /// c945369cf: a group is formed only from the active workspace's tabs; tabs of the same site in
    /// another workspace never count toward it.
    #[test]
    fn fix_c945369cf_groups_stay_inside_one_workspace(home_count in 1usize..4, work_count in 1usize..4) {
        let app = app_with_pending(rect(800, 600));
        let home_first = App::active_tab_id(&app);
        let home_id = App::workspaces(&app).active_id();
        let home = open_site_tabs(&app, Some(home_first), home_count);
        let work_id = App::create_workspace(&app, "Work").unwrap();
        let work_first = App::active_tab_id(&app);
        let work = open_site_tabs(&app, Some(work_first), work_count);

        prop_assert_eq!(App::tab_group_inputs(&app).len(), work_count);
        for id in &work {
            prop_assert_eq!(grouped(&app, *id), work_count >= 2, "work tab {:?}", id);
        }
        prop_assert!(App::switch_workspace(&app, home_id));
        prop_assert_eq!(App::tab_group_inputs(&app).len(), home_count);
        for id in &home {
            prop_assert_eq!(grouped(&app, *id), home_count >= 2, "home tab {:?}", id);
        }
        let _ = work_id;
    }

    /// b56e3c0c1: results pages of one search engine are unrelated searches and never form a group.
    #[test]
    fn fix_b56e3c0c1_search_results_never_group(
        engine in prop::sample::select(vec![
            "https://www.google.com/search?q=",
            "https://duckduckgo.com/?q=",
            "https://html.duckduckgo.com/html/?q=",
            "https://www.bing.com/search?q=",
            "https://search.yahoo.com/search?p=",
            "https://search.brave.com/search?q=",
            "https://www.ecosia.org/search?q=",
            "https://kagi.com/search?q=",
        ]),
        queries in prop::collection::vec("[a-z]{1,10}", 2..5),
    ) {
        let app = app_with_pending(rect(800, 600));
        let mut ids = vec![App::active_tab_id(&app)];
        while ids.len() < queries.len() {
            ids.push(App::new_tab(&app));
        }
        for (id, query) in ids.iter().zip(&queries) {
            test_show_page(&app, *id, &format!("{engine}{query}"));
        }
        for id in &ids {
            prop_assert!(!grouped(&app, *id), "{:?} grouped by its search engine", id);
        }
    }

    /// bb4a5a1ea: a new tab opened while a split is shown is registered and visible in the engine
    /// before it is navigated, and a closed tab is never navigated (which would recreate it).
    #[test]
    fn fix_bb4a5a1ea_tab_from_split_is_registered(count in 2usize..5, pair in (0usize..4, 0usize..4), closed in 0usize..4) {
        let (left, right) = (pair.0 % count, pair.1 % count);
        prop_assume!(left != right);
        let app = app_with_pending(rect(800, 600));
        let engine = Engine::default();
        let (known, visible, navigated) = (engine.known.clone(), engine.visible.clone(), engine.navigated.clone());
        app.borrow_mut().engine = Some(Box::new(engine));
        let mut ids = vec![App::active_tab_id(&app)];
        while ids.len() < count {
            ids.push(App::new_tab(&app));
        }
        for (n, id) in ids.iter().enumerate() {
            test_show_page(&app, *id, &format!("https://site{n}.test/"));
        }
        prop_assert!(App::open_split_view(&app, ids[left], ids[right], crate::split_view::Pane::Left, (rect(400, 600), rect(800, 600))));

        let fresh = App::new_tab(&app);
        prop_assert!(known.borrow().contains(&fresh), "the new tab is not registered");
        prop_assert!(visible.borrow().contains(&fresh), "the new tab is not visible");

        let gone = ids[closed % count];
        prop_assert!(App::close_tab(&app, gone));
        navigated.borrow_mut().clear();
        App::navigate_tab(&app, gone, &url::Url::parse("https://search.test/?q=x").unwrap());
        prop_assert!(navigated.borrow().is_empty(), "closed tab {:?} was navigated", gone);
    }
}
