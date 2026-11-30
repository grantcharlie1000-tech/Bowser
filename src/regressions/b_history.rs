use proptest::prelude::*;
use crate::productivity::VisitTracker;

proptest! {
    #![proptest_config(ProptestConfig::with_cases(96))]
    /// a4e848d28 Reduce work that interrupts scrolling: a reload of the SAME address is a new visit
    /// whenever the tab's completed-document count has grown, even if the UI never observed
    /// `loading == true` in between (fast reloads are batched away). Seeing the same count again
    /// records nothing, and a different tab is independent.
    #[test]
    fn b_a_same_address_reload_is_a_visit_when_the_completion_count_grows(
        host in "[a-z]{1,8}",
        path in "[a-z0-9]{0,6}",
        title in "[A-Za-z]{1,10}",
        counts in prop::collection::btree_set(1u64..50, 2..8),
    ) {
        let url = format!("https://{host}.test/{path}");
        let mut visits = VisitTracker::default();
        let mut first_url: Option<String> = None;
        for count in counts {
            // Never loading when observed: only the completion count tells a reload from a repeat.
            let recorded = visits.observe(1, Some(&url), &title, false, count);
            let (seen_url, seen_title) = recorded.expect("a newer completion count is a visit");
            prop_assert_eq!(&seen_title, &title);
            if let Some(first) = &first_url {
                prop_assert_eq!(first, &seen_url);
            }
            first_url = Some(seen_url);
            // The same observation again records nothing.
            prop_assert_eq!(visits.observe(1, Some(&url), &title, false, count), None);
        }
        // Another tab on the same address is its own visit.
        prop_assert!(visits.observe(2, Some(&url), &title, false, 1).is_some());
    }
}
