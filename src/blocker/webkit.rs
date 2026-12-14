//! Compile Bowser's supported rules into WebKit content blockers, before the first load.
pub mod scripts;

use super::{Blocker, BlockerState, Level, Rule};
use serde_json::{Value, json};
use std::path::Path;
use webkit6::{UserContentFilter, UserContentFilterStore, glib};

pub(crate) fn pattern(input: &str) -> String {
    let mut out = String::new();
    for ch in input.chars() {
        match ch {
            '*' => out.push_str(".*"),
            '|' => out.push('$'),
            '^' => out.push_str("[^a-zA-Z0-9_.%-]"),
            _ => {
                if ".?+()[]{}$\\".contains(ch) {
                    out.push('\\')
                }
                out.push(ch);
            }
        }
    }
    out
}

pub(crate) fn host_filter(host: &str) -> String {
    format!("^https?://([^/]+\\.)?{}(:[0-9]+)?/", pattern(host))
}

fn translate(rule: Rule) -> Value {
    let mut trigger = json!({});
    let mut action = json!({"type":"block"});
    let mut third = true;
    let mut sites = Vec::new();
    let filter = match rule {
        Rule::Host(host) => host_filter(&host),
        Rule::Path {
            host,
            pattern: path,
        } => host_filter(&host) + &pattern(path.trim_start_matches('/')),
        Rule::Exact { host, path } => {
            host_filter(&host) + &pattern(path.trim_start_matches('/')) + "$"
        }
        Rule::Substring {
            pattern: text,
            third_party_only,
            domains,
        } => {
            third = third_party_only;
            sites = domains;
            pattern(&text)
        }
        Rule::Cosmetic { domains, selector } => {
            action = json!({"type":"css-display-none","selector":selector});
            sites = domains;
            third = false;
            ".*".into()
        }
    };
    if !sites.is_empty() {
        trigger["if-top-url"] = json!(sites.iter().map(|s| host_filter(s)).collect::<Vec<_>>())
    }
    if third {
        trigger["load-type"] = json!(["third-party"])
    }
    if action["type"] == "block" {
        trigger["resource-type"] = json!([
            "image",
            "style-sheet",
            "script",
            "font",
            "media",
            "raw",
            "svg-document",
            "popup"
        ]);
    }
    trigger["url-filter"] = json!(filter);
    json!({"trigger":trigger,"action":action})
}

// Use the same parsed sources, budgets and tracker/advert split as the shared blocker.
// Cosmetic and cookie rules are applied by document host using the shared CSS builder.
fn rules(b: &Blocker) -> Vec<Value> {
    let mut list = Vec::new();
    for host in &b.hosts {
        list.push(translate(Rule::Host(host.to_string())))
    }
    for (host, paths) in &b.paths {
        for path in paths {
            list.push(translate(Rule::Path {
                host: host.to_string(),
                pattern: path.to_string(),
            }));
        }
    }
    for (host, paths) in &b.exact {
        for path in paths {
            list.push(translate(Rule::Exact {
                host: host.to_string(),
                path: path.to_string(),
            }));
        }
    }
    for rule in &b.substrings {
        list.push(translate(Rule::Substring {
            pattern: rule.pattern.to_string(),
            third_party_only: rule.third_party_only,
            domains: rule.domains.iter().map(ToString::to_string).collect(),
        }));
    }
    list
}

pub struct Filters {
    trackers: Option<UserContentFilter>,
    ads: Option<UserContentFilter>,
    pub strict_cookies: UserContentFilter,
}

impl Filters {
    pub fn compile(dir: &Path, state: &BlockerState) -> Result<Self, String> {
        let cache = dir.join("Cache/Filters");
        let store = UserContentFilterStore::new(cache.to_str().ok_or("Invalid profile path")?);
        let save = |name: &str, list: Vec<Value>| {
            let data = serde_json::to_vec(&list).map_err(|e| e.to_string())?;
            glib::MainContext::default()
                .block_on(store.save_future(name, &glib::Bytes::from_owned(data)))
                .map_err(|e| format!("Cannot load content filter: {e}"))
        };
        let compile = |name: &str, blocker: &Blocker| {
            let list = rules(blocker);
            (!list.is_empty()).then(|| save(name, list)).transpose()
        };
        // WebKit ignores the cookie manager's NoThirdParty policy when its
        // tracking prevention is on. Keep that protection and strip cookies
        // from third-party requests even when the site allows advertising.
        let strict_cookies = save(
            "strict-cookies",
            vec![json!({
                "trigger": {"url-filter": ".*", "load-type": ["third-party"]},
                "action": {"type": "block-cookies"}
            })],
        )?;
        Ok(Self {
            strict_cookies,
            trackers: compile("trackers", &state.trackers)?,
            ads: compile("ads", &state.matcher)?,
        })
    }

    pub fn get(&self, level: Level) -> Option<&UserContentFilter> {
        match level {
            Level::None => None,
            Level::Ads => self.ads.as_ref(),
            Level::Trackers => self.trackers.as_ref(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn private_filter_ignores_exceptions_and_blocks_third_party_hosts_only() {
        let b = Blocker::from_lists(Some("||blocked.test^"));
        let state = BlockerState::new(b, &["example.com".to_string()]);
        assert_eq!(state.level_for("example.com", false), Level::None);
        assert_eq!(state.level_for("example.com", true), Level::Ads);
        assert!(rules(&state.matcher).iter().any(|item| {
            item["trigger"]["url-filter"]
                .as_str()
                .is_some_and(|s| s.contains("blocked\\.test"))
        }));
        let host = translate(Rule::Host("blocked.test".into()));
        assert_eq!(host["trigger"]["load-type"][0], "third-party");
        assert!(
            host["trigger"]["url-filter"]
                .as_str()
                .unwrap()
                .contains("blocked\\.test")
        );
    }
}
