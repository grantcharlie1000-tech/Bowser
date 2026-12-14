//! Day grouping, display strings and selection state shared by the history views.
use crate::productivity::HistoryEntry;

/// Gap, in local seconds, that Today's bucket and the clear ranges are measured from.
const DAY: u64 = 86_400;

/// One history entry, shaped for display. `index` is its position in [`Model::lines`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Line {
    pub timestamp: u64,
    pub url: String,
    pub title: String,
    pub host: String,
    /// `HH:MM` in local time.
    pub clock: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Row {
    /// Day heading with its entry count: `Today`, `Yesterday` or a `YYYY-MM-DD` date.
    Header { label: String, count: usize },
    /// Index into [`Model::lines`].
    Entry(usize),
}

/// How far back a clear reaches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Range {
    LastHour,
    Today,
    All,
}

impl Range {
    #[cfg(windows)]
    pub(crate) const ALL: [Range; 3] = [Range::LastHour, Range::Today, Range::All];

    #[cfg(windows)]
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::LastHour => "Last hour",
            Self::Today => "Today",
            Self::All => "All time",
        }
    }

    /// Inclusive `(start, end)` Unix seconds the range covers, or `None` for everything.
    pub(crate) fn bounds(self, now: u64, offset_secs: i64) -> Option<(u64, u64)> {
        match self {
            Self::LastHour => Some((now.saturating_sub(3600), now)),
            Self::Today => Some((start_of_local_day(now, offset_secs), u64::MAX)),
            Self::All => None,
        }
    }
}

/// The first second of the local day containing `now`, in Unix seconds.
pub(crate) fn start_of_local_day(now: u64, offset_secs: i64) -> u64 {
    let local = (now as i64 + offset_secs).max(0) as u64;
    let midnight_local = local / DAY * DAY;
    (midnight_local as i64 - offset_secs).max(0) as u64
}

/// What the window must do. The model never touches the history file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Action {
    #[cfg(windows)]
    Nothing,
    Redraw,
    Open {
        url: String,
        new_tab: bool,
    },
    /// Remove every visit to one page, by URL. History keeps no per-visit id, so this is the finest
    /// removal it supports.
    RemoveEntry {
        url: String,
    },
    /// Remove every visit to a site, by host. The window confirms first.
    RemoveSite {
        host: String,
    },
    /// Clear one of the native panel's named time ranges after confirmation.
    ClearRange(Range),
    Dismiss,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Model {
    pub query: String,
    pub lines: Vec<Line>,
    pub rows: Vec<Row>,
    /// Selected entry, as an index into `lines`.
    pub selected: Option<usize>,
    /// Row under the pointer, for the remove button.
    pub hover: Option<usize>,
    pub scroll: i32,
}

/// Entries shown when there is no query, so the list stays responsive.
pub(crate) const LIMIT: usize = 500;

/// Builds the view from the entries the window fetched (`search_history` with the current query).
/// Day buckets use local time: `offset_secs` shifts each timestamp before grouping, so a visit
/// at 23:30 local is filed under the local day it happened on.
pub(crate) fn build_lines(entries: &[HistoryEntry], offset_secs: i64) -> Vec<Line> {
    let mut lines: Vec<Line> = entries
        .iter()
        .map(|(timestamp, url, title)| Line {
            timestamp: *timestamp,
            url: url.clone(),
            title: title.clone(),
            host: host_label(url),
            clock: clock_label(*timestamp, offset_secs),
        })
        .collect();
    lines.sort_by_key(|l| std::cmp::Reverse(l.timestamp));
    lines
}

/// Day-grouped rows. Each line appears once, under the local day of its timestamp. Days run newest
/// first and so do the lines inside them. `Line` order is kept, so line index and display order
/// agree.
pub(crate) fn group_rows(lines: &[Line], now: u64, offset_secs: i64) -> Vec<Row> {
    let today = days_of(now, offset_secs);
    let mut rows = Vec::with_capacity(lines.len() + 8);
    let mut current: Option<(i64, usize)> = None;
    for (index, line) in lines.iter().enumerate() {
        let day = days_of(line.timestamp, offset_secs);
        match current {
            Some((open_day, header)) if open_day == day => {
                if let Row::Header { count, .. } = &mut rows[header] {
                    *count += 1;
                }
            }
            _ => {
                rows.push(Row::Header {
                    label: day_label(day, today),
                    count: 1,
                });
                current = Some((day, rows.len() - 1));
            }
        }
        rows.push(Row::Entry(index));
    }
    rows
}

fn days_of(timestamp: u64, offset_secs: i64) -> i64 {
    shift_to_local(timestamp, offset_secs) as i64 / DAY as i64
}

fn day_label(day: i64, today: i64) -> String {
    match today - day {
        0 => "Today".into(),
        1 => "Yesterday".into(),
        _ => civil_date(day),
    }
}

/// `YYYY-MM-DD` for a count of days since 1970-01-01.
pub(crate) fn civil_date(days: i64) -> String {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

impl Model {
    pub(crate) fn rebuild(&mut self, entries: &[HistoryEntry], now: u64, offset_secs: i64) {
        self.lines = build_lines(entries, offset_secs);
        self.rows = group_rows(&self.lines, now, offset_secs);
        self.hover = None;
        if self.selected.is_some_and(|i| i >= self.lines.len()) {
            self.selected = None;
        }
    }

    pub(crate) fn set_query(&mut self, query: &str) {
        self.query = query.to_owned();
        self.scroll = 0;
    }
}

pub(crate) fn host_label(url: &str) -> String {
    url::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_ascii_lowercase))
        .map(|h| h.strip_prefix("www.").unwrap_or(&h).to_owned())
        .unwrap_or_default()
}

pub(crate) fn clock_label(timestamp: u64, offset_secs: i64) -> String {
    let local = (timestamp as i64 + offset_secs).max(0);
    let secs_of_day = local.rem_euclid(86400);
    format!("{:02}:{:02}", secs_of_day / 3600, secs_of_day % 3600 / 60)
}

pub(crate) fn shift_to_local(timestamp: u64, offset_secs: i64) -> u64 {
    (timestamp as i64 + offset_secs).max(0) as u64
}
