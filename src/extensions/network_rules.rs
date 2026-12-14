//! Translate the block and allow subset of declarativeNetRequest to one
//! WebKit filter per extension. An exception cannot turn off Bowser's filters.
use super::{Files, Package, text};
use crate::blocker::webkit::{host_filter, pattern};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

const MAX_RULES: usize = 5000;
const MAX_DOMAINS: usize = 64;
pub const MAX_BYTES: usize = 2 * 1024 * 1024;
const INVALID: &str = "Invalid or unsupported network rule.";
const LARGE: &str = "The extension network rule list is too large.";

#[derive(Debug)]
pub struct Ruleset {
    pub path: String,
    enabled: bool,
    rules: Vec<Value>,
}

pub type Rulesets = BTreeMap<String, Ruleset>;

#[derive(PartialEq, Default, Clone)]
pub struct State {
    pub dynamic: Vec<Value>,
    pub enabled: BTreeSet<String>,
}

fn keys(v: &Value, allowed: &[&str]) -> Result<(), String> {
    if v.as_object()
        .is_some_and(|map| map.keys().all(|k| allowed.contains(&k.as_str())))
    {
        Ok(())
    } else {
        Err(INVALID.into())
    }
}

fn list(value: &Value) -> Result<&[Value], String> {
    value
        .as_array()
        .filter(|v| v.len() <= MAX_RULES)
        .map(Vec::as_slice)
        .ok_or_else(|| INVALID.into())
}

fn optional<'a>(v: &'a Value, key: &str) -> Result<&'a [Value], String> {
    if let Some(items) = v.get(key) {
        list(items)
    } else {
        Ok(&[])
    }
}

fn positive(v: &Value) -> Result<u64, String> {
    v.as_u64()
        .filter(|id| (1..=i32::MAX as u64).contains(id))
        .ok_or_else(|| INVALID.into())
}

fn unique(rules: &[Value]) -> Result<(), String> {
    let mut seen = BTreeSet::new();
    for rule in rules {
        if !seen.insert(positive(&rule["id"])?) {
            return Err("Duplicate network rule ID.".into());
        }
    }
    Ok(())
}

pub fn parse(config: &str, files: &Files, allowed: bool) -> Result<Rulesets, String> {
    let mut result = Rulesets::new();
    let manifest: Value = serde_json::from_str(config).map_err(|_| INVALID)?;
    let Some(decl) = manifest.get("declarative_net_request") else {
        return Ok(result);
    };
    if !allowed {
        return Err("Network rules require the declarativeNetRequest permission.".into());
    }
    keys(decl, &["rule_resources"])?;
    let entries = list(&decl["rule_resources"])?;
    if entries.is_empty() || entries.len() > super::MAX_DECLARATIONS {
        return Err(INVALID.into());
    }
    let mut size = 0;
    let mut count = 0;
    for entry in entries {
        keys(entry, &["id", "path", "enabled"])?;
        let name = entry["id"]
            .as_str()
            .filter(|v| !v.is_empty() && v.len() <= 64 && !v.starts_with('_'))
            .ok_or(INVALID)?;
        let enabled = entry["enabled"].as_bool().ok_or(INVALID)?;
        let path = entry["path"]
            .as_str()
            .filter(|s| s.ends_with(".json"))
            .ok_or(INVALID)?;
        let data = text(files, path)?;
        size += data.len();
        if size > MAX_BYTES {
            return Err(LARGE.into());
        }
        let rules: Vec<Value> = serde_json::from_str(data).map_err(|_| INVALID)?;
        count += rules.len();
        if count > MAX_RULES {
            return Err(LARGE.into());
        }
        unique(&rules)?;
        for rule in &rules {
            translate(rule)?;
        }
        let ruleset = Ruleset {
            path: path.into(),
            enabled,
            rules,
        };
        if result.insert(name.into(), ruleset).is_some() {
            return Err("Duplicate network ruleset name.".into());
        }
    }
    Ok(result)
}

impl State {
    pub fn initial(p: &Package) -> Self {
        Self {
            dynamic: vec![],
            enabled: p
                .rulesets
                .iter()
                .filter(|(_, r)| r.enabled)
                .map(|(id, _)| id.clone())
                .collect(),
        }
    }

    pub fn update(&self, p: &Package, op: &str, details: &Value) -> Result<Self, String> {
        let mut next = self.clone();
        if op == "updateDynamicRules" {
            keys(details, &["removeRuleIds", "addRules"])?;
            let mut remove = BTreeSet::new();
            for num in optional(details, "removeRuleIds")? {
                remove.insert(positive(num)?);
            }
            next.dynamic
                .retain(|rule| !remove.contains(&rule["id"].as_u64().unwrap_or_default()));
            next.dynamic
                .extend_from_slice(optional(details, "addRules")?);
            if next.dynamic.len() > MAX_RULES {
                return Err(LARGE.into());
            }
            unique(&next.dynamic)?;
        } else if op == "updateEnabledRulesets" {
            keys(details, &["enableRulesetIds", "disableRulesetIds"])?;
            for (key, enable) in [("disableRulesetIds", false), ("enableRulesetIds", true)] {
                for name in optional(details, key)? {
                    let name = name
                        .as_str()
                        .filter(|id| p.rulesets.contains_key(*id))
                        .ok_or("Unknown network ruleset.")?;
                    if enable {
                        next.enabled.insert(name.into());
                    } else {
                        next.enabled.remove(name);
                    }
                }
            }
        } else {
            return Err(INVALID.into());
        }
        Ok(next)
    }

    pub fn encode(&self) -> Result<Vec<u8>, String> {
        let bytes =
            serde_json::to_vec(&json!({"addRules":self.dynamic, "enableRulesetIds":self.enabled}))
                .map_err(|_| INVALID)?;
        if bytes.len() > MAX_BYTES {
            return Err(LARGE.into());
        }
        Ok(bytes)
    }

    pub fn decode(p: &Package, bytes: &[u8]) -> Result<Self, String> {
        let data: Value = serde_json::from_slice(bytes).map_err(|_| INVALID)?;
        let state = Self::default().update(
            p,
            "updateDynamicRules",
            &json!({"addRules":data["addRules"]}),
        )?;
        state.update(
            p,
            "updateEnabledRulesets",
            &json!({"enableRulesetIds":data["enableRulesetIds"]}),
        )
    }

    pub fn compile(&self, p: &Package) -> Result<Option<Vec<u8>>, String> {
        let mut sorted = Vec::new();
        let rules = self
            .enabled
            .iter()
            .flat_map(|id| &p.rulesets[id].rules)
            .chain(&self.dynamic);
        let mut size = 0;
        for input in rules {
            let mut priority = 1;
            if let Some(v) = input.get("priority") {
                priority = positive(v)?;
            }
            let allow = input["action"]["type"] != "block";
            for output in translate(input)? {
                size += output.to_string().len();
                if size > 4 * MAX_BYTES || sorted.len() >= 4 * MAX_RULES {
                    return Err(LARGE.into());
                }
                sorted.push(((priority, allow), output));
            }
        }
        if sorted.is_empty() {
            return Ok(None);
        }
        // For equal priorities an allow rule wins over a block rule.
        sorted.sort_by_key(|(priority, _)| *priority);
        let rules: Vec<_> = sorted.into_iter().map(|(_, rule)| rule).collect();
        serde_json::to_vec(&rules)
            .map(Some)
            .map_err(|e| e.to_string())
    }
}

fn domains(items: &Value) -> Result<Vec<String>, String> {
    let names = list(items)?;
    if names.is_empty() || names.len() > MAX_DOMAINS {
        return Err(INVALID.into());
    }
    names
        .iter()
        .map(|v| {
            let name = v.as_str().ok_or(INVALID)?;
            if name.len() > 253
                || name.split('.').any(|segment| {
                    segment.is_empty()
                        || segment.len() > 63
                        || !segment
                            .bytes()
                            .all(|ch| ch.is_ascii_alphanumeric() || ch == b'-')
                })
            {
                return Err(INVALID.into());
            }
            Ok(host_filter(name))
        })
        .collect()
}

// Avoid compiling arbitrary extension-supplied regular expressions. Support
// Shield's domain-label template, exact hosts and literal URL patterns.
fn filters(c: &Value) -> Result<Vec<String>, String> {
    let fields = ["requestDomains", "regexFilter", "urlFilter"];
    if fields.iter().filter(|k| c.get(**k).is_some()).count() > 1 {
        return Err(INVALID.into());
    }
    if let Some(value) = c.get("requestDomains") {
        return domains(value);
    }
    if let Some(value) = c.get("regexFilter") {
        let regex = value.as_str().ok_or(INVALID)?;
        let label = regex
            .strip_prefix(r"^https?://([a-z0-9-]+\.)*[a-z0-9-]*")
            .and_then(|part| part.strip_suffix(r"[a-z0-9-]*\."))
            .ok_or(INVALID)?;
        if label.is_empty()
            || label.len() > 63
            || !label
                .bytes()
                .all(|v| v.is_ascii_alphanumeric() || v == b'-')
        {
            return Err(INVALID.into());
        }
        return Ok(vec![regex.into()]);
    }
    if let Some(value) = c.get("urlFilter") {
        let raw = value
            .as_str()
            .filter(|s| {
                !s.is_empty() && s.len() <= 512 && s.is_ascii() && !s.chars().any(char::is_control)
            })
            .ok_or(INVALID)?;
        if let Some(name) = raw.strip_prefix("||").and_then(|s| s.strip_suffix('^')) {
            return domains(&json!([name]));
        }
        if raw.contains('|') || raw.matches('*').count() > 8 {
            return Err(INVALID.into());
        }
        return Ok(vec![pattern(raw)]);
    }
    Ok(vec![".*".into()])
}

fn translate(rule: &Value) -> Result<Vec<Value>, String> {
    keys(rule, &["id", "priority", "action", "condition"])?;
    if let Some(priority) = rule.get("priority") {
        positive(priority)?;
    }
    keys(&rule["action"], &["type"])?;
    let c = &rule["condition"];
    let action = match rule["action"]["type"].as_str() {
        Some("block") => "block",
        Some("allow") => "ignore-previous-rules",
        Some("allowAllRequests") if c["resourceTypes"] == json!(["main_frame"]) => {
            keys(c, &["requestDomains", "resourceTypes"])?;
            return Ok(vec![
                json!({"trigger":{"url-filter":".*","if-top-url":domains(&c["requestDomains"])?},
                "action":{"type":"ignore-previous-rules"}}),
            ]);
        }
        _ => return Err(INVALID.into()),
    };
    keys(
        c,
        &[
            "requestDomains",
            "urlFilter",
            "regexFilter",
            "isUrlFilterCaseSensitive",
            "domainType",
            "initiatorDomains",
            "excludedInitiatorDomains",
            "resourceTypes",
        ],
    )?;
    let mut trigger = json!({});
    if let Some(case) = c.get("isUrlFilterCaseSensitive") {
        trigger["url-filter-is-case-sensitive"] = json!(case.as_bool().ok_or(INVALID)?);
    }
    if let Some(party) = c.get("domainType") {
        trigger["load-type"] = match party.as_str() {
            Some("firstParty") => json!(["first-party"]),
            Some("thirdParty") => json!(["third-party"]),
            _ => return Err(INVALID.into()),
        }
    }
    if c.get("initiatorDomains").is_some() && c.get("excludedInitiatorDomains").is_some() {
        return Err(INVALID.into());
    }
    for (key, webkit) in [
        ("initiatorDomains", "if-top-url"),
        ("excludedInitiatorDomains", "unless-top-url"),
    ] {
        if let Some(names) = c.get(key) {
            trigger[webkit] = json!(domains(names)?);
        }
    }
    // The Chrome default is all resources except the main frame.
    let mut types = BTreeSet::new();
    let mut sub = false;
    let mut main = false;
    if let Some(items) = c.get("resourceTypes") {
        for item in list(items)? {
            let names: &[&str] = match item.as_str() {
                Some("main_frame") => {
                    main = true;
                    continue;
                }
                Some("sub_frame") => {
                    sub = true;
                    continue;
                }
                Some("image") => &["image", "svg-document"],
                Some("stylesheet") => &["style-sheet"],
                Some("xmlhttprequest") => &["raw", "fetch"],
                Some("script" | "font" | "media" | "websocket" | "ping") => {
                    types.insert(item.as_str().unwrap());
                    continue;
                }
                Some("object" | "webtransport" | "other") => &["other"],
                Some("csp_report") => &["ping"],
                _ => return Err(INVALID.into()),
            };
            types.extend(names.iter().copied());
        }
        if types.is_empty() && !sub && !main {
            return Err(INVALID.into());
        }
    } else {
        sub = true;
        types.extend([
            "image",
            "svg-document",
            "style-sheet",
            "script",
            "font",
            "media",
            "raw",
            "fetch",
            "ping",
            "websocket",
            "other",
        ]);
    }
    let mut result = Vec::new();
    for filter in filters(c)? {
        let mut t = trigger.clone();
        t["url-filter"] = json!(filter);
        if !types.is_empty() {
            t["resource-type"] = json!(types);
            result.push(json!({"trigger":t,"action":{"type":action}}));
        }
        if main || sub {
            t["resource-type"] = json!(["document"]);
            if main != sub {
                t["load-context"] = json!([if main { "top-frame" } else { "child-frame" }]);
            }
            result.push(json!({"trigger":t,"action":{"type":action}}));
        }
    }
    Ok(result)
}
