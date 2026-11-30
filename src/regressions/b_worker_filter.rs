use proptest::prelude::*;
use std::{cell::Cell, rc::Rc};
use crate::engine::webview2::{claim_worker_filter, request_filter_uris, worker_request_site};
use webview2_com::Microsoft::Web::WebView2::Win32::{
    COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_SERVICE_WORKER,
    COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_SHARED_WORKER,
};

const WORKER_BITS: i32 = COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_SERVICE_WORKER.0
    | COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_SHARED_WORKER.0;

proptest! {
    #![proptest_config(ProptestConfig::with_cases(96))]

    /// 9de1fe8c3 Filter worker requests on one tab per profile: whatever order tabs open, claim and
    /// close in, at most one LIVE tab of a profile holds the worker filter, a closed tab never holds
    /// it, and while any tab is live one of them holds it (so workers are never left unfiltered).
    #[test]
    fn b_one_live_tab_holds_the_worker_filter(
        ops in prop::collection::vec((0usize..4, any::<bool>()), 1..40),
    ) {
        let tabs: Vec<Rc<Cell<bool>>> = (0..4).map(|_| Rc::new(Cell::new(true))).collect();
        let mut holder: Option<Rc<Cell<bool>>> = None;
        for (i, close) in ops {
            if close {
                tabs[i].set(false);
            } else {
                let got = claim_worker_filter(&mut holder, &tabs[i]);
                prop_assert!(!got || tabs[i].get(), "a closed tab took the filter");
            }
            // Ask every live tab, as each refresh does. Exactly one may answer yes.
            let live: Vec<&Rc<Cell<bool>>> = tabs.iter().filter(|t| t.get()).collect();
            let winners = live.iter().filter(|t| claim_worker_filter(&mut holder, t)).count();
            prop_assert_eq!(winners, usize::from(!live.is_empty()));
        }
    }

    /// 9de1fe8c3: a worker request is judged for the site that made it (Origin, else Referer), never
    /// for the page of the tab that happened to receive it. Origin wins over Referer; an opaque or
    /// non-web Origin falls back to Referer; nothing usable gives "" (every listed host third-party);
    /// a trailing dot on the host is dropped.
    #[test]
    fn b_worker_request_site_comes_from_origin_then_referer(
        origin_host in "[a-z]{1,10}\\.test",
        referer_host in "[a-z]{1,10}\\.example",
        path in "[a-z0-9/]{0,12}",
        dot in any::<bool>(),
    ) {
        let origin = format!("https://{origin_host}{}", if dot { "." } else { "" });
        let referer = format!("https://{referer_host}/{path}");
        prop_assert_eq!(worker_request_site(Some(&origin), Some(&referer)), origin_host.clone());
        prop_assert_eq!(worker_request_site(Some(&origin), None), origin_host);
        prop_assert_eq!(worker_request_site(None, Some(&referer)), referer_host.clone());
        for opaque in ["null", "chrome-extension://abc", ""] {
            prop_assert_eq!(worker_request_site(Some(opaque), Some(&referer)), referer_host.clone());
            prop_assert_eq!(worker_request_site(Some(opaque), None), String::new());
        }
        prop_assert_eq!(worker_request_site(None, None), String::new());
    }

    /// 9de1fe8c3: only the one holder tab registers the worker (service/shared worker) filter. A tab
    /// that is not the holder never has a worker source kind in any filter, whatever the blocker
    /// rules (a `*` rule included); the holder always has one; page filters are kept either way.
    #[test]
    fn b_only_the_holder_registers_worker_request_filters(
        picks in prop::collection::vec(0usize..4, 0..6),
    ) {
        let pool = ["*://*google.com/??????/*", "*://ads.test/*", "*://*.track.test/p", "*"];
        let filters: Vec<String> = picks.iter().map(|i| pool[*i].to_owned()).collect();

        let others = request_filter_uris(filters.clone(), false);
        prop_assert!(others.iter().all(|(_, kinds)| kinds.0 & WORKER_BITS != WORKER_BITS));
        prop_assert!(others.iter().all(|(_, kinds)| kinds.0 & WORKER_BITS == 0), "a non-holder asked for worker requests");

        let holder = request_filter_uris(filters.clone(), true);
        prop_assert!(holder.iter().any(|(_, kinds)| kinds.0 & WORKER_BITS == WORKER_BITS));

        // Page requests stay covered on every tab: each non-`*` rule appears for the page, and a
        // `*` rule still appears.
        for filter in filters.iter().filter(|f| f.as_str() != "*") {
            if !filters.iter().any(|f| f == "*") {
                prop_assert!(others.iter().any(|(uri, _)| uri == filter));
            }
        }
        if filters.iter().any(|f| f == "*") {
            prop_assert!(others.iter().any(|(uri, _)| uri == "*"));
        }
    }
}
