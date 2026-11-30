use proptest::prelude::*;
use crate::start_page::{startup_opens, startup_plan, Startup, StartSettings, StartupOpen, StartupPlan, LEGACY_START_PAGE};

const POOL: [&str; 4] = ["https://a.test/", "https://b.test/x", "https://c.test/", "https://d.test/y"];

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]

    /// b0fc4bf55 Settings: On startup opens its pages in front of the restored tabs. The plan puts
    /// each address in exactly one place: an address a tab already shows (restored, or opened earlier
    /// by the same plan) is shown, not opened again; the blank first tab (only when nothing was
    /// restored) takes at most one address; every other new address gets one new tab.
    #[test]
    fn b_startup_pages_open_once_in_front_of_restored_tabs(
        url_picks in prop::collection::vec(0usize..4, 0..8),
        open_picks in prop::collection::vec(prop::option::of(0usize..4), 0..6),
        blank_first in any::<bool>(),
    ) {
        let urls: Vec<url::Url> = url_picks.iter().map(|i| url::Url::parse(POOL[*i]).unwrap()).collect();
        // The app only asks for a blank first tab when the window holds exactly one tab with no address.
        let open: Vec<Option<String>> = if blank_first {
            vec![None]
        } else {
            open_picks.iter().map(|p| p.map(|i| POOL[i].to_owned())).collect()
        };

        let out = startup_opens(&urls, &open, blank_first);
        prop_assert_eq!(out.len(), urls.len());

        let first_tabs = out.iter().filter(|o| **o == StartupOpen::FirstTab).count();
        prop_assert!(first_tabs <= 1);
        prop_assert!(first_tabs == 0 || blank_first);

        let mut opened_new: Vec<&str> = Vec::new();
        for (url, how) in urls.iter().zip(&out) {
            let already_open = open.iter().position(|page| page.as_deref() == Some(url.as_str()));
            match how {
                StartupOpen::Existing(index) => {
                    // Shown, never reopened: the index is a restored tab with that address, or a
                    // tab an earlier address of this plan opened (index past the restored tabs).
                    if let Some(first) = already_open {
                        prop_assert_eq!(*index, first);
                    } else {
                        prop_assert!(*index < open.len() + urls.len());
                    }
                }
                StartupOpen::FirstTab | StartupOpen::NewTab => {
                    prop_assert!(already_open.is_none(), "an already-open page was opened again: {url}");
                    prop_assert!(!opened_new.contains(&url.as_str()), "the same page opened twice: {url}");
                    opened_new.push(url.as_str());
                }
            }
        }
        // Every distinct address that was not open yet got exactly one tab.
        let mut distinct_new: Vec<&str> = urls.iter().map(|u| u.as_str()).filter(|u| !open.iter().any(|p| p.as_deref() == Some(*u))).collect();
        distinct_new.sort_unstable();
        distinct_new.dedup();
        prop_assert_eq!(opened_new.len(), distinct_new.len());
    }

    /// b0fc4bf55: the retired `startup=start_page` value (a blank page instead of the tabs, which can
    /// no longer happen) still reads, in any case or padding, as "your tabs" (LastSession); every other
    /// value round-trips through its key; unknown words are refused.
    #[test]
    fn b_legacy_start_page_reads_as_last_session(pad in "[ \t]{0,3}", upper in any::<bool>(), junk in "[a-z_]{1,12}") {
        let text = if upper { LEGACY_START_PAGE.to_uppercase() } else { LEGACY_START_PAGE.to_owned() };
        prop_assert_eq!(Startup::parse(&format!("{pad}{text}{pad}")), Some(Startup::LastSession));
        for mode in Startup::ALL {
            prop_assert_eq!(Startup::parse(mode.key()), Some(mode));
        }
        let known = Startup::ALL.iter().any(|m| m.key() == junk) || junk == LEGACY_START_PAGE;
        prop_assert_eq!(Startup::parse(&junk).is_some(), known);
    }

    /// b0fc4bf55: a launch that already has a target (command-line address, benchmark URL,
    /// --restore-window, safe restore) opens nothing more, whatever the setting says; "your tabs"
    /// never opens anything; homepage / specific pages open exactly their configured addresses.
    #[test]
    fn b_startup_plan_stays_out_of_the_way_of_a_decided_launch(
        mode in 0usize..3,
        has_target in any::<bool>(),
        pages in prop::collection::vec(0usize..4, 0..5),
    ) {
        let mut settings = StartSettings::default();
        settings.startup = Startup::ALL[mode];
        settings.homepage = POOL[0].to_owned();
        settings.startup_pages = pages.iter().map(|i| POOL[*i].to_owned()).collect();
        let plan = startup_plan(&settings, has_target);
        if has_target || settings.startup == Startup::LastSession {
            prop_assert_eq!(plan, StartupPlan::ShowStartPage);
        } else if settings.startup == Startup::Homepage {
            prop_assert_eq!(plan, StartupPlan::Homepage(url::Url::parse(POOL[0]).unwrap()));
        } else if pages.is_empty() {
            prop_assert_eq!(plan, StartupPlan::ShowStartPage);
        } else {
            let expect: Vec<url::Url> = pages.iter().map(|i| url::Url::parse(POOL[*i]).unwrap()).collect();
            prop_assert_eq!(plan, StartupPlan::Pages(expect));
        }
    }
}
