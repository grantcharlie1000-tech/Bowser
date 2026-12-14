//! Linux extension installation and content script support.
pub(crate) use crate::manifest_json as json;
#[path = "manifest.rs"]
mod manifest;
pub use manifest::*;

#[path = "source.rs"]
mod source;
pub use source::inspect_source;

#[path = "network_rules.rs"]
pub(crate) mod network_rules;

use crate::{
    blocker::json::{base64_decode_limited, base64_encode},
    chrome_host::extensions_page::Entry,
};
use serde_json::{Value, json as value};
use source::Files;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::Arc,
};

const MAX_ARCHIVE: u64 = 64 * 1024 * 1024;
const MAX_PACKAGE: usize = 16 * 1024 * 1024;
const MAX_PROFILE: usize = 64 * 1024 * 1024;
const MAX_DECLARATIONS: usize = 64;
const MAX_INJECTED_BYTES: usize = 8 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Timing {
    Start,
    End,
    Idle,
}

#[derive(Clone, Debug)]
pub(crate) struct Script {
    pub allow: Vec<String>,
    pub block: Vec<String>,
    pub frames: bool,
    pub when: Timing,
    pub js: Vec<String>,
    pub css: Vec<String>,
}

#[derive(Debug)]
pub(crate) struct Package {
    pub id: String,
    pub manifest: Manifest,
    pub config: String,
    pub storage: bool,
    pub hosts: Vec<String>,
    pub rulesets: network_rules::Rulesets,
    pub scripts: Vec<Script>,
    pub background: Option<Background>,
    pub action: bool,
    pub popup: Option<String>,
    pub options: Option<String>,
    pub files: Files,
}

fn patterns(values: &[String]) -> Result<Vec<String>, String> {
    let mut out = BTreeSet::new();
    let error = "Use HTTP and HTTPS match patterns without a port or credentials.";
    for pattern in values {
        let pattern = if pattern == "<all_urls>" {
            "*://*/*"
        } else {
            pattern.as_str()
        };
        let (scheme, suffix) = pattern.split_once("://").ok_or(error)?;
        let (host, tail) = suffix.split_once('/').ok_or(error)?;
        if !matches!(scheme, "http" | "https" | "*") || tail.contains(['\\', '#']) {
            return Err(error.into());
        }
        let exact = host.strip_prefix("*.").unwrap_or(host);
        if host != "*"
            && (exact.is_empty()
                || !exact.is_ascii()
                || exact.split('.').any(|s| {
                    s.is_empty()
                        || s.starts_with('-')
                        || s.ends_with('-')
                        || !s.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
                })
                || url::Host::parse(exact).is_err())
        {
            return Err(error.into());
        }
        for protocol in ["http", "https"] {
            if scheme == "*" || scheme == protocol {
                out.insert(format!("{protocol}://{host}/{tail}"));
                if host != exact {
                    out.insert(format!("{protocol}://{exact}/{tail}"));
                }
            }
        }
    }
    Ok(out.into_iter().collect())
}

fn script(fields: &[(String, json::Value)]) -> Result<Script, String> {
    let unsupported = "This content script needs features Linux Bowser cannot provide.";
    for (key, v) in fields {
        match key.as_str() {
            "matches" | "exclude_matches" | "all_frames" | "js" | "css" | "run_at" => {}
            "world" if matches!(v,json::Value::String(s) if s=="ISOLATED") => {}
            "match_about_blank" | "match_origin_as_fallback" if *v == json::Value::Bool(false) => {}
            "include_globs" | "exclude_globs" if matches!(v,json::Value::Array(items) if items.is_empty()) =>
                {}
            _ => return Err(unsupported.into()),
        }
    }
    let list = |key| string_list(fields, key).map_err(|e| e.to_string());
    let allow = patterns(&list("matches")?)?;
    let block = patterns(&list("exclude_matches")?)?;
    let js = list("js")?;
    let css = list("css")?;
    if allow.is_empty() || (js.is_empty() && css.is_empty()) {
        return Err(
            "Every content script needs website matches and a script or style sheet.".into(),
        );
    }
    let frames = matches!(
        json::get(fields, "all_frames"),
        Some(json::Value::Bool(true))
    );
    let when = match json::get(fields, "run_at") {
        Some(json::Value::String(s)) if s == "document_start" => Timing::Start,
        Some(json::Value::String(s)) if s == "document_end" => Timing::End,
        _ => Timing::Idle,
    };
    Ok(Script {
        allow,
        block,
        frames,
        when,
        js,
        css,
    })
}

fn text<'a>(files: &'a Files, path: &str) -> Result<&'a str, String> {
    let data = files
        .get(path)
        .filter(|_| is_plain_page_path(path))
        .ok_or("A declared extension file is missing or has an unsafe name.")?;
    let value = std::str::from_utf8(data).map_err(|_| "An extension file is not UTF-8.")?;
    if value.contains('\0') {
        return Err("An extension file contains a null character.".into());
    }
    Ok(value.trim_start_matches('\u{feff}'))
}

#[derive(Debug)]
pub(crate) enum Background {
    Page(String),
    Scripts { paths: Vec<String>, module: bool },
}

impl Background {
    fn parse(files: &Files, value: &json::Value, version: u8) -> Result<Self, String> {
        let invalid = "Choose a local background page or local background scripts.";
        let json::Value::Object(fields) = value else {
            return Err(invalid.into());
        };
        let field = |key| json::get(fields, key);
        let known = |names: &[&str]| fields.iter().all(|(k, _)| names.contains(&k.as_str()));
        let (paths, module) = if version == 3 {
            let Some(json::Value::String(path)) = field("service_worker") else {
                return Err(invalid.into());
            };
            let module = match field("type") {
                None => false,
                Some(json::Value::String(s)) if s == "module" => true,
                _ => return Err(invalid.into()),
            };
            if !known(&["service_worker", "type"]) {
                return Err(invalid.into());
            }
            (vec![path.clone()], module)
        } else {
            if !matches!(field("persistent"), None | Some(json::Value::Bool(_))) {
                return Err(invalid.into());
            }
            if let Some(json::Value::String(path)) = field("page") {
                if !known(&["page", "persistent"]) || asset_type(path) != Some("text/html") {
                    return Err(invalid.into());
                }
                text(files, path)?;
                return Ok(Self::Page(path.clone()));
            }
            if !known(&["scripts", "persistent"]) {
                return Err(invalid.into());
            }
            (
                string_list(fields, "scripts").map_err(|e| e.to_string())?,
                false,
            )
        };
        if paths.is_empty() || paths.len() > MAX_DECLARATIONS {
            return Err(invalid.into());
        }
        let mut bytes = 0;
        for path in &paths {
            bytes += text(files, path)?.len();
            if asset_type(path) != Some("text/javascript") || bytes > MAX_INJECTED_BYTES {
                return Err(invalid.into());
            }
        }
        Ok(Self::Scripts { paths, module })
    }
}

impl Package {
    pub fn prepare(profile: &Path, path: &Path, crx: bool) -> Result<Self, String> {
        let (inspection, files) = if crx {
            let data = source::read_file(path, MAX_ARCHIVE).map_err(|e| e.to_string())?;
            source::unpack(profile, &data, None)?
        } else {
            source::load(path).map_err(|e| e.to_string())?
        };
        Self::validate(inspection.manifest, files)
    }

    pub fn from_store(profile: &Path, id: &str, data: &[u8]) -> Result<Self, String> {
        let (inspection, files) = source::unpack(profile, data, Some(id))?;
        Self::validate(inspection.manifest, files)
    }

    fn validate(mut manifest: Manifest, mut files: Files) -> Result<Self, String> {
        let config = text(&files, "manifest.json")?.to_owned();
        let Some(json::Value::Object(fields)) = json::parse(&config) else {
            return Err("Invalid extension manifest.".into());
        };
        let field = |key| json::get(&fields, key);
        let unsupported = [
            "devtools_page",
            "chrome_url_overrides",
            "chrome_settings_overrides",
            "externally_connectable",
            "sandbox",
            "side_panel",
            "web_accessible_resources",
            "omnibox",
            "commands",
            "content_security_policy",
        ];
        if let Some(name) = unsupported.iter().find(|k| field(k).is_some()) {
            return Err(format!(
                "This extension requires {name}, which Linux Bowser does not support."
            ));
        }
        let storage = manifest.permissions.iter().any(|p| p == "storage");
        if let Some(permission) = manifest.permissions.iter().find(|p| {
            !matches!(
                p.as_str(),
                "storage"
                    | "tabs"
                    | "activeTab"
                    | "scripting"
                    | "declarativeNetRequest"
                    | "declarativeNetRequestFeedback"
            )
        }) {
            return Err(format!(
                "Linux Bowser cannot grant the {permission} permission."
            ));
        }
        if !manifest.optional_permissions.is_empty()
            || !manifest.optional_host_permissions.is_empty()
        {
            return Err("Linux Bowser cannot grant optional permissions.".into());
        }
        let network = manifest
            .permissions
            .iter()
            .any(|p| p == "declarativeNetRequest");
        if !network
            && manifest
                .permissions
                .iter()
                .any(|p| p == "declarativeNetRequestFeedback")
        {
            return Err("Network feedback requires network rules.".into());
        }
        let rulesets = network_rules::parse(&config, &files, network)?;
        let hosts = patterns(&manifest.host_permissions)?;
        // Chrome host permissions cover the entire host. Never silently
        // expand a narrower path in the review dialog.
        if hosts
            .iter()
            .any(|s| !s.ends_with("/*") || s.matches('/').count() != 3)
        {
            return Err("Host permissions must cover the whole host with /*.".into());
        }
        if !store_review_fits(&manifest) {
            return Err("Extension declarations are too large to review.".into());
        }
        let mut scripts = Vec::new();
        let mut required = BTreeSet::new();
        required.insert("manifest.json".to_string());
        required.extend(rulesets.values().map(|r| r.path.clone()));
        if let Some(key) = manifest
            .name
            .strip_prefix("__MSG_")
            .and_then(|s| s.strip_suffix("__"))
        {
            let Some(json::Value::String(locale)) = field("default_locale") else {
                return Err("The localized name has no default locale.".into());
            };
            if locale.is_empty()
                || locale.len() > 35
                || !locale
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
            {
                return Err("The extension locale is invalid.".into());
            }
            let path = format!("_locales/{locale}/messages.json");
            let messages = text(&files, &path)?;
            if messages.len() as u64 > MAX_MANIFEST_BYTES {
                return Err("The localized name file is too large.".into());
            }
            manifest.name = crate::store::localized_name(key, messages)?;
            required.insert(path);
        }
        let mut total = 0;
        if let Some(json::Value::Array(items)) = field("content_scripts") {
            if items.len() > MAX_DECLARATIONS {
                return Err("Too many content scripts.".into());
            }
            for item in items {
                let json::Value::Object(f) = item else {
                    return Err("Invalid content script.".into());
                };
                let rule = script(f)?;
                for path in rule.js.iter().chain(&rule.css) {
                    total += text(&files, path)?.len();
                    if total > MAX_INJECTED_BYTES {
                        return Err("The extension would inject too much code.".into());
                    }
                    required.insert(path.clone());
                }
                scripts.push(rule);
            }
        }
        let popup = declared_page(config.as_bytes(), PageKind::Popup).or_else(|| {
            if let Some(json::Value::Object(action)) = field("browser_action")
                && let Some(json::Value::String(path)) = json::get(action, "default_popup")
            {
                Some(path.clone())
            } else {
                None
            }
        });
        let options = declared_page(config.as_bytes(), PageKind::Options);
        let background = field("background")
            .map(|v| Background::parse(&files, v, manifest.manifest_version))
            .transpose()?;
        let action = background.is_some()
            && matches!(
                field("action").or_else(|| field("browser_action")),
                Some(json::Value::Object(_))
            );
        if popup.is_none() && options.is_none() && background.is_none() {
            if !hosts.is_empty()
                || manifest
                    .permissions
                    .iter()
                    .any(|p| !matches!(p.as_str(), "storage" | "declarativeNetRequest"))
            {
                return Err("A content script cannot use privileged extension APIs.".into());
            }
            if scripts.is_empty() && rulesets.is_empty() {
                return Err(
                    "This extension has no supported content scripts, popup or options page."
                        .into(),
                );
            }
            files.retain(|name, _| required.contains(name));
        } else {
            for path in popup.iter().chain(&options) {
                text(&files, path)?;
                if !path.ends_with(".html") && !path.ends_with(".htm") {
                    return Err("Choose an extension with local HTML pages.".into());
                }
            }
            files.retain(|name, _| {
                is_plain_page_path(name) && (required.contains(name) || asset_type(name).is_some())
            });
        }
        if files.values().map(Vec::len).sum::<usize>() > MAX_PACKAGE {
            return Err("Extension files exceed the 16 MiB limit.".into());
        }
        let id = package_id(&files);
        Ok(Self {
            id,
            manifest,
            config,
            storage,
            hosts,
            rulesets,
            scripts,
            background,
            action,
            popup,
            options,
            files,
        })
    }
    pub fn permits(&self, name: &str) -> bool {
        self.manifest.permissions.iter().any(|p| p == name)
    }

    pub fn grants_host(&self, url: &url::Url) -> bool {
        let Some(host) = url.host_str() else {
            return false;
        };
        self.hosts.iter().any(|pattern| {
            let Some((scheme, rest)) = pattern.split_once("://") else {
                return false;
            };
            let Some(grant) = rest.strip_suffix("/*") else {
                return false;
            };
            url.scheme() == scheme
                && (grant == "*"
                    || host.eq_ignore_ascii_case(grant)
                    || grant.strip_prefix("*.").is_some_and(|domain| {
                        host.ends_with(&format!(".{}", domain.to_ascii_lowercase()))
                    }))
        })
    }

    pub fn injection(&self, paths: &[Value]) -> Result<String, String> {
        if !self.permits("scripting") || paths.is_empty() || paths.len() > MAX_DECLARATIONS {
            return Err("Expected approved extension scripts.".into());
        }
        let mut code = String::new();
        for path in paths {
            let name = path
                .as_str()
                .filter(|p| p.ends_with(".js"))
                .ok_or("Expected a script path.")?;
            let file = text(&self.files, name)?;
            if code.len() + file.len() > MAX_INJECTED_BYTES {
                return Err("Injected scripts exceed the size limit.".into());
            }
            code.push_str(file);
            code.push_str("\n;\n");
        }
        Ok(code)
    }

    pub fn has_button(&self) -> bool {
        self.popup.is_some() || self.action
    }

    pub fn code(&self, name: &str) -> &str {
        text(&self.files, name).expect("validated extension file")
    }
    pub fn entry(&self, enabled: bool) -> Entry {
        Entry {
            id: self.id.clone(),
            name: self.manifest.name.clone(),
            version: self.manifest.version.clone(),
            enabled,
            popup: self.popup.is_some(),
            options: self.options.is_some(),
            failure: String::new(),
            manifest: Some(self.manifest.clone()),
        }
    }
}

pub(crate) fn asset_type(path: &str) -> Option<&'static str> {
    Some(match path.rsplit_once('.')?.1 {
        "html" | "htm" => "text/html",
        "css" => "text/css",
        "js" | "mjs" => "text/javascript",
        "json" => "application/json",
        "srl" | "txt" => "text/plain",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "jpg" | "jpeg" => "image/jpeg",
        "woff2" => "font/woff2",
        "woff" => "font/woff",
        _ => return None,
    })
}

fn package_id(files: &Files) -> String {
    use ring::digest::{Context, SHA256};
    let mut hash = Context::new(&SHA256);
    for (name, bytes) in files {
        for value in [name.as_bytes(), bytes.as_slice()] {
            hash.update(&(value.len() as u64).to_le_bytes());
            hash.update(value);
        }
    }
    let digest = hash.finish();
    let n = u64::from_be_bytes(digest.as_ref()[..8].try_into().unwrap());
    format!("{ID_PREFIX}{n:016x}")
}

#[derive(Clone)]
struct Installed {
    package: Arc<Package>,
    enabled: bool,
}

pub(crate) struct Catalog {
    file: PathBuf,
    installed: Vec<Installed>,
    pub error: Option<String>,
}

fn decode(row: &Value) -> Result<Installed, String> {
    let invalid = "Invalid extension record.";
    let id = row["id"]
        .as_str()
        .filter(|s| is_valid_id(s))
        .ok_or(invalid)?;
    let enabled = row["enabled"].as_bool().ok_or(invalid)?;
    let data = row["files"]
        .as_object()
        .filter(|o| o.len() <= MAX_FILES)
        .ok_or(invalid)?;
    let mut remaining = MAX_PACKAGE;
    let mut files = Files::new();
    for (name, encoded) in data {
        if !is_plain_page_path(name) {
            return Err(invalid.into());
        }
        let bytes =
            base64_decode_limited(encoded.as_str().ok_or(invalid)?, remaining).ok_or(invalid)?;
        remaining -= bytes.len();
        files.insert(name.clone(), bytes);
    }
    let manifest =
        parse_manifest(files.get("manifest.json").ok_or(invalid)?).map_err(|e| e.to_string())?;
    let package = Package::validate(manifest, files)?;
    if package.id != id {
        return Err("Extension files changed after installation.".into());
    }
    Ok(Installed {
        package: Arc::new(package),
        enabled,
    })
}

fn load_catalog(file: &Path) -> Result<Vec<Installed>, String> {
    match std::fs::symlink_metadata(file) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
        Ok(m) if m.is_file() => {}
        _ => return Err("Cannot open the extension list.".into()),
    }
    let raw = source::read_file(file, MAX_PROFILE as u64).map_err(|e| e.to_string())?;
    let invalid = "The installed extension list is damaged.";
    let root: Value = serde_json::from_slice(&raw).map_err(|_| invalid)?;
    if root["format"] != 1 {
        return Err(invalid.into());
    }
    let items = root["installed"]
        .as_array()
        .filter(|v| v.len() <= MAX_INSTALLED)
        .ok_or(invalid)?;
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for row in items {
        let item = decode(row)?;
        if !seen.insert(item.package.id.clone()) {
            return Err(invalid.into());
        }
        out.push(item);
    }
    Ok(out)
}

impl Catalog {
    pub fn open(root: &Path, guest: bool) -> Self {
        let file = root.join("extensions-linux.json");
        let result = if guest {
            Err("Extensions are unavailable in guest windows.".into())
        } else {
            load_catalog(&file)
        };
        match result {
            Ok(installed) => Self {
                file,
                installed,
                error: None,
            },
            Err(error) => Self {
                file,
                installed: vec![],
                error: Some(error),
            },
        }
    }
    pub fn active(&self) -> impl Iterator<Item = &Arc<Package>> {
        self.installed
            .iter()
            .filter(|i| i.enabled)
            .map(|i| &i.package)
    }
    pub fn entries(&self) -> Vec<Entry> {
        self.installed
            .iter()
            .map(|i| i.package.entry(i.enabled))
            .collect()
    }
    pub fn install(&mut self, package: Package) -> Result<(), String> {
        if self.installed.len() >= MAX_INSTALLED {
            return Err(ExtensionError::TooManyInstalled.to_string());
        }
        if self.installed.iter().any(|i| i.package.id == package.id) {
            return Err("This extension is already installed.".into());
        }
        let mut list = self.installed.clone();
        list.push(Installed {
            enabled: true,
            package: Arc::new(package),
        });
        self.replace(list)
    }

    pub fn set(&mut self, id: &str, enabled: Option<bool>) -> Result<(), String> {
        let mut list = self.installed.clone();
        let index = list
            .iter()
            .position(|i| i.package.id == id)
            .ok_or_else(|| ExtensionError::NotInstalled.to_string())?;
        if let Some(enabled) = enabled {
            list[index].enabled = enabled;
        } else {
            list.remove(index);
        }
        self.replace(list)?;
        if enabled.is_none() {
            for path in [self.storage_file(id), self.network_file(id)] {
                if let Err(e) = std::fs::remove_file(path)
                    && e.kind() != std::io::ErrorKind::NotFound
                {
                    return Err(format!(
                        "Removed the extension, but could not clear its local storage. {e}"
                    ));
                }
            }
        }
        Ok(())
    }

    fn replace(&mut self, list: Vec<Installed>) -> Result<(), String> {
        if let Some(err) = &self.error {
            return Err(err.clone());
        }
        let mut size = 0;
        let mut rows = Vec::new();
        for item in &list {
            let mut files = BTreeMap::new();
            for (name, data) in &item.package.files {
                size += data.len().div_ceil(3) * 4 + name.len();
                if size > MAX_PROFILE {
                    return Err("Installed extension files exceed 64 MiB.".into());
                }
                files.insert(name, base64_encode(data));
            }
            rows.push(value!({"id":item.package.id,"enabled":item.enabled,"files":files}));
        }
        let data = serde_json::to_vec(&value!({"format":1,"installed":rows}))
            .map_err(|e| e.to_string())?;
        if data.len() > MAX_PROFILE {
            return Err("Installed extension files exceed 64 MiB.".into());
        }
        crate::productivity::atomic_write(&self.file, &data).map_err(|e| e.to_string())?;
        self.installed = list;
        Ok(())
    }

    fn network_file(&self, id: &str) -> PathBuf {
        self.file.with_file_name(format!("rules-{id}.json"))
    }

    pub fn load_rules(&self, p: &Package) -> Result<network_rules::State, String> {
        let file = self.network_file(&p.id);
        match std::fs::symlink_metadata(&file) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                Ok(network_rules::State::initial(p))
            }
            _ => {
                let raw = source::read_file(&file, network_rules::MAX_BYTES as u64)
                    .map_err(|e| e.to_string())?;
                network_rules::State::decode(p, &raw)
            }
        }
    }

    pub fn save_rules(&self, p: &Package, state: &network_rules::State) -> Result<(), String> {
        crate::productivity::atomic_write(&self.network_file(&p.id), &state.encode()?)
            .map_err(|e| e.to_string())
    }

    fn storage_file(&self, id: &str) -> PathBuf {
        self.file.with_file_name(format!("storage-{id}.json"))
    }
    pub fn storage_request(&self, id: &str, request: &str) -> Result<Value, String> {
        const LIMIT: u64 = 1024 * 1024;
        if !self.active().any(|p| p.id == id && p.storage) {
            return Err("This extension cannot use local storage.".into());
        }
        let path = self.storage_file(id);
        let invalid = "Invalid extension storage request.";
        if request.len() > LIMIT as usize {
            return Err("Storage request exceeds 1 MiB.".into());
        }
        let request: Value = serde_json::from_str(request).map_err(|_| invalid)?;
        let mut data = match std::fs::symlink_metadata(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => serde_json::Map::new(),
            _ => {
                let raw = source::read_file(&path, LIMIT).map_err(|e| e.to_string())?;
                serde_json::from_slice(&raw).map_err(|_| "Extension storage is damaged.")?
            }
        };
        let arg = &request["arg"];
        let names = || -> Result<Vec<&str>, String> {
            if let Some(name) = arg.as_str() {
                return Ok(vec![name]);
            }
            arg.as_array()
                .ok_or(invalid)?
                .iter()
                .map(|v| v.as_str().ok_or_else(|| invalid.into()))
                .collect()
        };
        let mut changes = serde_json::Map::new();
        match request["op"].as_str().ok_or(invalid)? {
            "getKeys" => return Ok(value!(data.keys().collect::<Vec<_>>())),
            "getBytesInUse" => {
                let requested = if arg.is_null() {
                    None
                } else {
                    Some(names()?.into_iter().collect::<BTreeSet<_>>())
                };
                let size = data
                    .iter()
                    .filter(|(key, _)| {
                        requested
                            .as_ref()
                            .is_none_or(|set| set.contains(key.as_str()))
                    })
                    .map(|(key, value)| key.len() + value.to_string().len())
                    .sum::<usize>();
                return Ok(value!(size));
            }
            "get" => {
                if arg.is_null() {
                    return Ok(Value::Object(data));
                }
                let mut selected = serde_json::Map::new();
                if let Some(fields) = arg.as_object() {
                    for (key, default) in fields {
                        selected.insert(key.clone(), data.get(key).unwrap_or(default).clone());
                    }
                } else {
                    for name in names()? {
                        if let Some(old) = data.get(name) {
                            selected.insert(name.into(), old.clone());
                        }
                    }
                }
                return Ok(Value::Object(selected));
            }
            "set" => {
                for (key, new) in arg.as_object().ok_or(invalid)? {
                    if data.get(key) == Some(new) {
                        continue;
                    }
                    let mut change = value!({"newValue":new});
                    if let Some(old) = data.insert(key.clone(), new.clone()) {
                        change["oldValue"] = old;
                    }
                    changes.insert(key.clone(), change);
                }
            }
            "remove" => {
                for key in names()? {
                    if let Some(old) = data.remove(key) {
                        changes.insert(key.into(), value!({"oldValue":old}));
                    }
                }
            }
            "clear" => {
                for (key, old) in std::mem::take(&mut data) {
                    changes.insert(key, value!({"oldValue":old}));
                }
            }
            _ => return Err(invalid.into()),
        }
        let bytes = serde_json::to_vec(&data).map_err(|e| e.to_string())?;
        if bytes.len() > LIMIT as usize {
            return Err("Local storage exceeds 1 MiB.".into());
        }
        crate::productivity::atomic_write(&path, &bytes).map_err(|e| e.to_string())?;
        Ok(Value::Object(changes))
    }
}

#[cfg(test)]
#[path = "linux_tests.rs"]
mod tests;
