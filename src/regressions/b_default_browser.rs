use proptest::prelude::*;
use std::collections::HashMap;
use std::path::Path;
use crate::default_browser::{open_command, registration_matches};

// These registry paths are the contract with Windows; they are restated here on purpose so a change
// to them in production code is caught.
const CLIENT: &str = r"Software\Clients\StartMenuInternet\Bowser";
const REGISTERED_APPLICATIONS: &str = r"Software\RegisteredApplications";
const PROG_ID_COMMAND: &str = r"Software\Classes\Bowser.HTML\shell\open\command";
const PROG_ID: &str = "Bowser.HTML";

/// The five registry values that make one copy of Bowser a working default-browser candidate.
fn good_registration(exe: &str) -> Vec<((String, String), String)> {
    let capabilities = format!(r"{CLIENT}\Capabilities");
    let urls = format!(r"{capabilities}\URLAssociations");
    let command = open_command(exe);
    vec![
        ((REGISTERED_APPLICATIONS.to_owned(), "Bowser".to_owned()), capabilities),
        ((urls.clone(), "http".to_owned()), PROG_ID.to_owned()),
        ((urls, "https".to_owned()), PROG_ID.to_owned()),
        ((format!(r"{CLIENT}\shell\open\command"), String::new()), command.clone()),
        ((PROG_ID_COMMAND.to_owned(), String::new()), command),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]
    /// f2b95b90e Keep default-browser setup available when registration is stale: a copy counts as
    /// registered only when ALL five registry values are present and equal (ignoring case) to what
    /// this exe would write. Any one missing or different value makes `is_http_default` false, so the
    /// Settings button stays available and can repair it.
    #[test]
    fn b_registration_matches_only_when_every_value_is_current(
        dir in "[A-Za-z0-9 ]{1,12}",
        which in 0usize..5,
        remove in any::<bool>(),
        suffix in "[a-z]{1,4}",
    ) {
        let exe = format!(r"C:\Programs\{dir}\Bowser.exe");
        let good = good_registration(&exe);
        let exe_path = Path::new(&exe);

        // Exact registration, and the same with every value upper-cased (registry data is compared
        // without regard to case).
        let table: HashMap<_, _> = good.iter().cloned().collect();
        prop_assert!(registration_matches(exe_path, |p, n| table.get(&(p.to_owned(), n.to_owned())).cloned()));
        let upper: HashMap<_, _> = good.iter().map(|(k, v)| (k.clone(), v.to_uppercase())).collect();
        prop_assert!(registration_matches(exe_path, |p, n| upper.get(&(p.to_owned(), n.to_owned())).cloned()));

        // One value absent or stale: not registered.
        let mut broken = table.clone();
        let key = good[which].0.clone();
        if remove {
            broken.remove(&key);
        } else {
            let stale = format!("{}{}", good[which].1, suffix);
            broken.insert(key, stale);
        }
        prop_assert!(!registration_matches(exe_path, |p, n| broken.get(&(p.to_owned(), n.to_owned())).cloned()));
    }
}
