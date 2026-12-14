//! WebKit can apply a script to selected hosts at document start, even on a
//! redirect. Keep site choices in WebKit's pattern lists, out of page code.
use crate::blocker::{BlockerState, Level, x_promoted, youtube};
use webkit6::{UserContentInjectedFrames, UserContentManager, UserScript, UserScriptInjectionTime};

fn scopes(state: &BlockerState, private: bool, root: &str) -> Vec<(String, Vec<String>)> {
    if private {
        return vec![(root.to_owned(), vec![])];
    }
    let ads = |host: &str| state.level_for(host, false) == Level::Ads;
    let mut enabled = Vec::new();
    if ads(root) {
        enabled.push((root.to_owned(), Vec::new()));
    }
    let mut sites = state.config_allowed_sites();
    sites.extend(state.site_rules().into_iter().map(|(host, _)| host));
    sites.retain(|host| host.strip_suffix(root).is_some_and(|s| s.ends_with('.')));
    sites.sort_by(|a, b| a.len().cmp(&b.len()).then_with(|| a.cmp(b)));
    sites.dedup();
    for host in sites {
        let Some((_, parent)) = host.split_once('.') else {
            continue;
        };
        match (ads(parent), ads(&host)) {
            (false, true) => enabled.push((host, vec![])),
            (true, false) => {
                if let Some((_, exclude)) = enabled.iter_mut().rev().find(|(base, _)| {
                    host.strip_suffix(base.as_str())
                        .is_some_and(|s| s.ends_with('.'))
                }) {
                    exclude.push(host)
                }
            }
            _ => {}
        }
    }
    enabled
}

fn matches(host: &str) -> [String; 2] {
    [format!("https://{host}/*"), format!("https://*.{host}/*")]
}

pub fn install(manager: &UserContentManager, state: &BlockerState, private: bool, video: bool) {
    let add = |root: &str, source: &str| {
        for (host, exclude) in scopes(state, private, root) {
            let allow = matches(&host);
            let deny: Vec<_> = exclude.iter().flat_map(|h| matches(h)).collect();
            manager.add_script(&UserScript::new(
                source,
                UserContentInjectedFrames::TopFrame,
                UserScriptInjectionTime::Start,
                &allow.each_ref().map(String::as_str),
                &deny.iter().map(String::as_str).collect::<Vec<_>>(),
            ));
        }
    };
    if video {
        let script = format!(
            "{}({});",
            include_str!("youtube.js"),
            serde_json::json!(youtube::PLAYER_AD_KEYS)
        );
        for site in ["youtube.com", "youtube-nocookie.com"] {
            add(site, &script);
        }
    }
    // The shared X reader uses the presence of this style as its switch.
    let mark = r#"(() => {
        const mark = () => {
            const style = document.createElement('style');
            style.id = 'bowser-cosmetic';
            document.documentElement.appendChild(style);
        };
        if (document.documentElement) mark();
        else document.addEventListener('DOMContentLoaded', mark, {once:true});
    })();
    "#;
    let script = format!("{mark}{}", x_promoted::SCRIPT);
    for site in ["x.com", "twitter.com"] {
        add(site, &script);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::blocker::Blocker;

    #[test]
    fn follows_nested_exceptions_without_exposing_them_to_the_page() {
        let mut state = BlockerState::new(Blocker::from_lists(None), &[]);
        state
            .set_site_level("m.youtube.com", Some(Level::Trackers))
            .unwrap();
        state
            .set_site_level("videos.m.youtube.com", Some(Level::Ads))
            .unwrap();
        state
            .set_site_level("other.youtube.com", Some(Level::Ads))
            .unwrap();
        state.set_config_allow(&["ads.videos.m.youtube.com".into(), "notyoutube.com".into()]);
        assert_eq!(
            scopes(&state, false, "youtube.com"),
            vec![
                ("youtube.com".into(), vec!["m.youtube.com".into()]),
                (
                    "videos.m.youtube.com".into(),
                    vec!["ads.videos.m.youtube.com".into()]
                )
            ]
        );
        state.set_config_allow(&["youtube.com".into()]);
        assert!(scopes(&state, false, "youtube.com").is_empty());
        assert_eq!(
            scopes(&state, true, "youtube.com"),
            vec![("youtube.com".into(), vec![])]
        );
    }
}
