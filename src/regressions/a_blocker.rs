//! Blocker regressions (range A). Each test names the commit whose fix it guards.

use crate::blocker::{add_kinded, Blocker, BlockerState, KindSelect, ListKind, BUILTIN_LIST};
use proptest::prelude::*;

fn matcher(list: &str) -> (Blocker, usize) {
    let mut all = Blocker::default();
    let mut trackers = Blocker::default();
    let added = add_kinded(&mut all, &mut trackers, list, KindSelect::All(ListKind::Ads));
    (all, added)
}

fn exact_rules(blocker: &Blocker) -> Vec<(String, String)> {
    blocker.exact_urls().map(|(host, path)| (host.to_owned(), path.to_owned())).collect()
}

fn plain_path_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'/' | b'.' | b'_' | b'-' | b'~' | b'%')
}

fn host() -> impl Strategy<Value = String> {
    ("[a-z]{1,8}", prop::sample::select(vec!["com", "net", "org", "io"])).prop_map(|(name, tld)| format!("{name}.{tld}"))
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// d56cbd6ee: a `||host/path|` line becomes an exact rule only when its path holds plain path
    /// characters, so a user-list line cannot become a malformed or broader DevTools pattern.
    #[test]
    fn fix_d56cbd6ee_exact_rule_needs_plain_path(host in host(), path in "[a-z0-9/._~%:(){}+*?-]{0,12}") {
        let path = format!("/{path}");
        let (blocker, _) = matcher(&format!("||{host}{path}|"));
        let exact = exact_rules(&blocker);
        if path.bytes().all(plain_path_byte) {
            prop_assert_eq!(exact, vec![(host, path)]);
        } else {
            prop_assert!(exact.is_empty(), "{path} became an exact rule");
        }
    }

    /// d56cbd6ee: an exact rule's DevTools patterns pin the empty query and fragment, so a longer
    /// URL (`path?x`) still loads.
    #[test]
    fn fix_d56cbd6ee_exact_patterns_pin_query(host in host(), path in "[a-z0-9_-]{1,10}") {
        let (blocker, _) = matcher(&format!("||{host}/{path}|"));
        let state = BlockerState::new(blocker, &[]);
        let patterns = state.blocked_url_patterns("page.example");
        let exact: Vec<_> = patterns.iter().filter(|p| p.contains(&format!("{host}/{path}"))).collect();
        prop_assert_eq!(exact.len(), 2);
        for pattern in exact {
            prop_assert!(pattern.ends_with("?#"), "{pattern} leaves the query open");
        }
    }

    /// d56cbd6ee: a repeated exact rule is stored and counted once.
    #[test]
    fn fix_d56cbd6ee_repeated_exact_rule_counts_once(host in host(), path in "[a-z0-9_-]{1,10}", repeats in 1usize..6) {
        let line = format!("||{host}/{path}|\n");
        let (blocker, added) = matcher(&line.repeat(repeats));
        prop_assert_eq!(added, 1);
        prop_assert_eq!(exact_rules(&blocker).len(), 1);
    }

    /// d56cbd6ee: consent-manager, fraud-detection and Klaviyo hosts are probe-only rules, not
    /// whole-host blocks, so consent-gated embeds and signup forms keep working.
    #[test]
    fn fix_d56cbd6ee_consent_and_form_hosts_load(
        host in prop::sample::select(vec!["static.klaviyo.com", "quantcast.com", "fingerprintjs.com", "fpjs.io", "siftscience.com"]),
        path in "[a-z]{1,8}/[a-z]{1,8}\\.js",
    ) {
        let (blocker, _) = matcher(BUILTIN_LIST);
        let state = BlockerState::new(blocker, &[]);
        let page = format!("https://{host}/{path}");
        let probe = format!("https://{host}/robots.txt");
        prop_assert!(!state.should_block(&page, "shop.example"), "{page} is blocked");
        prop_assert!(state.should_block(&probe, "shop.example"), "{probe} loads");
    }

    /// 9ecd9ed82: a host rule fails its requests in the network stack (DevTools patterns for the
    /// host and its subdomains), not with a 403 that a page counts as reachable. A first-party page
    /// gets no pattern for its own site.
    #[test]
    fn fix_9ecd9ed82_host_rules_fail_in_the_network(name in "[a-z]{3,8}", sub in "[a-z]{1,5}", page in "[a-z]{3,8}") {
        prop_assume!(name != page);
        let host = format!("{name}.com");
        let (blocker, _) = matcher(&format!("||{host}^"));
        let state = BlockerState::new(blocker, &[]);
        let third_party = state.blocked_url_patterns(&format!("{page}.org"));
        let bare = format!("*://{host}/*");
        let subdomains = format!("*://*.{host}/*");
        prop_assert!(third_party.contains(&bare) && third_party.contains(&subdomains), "{third_party:?}");
        let first_party = state.blocked_url_patterns(&format!("{sub}.{host}"));
        prop_assert!(first_party.is_empty(), "{first_party:?}");
    }
}
