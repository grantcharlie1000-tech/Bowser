use proptest::prelude::*;
use crate::navigation::{resolve_input, NavigationError, NavigationTarget, SearchProvider};

fn provider() -> SearchProvider {
    // No config file at this path, so the default search template is used.
    SearchProvider::from_config(None, &std::env::temp_dir().join("bowser-prop-no-such-search-config.txt"))
}

const KNOWN: [&str; 18] = [
    "http", "https", "javascript", "vbscript", "data", "file", "blob", "filesystem", "about",
    "view-source", "mailto", "tel", "sms", "ftp", "ws", "wss", "chrome", "edge",
];

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]
    /// 38269dd43 Search bare numbers: a scheme-less input made only of digits with 0 to 2 dots (42,
    /// 2024, 3.14, 1.2.3, 0x7f.1 style) is a search for exactly that text, never an IPv4 address.
    #[test]
    fn b_bare_numbers_are_searches(input in "[0-9]{1,9}(\\.[0-9]{1,3}){0,2}") {
        match resolve_input(&input, &provider()) {
            Ok(NavigationTarget::Search { query, .. }) => prop_assert_eq!(query, input),
            other => prop_assert!(false, "{input:?} gave {other:?}"),
        }
    }

    /// 38269dd43: a full dotted quad (four decimal octets, no leading zeros) still navigates to that IP.
    #[test]
    fn b_dotted_quads_still_navigate(a in 1u8..=255, b in 0u8..=255, c in 0u8..=255, d in 0u8..=255) {
        let input = format!("{a}.{b}.{c}.{d}");
        match resolve_input(&input, &provider()) {
            Ok(NavigationTarget::Web(url)) => prop_assert_eq!(url.host_str(), Some(input.as_str())),
            other => prop_assert!(false, "{input:?} gave {other:?}"),
        }
    }

    /// 38269dd43 Search word-colon queries: text with white space whose prefix before the first colon
    /// is not a known scheme ("Note: buy milk") is a search for exactly that text.
    #[test]
    fn b_word_colon_text_is_a_search(
        word in "[A-Za-z]{2,8}",
        rest in "[a-z]{1,8}( [a-z]{1,8}){0,2}",
    ) {
        prop_assume!(!KNOWN.iter().any(|k| k.eq_ignore_ascii_case(&word)));
        let input = format!("{word}: {rest}");
        match resolve_input(&input, &provider()) {
            Ok(NavigationTarget::Search { query, .. }) => prop_assert_eq!(query, input),
            other => prop_assert!(false, "{input:?} gave {other:?}"),
        }
    }

    /// 38269dd43: a real non-web scheme stays refused even when white space follows the colon, so the
    /// word-colon rule cannot smuggle `javascript: ...` into a search or a navigation.
    #[test]
    fn b_known_schemes_stay_refused_with_spaces(
        scheme in prop::sample::select(vec!["javascript", "JavaScript", "vbscript", "data", "file", "blob", "mailto", "tel", "ftp"]),
        rest in "[a-z]{1,6} [a-z]{1,6}",
    ) {
        let input = format!("{scheme}: {rest}");
        prop_assert!(matches!(resolve_input(&input, &provider()), Err(NavigationError::UnsupportedScheme(_))), "{input:?}");
    }
}
