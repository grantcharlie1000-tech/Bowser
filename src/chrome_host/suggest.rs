//! Compose suggestion rows and their actions for the HTML toolbar on both platforms.
use crate::{
    chrome_host::protocol::SuggestItem,
    omnibox::{Completion, History, SuggestKind, SuggestSource, Suggestion},
    tabs::TabId,
};
use url::Url;

/// What picking a row does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Target {
    /// Go to this address (the same path as typing it and pressing Enter).
    Navigate(String),
    /// Search for this text (the same path as typing it and pressing Enter).
    Search(String),
    /// Switch to an open tab.
    Tab(TabId),
    /// Put this text in the address field (a calculator answer).
    Fill(String),
    /// Search for this text with the engine of this id (a row of the search field's drop-down).
    EngineSearch { engine: String, query: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Row {
    pub item: SuggestItem,
    pub target: Target,
    /// Address used to find a favicon among the open tabs; empty for a search row.
    pub fav_url: String,
}

/// An open tab offered to the dropdown: id, full address and title.
pub(crate) type TabSource = (TabId, String, String);

fn to_row(row: Suggestion, tabs: &[TabSource]) -> Option<Row> {
    let target = match (row.kind, row.tab) {
        (SuggestKind::Tab, Some(index)) => Target::Tab(tabs.get(index)?.0),
        (SuggestKind::Search, _) => Target::Search(row.target.clone()),
        (SuggestKind::Calc, _) => Target::Fill(row.target.clone()),
        _ => Target::Navigate(row.target.clone()),
    };
    let fav_url = if matches!(row.kind, SuggestKind::Search | SuggestKind::Calc) {
        String::new()
    } else {
        row.target.clone()
    };
    Some(Row {
        item: SuggestItem {
            kind: row.kind.wire().to_owned(),
            text: row.text,
            title: row.title,
            url: row.url,
            png: None,
            badge: false,
        },
        target,
        fav_url,
    })
}

/// The open tab whose address has the same host as `url`, for borrowing its favicon.
pub(crate) fn tab_with_host(tabs: &[TabSource], url: &str) -> Option<TabId> {
    let host = Url::parse(url).ok()?.host_str()?.to_ascii_lowercase();
    tabs.iter()
        .find(|(_, tab_url, _)| {
            Url::parse(tab_url)
                .ok()
                .and_then(|u| u.host_str().map(str::to_ascii_lowercase))
                .as_deref()
                == Some(host.as_str())
        })
        .map(|(id, _, _)| *id)
}

// ----- address bar options -----

/// What the address options and the engine list add to the rows.
pub(crate) struct Env<'a> {
    pub settings: &'a crate::address_settings::AddressSettings,
    pub engines: &'a crate::search_engines::EngineStore,
    pub typed_history: &'a crate::address_suggest::TypedHistory,
    /// Suggestions an engine answered for the current query: the nickname's engine after a nickname,
    /// else the default engine for plain typing with "Search suggestions" on.
    pub engine_suggestions: &'a [String],
    pub private: bool,
}

/// Rows for `typed` under the address options: the enabled sources in their order, scoped
/// nicknames, engine nicknames and the calculator. `tabs` must not hold the active tab. Pure.
pub(crate) fn rows_for(
    history: &History,
    completion: Option<&Completion>,
    typed: &str,
    typed_url: Option<&Url>,
    tabs: &[TabSource],
    marks: &[Mark],
    env: &Env<'_>,
) -> Vec<Row> {
    let tab_sources: Vec<SuggestSource<'_>> = tabs
        .iter()
        .map(|(_, url, title)| SuggestSource { url, title })
        .collect();
    let mark_sources: Vec<crate::address_suggest::MarkSource<'_>> = marks
        .iter()
        .map(
            |(url, title, nickname)| crate::address_suggest::MarkSource {
                url,
                title,
                nickname,
            },
        )
        .collect();
    let ctx = crate::address_suggest::Context {
        typed,
        completion,
        typed_url,
        history,
        bookmarks: &mark_sources,
        tabs: &tab_sources,
        typed_history: env.typed_history,
        engines: env.engines,
        settings: env.settings,
        engine_suggestions: env.engine_suggestions,
        private: env.private,
    };
    let mut rows: Vec<Row> = crate::address_suggest::compose(&ctx)
        .into_iter()
        .filter_map(|row| to_row(row, tabs))
        .collect();
    if env.settings.always_badge {
        // The default row is what Enter does; every other row names its kind.
        for row in rows.iter_mut().skip(1) {
            row.item.badge = true;
        }
    }
    rows
}

/// Rows of the typed-history list (an empty field was focused, or the history button pressed).
pub(crate) fn typed_rows(
    history: &crate::address_suggest::TypedHistory,
    settings: &crate::address_settings::AddressSettings,
) -> Vec<Row> {
    crate::address_suggest::typed_rows(history, settings)
        .into_iter()
        .filter_map(|row| to_row(row, &[]))
        .map(|mut row| {
            row.item.badge = settings.always_badge;
            row
        })
        .collect()
}

/// A bookmarked page as (address, title, nickname).
pub(crate) type Mark = (String, String, String);

#[cfg(test)]
mod tests {
    use super::*;
    fn rows_with_defaults(
        history: &History,
        completion: Option<&Completion>,
        typed: &str,
        typed_url: Option<&Url>,
        tabs: &[TabSource],
        marks: &[Mark],
    ) -> Vec<Row> {
        let settings = crate::address_settings::AddressSettings::default();
        let engines = crate::search_engines::EngineStore::default();
        let typed_history = crate::address_suggest::TypedHistory::default();
        let env = Env {
            settings: &settings,
            engines: &engines,
            typed_history: &typed_history,
            engine_suggestions: &[],
            private: false,
        };
        rows_for(history, completion, typed, typed_url, tabs, marks, &env)
    }

    fn history(entries: &[(&str, &str)]) -> History {
        let mut history = History::default();
        for (url, title) in entries {
            history.record(url, title);
        }
        history
    }

    #[test]
    fn rows_start_with_the_default_row_and_map_tabs_to_switch_targets() {
        let history = history(&[("https://docs.example.com/guide", "Guide")]);
        let tabs = vec![(
            TabId(7),
            "https://docs.example.com/guide".to_owned(),
            "Guide".to_owned(),
        )];
        let marks = vec![("https://example.org/".to_owned(), "Example".to_owned())];
        let marks: Vec<Mark> = marks
            .into_iter()
            .map(|(url, title)| (url, title, String::new()))
            .collect();
        let rows = rows_with_defaults(&history, None, "exa", None, &tabs, &marks);
        assert_eq!(rows[0].item.kind, "search");
        assert_eq!(rows[0].target, Target::Search("exa".into()));
        assert!(rows[0].fav_url.is_empty());
        assert!(
            rows.iter()
                .any(|r| r.target == Target::Tab(TabId(7)) && r.item.kind == "tab")
        );
        assert!(
            rows.iter().any(|r| r.item.kind == "bm"
                && r.target == Target::Navigate("https://example.org/".into()))
        );
        // The tab page is not repeated as a history row.
        assert_eq!(
            rows.iter()
                .filter(|r| r.item.url.contains("docs.example.com"))
                .count(),
            1
        );
    }

    #[test]
    fn a_typed_address_is_the_default_row_and_hosts_find_their_tab() {
        let url = Url::parse("https://example.com/").unwrap();
        let rows = rows_with_defaults(
            &History::default(),
            None,
            "example.com",
            Some(&url),
            &[],
            &[],
        );
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].item.kind, "url");
        assert_eq!(
            rows[0].target,
            Target::Navigate("https://example.com/".into())
        );
        let tabs = vec![(
            TabId(3),
            "https://www.example.com/a".to_owned(),
            String::new(),
        )];
        assert_eq!(
            tab_with_host(&tabs, "https://www.example.com/b"),
            Some(TabId(3))
        );
        assert_eq!(tab_with_host(&tabs, "https://other.test/"), None);
    }
}
