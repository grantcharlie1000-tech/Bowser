//! Compile Bowser's supported rules into WebKit content blockers, before the first load.
use super::{BUILTIN_LIST, ListKind, Rule, marker_kind, parse_line};
use crate::settings::{BlockerLevel, Settings};
use serde_json::{Value, json};
use std::path::Path;
use webkit6::{UserContentFilter, UserContentFilterStore, glib};

fn pattern(input: &str) -> String {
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

fn host_filter(host: &str) -> String {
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

fn rules(settings: &Settings, private: bool, user: &str) -> Vec<Value> {
    let mut rules = vec![];
    let mut kind = ListKind::Ads;
    for line in BUILTIN_LIST.lines() {
        if let Some(next) = marker_kind(line) {
            kind = next;
            continue;
        }
        if (private || settings.blocker_level == BlockerLevel::Ads || kind == ListKind::Trackers)
            && let Some(rule) = parse_line(line)
        {
            rules.push(translate(rule))
        }
    }
    if private || settings.blocker_level == BlockerLevel::Ads {
        rules.extend(
            user.lines()
                .filter(|s| s.is_ascii() && s.len() <= 512)
                .filter_map(parse_line)
                .take(10000)
                .map(translate),
        );
    }
    if !private && !settings.blocker_allow.is_empty() {
        let allow = settings
            .blocker_allow
            .iter()
            .map(|s| host_filter(s))
            .collect::<Vec<_>>();
        rules.push(json!({"trigger":{"url-filter":".*","if-top-url":allow},"action":{"type":"ignore-previous-rules"}}));
    }
    rules
}

pub fn compile(
    dir: &Path,
    settings: &Settings,
    private: bool,
) -> Result<Option<UserContentFilter>, String> {
    if !private && !settings.blocker_enabled {
        return Ok(None);
    }
    let user = dir.join(super::USER_LIST_NAME);
    let extra = if user
        .metadata()
        .is_ok_and(|m| m.len() <= super::MAX_USER_LIST_BYTES as u64)
    {
        std::fs::read_to_string(user).unwrap_or_default()
    } else {
        String::new()
    };
    let cache = dir.join("Cache/Filters");
    let store = UserContentFilterStore::new(cache.to_str().ok_or("Invalid profile path")?);
    let name = if private { "private" } else { "regular" };
    let save = |text: &str| {
        let data =
            serde_json::to_vec(&rules(settings, private, text)).map_err(|e| e.to_string())?;
        glib::MainContext::default()
            .block_on(store.save_future(name, &glib::Bytes::from_owned(data)))
            .map(Some)
            .map_err(|e| format!("Cannot load content filter: {e}"))
    };
    match save(&extra) {
        Err(error) if !extra.is_empty() => {
            eprintln!("Bowser: {error}. Using built-in rules only.");
            save("")
        }
        result => result,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn private_filter_ignores_exceptions_and_blocks_third_party_hosts_only() {
        let s = Settings {
            blocker_allow: vec!["example.com".into()],
            ..Settings::default()
        };
        let regular = rules(&s, false, "");
        assert_eq!(
            regular.last().unwrap()["action"]["type"],
            "ignore-previous-rules"
        );
        let private = rules(&s, true, "");
        assert!(
            private
                .iter()
                .all(|r| r["action"]["type"] != "ignore-previous-rules")
        );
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
