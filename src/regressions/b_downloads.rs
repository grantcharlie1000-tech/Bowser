use proptest::prelude::*;
use std::path::PathBuf;
use crate::downloads::{Action, Change, DownloadEvent, DownloadManager, OpState, Outcome};

proptest! {
    #![proptest_config(ProptestConfig::with_cases(96))]
    /// f4e226c44 Downloads: let the user review files SmartScreen holds at 100%. A download that has
    /// every byte but is still in progress is marked for review: its row reads "review", the Review
    /// action is then (and only then) allowed and names the operation, and ANY later state change
    /// (kept, deleted, failed, paused...) clears the mark again. A Review for an unknown key, or
    /// for a download that is no longer active, changes nothing.
    #[test]
    fn b_a_download_held_at_full_size_can_be_reviewed_until_it_changes_state(
        key in 2u64..u64::MAX,
        total in 1i64..1_000_000_000,
        next in 0usize..5,
    ) {
        let mut m = DownloadManager::in_memory(false);
        m.on_event(DownloadEvent::Started { key, url: "https://h.test/setup.exe".into(), path: PathBuf::from(r"C:\Downloads\setup.exe"), total }, 1_000);
        // A fresh in-memory list hands out id 1 first.
        let id = 1;
        prop_assert!(m.get(id).is_some());
        m.on_event(DownloadEvent::Progress { key, got: total as u64, total }, 1_500);
        prop_assert_eq!(m.act(id, Action::Review), Outcome::Rejected, "no review before the engine reports one");

        prop_assert_eq!(m.on_event(DownloadEvent::Review { key: key - 1 }, 3_500), Change::None);
        prop_assert_eq!(m.on_event(DownloadEvent::Review { key }, 3_500), Change::State);
        prop_assert!(m.get(id).unwrap().review);
        prop_assert_eq!(m.get(id).unwrap().state_key(), "review");
        prop_assert_eq!(m.on_event(DownloadEvent::Review { key }, 3_600), Change::None, "reported once");
        prop_assert_eq!(m.act(id, Action::Review), Outcome::Review { key });

        let states = [OpState::InProgress, OpState::Paused, OpState::Completed, OpState::Cancelled, OpState::Failed];
        m.on_event(DownloadEvent::State { key, state: states[next], got: total as u64, total, err: String::new(), can_resume: false }, 4_000);
        prop_assert!(!m.get(id).unwrap().review, "a state change ends the review");
        prop_assert_ne!(m.get(id).unwrap().state_key(), "review");
        prop_assert_eq!(m.act(id, Action::Review), Outcome::Rejected);
        // A late Review for a download that already left the active state is ignored.
        if states[next] != OpState::InProgress {
            prop_assert_eq!(m.on_event(DownloadEvent::Review { key }, 5_000), Change::None);
        }
    }
}
