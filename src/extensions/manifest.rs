//! Extension identity and review. Both browser engines validate the same
//! strict manifest before asking the user about access to websites.
use super::json;
#[path = "script_review.rs"]
mod script_review;

/// Largest `manifest.json` accepted.
pub const MAX_MANIFEST_BYTES: u64 = 1024 * 1024;
/// Extensions one profile may hold.
pub const MAX_INSTALLED: usize = 64;
/// Files in one extension folder, including the manifest.
pub const MAX_FILES: usize = 2_000;
/// Total bytes of one extension folder.
pub const MAX_TOTAL_BYTES: u64 = 128 * 1024 * 1024;
/// Folder nesting below the extension root.
pub const MAX_DEPTH: usize = 12;

pub(super) const MAX_NAME_CHARS: usize = 128;
pub(super) const MAX_LIST_LEN: usize = 256;
pub(super) const MAX_LIST_ITEM_CHARS: usize = 256;
pub(super) const ID_PREFIX: &str = "ext-";
const ID_LEN: usize = ID_PREFIX.len() + 16;
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExtensionError {
    Io,
    NotAFolder,
    MissingManifest,
    ManifestTooLarge,
    InvalidManifest(&'static str),
    LinkNotAllowed,
    UnsupportedEntry,
    InvalidName,
    ReservedRootName,
    TooManyFiles,
    TooLarge,
    TooDeep,
    TooManyInstalled,
    NotInstalled,
    OutsideExtensions,
    InvalidRecords,
}

impl std::fmt::Display for ExtensionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let text = match self {
            Self::Io => "The extension files could not be read or copied.",
            Self::NotAFolder => "Choose the folder that contains the extension's manifest.json.",
            Self::MissingManifest => "The folder has no manifest.json file.",
            Self::ManifestTooLarge => "manifest.json is larger than Bowser accepts.",
            Self::InvalidManifest(reason) => reason,
            Self::LinkNotAllowed => "The folder contains a link or junction, which is not allowed.",
            Self::UnsupportedEntry => "The folder contains an entry that is not a file or folder.",
            Self::InvalidName => "The folder contains a file name Bowser does not accept.",
            Self::ReservedRootName => {
                "The folder has a top-level file or folder whose name starts with \"_\" (only _locales is allowed). WebView2 reserves those names."
            }
            Self::TooManyFiles => "The extension has too many files.",
            Self::TooLarge => "The extension is too large.",
            Self::TooDeep => "The extension folders are nested too deeply.",
            Self::TooManyInstalled => "This profile already has the maximum number of extensions.",
            Self::NotInstalled => "That extension is not installed.",
            Self::OutsideExtensions => {
                "Bowser refused to touch a folder outside the Extensions folder."
            }
            Self::InvalidRecords => "The installed extension list is damaged.",
        };
        f.write_str(text)
    }
}

impl std::error::Error for ExtensionError {}

/// The fields Bowser reads from a manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Manifest {
    pub name: String,
    pub version: String,
    pub manifest_version: u8,
    pub permissions: Vec<String>,
    pub host_permissions: Vec<String>,
    /// Every `content_scripts[].matches` pattern, in manifest order.
    pub content_script_matches: Vec<String>,
    /// Complete ASCII canonical static declarations, explicit documented defaults and unknown fields.
    pub content_script_declarations: Vec<String>,
    pub optional_permissions: Vec<String>,
    pub optional_host_permissions: Vec<String>,
}

/// A folder that passed inspection, with the manifest and the size of its contents.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Inspection {
    pub manifest: Manifest,
    pub files: usize,
    pub bytes: u64,
}

/// Parses and validates a `manifest.json`. Only the fields Bowser shows or relies on are checked;
/// other keys are ignored. Input that is too large, too deeply nested, not UTF-8, not strict JSON,
/// or has duplicate keys is rejected.
pub fn parse_manifest(bytes: &[u8]) -> Result<Manifest, ExtensionError> {
    if bytes.len() as u64 > MAX_MANIFEST_BYTES {
        return Err(ExtensionError::ManifestTooLarge);
    }
    let text = std::str::from_utf8(bytes)
        .map_err(|_| ExtensionError::InvalidManifest("manifest.json is not valid UTF-8."))?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let root = json::parse(text).ok_or(ExtensionError::InvalidManifest(
        "manifest.json is not valid JSON.",
    ))?;
    let json::Value::Object(fields) = root else {
        return Err(ExtensionError::InvalidManifest(
            "manifest.json must contain a JSON object.",
        ));
    };
    let manifest_version = match json::get(&fields, "manifest_version") {
        Some(json::Value::Number(token)) if token == "2" => 2,
        Some(json::Value::Number(token)) if token == "3" => 3,
        _ => {
            return Err(ExtensionError::InvalidManifest(
                "manifest_version must be 2 or 3.",
            ));
        }
    };
    let name = match json::get(&fields, "name") {
        Some(json::Value::String(name)) if is_plain_text(name, MAX_NAME_CHARS) => name.clone(),
        _ => {
            return Err(ExtensionError::InvalidManifest(
                "name must be text of 1 to 128 characters.",
            ));
        }
    };
    let version = match json::get(&fields, "version") {
        Some(json::Value::String(version)) if is_valid_version(version) => version.clone(),
        _ => {
            return Err(ExtensionError::InvalidManifest(
                "version must be 1 to 4 dot-separated numbers, each 0 to 65535.",
            ));
        }
    };
    Ok(Manifest {
        name,
        version,
        manifest_version,
        permissions: string_list(&fields, "permissions")?,
        host_permissions: string_list(&fields, "host_permissions")?,
        content_script_matches: content_script_matches(&fields)?,
        content_script_declarations: script_review::declarations(&fields)?,
        optional_permissions: string_list(&fields, "optional_permissions")?,
        optional_host_permissions: string_list(&fields, "optional_host_permissions")?,
    })
}

/// The `matches` patterns of every content script, combined. Each script's list is checked like any
/// other list; the combined list has the same cap.
fn content_script_matches(fields: &[(String, json::Value)]) -> Result<Vec<String>, ExtensionError> {
    let invalid = ExtensionError::InvalidManifest("content_scripts must be a list of objects.");
    match json::get(fields, "content_scripts") {
        None => Ok(Vec::new()),
        Some(json::Value::Array(scripts)) => {
            if scripts.len() > MAX_LIST_LEN {
                return Err(invalid);
            }
            let mut matches = Vec::new();
            for script in scripts {
                let json::Value::Object(script) = script else {
                    return Err(invalid);
                };
                matches.extend(string_list(script, "matches")?);
                if matches.len() > MAX_LIST_LEN {
                    return Err(ExtensionError::InvalidManifest(
                        "content_scripts has too many match patterns.",
                    ));
                }
            }
            Ok(matches)
        }
        Some(_) => Err(invalid),
    }
}

pub(super) fn string_list(
    fields: &[(String, json::Value)],
    key: &'static str,
) -> Result<Vec<String>, ExtensionError> {
    let invalid = ExtensionError::InvalidManifest("permissions must be a list of text values.");
    match json::get(fields, key) {
        None => Ok(Vec::new()),
        Some(json::Value::Array(items)) => {
            if items.len() > MAX_LIST_LEN {
                return Err(invalid);
            }
            items
                .iter()
                .map(|item| match item {
                    json::Value::String(text) if is_plain_text(text, MAX_LIST_ITEM_CHARS) => {
                        Ok(text.clone())
                    }
                    _ => Err(ExtensionError::InvalidManifest(
                        "permissions must be a list of text values.",
                    )),
                })
                .collect()
        }
        Some(_) => Err(invalid),
    }
}

/// Non-blank text of at most `max` characters with no control characters and no invisible format
/// characters. Such text is refused, never cleaned up: the user must be shown what the manifest says.
fn is_plain_text(text: &str, max: usize) -> bool {
    !text.trim().is_empty()
        && text.chars().count() <= max
        && !text.chars().any(|c| c.is_control() || is_invisible_format(c))
}

/// Unicode format characters (category Cf: bidi overrides and isolates, zero-width characters, the
/// soft hyphen, the BOM, tag characters and so on) plus the line and paragraph separators. They draw
/// nothing or reorder what is drawn, so they could disguise a name or a permission in a prompt.
pub(crate) fn is_invisible_format(c: char) -> bool {
    matches!(
        c,
        '\u{00ad}'
            | '\u{0600}'..='\u{0605}'
            | '\u{061c}'
            | '\u{06dd}'
            | '\u{070f}'
            | '\u{0890}'..='\u{0891}'
            | '\u{08e2}'
            | '\u{180e}'
            | '\u{200b}'..='\u{200f}'
            | '\u{2028}'..='\u{202e}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{206f}'
            | '\u{feff}'
            | '\u{fff9}'..='\u{fffb}'
            | '\u{110bd}'
            | '\u{110cd}'
            | '\u{13430}'..='\u{1343f}'
            | '\u{1bca0}'..='\u{1bca3}'
            | '\u{1d173}'..='\u{1d17a}'
            | '\u{e0001}'
            | '\u{e0020}'..='\u{e007f}'
    )
}

/// One to four dot-separated integers, each 0 to 65535, as Chrome requires.
pub(super) fn is_valid_version(version: &str) -> bool {
    let parts: Vec<&str> = version.split('.').collect();
    (1..=4).contains(&parts.len())
        && parts.iter().all(|part| {
            !part.is_empty()
                && part.len() <= 5
                && part.bytes().all(|b| b.is_ascii_digit())
                && part.parse::<u32>().is_ok_and(|value| value <= 65_535)
        })
}

/// `ext-` followed by 16 lowercase hex digits. Anything else is refused before it reaches a path.
pub fn is_valid_id(id: &str) -> bool {
    id.len() == ID_LEN
        && id.starts_with(ID_PREFIX)
        && id.as_bytes()[ID_PREFIX.len()..]
            .iter()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Longest item shown in the summary, and longest run of items on one line. Longer items are cut
/// and the rest of the list is replaced by a count, so a padded manifest cannot push lines out of
/// the dialog.
const MAX_SUMMARY_ITEM_CHARS: usize = 56;
const MAX_SUMMARY_LIST_CHARS: usize = 120;

/// Upper bound on the text of the install confirmation (see [`install_prompt`]).
pub const MAX_PROMPT_CHARS: usize = 2_400;

/// A complete Store permission review must fit the existing 256 KiB trusted snapshot envelope.
/// Reserve room for catalogue/identity/status JSON rather than silently truncating declarations.
/// This is an admission bound, not an increased bridge message allowance.
pub fn store_review_fits(manifest: &Manifest) -> bool {
    const MAX_REVIEW_JSON_BYTES: usize = 180 * 1024;
    let lists = [&manifest.permissions, &manifest.host_permissions, &manifest.content_script_matches,
        &manifest.content_script_declarations, &manifest.optional_permissions, &manifest.optional_host_permissions];
    let bytes = lists.iter().flat_map(|list| list.iter()).try_fold(0usize, |total, value| {
        total.checked_add(crate::chrome_host::protocol::json_string(value).len() + 1)
    });
    bytes.is_some_and(|bytes| bytes <= MAX_REVIEW_JSON_BYTES)
}

/// Human-readable summary for the install confirmation. Counts come first, then a flag for access to
/// every website, then site access and content-script pages, then permissions. Each list is capped,
/// with the real count stated, so nothing can be padded out of view.
pub fn permission_summary(manifest: &Manifest) -> String {
    let count = |items: &[String], one: &str, many: &str| {
        format!("{} {}", items.len(), if items.len() == 1 { one } else { many })
    };
    let mut lines = vec![
        format!("Manifest version {}.", manifest.manifest_version),
        format!(
            "Declared: {}, {}, {}, {}, {}.",
            count(&manifest.permissions, "permission", "permissions"),
            count(&manifest.host_permissions, "site access", "site access"),
            count(
                &manifest.content_script_matches,
                "content-script match",
                "content-script matches"
            ),
            count(
                &manifest.optional_permissions,
                "optional permission",
                "optional permissions"
            ),
            count(
                &manifest.optional_host_permissions,
                "optional site access",
                "optional site access"
            ),
        ),
    ];
    let broad = |lists: &[&[String]]| {
        lists
            .iter()
            .any(|list| list.iter().any(|item| is_broad_pattern(item)))
    };
    if broad(&[
        &manifest.permissions,
        &manifest.host_permissions,
        &manifest.content_script_matches,
    ]) {
        lines.push("Every website: yes".to_owned());
    } else if broad(&[
        &manifest.optional_permissions,
        &manifest.optional_host_permissions,
    ]) {
        lines.push("Every website (optional): yes".to_owned());
    }
    for (label, items) in [
        ("Site access", &manifest.host_permissions),
        ("Content scripts run on", &manifest.content_script_matches),
        ("Permissions", &manifest.permissions),
        ("Optional site access", &manifest.optional_host_permissions),
        ("Optional permissions", &manifest.optional_permissions),
    ] {
        lines.push(format!("{label}: {}", capped_list(items)));
    }
    lines.join("\n")
}

/// The whole install confirmation: what is being installed, the capped permission summary, and what
/// Bowser does and does not do about it. WebView2 is not documented to limit an extension to less
/// than its manifest declares, so the dialog assumes it has everything it declares; Bowser cannot
/// narrow it afterwards, so the answer is all or nothing.
pub fn install_prompt(manifest: &Manifest) -> String {
    format!(
        "Install \"{}\" version {}?\n\n{}\n\nAssume an extension that is on has everything it declares. Bowser shows these but cannot narrow them. Only install extensions you trust. An extension can read and change the pages it has access to.",
        manifest.name,
        manifest.version,
        permission_summary(manifest)
    )
}

/// `<all_urls>`, or any `*`, `http` or `https` pattern whose host is exactly `*`.
fn is_broad_pattern(pattern: &str) -> bool {
    if pattern == "<all_urls>" {
        return true;
    }
    let Some((scheme, rest)) = pattern.split_once("://") else {
        return false;
    };
    matches!(scheme, "*" | "http" | "https") && rest.split('/').next() == Some("*")
}

/// The first items that fit on one line, each cut to a fixed length, then how many were left out.
fn capped_list(items: &[String]) -> String {
    if items.is_empty() {
        return "none".to_owned();
    }
    let mut shown = String::new();
    let mut used = 0;
    let mut listed = 0;
    for item in items {
        let text = if item.chars().count() > MAX_SUMMARY_ITEM_CHARS {
            let cut: String = item.chars().take(MAX_SUMMARY_ITEM_CHARS).collect();
            format!("{cut}...")
        } else {
            item.clone()
        };
        let width = text.chars().count() + if listed == 0 { 0 } else { 2 };
        if listed > 0 && used + width > MAX_SUMMARY_LIST_CHARS {
            break;
        }
        if listed > 0 {
            shown.push_str(", ");
        }
        shown.push_str(&text);
        used += width;
        listed += 1;
    }
    let left_out = items.len() - listed;
    if left_out > 0 {
        shown.push_str(&format!(", and {left_out} more"));
    }
    shown
}

/// Whether the manifest's required site access, permissions or content scripts cover every website.
pub fn reaches_every_site(manifest: &Manifest) -> bool {
    [
        &manifest.permissions,
        &manifest.host_permissions,
        &manifest.content_script_matches,
    ]
    .iter()
    .any(|list| list.iter().any(|item| is_broad_pattern(item)))
}


/// Which page of an extension Bowser may host itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageKind {
    Popup,
    Options,
}

/// The raw page path a manifest declares, unvalidated. Popup: `action.default_popup`. Options:
/// `options_ui.page`, else `options_page`.
pub fn declared_page(manifest: &[u8], kind: PageKind) -> Option<String> {
    if manifest.len() as u64 > MAX_MANIFEST_BYTES {
        return None;
    }
    let text = std::str::from_utf8(manifest).ok()?;
    let json::Value::Object(fields) = json::parse(text.strip_prefix('\u{feff}').unwrap_or(text))?
    else {
        return None;
    };
    let text_member = |value: Option<&json::Value>, key: &str| match value {
        Some(json::Value::Object(inner)) => match json::get(inner, key) {
            Some(json::Value::String(text)) => Some(text.clone()),
            _ => None,
        },
        _ => None,
    };
    let text_field = |key: &str| match json::get(&fields, key) {
        Some(json::Value::String(text)) => Some(text.clone()),
        _ => None,
    };
    match kind {
        PageKind::Popup => text_member(json::get(&fields, "action"), "default_popup"),
        PageKind::Options => text_member(json::get(&fields, "options_ui"), "page")
            .or_else(|| text_field("options_page")),
    }
}

pub(super) const MAX_PAGE_PATH_CHARS: usize = 256;

/// A plain relative path: `/`-separated segments of ASCII letters, digits, `.`, `_` and `-`. That
/// leaves no scheme, drive, backslash, query, fragment, percent escape or `.`/`..` segment to
/// interpret, so the path means the same thing in a URL and on disk.
pub(super) fn is_plain_page_path(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= MAX_PAGE_PATH_CHARS
        && path.split('/').all(|segment| {
            !segment.is_empty()
                && segment != "."
                && segment != ".."
                && !segment.ends_with('.')
                && segment
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        })
}
