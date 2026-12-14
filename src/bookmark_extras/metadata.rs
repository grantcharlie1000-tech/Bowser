//! Metadata used when bookmarking the current page.

pub(crate) const SCRIPT: &str = "(()=>{const m=n=>{const e=document.querySelector(n);return e?String(e.getAttribute('content')||'').trim():''};return JSON.stringify({t:(m('meta[property=\"og:title\"]')||m('meta[name=\"twitter:title\"]')||'').slice(0,200),d:(m('meta[name=\"description\"]')||m('meta[property=\"og:description\"]')).slice(0,400)})})()";

/// --- wave-1 fixes --- whether a tab title says nothing of its own: empty, too short, the address
/// (with or without its scheme, `www.` or a trailing slash), the host, or a placeholder such as
/// "New tab" or "Loading…" that a page without a title of its own shows.
fn placeholder_title(title: &str, url: &str) -> bool {
    let title = title.trim();
    if title.chars().count() < 3 || title.starts_with("http") {
        return true;
    }
    let lower = title.to_lowercase();
    if [
        "new tab",
        "untitled",
        "loading",
        "loading…",
        "loading...",
        "about:blank",
    ]
    .contains(&lower.as_str())
    {
        return true;
    }
    let bare = |text: &str| {
        let text = text.trim().trim_end_matches('/').to_lowercase();
        let text = text
            .strip_prefix("https://")
            .or_else(|| text.strip_prefix("http://"))
            .map(str::to_owned)
            .unwrap_or(text);
        text.strip_prefix("www.").map(str::to_owned).unwrap_or(text)
    };
    let (title, address) = (bare(title), bare(url));
    let host = address
        .split(['/', '?', '#'])
        .next()
        .unwrap_or_default()
        .to_owned();
    title == address || title == host
}

/// The title a bookmark of `url` is saved with: the name the user gave the tab, when they gave one;
/// else the tab's own title unless it is only the address or a placeholder; else the title the page
/// declares (`og:title`); else the tab's title as it is.
pub(crate) fn bookmark_title(
    user_name: Option<&str>,
    tab_title: &str,
    meta_title: &str,
    url: &str,
) -> String {
    if let Some(name) = user_name.map(str::trim).filter(|name| !name.is_empty()) {
        return name.to_owned();
    }
    let (tab, meta) = (tab_title.trim(), meta_title.trim());
    if meta.is_empty() || !placeholder_title(tab, url) {
        return tab.to_owned();
    }
    meta.to_owned()
}

/// `ExecuteScript` answers a JSON string that holds JSON: the two-field object, read strictly.
pub(crate) fn parse_metadata(raw: &str) -> Option<(String, String)> {
    let outer = crate::translate::json::parse(raw)?;
    let inner = crate::translate::json::parse(outer.as_str()?)?;
    let clean = |text: &str| {
        text.chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect::<String>()
            .trim()
            .to_owned()
    };
    let title = clean(inner.get("t")?.as_str()?);
    let description = clean(inner.get("d")?.as_str()?);
    (!(title.is_empty() && description.is_empty())).then_some((title, description))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_metadata_is_read_from_the_double_encoded_answer() {
        let raw = r#""{\"t\":\"Rust\",\"d\":\"A language\\nempowering everyone\"}""#;
        assert_eq!(
            parse_metadata(raw),
            Some((
                "Rust".to_owned(),
                "A language empowering everyone".to_owned()
            ))
        );
        assert_eq!(
            parse_metadata(r#""{\"t\":\"\",\"d\":\"\"}""#),
            None,
            "nothing declared"
        );
        for bad in ["null", "{}", "\"x\"", r#""{\"t\":1,\"d\":2}""#, ""] {
            assert_eq!(parse_metadata(bad), None, "{bad}");
        }
    }

    #[test]
    fn the_page_s_own_title_replaces_a_missing_or_address_like_tab_title() {
        // --- wave-1 fixes --- the address without its scheme, the host and placeholders count as no title;
        // a name the user typed for the tab always wins.
        let url = "https://www.example.com/docs/";
        assert_eq!(
            bookmark_title(None, "example.com/docs", "Docs", url),
            "Docs"
        );
        assert_eq!(bookmark_title(None, "www.example.com", "Docs", url), "Docs");
        assert_eq!(bookmark_title(None, "New tab", "Docs", url), "Docs");
        assert_eq!(
            bookmark_title(None, "Example Docs", "Docs", url),
            "Example Docs",
            "a real tab title stays"
        );
        assert_eq!(
            bookmark_title(Some("My docs"), "example.com/docs", "Docs", url),
            "My docs"
        );
        assert_eq!(
            bookmark_title(Some("  "), "example.com/docs", "Docs", url),
            "Docs",
            "an empty name is no name"
        );
        assert_eq!(
            bookmark_title(None, "example.com/docs", "", url),
            "example.com/docs",
            "nothing better: as it is"
        );
        assert_eq!(
            bookmark_title(None, "https://x.example/a", "Real title", ""),
            "Real title"
        );
        assert_eq!(bookmark_title(None, "", "Real title", ""), "Real title");
        assert_eq!(bookmark_title(None, "Tab title", "Other", ""), "Tab title");
        assert_eq!(bookmark_title(None, "Tab title", "", ""), "Tab title");
        assert_eq!(bookmark_title(None, "", "", ""), "");
    }
}
