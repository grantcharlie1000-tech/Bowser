//! Bridge protocol between the HTML chrome page and the Rust host (see docs/html-chrome-protocol.md).
//!
//! Pure and dependency-free. `parse_command` accepts exactly one flat JSON object whose values are
//! strings, plain integers or booleans, and rejects everything else. The `ViewState` and `*_json`
//! helpers build the messages Rust posts to the page; every string is escaped so a value cannot
//! break out of its JSON literal, and theme colours are checked before they are emitted.

use std::{fmt, time::{Duration, Instant}};
use super::handshake::{ChromeView, DocumentToken, Revision, StateIdentity};

/// Largest raw message accepted from the page, in bytes. Room for the settings page's `save`
/// ([`MAX_SETTINGS_SAVE_CHARS`]) once JSON-escaped; every field keeps its own, smaller cap.
pub const MAX_RAW_BYTES: usize = 64 * 1024;
/// Longest text field accepted from the page, in characters.
pub const MAX_TEXT_CHARS: usize = 4096;
/// Longest `text` of the settings page's `{t:"set",a:"save"}` only: every profile setting at once,
/// with the allow list (`settings::MAX_BLOCKER_ALLOW_BYTES`), the homepage and eight startup pages at
/// their caps (`chrome_host::settings::MAX_SAVE_TEXT`, the page's `MAX_SETTINGS_SAVE`).
pub const MAX_SETTINGS_SAVE_CHARS: usize = 48 * 1024;
/// Longest name a composer page may submit (the page limits names to 40; Rust checks again).
pub const MAX_COMPOSER_NAME_CHARS: usize = 128;
/// Most keys one page message may carry (`v` and `t` included). The largest message type uses four
/// more; a seventh key is rejected before its duplicate check runs.
pub const MAX_FIELDS: usize = 6;
/// Most tabs in one `tabs` message. The active tab is always among them.
pub const MAX_TABS: usize = 512;
/// Largest favicon side, in pixels, read from the PNG header.
pub const MAX_FAVICON_DIMENSION: u32 = 256;
/// Sustained page messages per second accepted by one host, and the burst it may send at once.
pub const MESSAGE_RATE_PER_SEC: u32 = 120;
pub const MESSAGE_BURST: u32 = 60;
/// Least time between two menu, caption or drag commands from one host.
pub const POPUP_COMMAND_INTERVAL: Duration = Duration::from_millis(250);
/// Largest choice an `act` message may carry (a segmented control has at most this many + 1 options).
pub const MAX_ACT_CHOICE: u8 = 7;
/// Largest `dlact.n`: 0-7 and 11 act on an entry, 8-10 on the list (`downloads::Action::from_code`).
pub const MAX_DLACT: u8 = 11;
/// Theme keys Rust may send to the page. Anything else is dropped.
pub const THEME_TOKENS: [&str; 10] = [
    "bg",
    "fill",
    "border",
    "focusBorder",
    "text",
    "placeholder",
    "completion",
    "selection",
    "hover",
    "progress",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NavAction {
    Back,
    Forward,
    Reload,
    Stop,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenTarget {
    Menu,
    Site,
    NewTab,
    /// Toggles split view, the same action as the Ctrl+Shift+\ shortcut.
    Split,
    /// The toolbar's zoom chip: back to 100% for the active page, the same as Ctrl+0.
    ZoomReset,
    /// Toggles reader view for the active page, the same action as Ctrl+Alt+R.
    Reader,
    /// Translates the active page with Google Translate, or shows its original (`crate::translate`).
    Translate,
    /// The address bar's feed button: the Feeds panel, at the feeds this page offers (docs/feeds.md).
    Feeds,
}

// --- toolbars and feeds (thread T13) ---
/// Which bar a command button was pressed on (the rail's buttons come as `tool:<n>` rail keys).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolBar {
    Address,
    Tabs,
}

/// A command button on a bar: the item id (`cmd:new-tab`, `chain:2`), the name it shows and its place in
/// the bar's list (what a press sends back).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ToolButton {
    pub item: String,
    pub label: String,
    pub index: u8,
    /// The icon the button shows, when Rust names it (`toolbar_prefs::command_glyph`); sent as `g`. Without
    /// one the page picks the command's glyph itself.
    pub glyph: Option<&'static str>,
}

/// How the toolbar page lays out its buttons (`crate::toolbar_prefs`, docs/toolbars.md). `items` is
/// the address bar's list in order; `None` (a state for another view) leaves it out.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BarItems {
    pub items: Option<String>,
    /// The command buttons among `items`, with their names.
    pub tools: Vec<ToolButton>,
    /// CSS px the right end's always-there buttons take from the address field.
    pub extra: u32,
    /// How many feeds the page in front offers (`0` hides the feed button).
    pub feeds: u32,
}

/// Longest address-bar list sent with the toolbar state (`ui/src/protocol.ts` checks the same).
pub const MAX_BAR_ITEMS_CHARS: usize = MAX_TEXT_CHARS;
/// Most CSS px the always-there buttons may take: one 28 px slot per item a bar can hold.
pub const MAX_BAR_EXTRA: u32 = (crate::toolbar_prefs::MAX_ITEMS as u32) * 28;

/// Longest item id and button name accepted or sent.
pub const MAX_TOOL_ITEM_CHARS: usize = 64;
pub const MAX_TOOL_LABEL_CHARS: usize = 60;

fn tool_item_ok(item: &str) -> bool {
    !item.is_empty() && item.chars().count() <= MAX_TOOL_ITEM_CHARS && item.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b':'))
}

/// An icon name the page can look up: lowercase words joined by hyphens, as in `ui/src/icons.gen.ts`.
pub fn glyph_ok(glyph: &str) -> bool {
    !glyph.is_empty() && glyph.len() <= 32 && glyph.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// `[{"k":item,"l":label,"i":index,"g":glyph?},...]`.
fn tools_json(tools: &[ToolButton]) -> String {
    let mut out = String::from("[");
    for (index, tool) in tools.iter().take(crate::toolbar_prefs::MAX_ITEMS).enumerate() {
        if index > 0 {
            out.push(',');
        }
        out.push_str(&format!(
            "{{\"k\":{},\"l\":{},\"i\":{}",
            json_string(truncate_utf16(&tool.item, MAX_TOOL_ITEM_CHARS)),
            json_string(truncate_utf16(&tool.label, MAX_TOOL_LABEL_CHARS)),
            tool.index
        ));
        if let Some(glyph) = tool.glyph.filter(|glyph| glyph_ok(glyph)) {
            out.push_str(&format!(",\"g\":{}", json_string(glyph)));
        }
        out.push('}');
    }
    out.push(']');
    out
}

#[cfg(test)]
mod tool_glyph_tests {
    use super::*;

    #[test]
    fn a_command_button_carries_the_icon_rust_names_and_only_a_well_formed_one() {
        let tool = |glyph| ToolButton { item: "cmd:x".to_owned(), label: "X".to_owned(), index: 3, glyph };
        assert_eq!(tools_json(&[tool(None)]), r#"[{"k":"cmd:x","l":"X","i":3}]"#, "no icon named: the page picks one");
        assert_eq!(tools_json(&[tool(Some("key"))]), r#"[{"k":"cmd:x","l":"X","i":3,"g":"key"}]"#);
        assert_eq!(tools_json(&[tool(Some("Bad Name"))]), r#"[{"k":"cmd:x","l":"X","i":3}]"#, "a malformed name is never sent");
        let options = StripOptions { tools: vec![tool(Some("key"))], ..StripOptions::default() };
        assert!(tabopts_json(&options).contains(r#""tools":[{"k":"cmd:x","l":"X","i":3,"g":"key"}]"#));
    }
}
// --- end toolbars and feeds ---

#[cfg(test)]
mod restoration_protocol_tests {
    use super::*;
    #[test]
    fn chrome_restoration_wire_requires_exact_typed_identity() {
        let doc = "0123456789abcdef0123456789abcdef";
        for view in ["toolbar", "tabs", "rail"] {
            let raw = format!(r#"{{"v":1,"t":"chromeApplied","view":"{view}","doc":"{doc}","rev":1}}"#);
            assert!(matches!(parse_command(&raw), Ok(Command::ChromeApplied(_))));
            for invalid in [raw.replace("\"rev\":1", "\"rev\":0"), raw.replace("\"rev\":1", "\"rev\":4294967296"), raw.replace(doc, "ABCDEF"), raw.replace(view, "settings"), raw.replace("\"rev\":1", "\"rev\":1,\"extra\":true")] {
                assert!(parse_command(&invalid).is_err(), "{invalid}");
            }
        }
        let action = |text: &str| format!(r#"{{"v":1,"t":"chromeAction","view":"toolbar","doc":"{doc}","text":{}}}"#, json_string(text));
        let submit = r#"{"v":1,"t":"submit","text":"https://example.test/"}"#;
        assert!(matches!(parse_command(&action(submit)), Ok(Command::ChromeAction { command, .. }) if matches!(*command, Command::Submit(_))));
        assert!(parse_command(&action(&action(submit))).is_err(), "envelopes never recurse");
        assert!(parse_command(&action(r#"{"v":1,"t":"chromeReady","view":"toolbar","doc":"0123456789abcdef0123456789abcdef"}"#)).is_err());
        assert_eq!(parse_command(r#"{"v":1,"t":"ready"}"#), Ok(Command::Ready), "nonpersistent views keep their existing protocol");
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptionAction {
    ToggleMaximize,
    SystemMenu,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TabAction {
    Select,
    Close,
    /// Rust shows the native tab context menu at the cursor.
    Menu,
    Pin,
    Mute,
    // --- tab options --- a double click on the tab (the "Double click on a tab" option decides).
    DoubleClick,
    // --- end tab options ---
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GroupAction {
    /// Collapse or expand the group.
    Toggle,
    Menu,
    /// The group's handle was dragged (or moved by the keyboard) as one block: every member moves in
    /// front of tab `before` (a wire id, `0` = the end of the strip), keeping its order and group.
    Move { before: u32 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RailAction {
    /// Left click: what a native click on the button does.
    Click,
    /// Right click: Rust shows the native rail context menu at the cursor.
    Menu,
    /// The pointer rested on a flyout button (History, Bookmarks, Customize, More) for the hover
    /// intent delay while a flyout is open: Rust switches the open flyout to it.
    Hover,
}

/// What an anchored composer creates or edits (`composeopen`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ComposerMode { WorkspaceNew, AppAdd, AppEdit }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PanelType { Panel, History, Bookmarks, Customize, Notes, Settings, Privacy, Rename, HistoryPage, DownloadsPage, StartPage, Address, Sessions, Feeds, Toolbar }

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PanelFields {
    pub a: String,
    pub id: Option<u64>,
    pub parent: Option<u64>,
    pub before: Option<u64>,
    pub n: Option<i32>,
    pub on: Option<bool>,
    pub text: Option<String>,
    pub url: Option<String>,
}

/// The tab list's form, and whether it sits on the far side of the page (a sidebar at the right, or a
/// strip along the bottom), where a tab is dragged left or up onto the page.
/// `rail` is the unpinned vertical strip: icons until the pointer rests on it, then a flyout over the page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// How the tabs view is laid out. `float` (vertical only): the sidebar is the tabs part of a floating
/// card (an auto-hidden Zen column), so the page drops its own island look and lets the card show.
pub enum LayoutMode { Vertical { right: bool, rail: bool, float: bool }, Horizontal { bottom: bool } }
pub fn layout_needs_sync(cached: Option<LayoutMode>, current: LayoutMode) -> bool {
    cached != Some(current)
}
// --- vertical sidebar (lane S) ---
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SideAction { Workspace, NewTab, Collapse, Hover(bool) }
// --- end vertical sidebar ---


/// A rail button key as it travels on the wire. Grammar: `home`, `customize`, `addws`, `addapp`,
/// `bookmarks`, `history`, `menu`, `ws:<digits>` (at most 20 digits, a u64) and `app:<digits>` (at
/// most 10 digits, a u32). Digits are canonical decimal: no sign, and no leading zero unless the
/// number is `0`, so each key has exactly one spelling.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RailKeyWire {
    Home,
    Customize,
    AddWorkspace,
    AddApp,
    Bookmarks,
    History,
    Menu,
    Workspace(u64),
    App(u32),
    /// `tool:<n>`: an extra button of the panel bar (thread T13), `n` its place in `toolbar_panel`.
    Tool(u8),
}

/// Longest rail key on the wire, in bytes.
pub const MAX_RAIL_KEY_CHARS: usize = 24;
/// Most rail items in one `rail` message. Items past this are not sent.
pub const MAX_RAIL_ITEMS: usize = 128;
/// Longest rail item label, in characters.
pub const MAX_RAIL_LABEL_CHARS: usize = 64;

impl RailKeyWire {
    /// Parses a key of the grammar above. `None` for anything else.
    pub fn parse(raw: &str) -> Option<Self> {
        if raw.len() > MAX_RAIL_KEY_CHARS {
            return None;
        }
        Some(match raw {
            "home" => Self::Home,
            "customize" => Self::Customize,
            "addws" => Self::AddWorkspace,
            "addapp" => Self::AddApp,
            "bookmarks" => Self::Bookmarks,
            "history" => Self::History,
            "menu" => Self::Menu,
            _ => {
                if let Some(digits) = raw.strip_prefix("ws:") {
                    Self::Workspace(canonical_decimal(digits, 20)?)
                } else if let Some(digits) = raw.strip_prefix("app:") {
                    Self::App(u32::try_from(canonical_decimal(digits, 10)?).ok()?)
                } else {
                    let digits = raw.strip_prefix("tool:")?;
                    Self::Tool(u8::try_from(canonical_decimal(digits, 2)?).ok().filter(|n| usize::from(*n) < crate::toolbar_prefs::MAX_ITEMS)?)
                }
            }
        })
    }

    /// The wire spelling of the key. `parse(to_wire())` returns the same key.
    pub fn to_wire(self) -> String {
        match self {
            Self::Home => "home".to_owned(),
            Self::Customize => "customize".to_owned(),
            Self::AddWorkspace => "addws".to_owned(),
            Self::AddApp => "addapp".to_owned(),
            Self::Bookmarks => "bookmarks".to_owned(),
            Self::History => "history".to_owned(),
            Self::Menu => "menu".to_owned(),
            Self::Workspace(id) => format!("ws:{id}"),
            Self::App(id) => format!("app:{id}"),
            Self::Tool(n) => format!("tool:{n}"),
        }
    }
}

/// Digits only, at most `max_len` of them, canonical (no leading zero unless the value is `0`).
fn canonical_decimal(digits: &str, max_len: usize) -> Option<u64> {
    if digits.is_empty() || digits.len() > max_len || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if digits.len() > 1 && digits.starts_with('0') {
        return None;
    }
    digits.parse().ok()
}

/// The cards of a menu that has submenus, in CSS pixels of the popup page. The parent card is the
/// menu itself: Rust anchors it, and the page around it is room for a child card. The child card is
/// the part of an open submenu that shows (only as tall as its own rows, beside the row that opened
/// it); `child_w == 0` when no child card shows. The window is clipped to these cards.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MenuCards {
    pub parent_x: u16,
    pub parent_y: u16,
    pub parent_w: u16,
    pub parent_h: u16,
    pub child_x: u16,
    pub child_y: u16,
    pub child_w: u16,
    pub child_h: u16,
    /// A second child card, opened from the first one (all zero while there is none).
    pub grand_x: u16,
    pub grand_y: u16,
    pub grand_w: u16,
    pub grand_h: u16,
}

/// A validated message from the chrome page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    ChromeAction { view: ChromeView, document: DocumentToken, command: Box<Command> },
    ChromeReady { view: ChromeView, document: DocumentToken },
    ChromeApplied(StateIdentity),
    ChromeFailed(StateIdentity),
    /// Native-only notification; never accepted by the wire parser.
    ChromeNavigating(u64),
    Ready,
    /// Non-action telemetry, accepted only from the toolbar and dropped unless opted in.
    Interaction { event: &'static str, count: u32 },
    Nav(NavAction),
    Edit { seq: u32, text: String },
    Submit(String),
    Escape,
    Focus(bool),
    Open(OpenTarget),
    /// Left mousedown on an empty toolbar area: start a native window move.
    BeginDrag,
    Caption(CaptionAction),
    Tab { action: TabAction, id: u32 },
    /// Drag-reorder drop: move tab `id` before tab `before` (`0` = end of strip).
    TabMove { id: u32, before: u32 },
    // --- tab stacks (T10) ---
    /// The held tab `id` was dropped on tab `onto` after resting over it ("Group tabs by dragging one
    /// onto another"): Rust stacks the two.
    TabStack { id: u32, onto: u32 },
    /// The wheel turned over the rail's workspaces: `d` notches, down positive ("Switch workspaces
    /// by scrolling"; Rust acts only while the option is on).
    RailWheel { d: i32 },
    // --- end tab stacks ---
    // --- tab options ---
    /// The strip's selection after a Ctrl or Shift click, as wire ids in strip order (empty clears it).
    TabSelection { ids: Vec<u32> },
    /// The strip's Closed tabs button: Rust shows the list of closed tabs at the cursor.
    ClosedTabs,
    // --- end tab options ---
    Group { action: GroupAction, key: u32 },
    // --- vertical sidebar (lane S) ---
    Side(SideAction),
    // --- end vertical sidebar ---
    // --- toolbars and feeds (thread T13) ---
    /// A command button of the address bar or the tab bar: Rust checks `item` is at `index` in that bar's
    /// list (what the user put there) before running its command.
    Tool { bar: ToolBar, item: String, index: u8 },
    // --- end toolbars and feeds ---
    /// A click, right click or flyout hover on a rail button. `rect` is the button in rail CSS
    /// pixels (optional for clicks and menus, required for hover); it anchors a flyout.
    Rail { action: RailAction, key: RailKeyWire, rect: Option<HoverRect> },
    /// Drag-reorder drop of a workspace or app: before `before`, or at the end of its section when
    /// `None`. `key` is always a `ws:` or `app:` key.
    RailMove { key: RailKeyWire, before: Option<RailKeyWire> },
    Panel { kind: PanelType, f: PanelFields },
    /// `cards` is set by a menu that has submenus (the parent card, and a child card while one shows).
    /// Absent, the popup is one card and the window is the whole page.
    PopupSize { tok: u32, w: u16, h: u16, cards: Option<MenuCards> },
    PopupPick { tok: u32, id: u32 },
    PopupDismiss { tok: u32 },
    /// An in-place action on an open popup page (a site info toggle): row `id` of the page with
    /// token `tok` set to choice `n`. The popup stays open; Rust validates `id` and `n` against the
    /// page it sent and answers with a refreshed page.
    PopupAct { tok: u32, id: u32, n: u8 },
    /// The toolbar's download button was clicked: `rect` is the button in toolbar CSS pixels, the
    /// bubble's anchor (docs/design/downloads.md). A popup command.
    DownloadsToggle { rect: HoverRect },
    /// The toolbar's extensions button was clicked: `rect` is the button in toolbar CSS pixels, the
    /// anchor of the list of extension popups (docs/extensions.md). A popup command.
    ExtensionsButton { rect: HoverRect },
    /// A row or list action on the open downloads bubble (`tok` is the bubble's): `n` 0..=7 name
    /// entry `id` (>= 1), 8..=10 are list actions with `id` 0. Rust checks the id and the state.
    DownloadsAct { tok: u32, id: u32, n: u8 },
    /// Enter or the confirm row on an open composer page: the name (and, for web apps, the address)
    /// as typed. Rust validates them again and answers with the page, carrying an error or `done`.
    PopupCompose { tok: u32, name: String, url: Option<String> },
    /// A Customize flyout button asks for a composer below-left of `rect` (CSS pixels of the
    /// panel). `id` names the web app of an edit; `name` and `url` prefill a preset.
    ComposerOpen { mode: ComposerMode, id: Option<u32>, name: Option<String>, url: Option<String>, rect: HoverRect },
    // --- hover layer ---
    /// A `data-tip` element was hovered long enough: show `text` under `rect`, a rectangle in CSS
    /// pixels of the sending view's viewport.
    Tip { text: String, rect: HoverRect },
    /// Hide the tooltip: the pointer left its target, or the view scrolled, clicked or typed.
    TipOff,
    /// The pointer is over a tab or a group ball of the tab strip, or over neither.
    Hover(HoverTarget),
    /// An action inside the hover layer's card or island menu, for content token `tok`.
    HoverAct { tok: u32, action: HoverAction },
    // --- end hover layer ---
    // --- omnibox suggest ---
    /// Enter (toolbar) or a click (suggest popup) on row `i` of the list for edit `seq`.
    SuggestPick { seq: u32, i: u8 },
    /// The toolbar moved the keyboard selection to row `i` of the list for edit `seq`.
    SuggestPreview { seq: u32, i: u8 },
    /// The toolbar closed the list (Escape); the typed text stays.
    SuggestEnd,
    // --- end omnibox suggest ---
    // --- split view ---
    /// The split view's empty side (`View::Split`) or a tab dragged out of the strip (`View::Tabs`).
    Split(SplitCommand),
    // --- end split view ---
    /// The native ghost of a held tab (`View::Tabs`, docs/design/tab-drag.md).
    TabDrag(super::tab_drag::TabDragCommand), // --- tab ghost ---
}

// --- split view ---
/// Most rows the empty side lists under "Recently closed"; `reopen` names one by index.
pub const MAX_SPLIT_CLOSED: u32 = 8;
/// Largest drag coordinate accepted from the tab strip, in CSS pixels of that view.
pub const MAX_SPLIT_COORD: i32 = 16_384;

/// One validated split-view command. Tab ids are wire ids (`TabId + 1`); Rust checks every id
/// against the live model before acting.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SplitCommand {
    /// The empty side takes open tab `id`.
    Pick { id: u32 },
    /// The empty side opens recently closed row `n` again.
    Reopen { n: u8 },
    /// The empty side navigates to typed text (Rust normalises it as the omnibox does).
    Go(String),
    /// Close the empty side (its tab), which ends the split.
    Close,
    /// Cut the empty side out of the window (`App::set_split_cut_out`).
    CutOut,
    /// The empty side was clicked: it becomes the focused side.
    Focus,
    /// The private landing's "Close all private tabs" (docs/design/private-tabs.md).
    ClosePrivate,
    /// Tab `id` is being dragged at `x`,`y` (CSS pixels of the tab view, negative left of or above
    /// it; past the strip or sidebar edge towards the page means over the page).
    DragOver { id: u32, x: i32, y: i32 },
    /// Tab `id` was released while the page showed a split drop target.
    Drop { id: u32 },
    /// The drag of tab `id` ended without a split drop.
    DragEnd { id: u32 },
}

/// The `a` of a `split` message, with exactly the fields that action takes.
fn split_command(fields: &[(String, Value)]) -> Result<SplitCommand, ProtocolError> {
    let a = str_field(fields, "a")?;
    let wanted: &[&str] = match a {
        "pick" | "drop" | "end" => &["id"],
        "reopen" => &["n"],
        "go" => &["text"],
        "close" | "cutout" | "focus" | "closeprivate" => &[],
        "over" => &["id", "x", "y"],
        _ => return Err(ProtocolError::InvalidValue("a")),
    };
    for name in ["id", "n", "text", "x", "y"] {
        if field(fields, name).is_some() != wanted.contains(&name) {
            return Err(ProtocolError::UnknownKey(name.to_owned()));
        }
    }
    // Signed: with the sidebar at the right or the strip at the bottom, the page is left of or above the view.
    let coord = |name: &'static str| -> Result<i32, ProtocolError> {
        let value = int_field(fields, name)?;
        if value.unsigned_abs() > MAX_SPLIT_COORD.unsigned_abs() { Err(ProtocolError::InvalidValue(name)) } else { Ok(value) }
    };
    Ok(match a {
        "pick" => SplitCommand::Pick { id: uint_field(fields, "id")? },
        "drop" => SplitCommand::Drop { id: uint_field(fields, "id")? },
        "end" => SplitCommand::DragEnd { id: uint_field(fields, "id")? },
        "reopen" => {
            let n = uint_field(fields, "n")?;
            if n >= MAX_SPLIT_CLOSED { return Err(ProtocolError::InvalidValue("n")); }
            SplitCommand::Reopen { n: n as u8 }
        }
        "go" => {
            let text = text_field(fields)?;
            if text.trim().is_empty() { return Err(ProtocolError::InvalidValue("text")); }
            SplitCommand::Go(text)
        }
        "close" => SplitCommand::Close,
        "cutout" => SplitCommand::CutOut,
        "focus" => SplitCommand::Focus,
        "closeprivate" => SplitCommand::ClosePrivate,
        _ => SplitCommand::DragOver { id: uint_field(fields, "id")?, x: coord("x")?, y: coord("y")? },
    })
}
// --- end split view ---

// --- tab ghost ---
/// `count` comma-separated decimal integers, each at most `max` (packed so a message stays within
/// `MAX_FIELDS`).
fn packed_uints(raw: &str, count: usize, max: u32, name: &'static str) -> Result<Vec<u32>, ProtocolError> {
    let parts: Vec<&str> = raw.split(',').collect();
    if parts.len() != count {
        return Err(ProtocolError::InvalidValue(name));
    }
    parts
        .into_iter()
        .map(|part| {
            if part.is_empty() || part.len() > 5 || !part.bytes().all(|b| b.is_ascii_digit()) {
                return Err(ProtocolError::InvalidValue(name));
            }
            let value: u32 = part.parse().map_err(|_| ProtocolError::InvalidValue(name))?;
            if value > max { Err(ProtocolError::InvalidValue(name)) } else { Ok(value) }
        })
        .collect()
}

/// The `a` of a `tabdrag` message, with exactly the fields that action takes (docs/design/tab-drag.md):
/// `start` packs `r` = "w,h,gx,gy,c" (c 0 or 1), `end` with `m` = "settle" or "drop" packs `p` = "x,y".
fn tab_drag_command(fields: &[(String, Value)]) -> Result<super::tab_drag::TabDragCommand, ProtocolError> {
    use super::tab_drag::{valid_start, GhostEnd, GhostKind, TabDragCommand, MAX_GHOST_COORD, MAX_GHOST_SIDE};
    let a = str_field(fields, "a")?;
    let mode = if a == "end" { Some(str_field(fields, "m")?) } else { None };
    let wanted: &[&str] = match (a, mode) {
        ("start", _) => &["id", "k", "r"],
        ("move", _) => &["id", "f"],
        ("end", Some("settle" | "drop")) => &["id", "m", "p"],
        ("end", Some("none")) => &["id", "m"],
        ("end", _) => return Err(ProtocolError::InvalidValue("m")),
        _ => return Err(ProtocolError::InvalidValue("a")),
    };
    for name in ["id", "k", "r", "f", "m", "p"] {
        if field(fields, name).is_some() != wanted.contains(&name) {
            return Err(ProtocolError::UnknownKey(name.to_owned()));
        }
    }
    let id = uint_field(fields, "id")?;
    if id == 0 {
        return Err(ProtocolError::InvalidValue("id"));
    }
    Ok(match (a, mode) {
        ("start", _) => {
            let kind = match str_field(fields, "k")? {
                "tab" => GhostKind::Tab,
                "row" => GhostKind::Row,
                "tile" => GhostKind::Tile,
                _ => return Err(ProtocolError::InvalidValue("k")),
            };
            let Some(Value::Str(raw)) = field(fields, "r") else { return Err(ProtocolError::WrongType("r")) };
            let r = packed_uints(raw, 5, MAX_GHOST_SIDE, "r")?;
            let (w, h, gx, gy, c) = (r[0], r[1], r[2], r[3], r[4]);
            if !valid_start(w, h, gx, gy) || c > 1 {
                return Err(ProtocolError::InvalidValue("r"));
            }
            TabDragCommand::Start { id, kind, w, h, gx, gy, close: c == 1 }
        }
        ("move", _) => TabDragCommand::Move { id, floating: bool_field(fields, "f")? },
        (_, Some("settle")) => {
            let Some(Value::Str(raw)) = field(fields, "p") else { return Err(ProtocolError::WrongType("p")) };
            let p = packed_uints(raw, 2, MAX_GHOST_COORD, "p")?;
            TabDragCommand::End { id, end: GhostEnd::Settle { x: p[0], y: p[1] } }
        }
        (_, Some("drop")) => {
            let Some(Value::Str(raw)) = field(fields, "p") else { return Err(ProtocolError::WrongType("p")) };
            let p = packed_uints(raw, 2, MAX_GHOST_COORD, "p")?;
            TabDragCommand::End { id, end: GhostEnd::Drop { x: p[0], y: p[1] } }
        }
        _ => TabDragCommand::End { id, end: GhostEnd::None },
    })
}
// --- end tab ghost ---

// --- hover layer ---
/// Largest coordinate or size accepted in a hover rectangle, in CSS pixels.
pub const MAX_HOVER_COORD: u32 = 16_384;
/// Longest tooltip text accepted from a view, in characters.
pub const MAX_TIP_CHARS: usize = 256;
/// Largest member-row index a hover action may name. The card and island menu draw fewer rows.
pub const MAX_HOVER_ROW: u32 = 63;
/// Largest swatch index a hover action may name. Rust checks it against the island's swatch count.
pub const MAX_HOVER_SWATCH: u32 = 31;
/// Number of marker swatches on the tab card (`tab_card::MARKER_COUNT`).
pub const HOVER_MARKERS: u32 = 5;

/// A rectangle in CSS pixels of the sending view's viewport. Each value is at most
/// [`MAX_HOVER_COORD`]; the page clamps negative edges to zero before sending.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HoverRect {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

impl HoverRect {
    /// Parses `"x,y,w,h"`: four canonical decimals (no sign, no leading zeros, no spaces).
    pub fn parse(raw: &str) -> Option<Self> {
        if raw.len() > 23 {
            return None;
        }
        let mut parts = raw.split(',');
        let mut next = || {
            let value = canonical_decimal(parts.next()?, 5)?;
            u32::try_from(value).ok().filter(|v| *v <= MAX_HOVER_COORD)
        };
        let rect = Self { x: next()?, y: next()?, w: next()?, h: next()? };
        if parts.next().is_some() {
            return None;
        }
        Some(rect)
    }
}

/// What the tab strip pointer is over, for the hover card and the island menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HoverTarget {
    /// A tab, by wire id (`TabId + 1`).
    Tab { id: u32, rect: HoverRect },
    /// A group ball, by group wire key.
    Ball { key: u32, rect: HoverRect },
    None,
}

/// A click or edit inside the hover layer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HoverAction {
    /// Card: a marker swatch, `0..HOVER_MARKERS`.
    Marker(u8),
    /// Card: the "+" button, which steps to the next marker.
    NextMarker,
    /// Card or island: a member row, by index into the rows last sent.
    Row(u8),
    /// Island: a colour swatch slot.
    Swatch(u8),
    /// Island: the "Close Tab Island" button.
    CloseIsland,
    /// Island: commit this name (at most `MAX_GROUP_NAME_CHARS` characters).
    Name(String),
    /// Island: the name field was clicked and needs the keyboard.
    Focus,
    /// Escape or Enter in the island menu: close it and give the keyboard back.
    Dismiss,
}
// --- end hover layer ---

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProtocolError {
    /// Raw message longer than `MAX_RAW_BYTES`.
    TooLarge,
    /// Not valid JSON within the accepted subset; the payload names the problem.
    Syntax(&'static str),
    /// A value that is a nested object, an array or null.
    UnsupportedValue(&'static str),
    DuplicateKey(String),
    UnknownKey(String),
    UnknownType(String),
    MissingField(&'static str),
    WrongType(&'static str),
    /// `v` is a number other than 1.
    UnsupportedVersion,
    /// Right type, but outside the allowed set or range.
    InvalidValue(&'static str),
    /// Text longer than `MAX_TEXT_CHARS` characters.
    TooLong(&'static str),
    /// More than `MAX_FIELDS` keys in one object.
    TooManyFields,
}

impl fmt::Display for ProtocolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLarge => write!(f, "message exceeds {MAX_RAW_BYTES} bytes"),
            Self::TooManyFields => write!(f, "message has more than {MAX_FIELDS} fields"),
            Self::Syntax(what) => write!(f, "malformed message: {what}"),
            Self::UnsupportedValue(what) => write!(f, "unsupported value: {what}"),
            Self::DuplicateKey(key) => write!(f, "duplicate key {key:?}"),
            Self::UnknownKey(key) => write!(f, "unknown key {key:?}"),
            Self::UnknownType(kind) => write!(f, "unknown message type {kind:?}"),
            Self::MissingField(name) => write!(f, "missing field {name:?}"),
            Self::WrongType(name) => write!(f, "wrong type for field {name:?}"),
            Self::UnsupportedVersion => write!(f, "unsupported protocol version"),
            Self::InvalidValue(name) => write!(f, "invalid value for field {name:?}"),
            Self::TooLong(name) => write!(f, "field {name:?} exceeds {MAX_TEXT_CHARS} characters"),
        }
    }
}

impl std::error::Error for ProtocolError {}

/// Parses one page message. Pure: no I/O, no allocation beyond the returned value.
pub fn parse_command(raw: &str) -> Result<Command, ProtocolError> { parse_message(raw, true) }

fn parse_message(raw: &str, envelope: bool) -> Result<Command, ProtocolError> {
    if raw.len() > MAX_RAW_BYTES {
        return Err(ProtocolError::TooLarge);
    }
    let mut parser = Parser { src: raw, pos: 0 };
    let fields = parser.parse_object()?;
    parser.skip_ws();
    if parser.pos != raw.len() {
        return Err(ProtocolError::Syntax("trailing characters"));
    }
    if !envelope && matches!(str_field(&fields, "t")?, "chromeAction" | "chromeReady" | "chromeApplied" | "chromeFailed") { return Err(ProtocolError::InvalidValue("t")); }
    build_command(&fields)
}

#[derive(Clone, Debug, PartialEq)]
enum Value {
    Str(String),
    /// The literal as written, validated against the JSON number grammar.
    Number(String),
    Bool(bool),
}

struct Parser<'a> {
    src: &'a str,
    pos: usize,
}

impl Parser<'_> {
    fn peek(&self) -> Option<u8> {
        self.src.as_bytes().get(self.pos).copied()
    }

    fn rest(&self) -> &str {
        &self.src[self.pos..]
    }

    fn skip_ws(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.pos += 1;
        }
    }

    fn eat(&mut self, byte: u8, message: &'static str) -> Result<(), ProtocolError> {
        if self.peek() == Some(byte) {
            self.pos += 1;
            Ok(())
        } else {
            Err(ProtocolError::Syntax(message))
        }
    }

    fn parse_object(&mut self) -> Result<Vec<(String, Value)>, ProtocolError> {
        self.skip_ws();
        self.eat(b'{', "expected '{'")?;
        let mut fields: Vec<(String, Value)> = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(fields);
        }
        loop {
            self.skip_ws();
            // Checked before the key is read, so the duplicate scan below never sees a long object.
            if fields.len() == MAX_FIELDS {
                return Err(ProtocolError::TooManyFields);
            }
            if self.peek() != Some(b'"') {
                return Err(ProtocolError::Syntax("expected key"));
            }
            let key = self.parse_string()?;
            if fields.iter().any(|(existing, _)| *existing == key) {
                return Err(ProtocolError::DuplicateKey(key));
            }
            self.skip_ws();
            self.eat(b':', "expected ':'")?;
            self.skip_ws();
            let value = self.parse_value()?;
            fields.push((key, value));
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(fields);
                }
                _ => return Err(ProtocolError::Syntax("expected ',' or '}'")),
            }
        }
    }

    fn parse_value(&mut self) -> Result<Value, ProtocolError> {
        match self.peek() {
            Some(b'"') => Ok(Value::Str(self.parse_string()?)),
            Some(b't') => self.literal("true", Value::Bool(true)),
            Some(b'f') => self.literal("false", Value::Bool(false)),
            Some(b'n') if self.rest().starts_with("null") => {
                Err(ProtocolError::UnsupportedValue("null"))
            }
            Some(b'{') => Err(ProtocolError::UnsupportedValue("nested object")),
            Some(b'[') => Err(ProtocolError::UnsupportedValue("array")),
            Some(b'-' | b'0'..=b'9') => Ok(Value::Number(self.parse_number()?)),
            _ => Err(ProtocolError::Syntax("expected value")),
        }
    }

    fn literal(&mut self, word: &str, value: Value) -> Result<Value, ProtocolError> {
        if self.rest().starts_with(word) {
            self.pos += word.len();
            Ok(value)
        } else {
            Err(ProtocolError::Syntax("invalid literal"))
        }
    }

    fn parse_number(&mut self) -> Result<String, ProtocolError> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        match self.peek() {
            Some(b'0') => self.pos += 1,
            Some(b'1'..=b'9') => self.skip_digits(),
            _ => return Err(ProtocolError::Syntax("invalid number")),
        }
        if self.peek() == Some(b'.') {
            self.pos += 1;
            self.require_digits()?;
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            self.require_digits()?;
        }
        Ok(self.src[start..self.pos].to_string())
    }

    fn skip_digits(&mut self) {
        while matches!(self.peek(), Some(b'0'..=b'9')) {
            self.pos += 1;
        }
    }

    fn require_digits(&mut self) -> Result<(), ProtocolError> {
        if !matches!(self.peek(), Some(b'0'..=b'9')) {
            return Err(ProtocolError::Syntax("invalid number"));
        }
        self.skip_digits();
        Ok(())
    }

    fn parse_string(&mut self) -> Result<String, ProtocolError> {
        self.eat(b'"', "expected string")?;
        let mut out = String::new();
        loop {
            let Some(c) = self.rest().chars().next() else {
                return Err(ProtocolError::Syntax("unterminated string"));
            };
            self.pos += c.len_utf8();
            match c {
                '"' => return Ok(out),
                '\\' => out.push(self.parse_escape()?),
                c if (c as u32) < 0x20 => {
                    return Err(ProtocolError::Syntax("control character in string"));
                }
                c => out.push(c),
            }
        }
    }

    fn parse_escape(&mut self) -> Result<char, ProtocolError> {
        let Some(e) = self.rest().chars().next() else {
            return Err(ProtocolError::Syntax("unterminated string"));
        };
        self.pos += e.len_utf8();
        Ok(match e {
            '"' => '"',
            '\\' => '\\',
            '/' => '/',
            'b' => '\u{8}',
            'f' => '\u{c}',
            'n' => '\n',
            'r' => '\r',
            't' => '\t',
            'u' => return self.parse_unicode_escape(),
            _ => return Err(ProtocolError::Syntax("invalid escape")),
        })
    }

    fn parse_unicode_escape(&mut self) -> Result<char, ProtocolError> {
        let high = self.parse_hex4()?;
        let code = if (0xD800..=0xDBFF).contains(&high) {
            if !self.rest().starts_with("\\u") {
                return Err(ProtocolError::Syntax("unpaired surrogate"));
            }
            self.pos += 2;
            let low = self.parse_hex4()?;
            if !(0xDC00..=0xDFFF).contains(&low) {
                return Err(ProtocolError::Syntax("unpaired surrogate"));
            }
            0x10000 + ((high - 0xD800) << 10) + (low - 0xDC00)
        } else if (0xDC00..=0xDFFF).contains(&high) {
            return Err(ProtocolError::Syntax("unpaired surrogate"));
        } else {
            high
        };
        char::from_u32(code).ok_or(ProtocolError::Syntax("unpaired surrogate"))
    }

    fn parse_hex4(&mut self) -> Result<u32, ProtocolError> {
        let src = self.src;
        let Some(digits) = src.as_bytes().get(self.pos..self.pos + 4) else {
            return Err(ProtocolError::Syntax("truncated \\u escape"));
        };
        let mut value = 0;
        for &byte in digits {
            let digit = (byte as char)
                .to_digit(16)
                .ok_or(ProtocolError::Syntax("invalid \\u escape"))?;
            value = value * 16 + digit;
        }
        self.pos += 4;
        Ok(value)
    }
}

fn field<'a>(fields: &'a [(String, Value)], name: &str) -> Option<&'a Value> {
    fields
        .iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value)
}

fn str_field<'a>(
    fields: &'a [(String, Value)],
    name: &'static str,
) -> Result<&'a str, ProtocolError> {
    match field(fields, name) {
        Some(Value::Str(text)) => Ok(text.as_str()),
        Some(_) => Err(ProtocolError::WrongType(name)),
        None => Err(ProtocolError::MissingField(name)),
    }
}

// --- tab options ---
/// Most ids a `tabsel` list may carry (the strip never shows more than `MAX_TABS` tabs).
pub const MAX_TAB_SELECTION: usize = 512;

/// A comma-separated list of tab wire ids: digits only, no empty items, at most [`MAX_TAB_SELECTION`].
/// The empty string is the empty list.
fn id_list_field(fields: &[(String, Value)], name: &'static str) -> Result<Vec<u32>, ProtocolError> {
    let text = str_field(fields, name)?;
    if text.is_empty() {
        return Ok(Vec::new());
    }
    if text.len() > MAX_TAB_SELECTION * 11 {
        return Err(ProtocolError::TooLong(name));
    }
    let mut ids = Vec::new();
    for item in text.split(',') {
        if item.is_empty() || item.len() > 10 || !item.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(ProtocolError::InvalidValue(name));
        }
        ids.push(item.parse::<u32>().map_err(|_| ProtocolError::InvalidValue(name))?);
        if ids.len() > MAX_TAB_SELECTION {
            return Err(ProtocolError::TooLong(name));
        }
    }
    Ok(ids)
}
// --- end tab options ---

fn text_field(fields: &[(String, Value)]) -> Result<String, ProtocolError> {
    let text = str_field(fields, "text")?;
    if text.chars().count() > MAX_TEXT_CHARS {
        return Err(ProtocolError::TooLong("text"));
    }
    Ok(text.to_string())
}

fn bool_field(fields: &[(String, Value)], name: &'static str) -> Result<bool, ProtocolError> {
    match field(fields, name) {
        Some(Value::Bool(flag)) => Ok(*flag),
        Some(_) => Err(ProtocolError::WrongType(name)),
        None => Err(ProtocolError::MissingField(name)),
    }
}

/// Menu card rectangles, packed as `c` so the message stays within `MAX_FIELDS`. Four
/// comma-separated integers (parent x, y, w, h) while no child card shows, eight with one child card
/// (then child x, y, w, h), or twelve with a second child card cascading from the first. Widths and
/// heights are at least 1; origins may be 0. Absent when the menu has no submenus.
fn menu_cards(fields: &[(String, Value)]) -> Result<Option<MenuCards>, ProtocolError> {
    let Some(value) = field(fields, "c") else {
        return Ok(None);
    };
    let Value::Str(raw) = value else {
        return Err(ProtocolError::WrongType("c"));
    };
    let count = raw.split(',').count();
    if count != 4 && count != 8 && count != 12 {
        return Err(ProtocolError::InvalidValue("c"));
    }
    let mut parts = raw.split(',');
    let mut values = [0u16; 12];
    for (index, name) in ["px", "py", "pw", "ph", "cx", "cy", "cw", "ch", "gx", "gy", "gw", "gh"].into_iter().enumerate().take(count) {
        let Some(part) = parts.next() else {
            return Err(ProtocolError::InvalidValue("c"));
        };
        if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
            return Err(ProtocolError::InvalidValue("c"));
        }
        let value: u32 = part.parse().map_err(|_| ProtocolError::InvalidValue("c"))?;
        let extent = matches!(name, "pw" | "ph" | "cw" | "ch" | "gw" | "gh");
        let ok = if extent { (1..=4000).contains(&value) } else { value <= 4000 };
        if !ok {
            return Err(ProtocolError::InvalidValue("c"));
        }
        values[index] = value as u16;
    }
    if parts.next().is_some() {
        return Err(ProtocolError::InvalidValue("c"));
    }
    Ok(Some(MenuCards {
        parent_x: values[0],
        parent_y: values[1],
        parent_w: values[2],
        parent_h: values[3],
        child_x: values[4],
        child_y: values[5],
        child_w: values[6],
        child_h: values[7],
        grand_x: values[8],
        grand_y: values[9],
        grand_w: values[10],
        grand_h: values[11],
    }))
}

/// A plain integer in `0..=u32::MAX`, read from field `name`.
fn uint_field(fields: &[(String, Value)], name: &'static str) -> Result<u32, ProtocolError> {
    match field(fields, name) {
        Some(Value::Number(raw)) => {
            if !raw.bytes().all(|b| b.is_ascii_digit() || b == b'-') {
                return Err(ProtocolError::WrongType(name));
            }
            let value: i128 = raw
                .parse()
                .map_err(|_| ProtocolError::InvalidValue(name))?;
            u32::try_from(value).map_err(|_| ProtocolError::InvalidValue(name))
        }
        Some(_) => Err(ProtocolError::WrongType(name)),
        None => Err(ProtocolError::MissingField(name)),
    }
}

/// --- tab stacks (T10) --- a plain, possibly negative, integer that fits an `i32`.
fn int_field(fields: &[(String, Value)], name: &'static str) -> Result<i32, ProtocolError> {
    match field(fields, name) {
        Some(Value::Number(raw)) => {
            let digits = raw.strip_prefix('-').unwrap_or(raw);
            if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
                return Err(ProtocolError::WrongType(name));
            }
            raw.parse::<i32>().map_err(|_| ProtocolError::InvalidValue(name))
        }
        Some(_) => Err(ProtocolError::WrongType(name)),
        None => Err(ProtocolError::MissingField(name)),
    }
}

/// Most notches one `railwheel` message carries (a fast wheel is reported once per frame).
pub const MAX_RAIL_WHEEL: u32 = 8;

/// `seq` must be a plain integer in `0..=u32::MAX`.
fn seq_field(fields: &[(String, Value)]) -> Result<u32, ProtocolError> {
    uint_field(fields, "seq")
}

/// A rail key string in field `name`, which must match the key grammar.
fn rail_key_field(
    fields: &[(String, Value)],
    name: &'static str,
) -> Result<RailKeyWire, ProtocolError> {
    RailKeyWire::parse(str_field(fields, name)?).ok_or(ProtocolError::InvalidValue(name))
}

fn optional_u64(fields: &[(String, Value)], name: &'static str) -> Result<Option<u64>, ProtocolError> {
    match field(fields, name) {
        None => Ok(None),
        Some(Value::Number(raw)) => {
            if !raw.bytes().all(|b| b.is_ascii_digit()) { return Err(ProtocolError::WrongType(name)); }
            let value = raw.parse::<u64>().map_err(|_| ProtocolError::InvalidValue(name))?;
            if value > 9_007_199_254_740_991 { return Err(ProtocolError::InvalidValue(name)); }
            Ok(Some(value))
        }
        Some(_) => Err(ProtocolError::WrongType(name)),
    }
}

fn optional_i32(fields: &[(String, Value)], name: &'static str) -> Result<Option<i32>, ProtocolError> {
    match field(fields, name) {
        None => Ok(None),
        Some(Value::Number(raw)) if raw.bytes().enumerate().all(|(i, b)| b.is_ascii_digit() || (i == 0 && b == b'-')) =>
            raw.parse().map(Some).map_err(|_| ProtocolError::InvalidValue(name)),
        Some(_) => Err(ProtocolError::WrongType(name)),
    }
}

fn optional_text(fields: &[(String, Value)], name: &'static str) -> Result<Option<String>, ProtocolError> {
    optional_text_capped(fields, name, MAX_TEXT_CHARS)
}

fn optional_text_capped(fields: &[(String, Value)], name: &'static str, max_chars: usize) -> Result<Option<String>, ProtocolError> {
    match field(fields, name) {
        None => Ok(None),
        Some(Value::Str(value)) if value.chars().count() <= max_chars => Ok(Some(value.clone())),
        Some(Value::Str(_)) => Err(ProtocolError::TooLong(name)),
        Some(_) => Err(ProtocolError::WrongType(name)),
    }
}

// --- hover layer ---
fn rect_field(fields: &[(String, Value)]) -> Result<HoverRect, ProtocolError> {
    HoverRect::parse(str_field(fields, "r")?).ok_or(ProtocolError::InvalidValue("r"))
}

/// The `a` of a `hact` message, with exactly the fields that action takes: `n` for `marker`, `row`
/// and `swatch`, `text` for `name`, and neither for the rest.
fn hover_action(fields: &[(String, Value)]) -> Result<HoverAction, ProtocolError> {
    let a = str_field(fields, "a")?;
    let wants_n = matches!(a, "marker" | "row" | "swatch");
    let wants_text = a == "name";
    if field(fields, "n").is_some() != wants_n {
        return Err(if wants_n { ProtocolError::MissingField("n") } else { ProtocolError::UnknownKey("n".into()) });
    }
    if field(fields, "text").is_some() != wants_text {
        return Err(if wants_text { ProtocolError::MissingField("text") } else { ProtocolError::UnknownKey("text".into()) });
    }
    let n = |max: u32| -> Result<u8, ProtocolError> {
        let value = uint_field(fields, "n")?;
        if value > max { return Err(ProtocolError::InvalidValue("n")); }
        Ok(value as u8)
    };
    Ok(match a {
        "marker" => HoverAction::Marker(n(HOVER_MARKERS - 1)?),
        "next" => HoverAction::NextMarker,
        "row" => HoverAction::Row(n(MAX_HOVER_ROW)?),
        "swatch" => HoverAction::Swatch(n(MAX_HOVER_SWATCH)?),
        "close" => HoverAction::CloseIsland,
        "name" => {
            let text = str_field(fields, "text")?;
            if text.chars().count() > MAX_GROUP_NAME_CHARS { return Err(ProtocolError::TooLong("text")); }
            HoverAction::Name(text.to_owned())
        }
        "focus" => HoverAction::Focus,
        "dismiss" => HoverAction::Dismiss,
        _ => return Err(ProtocolError::InvalidValue("a")),
    })
}
// --- end hover layer ---

fn panel_token(raw: &str) -> bool {
    !raw.is_empty() && raw.len() <= 24 && raw.bytes().all(|b| b.is_ascii_lowercase())
}

fn panel_action(raw: &str) -> bool {
    !raw.is_empty() && raw.len() <= 24 && raw.bytes().all(|b| b.is_ascii_lowercase() || b == b'-')
        && !raw.starts_with('-') && !raw.ends_with('-') && !raw.contains("--")
}

fn build_command(fields: &[(String, Value)]) -> Result<Command, ProtocolError> {
    match field(fields, "v") {
        Some(Value::Number(raw)) if raw == "1" => {}
        Some(Value::Number(_)) => return Err(ProtocolError::UnsupportedVersion),
        Some(_) => return Err(ProtocolError::WrongType("v")),
        None => return Err(ProtocolError::MissingField("v")),
    }
    let kind = str_field(fields, "t")?;
    let allowed: &[&str] = match kind {
        "ready" | "escape" => &[],
        "chromeReady" => &["view", "doc"],
        "chromeAction" => &["view", "doc", "text"],
        "chromeApplied" | "chromeFailed" => &["view", "doc", "rev"],
        "nav" | "open" => &["a"],
        "interaction" => &["e", "n"],
        "edit" => &["seq", "text"],
        "submit" => &["text"],
        "focus" => &["on"],
        "drag" => &[],
        "caption" => &["a"],
        "tab" => &["a", "id"],
        "tabmove" => &["id", "before"],
        "tabstack" => &["id", "onto"], // --- tab stacks (T10) ---
        "railwheel" => &["d"], // --- tab stacks (T10) ---
        // --- tab options ---
        "tabsel" => &["ids"],
        "closedtabs" => &[],
        // --- end tab options ---
        // `before` only with `a: "move"` (a whole group dragged by its handle).
        "group" => &["a", "key", "before"],
        // --- vertical sidebar (lane S) ---
        "side" => &["a", "on"],
        // --- end vertical sidebar ---
        "tool" => &["b", "k", "i"], // --- toolbars and feeds (thread T13) ---
        "rail" => &["a", "k", "r"],
        "railmove" => &["k", "before"],
        // `a` is required; at most three more fields fit beside `v` and `t`.
        "panel" | "hist" | "bm" | "cust" | "notes" | "set" | "priv" | "ren" | "hpage" | "dpage" | "spage" | "addr" | "sess" | "feed" | "tbar" =>
            &["a", "id", "parent", "before", "n", "on", "text", "url"],
        "size" => &["tok", "w", "h", "c"],
        "pick" => &["tok", "id"],
        "dismiss" => &["tok"],
        "act" => &["tok", "id", "n"],
        // The downloads button and bubble (docs/design/downloads.md).
        "dl" => &["a", "text"],
        // The extensions button (docs/extensions.md).
        "ext" => &["a", "text"],
        "dlact" => &["tok", "id", "n"],
        "compose" => &["tok", "name", "url"],
        "composeopen" => &["a", "id", "name", "url", "r"],
        // --- hover layer ---
        "tip" => &["text", "r"],
        "tipoff" => &[],
        "hover" => &["k", "id", "r"],
        "hact" => &["tok", "a", "n", "text"],
        // --- end hover layer ---
        "suggestPick" | "suggestPreview" => &["seq", "i"],
        "suggestEnd" => &[],
        // --- split view ---
        "split" => &["a", "id", "n", "text", "x", "y"],
        // --- end split view ---
        "tabdrag" => &["a", "id", "k", "r", "f", "m", "p"], // --- tab ghost ---
        other => return Err(ProtocolError::UnknownType(other.to_string())),
    };
    if let Some((key, _)) = fields
        .iter()
        .find(|(key, _)| key != "v" && key != "t" && !allowed.contains(&key.as_str()))
    {
        return Err(ProtocolError::UnknownKey(key.clone()));
    }
    Ok(match kind {
        "ready" => Command::Ready,
        "chromeAction" => {
            let view = ChromeView::parse(str_field(fields, "view")?).ok_or(ProtocolError::InvalidValue("view"))?;
            let document = DocumentToken::parse(str_field(fields, "doc")?).ok_or(ProtocolError::InvalidValue("doc"))?;
            let command = Box::new(parse_message(str_field(fields, "text")?, false)?);
            Command::ChromeAction { view, document, command }
        }
        "chromeReady" | "chromeApplied" | "chromeFailed" => {
            let view = ChromeView::parse(str_field(fields, "view")?).ok_or(ProtocolError::InvalidValue("view"))?;
            let document = DocumentToken::parse(str_field(fields, "doc")?).ok_or(ProtocolError::InvalidValue("doc"))?;
            if kind == "chromeReady" { Command::ChromeReady { view, document } } else {
                let revision = Revision::new(uint_field(fields, "rev")?).ok_or(ProtocolError::InvalidValue("rev"))?;
                let id = StateIdentity { view, document, revision };
                if kind == "chromeApplied" { Command::ChromeApplied(id) } else { Command::ChromeFailed(id) }
            }
        },
        "interaction" => {
            let event=match str_field(fields,"e")? {
                "armed"=>"interaction_dom_armed", "enter_capture"=>"interaction_dom_enter_capture",
                "enter_bubble"=>"interaction_dom_enter_bubble", "focus_in"=>"interaction_dom_focus_in",
                "focus_out"=>"interaction_dom_focus_out", _=>return Err(ProtocolError::InvalidValue("e")),
            };
            let count=uint_field(fields,"n")?;
            if count>65535{return Err(ProtocolError::InvalidValue("n"));}
            Command::Interaction{event,count}
        },
        "escape" => Command::Escape,
        "nav" => Command::Nav(match str_field(fields, "a")? {
            "back" => NavAction::Back,
            "forward" => NavAction::Forward,
            "reload" => NavAction::Reload,
            "stop" => NavAction::Stop,
            _ => return Err(ProtocolError::InvalidValue("a")),
        }),
        "edit" => Command::Edit {
            seq: seq_field(fields)?,
            text: text_field(fields)?,
        },
        "submit" => Command::Submit(text_field(fields)?),
        "focus" => Command::Focus(bool_field(fields, "on")?),
        "drag" => Command::BeginDrag,
        "caption" => Command::Caption(match str_field(fields, "a")? {
            "toggleMaximize" => CaptionAction::ToggleMaximize,
            "systemMenu" => CaptionAction::SystemMenu,
            _ => return Err(ProtocolError::InvalidValue("a")),
        }),
        "open" => Command::Open(match str_field(fields, "a")? {
            "menu" => OpenTarget::Menu,
            "site" => OpenTarget::Site,
            "newtab" => OpenTarget::NewTab,
            "split" => OpenTarget::Split,
            "zoomreset" => OpenTarget::ZoomReset,
            "reader" => OpenTarget::Reader,
            "translate" => OpenTarget::Translate,
            "feeds" => OpenTarget::Feeds,
            _ => return Err(ProtocolError::InvalidValue("a")),
        }),
        "tab" => Command::Tab {
            action: match str_field(fields, "a")? {
                "select" => TabAction::Select,
                "close" => TabAction::Close,
                "menu" => TabAction::Menu,
                "pin" => TabAction::Pin,
                "mute" => TabAction::Mute,
                "dblclick" => TabAction::DoubleClick, // --- tab options ---
                _ => return Err(ProtocolError::InvalidValue("a")),
            },
            id: uint_field(fields, "id")?,
        },
        // --- tab options ---
        "tabsel" => Command::TabSelection { ids: id_list_field(fields, "ids")? },
        "closedtabs" => Command::ClosedTabs,
        // --- end tab options ---
        "tabmove" => Command::TabMove {
            id: uint_field(fields, "id")?,
            before: uint_field(fields, "before")?,
        },
        // --- tab stacks (T10) ---
        "tabstack" => Command::TabStack {
            id: uint_field(fields, "id")?,
            onto: uint_field(fields, "onto")?,
        },
        "railwheel" => {
            let d = int_field(fields, "d")?;
            if d == 0 || d.unsigned_abs() > MAX_RAIL_WHEEL {
                return Err(ProtocolError::InvalidValue("d"));
            }
            Command::RailWheel { d }
        }
        // --- end tab stacks ---
        "group" => {
            let a = str_field(fields, "a")?;
            if !matches!(a, "toggle" | "menu" | "move") {
                return Err(ProtocolError::InvalidValue("a"));
            }
            // Exactly the fields each action takes: `before` with `move`, never with the others.
            let wants_before = a == "move";
            if field(fields, "before").is_some() != wants_before {
                return Err(if wants_before { ProtocolError::MissingField("before") } else { ProtocolError::UnknownKey("before".to_owned()) });
            }
            let key = uint_field(fields, "key")?;
            let action = match a {
                "toggle" => GroupAction::Toggle,
                "menu" => GroupAction::Menu,
                _ => GroupAction::Move { before: uint_field(fields, "before")? },
            };
            Command::Group { action, key }
        }
        // --- vertical sidebar (lane S) ---
        "side" => Command::Side(match str_field(fields, "a")? {
            "hover" => SideAction::Hover(bool_field(fields, "on")?),
            "workspace" | "newtab" | "collapse" if field(fields, "on").is_some() => {
                return Err(ProtocolError::UnknownKey("on".to_owned()));
            }
            "workspace" => SideAction::Workspace,
            "newtab" => SideAction::NewTab,
            "collapse" => SideAction::Collapse,
            _ => return Err(ProtocolError::InvalidValue("a")),
        }),
        // --- end vertical sidebar ---
        // --- toolbars and feeds (thread T13) ---
        "tool" => {
            let bar = match str_field(fields, "b")? {
                "address" => ToolBar::Address,
                "tabs" => ToolBar::Tabs,
                _ => return Err(ProtocolError::InvalidValue("b")),
            };
            let item = str_field(fields, "k")?;
            if !tool_item_ok(item) {
                return Err(ProtocolError::InvalidValue("k"));
            }
            let index = uint_field(fields, "i")?;
            if index >= crate::toolbar_prefs::MAX_ITEMS as u32 {
                return Err(ProtocolError::InvalidValue("i"));
            }
            Command::Tool { bar, item: item.to_owned(), index: index as u8 }
        }
        // --- end toolbars and feeds ---
        "rail" => {
            let action = match str_field(fields, "a")? {
                "click" => RailAction::Click,
                "menu" => RailAction::Menu,
                "hover" => RailAction::Hover,
                _ => return Err(ProtocolError::InvalidValue("a")),
            };
            let key = rail_key_field(fields, "k")?;
            let rect = match field(fields, "r") {
                None if action == RailAction::Hover => return Err(ProtocolError::MissingField("r")),
                None => None,
                Some(_) => Some(rect_field(fields)?),
            };
            Command::Rail { action, key, rect }
        }
        "railmove" => {
            let key = rail_key_field(fields, "k")?;
            if !matches!(key, RailKeyWire::Workspace(_) | RailKeyWire::App(_)) {
                return Err(ProtocolError::InvalidValue("k"));
            }
            let before = match str_field(fields, "before")? {
                "" => None,
                raw => Some(RailKeyWire::parse(raw).ok_or(ProtocolError::InvalidValue("before"))?),
            };
            Command::RailMove { key, before }
        }
        "panel" | "hist" | "bm" | "cust" | "notes" | "set" | "priv" | "ren" | "hpage" | "dpage" | "spage" | "addr" | "sess" | "feed" | "tbar" => {
            let a = str_field(fields, "a")?;
            if !panel_action(a) { return Err(ProtocolError::InvalidValue("a")); }
            let kind = match kind {
                "panel" => PanelType::Panel, "hist" => PanelType::History,
                "bm" => PanelType::Bookmarks, "cust" => PanelType::Customize,
                "notes" => PanelType::Notes, "set" => PanelType::Settings,
                "ren" => PanelType::Rename,
                // The bowser://downloads page (docs/design/downloads.md).
                "dpage" => PanelType::DownloadsPage,
                // The address field's own commands and the search field (address_page.rs).
                "addr" => PanelType::Address,
                // The bowser://history page (docs/design/history-page.md); not the rail panel's `hist`.
                "hpage" => PanelType::HistoryPage,
                // The start page over a blank new tab (docs/design/start-page.md).
                "spage" => PanelType::StartPage,
                // The Sessions panel (Settings > Tabs, docs/design/sessions.md).
                "sess" => PanelType::Sessions,
                // The Feeds panel (docs/feeds.md).
                "feed" => PanelType::Feeds,
                // The docked toolbar customiser (docs/toolbars.md).
                "tbar" => PanelType::Toolbar,
                _ => PanelType::Privacy,
            };
            let on = match field(fields, "on") {
                None => None, Some(Value::Bool(value)) => Some(*value),
                Some(_) => return Err(ProtocolError::WrongType("on")),
            };
            Command::Panel { kind, f: PanelFields {
                a: a.to_owned(), id: optional_u64(fields, "id")?,
                parent: optional_u64(fields, "parent")?, before: optional_u64(fields, "before")?,
                n: optional_i32(fields, "n")?, on,
                text: if kind == PanelType::Settings && a == "save" {
                    optional_text_capped(fields, "text", MAX_SETTINGS_SAVE_CHARS)?
                } else {
                    optional_text(fields, "text")?
                },
                url: optional_text(fields, "url")?,
            }}
        }
        "size" => {
            let w = uint_field(fields, "w")?;
            let h = uint_field(fields, "h")?;
            if !(1..=4000).contains(&w) { return Err(ProtocolError::InvalidValue("w")); }
            if !(1..=4000).contains(&h) { return Err(ProtocolError::InvalidValue("h")); }
            Command::PopupSize { tok: uint_field(fields, "tok")?, w: w as u16, h: h as u16, cards: menu_cards(fields)? }
        }
        "pick" => Command::PopupPick { tok: uint_field(fields, "tok")?, id: uint_field(fields, "id")? },
        "dismiss" => Command::PopupDismiss { tok: uint_field(fields, "tok")? },
        "act" => {
            let n = uint_field(fields, "n")?;
            if n > u32::from(MAX_ACT_CHOICE) { return Err(ProtocolError::InvalidValue("n")); }
            Command::PopupAct { tok: uint_field(fields, "tok")?, id: uint_field(fields, "id")?, n: n as u8 }
        }
        "dl" => {
            if str_field(fields, "a")? != "toggle" { return Err(ProtocolError::InvalidValue("a")); }
            let rect = HoverRect::parse(str_field(fields, "text")?).ok_or(ProtocolError::InvalidValue("text"))?;
            Command::DownloadsToggle { rect }
        }
        "ext" => {
            if str_field(fields, "a")? != "open" { return Err(ProtocolError::InvalidValue("a")); }
            let rect = HoverRect::parse(str_field(fields, "text")?).ok_or(ProtocolError::InvalidValue("text"))?;
            Command::ExtensionsButton { rect }
        }
        "dlact" => {
            let n = uint_field(fields, "n")?;
            if n > u32::from(MAX_DLACT) { return Err(ProtocolError::InvalidValue("n")); }
            let id = uint_field(fields, "id")?;
            // Entry actions (0-7, 11) name an entry; list actions (8-10) name none.
            if (8..=10).contains(&n) == (id > 0) { return Err(ProtocolError::InvalidValue("id")); }
            Command::DownloadsAct { tok: uint_field(fields, "tok")?, id, n: n as u8 }
        }
        "compose" => {
            let name = str_field(fields, "name")?;
            if name.chars().count() > MAX_COMPOSER_NAME_CHARS { return Err(ProtocolError::TooLong("name")); }
            Command::PopupCompose { tok: uint_field(fields, "tok")?, name: name.to_owned(), url: optional_text(fields, "url")? }
        }
        "composeopen" => {
            let mode = match str_field(fields, "a")? {
                "workspace-new" => ComposerMode::WorkspaceNew,
                "app-add" => ComposerMode::AppAdd,
                "app-edit" => ComposerMode::AppEdit,
                _ => return Err(ProtocolError::InvalidValue("a")),
            };
            let id = match field(fields, "id") {
                None => None,
                Some(_) => Some(uint_field(fields, "id")?),
            };
            // An edit names its app; the other two never do. Only a web app carries an address.
            if (mode == ComposerMode::AppEdit) != id.is_some() { return Err(ProtocolError::InvalidValue("id")); }
            let name = optional_text(fields, "name")?;
            let url = optional_text(fields, "url")?;
            if name.as_ref().is_some_and(|name| name.chars().count() > MAX_COMPOSER_NAME_CHARS) { return Err(ProtocolError::TooLong("name")); }
            if mode == ComposerMode::WorkspaceNew && url.is_some() { return Err(ProtocolError::UnknownKey("url".into())); }
            Command::ComposerOpen { mode, id, name, url, rect: rect_field(fields)? }
        }
        // --- hover layer ---
        "tip" => {
            let text = str_field(fields, "text")?;
            if text.trim().is_empty() { return Err(ProtocolError::InvalidValue("text")); }
            if text.chars().count() > MAX_TIP_CHARS { return Err(ProtocolError::TooLong("text")); }
            Command::Tip { text: text.to_owned(), rect: rect_field(fields)? }
        }
        "tipoff" => Command::TipOff,
        "hover" => Command::Hover(match str_field(fields, "k")? {
            "tab" => HoverTarget::Tab { id: uint_field(fields, "id")?, rect: rect_field(fields)? },
            "ball" => HoverTarget::Ball { key: uint_field(fields, "id")?, rect: rect_field(fields)? },
            "none" => {
                if fields.len() != 3 { return Err(ProtocolError::InvalidValue("k")); }
                HoverTarget::None
            }
            _ => return Err(ProtocolError::InvalidValue("k")),
        }),
        "hact" => Command::HoverAct { tok: uint_field(fields, "tok")?, action: hover_action(fields)? },
        // --- end hover layer ---
        "suggestPick" | "suggestPreview" => {
            let seq = seq_field(fields)?;
            let i = uint_field(fields, "i")?;
            if i >= MAX_SUGGEST_ITEMS as u32 { return Err(ProtocolError::InvalidValue("i")); }
            if kind == "suggestPick" { Command::SuggestPick { seq, i: i as u8 } } else { Command::SuggestPreview { seq, i: i as u8 } }
        }
        "suggestEnd" => Command::SuggestEnd,
        // --- split view ---
        "split" => Command::Split(split_command(fields)?),
        "tabdrag" => Command::TabDrag(tab_drag_command(fields)?), // --- tab ghost ---
        // --- end split view ---
        _ => return Err(ProtocolError::UnknownType(kind.to_string())),
    })
}

/// Selects the active panel in the reusable panel page. A token uses the same grammar as `a`.
pub fn panelshow_json(p: &str) -> Option<String> {
    panel_token(p).then(|| format!("{{\"v\":1,\"t\":\"panelshow\",\"p\":{}}}", json_string(p)))
}

/// Largest caret offset the flyout page accepts (CSS px from the surface top).
pub const MAX_FLYOUT_CARET: i32 = 4000;

/// Tells the panel page it is shown as a rail flyout: where its caret points (CSS px from the
/// surface top, `-1` for no caret). Sent before `panelshow` on every open and switch; the page
/// restarts its enter motion and answers `{t:"panel",a:"shown"}` once it has drawn.
pub fn flyout_json(caret: i32) -> String {
    let caret = if (0..=MAX_FLYOUT_CARET).contains(&caret) { caret } else { -1 };
    format!("{{\"v\":1,\"t\":\"flyout\",\"caret\":{caret}}}")
}

pub fn layout_json(mode: LayoutMode) -> String {
    match mode {
        LayoutMode::Vertical { right, rail, float } => {
            let side = if right { ",\"side\":\"right\"" } else { "" };
            // Absent unless the strip is the unpinned rail, so older fixtures keep their bytes.
            let rail = if rail { ",\"rail\":true" } else { "" };
            // --- floating zen sidebar --- absent unless the column floats, likewise.
            let float = if float { ",\"float\":true" } else { "" };
            format!("{{\"v\":1,\"t\":\"layout\",\"mode\":\"vertical\"{side}{rail}{float}}}")
        }
        LayoutMode::Horizontal { bottom } => {
            let side = if bottom { ",\"side\":\"bottom\"" } else { "" };
            format!("{{\"v\":1,\"t\":\"layout\",\"mode\":\"horizontal\"{side}}}")
        }
    }
}

// --- vertical sidebar (lane S) ---
/// Active workspace metadata for the vertical sidebar. Only the known glyph tokens are emitted.
pub fn workspace_json(name: &str, icon: &str) -> Option<String> {
    workspace_json_with(name, icon, None, true)
}

/// --- tab stacks and workspaces (T10) --- [`workspace_json`] with the emoji the workspace shows
/// instead of its glyph (`emoji` rides only when there is one the emoji check accepts), and
/// `"off":true` while workspaces are off, which hides the sidebar's workspace switcher.
pub fn workspace_json_with(name: &str, icon: &str, emoji: Option<&str>, on: bool) -> Option<String> {
    const ICONS: [&str; 12] = ["g:briefcase", "g:home", "g:code", "g:book", "g:cart", "g:game", "g:music", "g:heart", "g:star", "g:bolt", "g:globe", "g:leaf"];
    if !ICONS.contains(&icon) { return None; }
    let emoji = emoji.and_then(crate::workspaces::clean_emoji).map(|emoji| format!(",\"emoji\":{}", json_string(&emoji))).unwrap_or_default();
    let off = if on { "" } else { ",\"off\":true" };
    Some(format!(
        "{{\"v\":1,\"t\":\"workspace\",\"name\":{},\"icon\":{}{emoji}{off}}}",
        json_string(truncate_utf16(name, MAX_RAIL_LABEL_CHARS)),
        json_string(icon),
    ))
}
// --- end vertical sidebar ---


/// Builds a versioned snapshot envelope with a structurally-written data object.
pub fn snap_json(p: &str, build: impl FnOnce(&mut super::json::Object<'_>)) -> Option<String> {
    if !panel_token(p) { return None; }
    Some(super::json::Json::object(|out| {
        out.int("v", 1);
        out.string("t", "snap");
        out.string("p", p);
        out.object("d", build);
    }))
}

/// Security summary shown in the omnibox; the wire strings are fixed by the contract.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Security {
    Secure,
    NotSecure,
    CertProblem,
    Internal,
    Unknown,
    None,
}

impl Security {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Secure => "secure",
            Self::NotSecure => "notsecure",
            Self::CertProblem => "certproblem",
            Self::Internal => "internal",
            Self::Unknown => "unknown",
            Self::None => "none",
        }
    }
}

/// Everything the page needs to paint one frame of the toolbar.
#[derive(Clone, Debug, PartialEq)]
pub struct ViewState {
    /// Device pixel ratio hint. Non-finite or non-positive values fall back to 1.
    pub scale: f32,
    /// Toolbar-local CSS px offset and width for native omnibox alignment.
    pub pillx: i32,
    pub pillw: i32,
    /// Toolbar-local CSS px offset of the native main-menu button.
    pub menux: i32,
    pub solid: bool,
    pub dark: bool,
    pub back: bool,
    pub forward: bool,
    pub loading: bool,
    /// The window shows a split view (the split button reads as on).
    pub split: bool,
    /// The page the tab shows is bookmarked.
    pub bookmarked: bool,
    /// Clamped to 0..=100 when serialised.
    pub progress: u8,
    /// `show_load_progress` setting: whether the pill's loading bar is shown at all.
    pub show_progress: bool,
    pub security: Security,
    pub label: String,
    /// A camera, microphone, location or notification request was denied on the current page
    /// (Bowser never prompts). The toolbar shows a passive indicator in the pill.
    pub permblocked: bool,
    /// The page zoom of the active tab in percent. Clamped to 25..=500 when serialised; the toolbar
    /// shows a reset chip while it is not 100.
    pub zoom: u16,
    /// `show_zoom_indicator` setting: whether the zoom chip may show at all. The chip still only
    /// appears while `zoom` is not 100.
    pub show_zoom: bool,
    /// The active tab is a private tab (the pill shows the private indicator).
    pub private: bool,
    /// The reader view button: hidden, offered (the page looks like an article) or on.
    pub reader: crate::reader::Pill,
    /// The translate button: hidden, offered (the page is in another language) or on.
    pub translate: crate::translate::Pill,
    /// `font_size`, as a percentage of the default chrome font size. The page scales its root
    /// font-size by this.
    pub font_scale: u32,
    /// `ui_font`; empty means the page's own default font-family.
    pub ui_font: String,
    // --- layout (thread T6) ---
    /// `ui_density`: the page sets `data-density` on its root, which its list rows read.
    pub density: crate::layout_prefs::UiDensity,
    /// `compact_menus`: shorter menu rows (`data-compact-menus`).
    pub compact_menus: bool,
    // --- end layout ---
    /// Window appearance options (thread T9): animation, scrollbars, icons, fading, panel buttons.
    pub look: crate::window_prefs::Look,
    /// The address bar's buttons and the feed button (docs/toolbars.md); neutral for the other views.
    pub bar: BarItems, // --- toolbars and feeds (thread T13) ---
    /// Colour tokens. Entries whose key is not in `THEME_TOKENS`, or whose value fails
    /// `is_safe_css_colour`, are dropped by `to_json`.
    pub theme: Vec<(&'static str, String)>,
}

impl ViewState {
    /// The part of the state the tabs strip and the rail use: scale, solid, dark, the theme and the
    /// font settings. Every toolbar-only field is neutral, so the serialised form does not change
    /// while the toolbar's loading, label, zoom or progress do.
    pub fn theme_only(&self) -> ViewState {
        ViewState {
            scale: self.scale,
            pillx: 0,
            pillw: 0,
            menux: 0,
            solid: self.solid,
            dark: self.dark,
            back: false,
            forward: false,
            loading: false,
            split: false,
            bookmarked: false,
            progress: 0,
            show_progress: false,
            security: Security::None,
            label: String::new(),
            permblocked: false,
            zoom: 100,
            show_zoom: false,
            private: false,
            reader: crate::reader::Pill::Hidden,
            translate: crate::translate::Pill::Hidden,
            font_scale: self.font_scale,
            ui_font: self.ui_font.clone(),
            density: self.density, // --- layout (thread T6) ---
            compact_menus: self.compact_menus,
            look: self.look, // --- window and panels (thread T9) ---
            bar: BarItems::default(),
            theme: self.theme.clone(),
        }
    }

    /// Serialises a `state` message. Output is one JSON object.
    pub fn to_json(&self) -> String {
        self.state_json(true, true)
    }

    /// A host without fixed native control positions uses the toolbar's flex layout.
    pub fn flex_json(&self, centred: bool) -> String {
        self.state_json(false, centred)
    }

    fn state_json(&self, placed: bool, centred: bool) -> String {
        let mut out = String::with_capacity(256);
        out.push_str("{\"t\":\"state\",\"scale\":");
        out.push_str(&format_scale(self.scale));
        if !centred {
            out.push_str(r#","centred":false"#);
        }
        if placed {
            out.push_str(&format!(",\"pillx\":{},\"pillw\":{},\"menux\":{}", self.pillx.max(0), self.pillw.max(0), self.menux.max(0)));
        }
        for (name, value) in [
            ("solid", self.solid),
            ("dark", self.dark),
            ("back", self.back),
            ("forward", self.forward),
            ("loading", self.loading),
            ("split", self.split),
            ("bookmarked", self.bookmarked),
        ] {
            out.push_str(",\"");
            out.push_str(name);
            out.push_str("\":");
            out.push_str(if value { "true" } else { "false" });
        }
        out.push_str(",\"progress\":");
        out.push_str(&self.progress.min(100).to_string());
        out.push_str(",\"showProgress\":");
        out.push_str(if self.show_progress { "true" } else { "false" });
        out.push_str(",\"security\":");
        out.push_str(&json_string(self.security.as_str()));
        out.push_str(",\"label\":");
        out.push_str(&json_string(&self.label));
        out.push_str(",\"permblocked\":");
        out.push_str(if self.permblocked { "true" } else { "false" });
        out.push_str(",\"zoom\":");
        out.push_str(&self.zoom.clamp(crate::site_prefs::ZOOM_MIN, crate::site_prefs::ZOOM_MAX).to_string());
        out.push_str(",\"showZoom\":");
        out.push_str(if self.show_zoom { "true" } else { "false" });
        out.push_str(",\"private\":");
        out.push_str(if self.private { "true" } else { "false" });
        out.push_str(",\"reader\":");
        out.push_str(&json_string(self.reader.as_str()));
        out.push_str(",\"translate\":");
        out.push_str(&json_string(self.translate.as_str()));
        out.push_str(",\"fontScale\":");
        out.push_str(&self.font_scale.clamp(50, 200).to_string());
        out.push_str(",\"uiFont\":");
        out.push_str(&json_string(truncate_utf16(&self.ui_font, crate::settings::MAX_UI_FONT_CHARS)));
        // --- layout (thread T6) ---
        out.push_str(",\"density\":");
        out.push_str(&json_string(self.density.key()));
        out.push_str(",\"compactMenus\":");
        out.push_str(if self.compact_menus { "true" } else { "false" });
        // --- end layout ---
        // --- window and panels (thread T9) ---
        out.push_str(",\"look\":");
        out.push_str(&self.look.to_json());
        // --- end window and panels ---
        // --- toolbars and feeds (thread T13) ---
        if let Some(items) = &self.bar.items {
            out.push_str(",\"items\":");
            out.push_str(&json_string(truncate_utf16(items, MAX_BAR_ITEMS_CHARS)));
            out.push_str(",\"tools\":");
            out.push_str(&tools_json(&self.bar.tools));
            out.push_str(&format!(",\"extra\":{},\"feeds\":{}", self.bar.extra.min(MAX_BAR_EXTRA), self.bar.feeds.min(9)));
        }
        // --- end toolbars and feeds ---
        out.push_str(",\"theme\":{");
        let mut written: Vec<&str> = Vec::new();
        for (token, value) in &self.theme {
            if !THEME_TOKENS.contains(token)
                || written.contains(token)
                || !is_safe_css_colour(value)
            {
                continue;
            }
            if !written.is_empty() {
                out.push(',');
            }
            written.push(*token);
            out.push_str(&json_string(token));
            out.push(':');
            out.push_str(&json_string(value));
        }
        out.push_str("}}");
        out
    }
}

/// `{"t":"setText","text":...,"select":...}`: Rust sets the omnibox text.
/// The native EDIT's UTF-16 selection is transferred without focusing the parked document.
pub fn native_text_json(text: &str, start: usize, end: usize) -> String {
    let text = truncate_utf16(text, MAX_TEXT_CHARS);
    let len = text.encode_utf16().count();
    let start = start.min(len);
    let end = end.max(start).min(len);
    format!(r#"{{"v":1,"t":"nativeText","text":{},"start":{start},"end":{end}}}"#, json_string(text))
}

pub fn focus_native_json(start: usize, end: usize) -> String {
    let start = start.min(MAX_TEXT_CHARS);
    let end = end.max(start).min(MAX_TEXT_CHARS);
    format!(r#"{{"v":1,"t":"focusNative","start":{start},"end":{end}}}"#)
}

pub fn set_text_json(text: &str, select: bool) -> String {
    format!(
        "{{\"t\":\"setText\",\"text\":{},\"select\":{select}}}",
        json_string(truncate_utf16(text, MAX_TEXT_CHARS))
    )
}

/// [`set_text_json`] plus `"full"`: the address the field swaps in while focused when `minimal_url`
/// condenses `text` (left out when they are the same, or there is no full form).
pub fn set_text_full_json(text: &str, full: &str, select: bool) -> String {
    let base = set_text_json(text, select);
    if full.is_empty() || full == text {
        return base;
    }
    format!(
        "{},\"full\":{}}}",
        &base[..base.len() - 1],
        json_string(truncate_utf16(full, MAX_TEXT_CHARS))
    )
}

/// `{"t":"focusOmnibox","select":...}`.
pub fn focus_json(select: bool) -> String {
    format!("{{\"t\":\"focusOmnibox\",\"select\":{select}}}")
}

/// `{"t":"completion","seq":...,"suffix":...}`: inline completion for edit `seq`.
pub fn completion_json(seq: u32, suffix: &str) -> String {
    format!(
        "{{\"t\":\"completion\",\"seq\":{seq},\"suffix\":{}}}",
        json_string(suffix)
    )
}

/// Longest tab title sent to the page, in characters.
pub const MAX_TAB_TITLE_CHARS: usize = 200;
/// Longest group name sent to the page, in characters.
pub const MAX_GROUP_NAME_CHARS: usize = 64;
/// Largest favicon PNG sent to the page, in bytes.
pub const MAX_FAVICON_BYTES: usize = 16 * 1024;

const PNG_SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];

/// One tab as the tab strip shows it. The group fields are sent only for a group leader.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TabItem {
    pub id: u32,
    pub title: String,
    pub loading: bool,
    pub pinned: bool,
    pub muted: bool,
    /// A private (InPrivate) tab: the strip shows the private indicator.
    pub private: bool,
    /// Marker id; `-1` for none.
    pub marker: i32,
    /// Group key; `0` for none.
    pub group: u32,
    /// True for the first tab of a group, the one that carries the group fields.
    pub leader: bool,
    pub group_name: String,
    /// Colour id; `-1` for the accent colour.
    pub group_colour: i32,
    pub collapsed: bool,
    pub group_size: u32,
    /// A favicon is cached for this tab id.
    pub has_favicon: bool,
    // --- tab options ---
    pub marks: TabMarks,
    // --- end tab options ---
}

// --- tab options ---
/// What a tab shows beyond the model's own fields (Settings > Tabs): each is sent only when set, so
/// a strip with none of them reads exactly as before.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TabMarks {
    /// Changed while out of sight and not looked at since.
    pub unread: bool,
    /// The count a page title announces; `0` for none.
    pub notify: u32,
    /// The page is asleep (the icon is dimmed).
    pub asleep: bool,
    /// Page load progress, 0 to 100.
    pub progress: Option<u8>,
    /// Seconds until the tab's periodic reload.
    pub reload: Option<u32>,
    /// Not used for longer than the inactive threshold.
    pub idle: bool,
}

/// Largest notification count sent.
pub const MAX_NOTIFY: u32 = 999;

/// What the strip needs from the Tabs settings, sent as `{"t":"tabopts",...}` whenever any of it
/// changes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StripOptions {
    pub close_left: bool,
    pub close_always: bool,
    pub scroll: bool,
    pub min_width: u32,
    /// `spinner`, `bar`, `favicon` or `none`.
    pub indicator: &'static str,
    pub wheel: bool,
    pub separator: bool,
    pub align_close: bool,
    pub selection: bool,
    /// --- wave-1 fixes --- the active tab joins a Ctrl or Shift click selection (`tabs_selection_active`).
    pub selection_active: bool,
    pub remove_spacing: bool,
    pub maximised: bool,
    /// Tabs in the closed-tabs list; `0` hides the Closed tabs button.
    pub closed: u32,
    // --- toolbars and feeds (thread T13) ---
    /// `toolbar_tabs` lists `closed-tabs`: the Closed tabs button may show at all.
    pub closed_button: bool,
    /// The tab bar's command buttons, in order.
    pub tools: Vec<ToolButton>,
    // --- end toolbars and feeds ---
}

impl Default for StripOptions {
    fn default() -> Self {
        Self {
            close_left: false,
            close_always: false,
            scroll: false,
            min_width: 0,
            indicator: "spinner",
            wheel: false,
            separator: false,
            align_close: false,
            selection: true,
            selection_active: true,
            remove_spacing: false,
            maximised: false,
            closed: 0,
            closed_button: true,
            tools: Vec::new(),
        }
    }
}

/// `{"v":1,"t":"tabopts",...}`: every key always present.
pub fn tabopts_json(options: &StripOptions) -> String {
    super::json::Json::object(|out| {
        out.int("v", 1);
        out.string("t", "tabopts");
        out.bool("closeLeft", options.close_left);
        out.bool("closeAlways", options.close_always);
        out.bool("scroll", options.scroll);
        out.uint("minWidth", u64::from(options.min_width.min(400)));
        out.string("indicator", options.indicator);
        out.bool("wheel", options.wheel);
        out.bool("separator", options.separator);
        out.bool("alignClose", options.align_close);
        out.bool("selection", options.selection);
        out.bool("selectionActive", options.selection_active);
        out.bool("removeSpacing", options.remove_spacing);
        out.bool("maximised", options.maximised);
        out.uint("closed", u64::from(options.closed.min(99)));
        // --- toolbars and feeds (thread T13) ---
        out.bool("closedButton", options.closed_button);
        out.array("tools", |list| {
            for tool in options.tools.iter().take(crate::toolbar_prefs::MAX_ITEMS) {
                list.object(|o| {
                    o.string("k", truncate_utf16(&tool.item, MAX_TOOL_ITEM_CHARS));
                    o.string("l", truncate_utf16(&tool.label, MAX_TOOL_LABEL_CHARS));
                    o.uint("i", u64::from(tool.index));
                    if let Some(glyph) = tool.glyph.filter(|glyph| glyph_ok(glyph)) {
                        o.string("g", glyph);
                    }
                });
            }
        });
        // --- end toolbars and feeds ---
    })
}
// --- end tab options ---

/// `{"v":1,"t":"tabs","active":...,"items":[...]}`: the whole tab strip. Titles are capped at
/// `MAX_TAB_TITLE_CHARS` and group names at `MAX_GROUP_NAME_CHARS`, both on character boundaries.
/// At most `MAX_TABS` items are sent, in their order: the first ones, with the active tab kept in
/// place of the last one when it lies beyond them.
pub fn tabs_json(active: u32, items: &[TabItem]) -> String {
    use std::fmt::Write;
    let mut out = format!("{{\"v\":1,\"t\":\"tabs\",\"active\":{active},\"items\":[");
    for (index, item) in capped_items(active, items).into_iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        let _ = write!(out, "{{\"id\":{},\"title\":", item.id);
        push_json_string(&mut out, truncate_chars(&item.title, MAX_TAB_TITLE_CHARS));
        let _ = write!(
            out,
            ",\"loading\":{},\"pinned\":{},\"muted\":{},\"private\":{},\"marker\":{},\"g\":{},\"gl\":{}",
            item.loading, item.pinned, item.muted, item.private, item.marker, item.group, item.leader,
        );
        if item.leader {
            out.push_str(",\"gname\":");
            push_json_string(&mut out, truncate_chars(&item.group_name, MAX_GROUP_NAME_CHARS));
            let _ = write!(out, ",\"gcol\":{},\"gcollapsed\":{},\"gsize\":{}", item.group_colour, item.collapsed, item.group_size);
        }
        let _ = write!(out, ",\"fav\":{}", item.has_favicon);
        // --- tab options --- only what is set.
        let marks = &item.marks;
        if marks.unread {
            out.push_str(",\"unread\":true");
        }
        if marks.notify > 0 {
            let _ = write!(out, ",\"notify\":{}", marks.notify.min(MAX_NOTIFY));
        }
        if marks.asleep {
            out.push_str(",\"asleep\":true");
        }
        if let Some(progress) = marks.progress {
            let _ = write!(out, ",\"pct\":{}", progress.min(100));
        }
        if let Some(reload) = marks.reload {
            let _ = write!(out, ",\"rl\":{}", reload.min(86_400));
        }
        if marks.idle {
            out.push_str(",\"idle\":true");
        }
        // --- end tab options ---
        out.push('}');
    }
    out.push_str("]}");
    out
}

/// The items `tabs_json` sends: all of them up to `MAX_TABS`. Beyond that, the first `MAX_TABS` are
/// kept, except that the active tab replaces the last kept one when it lies further on. Order holds.
fn capped_items(active: u32, items: &[TabItem]) -> Vec<&TabItem> {
    if items.len() <= MAX_TABS {
        return items.iter().collect();
    }
    let mut keep: Vec<usize> = (0..MAX_TABS).collect();
    if let Some(position) = items.iter().position(|item| item.id == active)
        && position >= MAX_TABS
    {
        keep[MAX_TABS - 1] = position;
    }
    keep.into_iter().map(|index| &items[index]).collect()
}

/// `{"v":1,"t":"fav","id":...,"uri":"data:image/png;base64,..."}` for a favicon. `None` unless
/// `png` starts with the PNG signature, is at most `MAX_FAVICON_BYTES` long and its IHDR header
/// gives a width and height from 1 to `MAX_FAVICON_DIMENSION`.
pub fn fav_json(id: u32, png: &[u8]) -> Option<String> {
    if !png_is_sendable(png) {
        return None;
    }
    Some(format!(
        "{{\"v\":1,\"t\":\"fav\",\"id\":{id},\"uri\":\"data:image/png;base64,{}\"}}",
        base64_encode(png)
    ))
}

/// `data:image/png;base64,...` for a favicon shown in a popup menu row, under the same gate as
/// `fav_json`. `None` when `png` fails the gate.
pub fn favicon_data_uri(png: &[u8]) -> Option<String> {
    if !png_is_sendable(png) {
        return None;
    }
    Some(format!("data:image/png;base64,{}", base64_encode(png)))
}

// --- hover layer ---
/// Most member rows in one island message (the island menu draws twelve).
pub const MAX_HOVER_ROWS: usize = 12;
/// Most swatch colours in one island message.
pub const MAX_HOVER_SWATCHES: usize = 32;
/// Total base64 favicon text one card or island message may carry; rows past it get no favicon.
pub const MAX_HOVER_FAV_TEXT: usize = 128 * 1024;
const MAX_HOVER_HOST_CHARS: usize = 253;

/// `data:image/png;base64,...` for a favicon that passes the `fav` gate, else `None`.
pub fn favicon_uri(png: &[u8]) -> Option<String> {
    png_is_sendable(png).then(|| format!("data:image/png;base64,{}", base64_encode(png)))
}

/// One member row of the island menu.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HoverRow {
    pub title: String,
    pub active: bool,
    /// Favicon PNG bytes; sent only when they pass the `fav` gate and the message budget.
    pub png: Option<Vec<u8>>,
}

/// The tab hover card: what `tab_card` shows natively, plus the favicon and a sleeping badge.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HoverCard {
    pub title: String,
    pub host: String,
    /// Marker id `0..HOVER_MARKERS`, or `None`.
    pub marker: Option<u8>,
    /// CSS colours of the marker swatches, in marker order.
    pub markers: Vec<String>,
    /// The tab's page was discarded or suspended to save memory.
    pub sleeping: bool,
    pub png: Option<Vec<u8>>,
    // --- tab options --- Settings > Appearance: "Show a thumbnail in tab previews" and "Show memory use".
    /// A JPEG thumbnail of the page (`crate::thumbnail`), sent only when it is small enough.
    pub thumb: Option<Vec<u8>>,
    /// Memory of the tab's page process in megabytes.
    pub memory_mb: Option<u32>,
    /// The card has a preview frame: previews are on and the tab is awake. Without a `thumb` (an awake
    /// tab that has not been on screen since its page loaded) the page draws a placeholder in it.
    pub preview: bool,
    // --- end tab options ---
}

/// The island menu: name field, colour swatches, member rows and the close button.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HoverIsland {
    pub name: String,
    pub hint: String,
    /// Selected swatch slot (`0` is the theme accent).
    pub slot: usize,
    pub swatches: Vec<String>,
    pub rows: Vec<HoverRow>,
    pub more: usize,
    pub close: String,
}

fn safe_colour_or_empty(value: &str) -> &str {
    if is_safe_css_colour(value) { value } else { "" }
}

fn write_hover_rows(out: &mut super::json::Object<'_>, rows: &[HoverRow], budget: &mut usize) {
    out.array("rows", |items| {
        for row in rows.iter().take(MAX_HOVER_ROWS) {
            items.object(|item| {
                item.string("title", truncate_chars(&row.title, MAX_TAB_TITLE_CHARS));
                item.bool("active", row.active);
                item.string("fav", &budgeted_uri(row.png.as_deref(), budget));
            });
        }
    });
}

fn budgeted_uri(png: Option<&[u8]>, budget: &mut usize) -> String {
    match png.and_then(favicon_uri) {
        Some(uri) if uri.len() <= *budget => {
            *budget -= uri.len();
            uri
        }
        _ => String::new(),
    }
}

/// `{"v":1,"t":"hover","tok":..,"kind":"tooltip","text":..}`. Text is capped at `MAX_TIP_CHARS`.
pub fn tooltip_json(tok: u32, text: &str) -> String {
    super::json::Json::object(|out| {
        out.int("v", 1);
        out.string("t", "hover");
        out.uint("tok", u64::from(tok));
        out.string("kind", "tooltip");
        out.string("text", truncate_chars(text, MAX_TIP_CHARS));
    })
}

/// `{"v":1,"t":"hover","tok":..,"kind":"card",...}`: the hovered tab alone. Unsafe marker colours
/// are sent as `""`.
pub fn card_json(tok: u32, card: &HoverCard) -> String {
    let mut budget = MAX_HOVER_FAV_TEXT;
    super::json::Json::object(|out| {
        out.int("v", 1);
        out.string("t", "hover");
        out.uint("tok", u64::from(tok));
        out.string("kind", "card");
        out.string("title", truncate_chars(&card.title, MAX_TAB_TITLE_CHARS));
        out.string("host", truncate_chars(&card.host, MAX_HOVER_HOST_CHARS));
        out.int("marker", card.marker.filter(|m| u32::from(*m) < HOVER_MARKERS).map_or(-1, i64::from));
        out.array("markers", |items| {
            for colour in card.markers.iter().take(HOVER_MARKERS as usize) {
                items.string(safe_colour_or_empty(colour));
            }
        });
        out.bool("sleeping", card.sleeping);
        out.string("fav", &budgeted_uri(card.png.as_deref(), &mut budget));
        // --- tab options --- only what is there, so a card without them reads as before.
        if let Some(uri) = card.thumb.as_deref().and_then(crate::thumbnail::data_uri) {
            out.string("thumb", &uri);
        }
        if let Some(memory) = card.memory_mb {
            out.uint("mem", u64::from(memory.min(99_999)));
        }
        if card.preview {
            out.bool("preview", true);
        }
        // --- end tab options ---
    })
}

/// `{"v":1,"t":"hover","tok":..,"kind":"island",...}`. Same caps as [`card_json`]; the name and
/// hint are capped at `MAX_GROUP_NAME_CHARS`.
/// `edit`: the menu was opened to edit the group, so the page focuses and selects the name field
/// (`"edit":true`, left out otherwise).
pub fn island_json(tok: u32, island: &HoverIsland, edit: bool) -> String {
    let mut budget = MAX_HOVER_FAV_TEXT;
    let hidden = island.rows.len().saturating_sub(MAX_HOVER_ROWS);
    let swatches = island.swatches.len().min(MAX_HOVER_SWATCHES);
    super::json::Json::object(|out| {
        out.int("v", 1);
        out.string("t", "hover");
        out.uint("tok", u64::from(tok));
        out.string("kind", "island");
        out.string("name", truncate_chars(&island.name, MAX_GROUP_NAME_CHARS));
        out.string("hint", truncate_chars(&island.hint, MAX_GROUP_NAME_CHARS));
        out.uint("slot", island.slot.min(swatches.saturating_sub(1)) as u64);
        out.array("swatches", |items| {
            for colour in island.swatches.iter().take(MAX_HOVER_SWATCHES) {
                items.string(safe_colour_or_empty(colour));
            }
        });
        write_hover_rows(out, &island.rows, &mut budget);
        out.uint("more", (island.more + hidden) as u64);
        out.string("close", truncate_chars(&island.close, MAX_GROUP_NAME_CHARS));
        if edit {
            out.bool("edit", true);
        }
    })
}

/// `{"v":1,"t":"hoverhide"}`: the layer was hidden; the page clears its content.
pub fn hover_hide_json() -> String {
    "{\"v\":1,\"t\":\"hoverhide\"}".to_owned()
}
// --- end hover layer ---

// --- omnibox suggest ---
/// Most rows in one `suggest` message, the default row included.
pub const MAX_SUGGEST_ITEMS: usize = 20;
/// Longest suggestion text and URL sent to the page, in UTF-16 code units: the unit the page
/// validates in (JavaScript string length), so an emoji-heavy row is cut here instead of rejected
/// there. Cuts fall on character boundaries.
pub const MAX_SUGGEST_TEXT_CHARS: usize = 256;
/// Widest dropdown Rust may ask for, in CSS pixels.
pub const MAX_SUGGEST_WIDTH: u32 = 4000;
/// Row kinds on the wire: a search, a typed or completed address, history, a bookmark, an open tab.
pub const SUGGEST_KINDS: [&str; 6] = ["search", "url", "hist", "bm", "tab", "calc"];

/// One dropdown row as the page shows it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SuggestItem {
    /// One of [`SUGGEST_KINDS`]; anything else is sent as `url`.
    pub kind: String,
    /// What the omnibox shows while the row is selected.
    pub text: String,
    pub title: String,
    /// Display form of the address; empty for a search row.
    pub url: String,
    /// A favicon PNG, when one is known.
    pub png: Option<Vec<u8>>,
    /// Show the kind badge on this row (`dd_always_badge`); sent as `"bd":true` only when set.
    pub badge: bool,
}

/// `{"v":1,"t":"suggest","tok":..,"seq":..,"w":..,"sel":..,"q":..,"items":[{"k","text","title","url","fav"?,"bd"?}]}`.
/// `seq` is the edit the list answers; `tok` is the hover layer's content token (`0` for the
/// toolbar's copy, which carries no favicons); `w` is the dropdown width in CSS pixels; `q` is the
/// typed text the rows answer (capped at twice `MAX_SUGGEST_TEXT_CHARS` UTF-16 units), used to emphasise
/// matches. At most `MAX_SUGGEST_ITEMS` rows are sent, with text and URL capped at
/// `MAX_SUGGEST_TEXT_CHARS` UTF-16 units and titles at `MAX_TAB_TITLE_CHARS` characters (so never
/// past the page's title limit). `sel` is clamped to the rows sent. No rows closes the list.
pub fn suggest_json(tok: u32, seq: u32, w: u32, sel: usize, q: &str, items: &[SuggestItem]) -> String {
    let mut budget = MAX_HOVER_FAV_TEXT;
    let items = &items[..items.len().min(MAX_SUGGEST_ITEMS)];
    super::json::Json::object(|out| {
        out.int("v", 1);
        out.string("t", "suggest");
        out.uint("tok", u64::from(tok));
        out.uint("seq", u64::from(seq));
        out.uint("w", u64::from(w.min(MAX_SUGGEST_WIDTH)));
        out.uint("sel", sel.min(items.len().saturating_sub(1)) as u64);
        out.string("q", truncate_utf16(q, MAX_SUGGEST_TEXT_CHARS * 2));
        out.array("items", |list| {
            for item in items {
                list.object(|row| {
                    let kind = SUGGEST_KINDS.iter().find(|k| **k == item.kind).copied().unwrap_or("url");
                    row.string("k", kind);
                    row.string("text", truncate_utf16(&item.text, MAX_SUGGEST_TEXT_CHARS));
                    row.string("title", truncate_chars(&item.title, MAX_TAB_TITLE_CHARS));
                    row.string("url", truncate_utf16(&item.url, MAX_SUGGEST_TEXT_CHARS));
                    let fav = budgeted_uri(item.png.as_deref(), &mut budget);
                    if !fav.is_empty() {
                        row.string("fav", &fav);
                    }
                    if item.badge {
                        row.bool("bd", true);
                    }
                });
            }
        });
    })
}

/// `{"v":1,"t":"suggestSel","seq":..,"sel":..}`: the keyboard selection moved (hover layer only).
pub fn suggest_sel_json(seq: u32, sel: usize) -> String {
    format!("{{\"v\":1,\"t\":\"suggestSel\",\"seq\":{seq},\"sel\":{}}}", sel.min(MAX_SUGGEST_ITEMS - 1))
}

/// `{"v":1,"t":"suggestOpen","on":..}` (toolbar only): whether the dropdown is on screen under the
/// pill, so the pill joins it as one surface. Sent when the popup is shown and again once it is
/// fully hidden (after its close animation), never per keystroke. Independent of the toolbar's
/// row copy, which drives the keyboard and is dropped as soon as a close starts.
pub fn suggest_open_json(on: bool) -> String {
    format!("{{\"v\":1,\"t\":\"suggestOpen\",\"on\":{on}}}")
}
// --- end omnibox suggest ---

/// `{"v":1,"t":"menuOpen","on":..}` (toolbar only): whether the main menu is open, so the toolbar's
/// menu button shows it (`aria-expanded`, the pressed bubble and its spread dots). Sent when the
/// menu opens and again when it closes, from the native pressed state (`Hit::MainMenu`).
pub fn menu_open_json(on: bool) -> String {
    format!("{{\"v\":1,\"t\":\"menuOpen\",\"on\":{on}}}")
}

/// The favicon gate shared by `fav` and `railfav`: a PNG of at most `MAX_FAVICON_BYTES` whose IHDR
/// size is in range.
fn png_is_sendable(png: &[u8]) -> bool {
    png.len() <= MAX_FAVICON_BYTES && png.starts_with(&PNG_SIGNATURE) && png_size_ok(png)
}

/// One left rail button as the rail view shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RailItem {
    /// Wire key (see [`RailKeyWire`]).
    pub key: String,
    /// Icon name: `home`, `customize`, `plus`, `heart`, `clock`, `dots`, `apptile`, `letter`, or
    /// `g:` followed by a workspace glyph name.
    pub icon: String,
    pub label: String,
    /// The current workspace, or the open panel of its kind.
    pub active: bool,
    pub dot: bool,
    /// CSS colour from the safe set, or `""` for the theme accent.
    pub accent: String,
    /// A favicon is cached for this key (`railfav` follows).
    pub has_favicon: bool,
    /// --- tab stacks and workspaces (T10) --- a workspace's tab count badge, 0 for none (`n`).
    pub count: u32,
    /// The emoji a workspace shows instead of its glyph, `""` for none.
    pub emoji: String,
}

/// Largest tab count a rail badge carries (it shows "99+" beyond 99).
pub const MAX_RAIL_COUNT: u32 = 9999;

/// `{"v":1,"t":"rail","items":[...]}`: the whole rail, in order. At most `MAX_RAIL_ITEMS` items are
/// sent. Labels are capped at `MAX_RAIL_LABEL_CHARS` characters; an accent that is not a safe CSS
/// colour is sent as `""`. `n` and `emoji` ride only on items that have them.
pub fn rail_json(items: &[RailItem]) -> String {
    let mut out = String::from("{\"v\":1,\"t\":\"rail\",\"items\":[");
    for (index, item) in items.iter().take(MAX_RAIL_ITEMS).enumerate() {
        if index > 0 {
            out.push(',');
        }
        let accent = if is_safe_css_colour(&item.accent) { item.accent.as_str() } else { "" };
        out.push_str(&format!(
            "{{\"k\":{},\"icon\":{},\"label\":{},\"active\":{},\"dot\":{},\"accent\":{},\"fav\":{}",
            json_string(&item.key),
            json_string(&item.icon),
            json_string(truncate_chars(&item.label, MAX_RAIL_LABEL_CHARS)),
            item.active,
            item.dot,
            json_string(accent),
            item.has_favicon,
        ));
        // --- tab stacks and workspaces (T10) ---
        if item.count > 0 {
            out.push_str(&format!(",\"n\":{}", item.count.min(MAX_RAIL_COUNT)));
        }
        if let Some(emoji) = crate::workspaces::clean_emoji(&item.emoji) {
            out.push_str(&format!(",\"emoji\":{}", json_string(&emoji)));
        }
        out.push('}');
    }
    out.push_str("]}");
    out
}

/// `{"v":1,"t":"railfav","k":...,"uri":"data:image/png;base64,..."}` for a rail button's favicon.
/// `None` under the same gate as `fav_json`.
pub fn railfav_json(key: &str, png: &[u8]) -> Option<String> {
    if !png_is_sendable(png) {
        return None;
    }
    Some(format!(
        "{{\"v\":1,\"t\":\"railfav\",\"k\":{},\"uri\":\"data:image/png;base64,{}\"}}",
        json_string(key),
        base64_encode(png)
    ))
}

/// Reads the IHDR chunk, which must come first: its type at bytes 12..16, then the big-endian width
/// and height at 16..24. Both must be within `1..=MAX_FAVICON_DIMENSION`.
fn png_size_ok(png: &[u8]) -> bool {
    if png.len() < 24 || &png[12..16] != b"IHDR" {
        return false;
    }
    let width = u32::from_be_bytes([png[16], png[17], png[18], png[19]]);
    let height = u32::from_be_bytes([png[20], png[21], png[22], png[23]]);
    let sides = 1..=MAX_FAVICON_DIMENSION;
    sides.contains(&width) && sides.contains(&height)
}

/// Commands that open a native menu or popup, or move or caption the window. A host lets at most
/// one of these through per `POPUP_COMMAND_INTERVAL`.
pub fn is_popup_command(command: &Command) -> bool {
    matches!(
        command,
        Command::BeginDrag
            | Command::Caption(_)
            | Command::Open(OpenTarget::Menu | OpenTarget::Site | OpenTarget::Split | OpenTarget::Reader | OpenTarget::Translate | OpenTarget::Feeds)
            | Command::Tool { .. } // --- toolbars and feeds (thread T13) ---
            | Command::DownloadsToggle { .. }
            | Command::ExtensionsButton { .. }
            | Command::Tab { action: TabAction::Menu, .. }
            | Command::Group { action: GroupAction::Menu, .. }
            // --- vertical sidebar (lane S) ---
            | Command::Side(SideAction::Workspace)
            // --- end vertical sidebar ---
            | Command::Rail { action: RailAction::Menu, .. }
    )
}

/// Token bucket bounding how fast one host may send messages: each message takes one token, and
/// tokens refill at `per_second` up to `burst`. Time is passed in, so the bucket has no clock of its
/// own. A new bucket starts full.
#[derive(Clone, Debug, PartialEq)]
pub struct TokenBucket {
    burst: f64,
    per_second: f64,
    tokens: f64,
    last: Option<Instant>,
}

impl TokenBucket {
    pub fn new(burst: u32, per_second: u32) -> Self {
        Self {
            burst: f64::from(burst),
            per_second: f64::from(per_second),
            tokens: f64::from(burst),
            last: None,
        }
    }

    /// Takes one token at `now`. False means the message is over the limit and must be dropped.
    pub fn take(&mut self, now: Instant) -> bool {
        if let Some(last) = self.last {
            let elapsed = now.saturating_duration_since(last).as_secs_f64();
            self.tokens = (self.tokens + elapsed * self.per_second).min(self.burst);
        }
        self.last = Some(now);
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            true
        } else {
            false
        }
    }
}

/// Lets one event through per `interval`. Events inside the interval are dropped and do not restart
/// it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Throttle {
    interval: Duration,
    last: Option<Instant>,
}

impl Throttle {
    pub fn new(interval: Duration) -> Self {
        Self {
            interval,
            last: None,
        }
    }

    /// True when the event at `now` may pass; it then starts the interval.
    pub fn allow(&mut self, now: Instant) -> bool {
        if let Some(last) = self.last
            && now.saturating_duration_since(last) < self.interval
        {
            return false;
        }
        self.last = Some(now);
        true
    }
}

/// The first `max` characters of `text`, cut on a character boundary.
fn truncate_chars(text: &str, max: usize) -> &str {
    match text.char_indices().nth(max) {
        Some((index, _)) => &text[..index],
        None => text,
    }
}

/// Truncates to UTF-16 code units, matching JavaScript string length.
fn truncate_utf16(text: &str, max: usize) -> &str {
    let mut units = 0;
    for (index, ch) in text.char_indices() {
        if units + ch.len_utf16() > max {
            return &text[..index];
        }
        units += ch.len_utf16();
    }
    text
}

/// Standard base64 (RFC 4648 section 4) with `=` padding.
pub fn base64_encode(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] =
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = u32::from(chunk.get(1).copied().unwrap_or(0));
        let b2 = u32::from(chunk.get(2).copied().unwrap_or(0));
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(char::from(ALPHABET[((n >> 18) & 63) as usize]));
        out.push(char::from(ALPHABET[((n >> 12) & 63) as usize]));
        out.push(if chunk.len() > 1 {
            char::from(ALPHABET[((n >> 6) & 63) as usize])
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            char::from(ALPHABET[(n & 63) as usize])
        } else {
            '='
        });
    }
    out
}

/// Accepts only `#` followed by 3, 4, 6 or 8 hex digits, or a lowercase `rgb(`/`rgba(` call whose
/// arguments are digits, commas, dots, spaces and percent signs. Everything else is rejected, so
/// the value cannot carry `;`, `}`, `(` nesting, `url(` or `expression(`.
pub fn is_safe_css_colour(value: &str) -> bool {
    if value.len() > 64 {
        return false;
    }
    if let Some(hex) = value.strip_prefix('#') {
        return matches!(hex.len(), 3 | 4 | 6 | 8) && hex.bytes().all(|b| b.is_ascii_hexdigit());
    }
    let args = value
        .strip_prefix("rgba(")
        .or_else(|| value.strip_prefix("rgb("))
        .and_then(|rest| rest.strip_suffix(')'));
    match args {
        Some(args) => {
            args.bytes().any(|b| b.is_ascii_digit())
                && args
                    .bytes()
                    .all(|b| b.is_ascii_digit() || matches!(b, b',' | b'.' | b' ' | b'%'))
        }
        None => false,
    }
}

fn format_scale(scale: f32) -> String {
    if scale.is_finite() && scale > 0.0 {
        format!("{scale}")
    } else {
        "1".to_string()
    }
}

/// Encodes `text` as a JSON string literal. Besides the mandatory escapes it writes `<` and the
/// two line separators as `\u` escapes, so the output is safe inside a script context too.
pub(crate) fn json_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    push_json_string(&mut out, text);
    out
}

/// Appends [`json_string`] of `text` to `out`. Text between two escapes is copied in one piece.
pub(crate) fn push_json_string(out: &mut String, text: &str) {
    use std::fmt::Write;
    out.push('"');
    let mut copied = 0;
    for (at, c) in text.char_indices() {
        let escape = match c {
            '"' => "\\\"",
            '\\' => "\\\\",
            '\n' => "\\n",
            '\r' => "\\r",
            '\t' => "\\t",
            '\u{8}' => "\\b",
            '\u{c}' => "\\f",
            // Written as a `\u` escape below.
            '<' | '\u{2028}' | '\u{2029}' => "",
            c if (c as u32) < 0x20 => "",
            _ => continue,
        };
        out.push_str(&text[copied..at]);
        if escape.is_empty() {
            let _ = write!(out, "\\u{:04x}", c as u32);
        } else {
            out.push_str(escape);
        }
        copied = at + c.len_utf8();
    }
    out.push_str(&text[copied..]);
    out.push('"');
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok(raw: &str) -> Command {
        parse_command(raw).unwrap_or_else(|e| panic!("{raw:?} rejected: {e}"))
    }

    #[test]
    fn interaction_diagnostics_are_closed_numeric_non_action_messages() {
        for event in ["armed","enter_capture","enter_bubble","focus_in","focus_out"] {
            assert!(matches!(parse_command(&format!(r#"{{"v":1,"t":"interaction","e":"{event}","n":65535}}"#)),Ok(Command::Interaction{..})));
        }
        for raw in [r#"{"v":1,"t":"interaction","e":"url","n":0}"#,r#"{"v":1,"t":"interaction","e":"armed","n":65536}"#,r#"{"v":1,"t":"interaction","e":"armed","n":-1}"#,r#"{"v":1,"t":"interaction","e":"armed","n":0,"text":"secret"}"#,r#"{"v":1,"t":"interaction","e":"armed","n":0,"n":1}"#] {
            assert!(parse_command(raw).is_err(),"{raw}");
        }
    }
    #[test]
    fn composer_messages_carry_text_and_a_rectangle_and_nothing_else() {
        assert_eq!(
            ok(r#"{"v":1,"t":"compose","tok":3,"name":"Work"}"#),
            Command::PopupCompose { tok: 3, name: "Work".into(), url: None },
        );
        assert_eq!(
            ok(r#"{"v":1,"t":"compose","tok":3,"name":"Mail","url":"https://mail.example/"}"#),
            Command::PopupCompose { tok: 3, name: "Mail".into(), url: Some("https://mail.example/".into()) },
        );
        assert_eq!(
            ok(r#"{"v":1,"t":"composeopen","a":"workspace-new","r":"4,8,120,28"}"#),
            Command::ComposerOpen { mode: ComposerMode::WorkspaceNew, id: None, name: None, url: None, rect: HoverRect { x: 4, y: 8, w: 120, h: 28 } },
        );
        assert_eq!(
            ok(r#"{"v":1,"t":"composeopen","a":"app-add","name":"Spotify","url":"https://open.spotify.com/","r":"1,2,3,4"}"#),
            Command::ComposerOpen {
                mode: ComposerMode::AppAdd, id: None, name: Some("Spotify".into()), url: Some("https://open.spotify.com/".into()),
                rect: HoverRect { x: 1, y: 2, w: 3, h: 4 },
            },
        );
        assert!(matches!(
            ok(r#"{"v":1,"t":"composeopen","a":"app-edit","id":9,"r":"1,2,3,4"}"#),
            Command::ComposerOpen { mode: ComposerMode::AppEdit, id: Some(9), .. }
        ));
        for raw in [
            r#"{"v":1,"t":"compose","tok":3}"#,
            r#"{"v":1,"t":"compose","tok":3,"name":"x","extra":1}"#,
            r#"{"v":1,"t":"compose","name":"x"}"#,
            r#"{"v":1,"t":"composeopen","a":"app-edit","r":"1,2,3,4"}"#,
            r#"{"v":1,"t":"composeopen","a":"app-add","id":1,"r":"1,2,3,4"}"#,
            r#"{"v":1,"t":"composeopen","a":"workspace-new","url":"https://x.test/","r":"1,2,3,4"}"#,
            r#"{"v":1,"t":"composeopen","a":"delete","r":"1,2,3,4"}"#,
            r#"{"v":1,"t":"composeopen","a":"app-add"}"#,
        ] {
            assert!(parse_command(raw).is_err(), "{raw}");
        }
        let long = "a".repeat(MAX_COMPOSER_NAME_CHARS + 1);
        assert!(parse_command(&format!(r#"{{"v":1,"t":"compose","tok":3,"name":"{long}"}}"#)).is_err());
    }

    fn err(raw: &str) -> ProtocolError {
        match parse_command(raw) {
            Ok(command) => panic!("{raw:?} accepted as {command:?}"),
            Err(error) => error,
        }
    }

    fn sample_state() -> ViewState {
        ViewState {
            scale: 1.0,
            pillx: 0,
            pillw: 0,
            menux: 0,
            solid: false,
            dark: true,
            back: false,
            forward: false,
            loading: false,
            split: false,
            bookmarked: false,
            progress: 0,
            show_progress: true,
            security: Security::Secure,
            label: "Secure".to_string(),
            permblocked: false,
            zoom: 100,
            show_zoom: true,
            private: false,
            reader: crate::reader::Pill::Hidden,
            translate: crate::translate::Pill::Hidden,
            font_scale: 100,
            ui_font: String::new(),
            density: crate::layout_prefs::UiDensity::Regular,
            compact_menus: false,
            look: crate::window_prefs::Look::default(), // --- window and panels (thread T9) ---
            bar: BarItems::default(),
            theme: Vec::new(),
        }
    }

    #[test]
    fn theme_only_ignores_toolbar_fields_and_tracks_theme() {
        let mut base = sample_state();
        base.theme = vec![("bg", "#101010".to_string())];
        let mut busy = base.clone();
        busy.loading = true;
        busy.label = "Loading".to_string();
        busy.zoom = 150;
        busy.progress = 40;
        assert_ne!(base.to_json(), busy.to_json());
        assert_eq!(base.theme_only().to_json(), busy.theme_only().to_json());

        let mut light = base.clone();
        light.dark = false;
        assert_ne!(base.theme_only().to_json(), light.theme_only().to_json());
        let mut retoned = base.clone();
        retoned.theme = vec![("bg", "#202020".to_string())];
        assert_ne!(base.theme_only().to_json(), retoned.theme_only().to_json());
    }

    #[test]
    fn rust_messages_match_committed_fixture() {
        let mut leader = plain_tab(7, "Group <one>");
        leader.group = 42;
        leader.leader = true;
        leader.group_name = "Work & Play".to_owned();
        leader.group_colour = 2;
        leader.group_size = 2;
        leader.has_favicon = true;
        let mut member = plain_tab(8, "Second 😀");
        member.group = 42;
        member.collapsed = true;
        let mut hidden = plain_tab(9, "Private browsing");
        hidden.private = true;
        let png = png_with_size(16, 16, 24);
        let mut state = sample_state();
        state.private = true;
        state.scale = 1.25;
        state.pillw = 624;
        state.menux = 627;
        state.solid = true;
        state.theme = vec![("bg", "#123456".to_owned()), ("text", "#fff".to_owned())];
        let rail = [rail_item("home", "Home", ""), rail_item("app:5", "Mail & More", "#abc")];
        let snap = snap_json("history", |d| { d.array("items", |_| {}); d.int("count", 0); }).unwrap();
        let content = format!(
            "{{\"tabs\":{},\"fav\":{},\"rail\":{},\"railfav\":{},\"state\":{},\"setText\":{},\"completion\":{},\"panelshow\":{},\"layout\":{},\"snap\":{}}}\n",
            tabs_json(7, &[leader, member, hidden]),
            fav_json(7, &png).expect("fixture PNG"),
            rail_json(&rail),
            railfav_json("app:5", &png).expect("fixture PNG"),
            state.to_json(),
            set_text_json("https://example.test/😀", false),
            completion_json(9, ".test/"),
            panelshow_json("history").expect("panel token"),
            layout_json(LayoutMode::Vertical { right: false, rail: false, float: false }),
            snap,
        );
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("ui/test/fixtures/rust-messages.json");
        if std::env::var_os("BOWSER_WRITE_FIXTURES").is_some_and(|value| value == "1") {
            std::fs::create_dir_all(path.parent().expect("fixtures directory")).expect("create fixtures directory");
            std::fs::write(&path, content).expect("write Rust messages fixture");
        } else {
            assert_eq!(std::fs::read_to_string(path).expect("committed Rust messages fixture"), content);
        }
    }

    // --- vertical sidebar (lane S) ---
    #[test]
    fn sidebar_messages_match_own_committed_fixture() {
        let content = format!(
            "{{\"layoutVertical\":{},\"layoutHorizontal\":{},\"workspace\":{}}}\n",
            layout_json(LayoutMode::Vertical { right: false, rail: false, float: false }),
            layout_json(LayoutMode::Horizontal { bottom: false }),
            workspace_json("Work & Play", "g:code").expect("workspace glyph"),
        );
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("ui/test/fixtures/sidebar-messages.json");
        if std::env::var_os("BOWSER_WRITE_FIXTURES").is_some_and(|value| value == "1") {
            std::fs::create_dir_all(path.parent().expect("fixtures directory")).expect("create fixtures directory");
            std::fs::write(&path, content).expect("write sidebar messages fixture");
        } else {
            assert_eq!(std::fs::read_to_string(path).expect("committed sidebar messages fixture"), content);
        }
    }

    #[test]
    fn layout_sync_is_required_after_mode_changes_and_host_ready() {
        assert!(layout_needs_sync(None, LayoutMode::Vertical { right: false, rail: false, float: false }));
        assert!(layout_needs_sync(Some(LayoutMode::Horizontal { bottom: false }), LayoutMode::Vertical { right: false, rail: false, float: false }));
        assert!(!layout_needs_sync(Some(LayoutMode::Vertical { right: false, rail: false, float: false }), LayoutMode::Vertical { right: false, rail: false, float: false }));
    }

    #[test]
    fn parses_side_commands_strictly() {
        assert_eq!(ok(r#"{"v":1,"t":"side","a":"workspace"}"#), Command::Side(SideAction::Workspace));
        assert_eq!(ok(r#"{"v":1,"t":"side","a":"newtab"}"#), Command::Side(SideAction::NewTab));
        assert_eq!(ok(r#"{"v":1,"t":"side","a":"collapse"}"#), Command::Side(SideAction::Collapse));
        assert_eq!(ok(r#"{"v":1,"t":"side","a":"hover","on":true}"#), Command::Side(SideAction::Hover(true)));
        assert_eq!(ok(r#"{"v":1,"t":"side","a":"hover","on":false}"#), Command::Side(SideAction::Hover(false)));
        assert!(parse_command(r#"{"v":1,"t":"side","a":"collapse","id":1}"#).is_err());
        assert!(parse_command(r#"{"v":1,"t":"side","a":"menu"}"#).is_err());
        assert!(parse_command(r#"{"v":1,"t":"side","a":"workspace","id":1}"#).is_err());
        assert!(parse_command(r#"{"v":1,"t":"side","a":"hover"}"#).is_err());
        assert!(parse_command(r#"{"v":1,"t":"side","a":"hover","on":"true"}"#).is_err());
        assert!(parse_command(r#"{"v":1,"t":"side","a":"collapse","on":true}"#).is_err());
        assert!(parse_command(r#"{"v":1,"t":"side","a":"newtab","on":false}"#).is_err());
        assert!(!is_popup_command(&Command::Side(SideAction::Hover(true))));
    }
    // --- end vertical sidebar ---

    #[test]
    fn foundation_commands_accept_boundaries_and_reject_bad_fields() {
        let cases = [
            r#"{"v":1,"t":"panel","a":"dismiss"}"#,
            r#"{"v":1,"t":"hist","a":"open","id":9007199254740991,"n":-2147483648}"#,
            r#"{"v":1,"t":"bm","a":"move","id":1,"parent":2,"before":3}"#,
            r#"{"v":1,"t":"cust","a":"rename","text":"hello","url":"https://example.test/"}"#,
            r#"{"v":1,"t":"size","tok":4294967295,"w":1,"h":4000}"#,
            r#"{"v":1,"t":"pick","tok":0,"id":4294967295}"#,
            r#"{"v":1,"t":"dismiss","tok":0}"#,
            r#"{"v":1,"t":"act","tok":4294967295,"id":4294967295,"n":7}"#,
            r#"{"v":1,"t":"ren","a":"save","text":"Work"}"#,
        ];
        for raw in cases { assert!(parse_command(raw).is_ok(), "{raw}"); }
        assert_eq!(ok(r#"{"v":1,"t":"act","tok":3,"id":2,"n":1}"#), Command::PopupAct { tok: 3, id: 2, n: 1 });
        assert!(matches!(ok(r#"{"v":1,"t":"ren","a":"cancel"}"#), Command::Panel { kind: PanelType::Rename, .. }));
        for raw in [
            r#"{"v":1,"t":"hist","a":"open","extra":1}"#,
            r#"{"v":1,"t":"hist","a":"open","a":"close"}"#,
            r#"{"v":1,"t":"hist","a":1}"#,
            r#"{"v":1,"t":"hist","a":"Open"}"#,
            r#"{"v":1,"t":"hist","a":"abcdefghijklmnopqrstuvwxyz"}"#,
            r#"{"v":1,"t":"hist","a":"open","id":9007199254740992}"#,
            r#"{"v":1,"t":"hist","a":"open","id":-1}"#,
            r#"{"v":1,"t":"hist","a":"open","parent":9007199254740992}"#,
            r#"{"v":1,"t":"hist","a":"open","before":-1}"#,
            r#"{"v":1,"t":"hist","a":"open","n":2147483648}"#,
            r#"{"v":1,"t":"hist","a":"open","url":false}"#,
            r#"{"v":1,"t":"hist","a":"open","id":1,"parent":2,"before":3,"n":4}"#,
            r#"{"v":1,"t":"hist","a":"open","id":1,"parent":2,"before":3,"a":"again"}"#,
            r#"{"v":1,"t":"hist","a":"open","on":"true"}"#,
            r#"{"v":1,"t":"size","tok":0,"w":0,"h":4}"#,
            r#"{"v":1,"t":"pick","tok":4294967296,"id":1}"#,
            // `act`: every field required, `n` a small choice, nothing extra.
            r#"{"v":1,"t":"act","tok":1,"id":1}"#,
            r#"{"v":1,"t":"act","tok":1,"id":1,"n":8}"#,
            r#"{"v":1,"t":"act","tok":1,"id":1,"n":-1}"#,
            r#"{"v":1,"t":"act","tok":1,"id":1,"n":1.5}"#,
            r#"{"v":1,"t":"act","tok":1,"id":1,"n":"1"}"#,
            r#"{"v":1,"t":"act","tok":1,"id":4294967296,"n":1}"#,
            r#"{"v":1,"t":"act","tok":1,"id":1,"n":1,"on":true}"#,
            r#"{"v":1,"t":"ren","a":"save","text":false}"#,
            r#"{"v":1,"t":"ren","a":"Save"}"#,
        ] { assert!(parse_command(raw).is_err(), "{raw}"); }
        let long_name = format!(r#"{{"v":1,"t":"ren","a":"save","text":"{}"}}"#, "x".repeat(MAX_TEXT_CHARS + 1));
        assert!(parse_command(&long_name).is_err());
        let long = format!(r#"{{"v":1,"t":"notes","a":"save","text":"{}"}}"#, "x".repeat(MAX_TEXT_CHARS + 1));
        assert!(parse_command(&long).is_err());
        let long_url = format!(r#"{{"v":1,"t":"bm","a":"open","url":"{}"}}"#, "é".repeat(MAX_TEXT_CHARS + 1));
        assert!(parse_command(&long_url).is_err());
        assert_eq!(
            err(r#"{"v":1,"t":"hist","a":"open","id":1,"parent":2,"before":3,"a":"again"}"#),
            ProtocolError::TooManyFields,
        );
    }

    #[test]
    fn foundation_message_builders_have_exact_shapes() {
        assert_eq!(panelshow_json("history").as_deref(), Some(r#"{"v":1,"t":"panelshow","p":"history"}"#));
        assert_eq!(panelshow_json("History"), None);
        assert_eq!(flyout_json(22), r#"{"v":1,"t":"flyout","caret":22}"#);
        assert_eq!(flyout_json(-1), r#"{"v":1,"t":"flyout","caret":-1}"#);
        assert_eq!(flyout_json(MAX_FLYOUT_CARET + 1), r#"{"v":1,"t":"flyout","caret":-1}"#);
        assert_eq!(layout_json(LayoutMode::Vertical { right: false, rail: false, float: false }), r#"{"v":1,"t":"layout","mode":"vertical"}"#);
        assert_eq!(layout_json(LayoutMode::Horizontal { bottom: false }), r#"{"v":1,"t":"layout","mode":"horizontal"}"#);
        // The far side rides only when the tabs are there, so the near-side shape is unchanged.
        assert_eq!(layout_json(LayoutMode::Vertical { right: true, rail: false, float: false }), r#"{"v":1,"t":"layout","mode":"vertical","side":"right"}"#);
        assert_eq!(layout_json(LayoutMode::Horizontal { bottom: true }), r#"{"v":1,"t":"layout","mode":"horizontal","side":"bottom"}"#);
        assert_eq!(layout_json(LayoutMode::Vertical { right: false, rail: true, float: false }), r#"{"v":1,"t":"layout","mode":"vertical","rail":true}"#);
        assert_eq!(layout_json(LayoutMode::Vertical { right: true, rail: true, float: false }), r#"{"v":1,"t":"layout","mode":"vertical","side":"right","rail":true}"#);
        assert!(layout_needs_sync(Some(LayoutMode::Vertical { right: false, rail: false, float: false }), LayoutMode::Vertical { right: true, rail: false, float: false }));
        assert!(layout_needs_sync(Some(LayoutMode::Vertical { right: false, rail: false, float: false }), LayoutMode::Vertical { right: false, rail: true, float: false }));
        // --- floating zen sidebar --- the card flag rides last, and a change of it is sent again.
        assert_eq!(layout_json(LayoutMode::Vertical { right: false, rail: true, float: true }), r#"{"v":1,"t":"layout","mode":"vertical","rail":true,"float":true}"#);
        assert_eq!(layout_json(LayoutMode::Vertical { right: true, rail: false, float: true }), r#"{"v":1,"t":"layout","mode":"vertical","side":"right","float":true}"#);
        assert!(layout_needs_sync(Some(LayoutMode::Vertical { right: false, rail: true, float: false }), LayoutMode::Vertical { right: false, rail: true, float: true }));
        // --- vertical sidebar (lane S) ---
        assert_eq!(workspace_json("Work & Play", "g:code").as_deref(), Some(r#"{"v":1,"t":"workspace","name":"Work & Play","icon":"g:code"}"#));
        assert_eq!(workspace_json("Work", "javascript:alert(1)"), None);
        // --- T10 --- the emoji rides only when set and clean.
        assert_eq!(workspace_json_with("Work", "g:code", Some("🚀"), true).as_deref(), Some(r#"{"v":1,"t":"workspace","name":"Work","icon":"g:code","emoji":"🚀"}"#));
        assert_eq!(workspace_json_with("Work", "g:code", Some("a b"), true), workspace_json("Work", "g:code"));
        assert_eq!(workspace_json_with("Work", "g:code", None, false).as_deref(), Some(r#"{"v":1,"t":"workspace","name":"Work","icon":"g:code","off":true}"#));
        // --- end vertical sidebar ---
        assert_eq!(snap_json("history", |d| d.int("count", 0)).as_deref(), Some(r#"{"v":1,"t":"snap","p":"history","d":{"count":0}}"#));
        assert_eq!(snap_json("History", |_| {}), None);
    }

    #[test]
    fn parses_ready_and_escape() {
        assert_eq!(ok(r#"{"v":1,"t":"ready"}"#), Command::Ready);
        assert_eq!(ok(r#"{"v":1,"t":"escape"}"#), Command::Escape);
    }

    #[test]
    fn size_accepts_a_submenu_as_two_cards_and_rejects_a_partial_one() {
        assert_eq!(
            ok(r#"{"v":1,"t":"size","tok":7,"w":240,"h":400,"c":"8,0,140,400,152,280,88,92"}"#),
            Command::PopupSize {
                tok: 7,
                w: 240,
                h: 400,
                cards: Some(MenuCards {
                    parent_x: 8,
                    parent_y: 0,
                    parent_w: 140,
                    parent_h: 400,
                    child_x: 152,
                    child_y: 280,
                    child_w: 88,
                    child_h: 92,
                    grand_x: 0,
                    grand_y: 0,
                    grand_w: 0,
                    grand_h: 0,
                }),
            }
        );
        assert_eq!(
            ok(r#"{"v":1,"t":"size","tok":1,"w":10,"h":10}"#),
            Command::PopupSize { tok: 1, w: 10, h: 10, cards: None }
        );
        assert!(parse_command(r#"{"v":1,"t":"size","tok":1,"w":10,"h":10,"c":"0,0,0,10,0,0,10,10"}"#).is_err());
        assert!(parse_command(r#"{"v":1,"t":"size","tok":1,"w":10,"h":10,"c":"0,0,10,10,0,4001,10,10"}"#).is_err());
        // The parent card alone (a menu with submenus, none open): the child is absent, width 0.
        assert_eq!(
            ok(r#"{"v":1,"t":"size","tok":1,"w":718,"h":300,"c":"354,0,280,300"}"#),
            Command::PopupSize {
                tok: 1,
                w: 718,
                h: 300,
                cards: Some(MenuCards {
                    parent_x: 354,
                    parent_y: 0,
                    parent_w: 280,
                    parent_h: 300,
                    child_x: 0,
                    child_y: 0,
                    child_w: 0,
                    child_h: 0,
                    grand_x: 0,
                    grand_y: 0,
                    grand_w: 0,
                    grand_h: 0,
                }),
            }
        );
        assert!(parse_command(r#"{"v":1,"t":"size","tok":1,"w":10,"h":10,"c":"0,0,0,10"}"#).is_err());
        assert!(parse_command(r#"{"v":1,"t":"size","tok":1,"w":10,"h":10,"c":"0,0,10"}"#).is_err());
        assert!(parse_command(r#"{"v":1,"t":"size","tok":1,"w":10,"h":10,"c":"0,0,10,10,0,0"}"#).is_err());
        assert!(parse_command(r#"{"v":1,"t":"size","tok":1,"w":10,"h":10,"c":"0,0,10,10,0,0,10,10,1"}"#).is_err());
        // A second child card cascading from the first: twelve integers, never more.
        let Command::PopupSize { cards: Some(cards), .. } = ok(r#"{"v":1,"t":"size","tok":1,"w":2000,"h":600,"c":"708,0,280,500,350,40,354,200,0,80,300,160"}"#) else { panic!("cards") };
        assert_eq!((cards.child_x, cards.child_w, cards.grand_x, cards.grand_y, cards.grand_w, cards.grand_h), (350, 354, 0, 80, 300, 160));
        assert!(parse_command(r#"{"v":1,"t":"size","tok":1,"w":10,"h":10,"c":"0,0,10,10,0,0,10,10,0,0,0,10"}"#).is_err());
        assert!(parse_command(r#"{"v":1,"t":"size","tok":1,"w":10,"h":10,"c":"0,0,10,10,0,0,10,10,0,0,10,10,0,0,10,10"}"#).is_err());
    }

    #[test]
    fn parses_every_nav_action() {
        assert_eq!(
            ok(r#"{"v":1,"t":"nav","a":"back"}"#),
            Command::Nav(NavAction::Back)
        );
        assert_eq!(
            ok(r#"{"v":1,"t":"nav","a":"forward"}"#),
            Command::Nav(NavAction::Forward)
        );
        assert_eq!(
            ok(r#"{"v":1,"t":"nav","a":"reload"}"#),
            Command::Nav(NavAction::Reload)
        );
        assert_eq!(
            ok(r#"{"v":1,"t":"nav","a":"stop"}"#),
            Command::Nav(NavAction::Stop)
        );
    }

    #[test]
    fn parses_every_open_target() {
        assert_eq!(
            ok(r#"{"v":1,"t":"open","a":"menu"}"#),
            Command::Open(OpenTarget::Menu)
        );
        assert_eq!(
            ok(r#"{"v":1,"t":"open","a":"site"}"#),
            Command::Open(OpenTarget::Site)
        );
        assert_eq!(
            ok(r#"{"v":1,"t":"open","a":"newtab"}"#),
            Command::Open(OpenTarget::NewTab)
        );
        assert_eq!(
            ok(r#"{"v":1,"t":"open","a":"split"}"#),
            Command::Open(OpenTarget::Split)
        );
        assert_eq!(
            ok(r#"{"v":1,"t":"open","a":"zoomreset"}"#),
            Command::Open(OpenTarget::ZoomReset)
        );
        assert!(parse_command(r#"{"v":1,"t":"open","a":"zoom"}"#).is_err());
        assert!(parse_command(r#"{"v":1,"t":"open","a":"zoomreset","pct":100}"#).is_err());
        assert_eq!(
            ok(r#"{"v":1,"t":"open","a":"reader"}"#),
            Command::Open(OpenTarget::Reader)
        );
    }

    #[test]
    fn open_reader_is_exact_and_strict() {
        for raw in [
            r#"{"v":1,"t":"open","a":"Reader"}"#,
            r#"{"v":1,"t":"open","a":"reader "}"#,
            r#"{"v":1,"t":"open","a":"readerview"}"#,
            r#"{"v":1,"t":"open","a":"reader","id":1}"#,
        ] {
            assert!(parse_command(raw).is_err(), "{raw}");
        }
    }

    #[test]
    fn state_reader_button_wire_values() {
        use crate::reader::Pill;
        for (pill, wire) in [(Pill::Hidden, "none"), (Pill::Available, "available"), (Pill::On, "on")] {
            let mut state = sample_state();
            state.reader = pill;
            assert!(state.to_json().contains(&format!(r#""reader":"{wire}","translate":"none","fontScale""#)), "{wire}");
        }
    }

    #[test]
    fn open_translate_is_exact_and_strict() {
        assert_eq!(ok(r#"{"v":1,"t":"open","a":"translate"}"#), Command::Open(OpenTarget::Translate));
        for raw in [
            r#"{"v":1,"t":"open","a":"Translate"}"#,
            r#"{"v":1,"t":"open","a":"translate "}"#,
            r#"{"v":1,"t":"open","a":"translation"}"#,
            r#"{"v":1,"t":"open","a":"translate","lang":"fr"}"#,
            r#"{"v":1,"t":"open","a":"translate","id":1}"#,
        ] {
            assert!(parse_command(raw).is_err(), "{raw}");
        }
        assert!(is_popup_command(&Command::Open(OpenTarget::Translate)), "rate limited like the other toolbar buttons");
    }

    #[test]
    fn state_translate_button_wire_values() {
        use crate::translate::Pill;
        for (pill, wire) in [(Pill::Hidden, "none"), (Pill::Available, "available"), (Pill::On, "on")] {
            let mut state = sample_state();
            state.translate = pill;
            assert!(state.to_json().contains(&format!(r#""translate":"{wire}","fontScale""#)), "{wire}");
        }
    }

    #[test]
    fn the_extensions_button_sends_only_its_rectangle() {
        assert_eq!(
            ok(r#"{"v":1,"t":"ext","a":"open","text":"608,3,28,28"}"#),
            Command::ExtensionsButton { rect: HoverRect { x: 608, y: 3, w: 28, h: 28 } },
        );
        for raw in [
            r#"{"v":1,"t":"ext","a":"open"}"#,
            r#"{"v":1,"t":"ext","text":"1,2,3,4"}"#,
            r#"{"v":1,"t":"ext","a":"toggle","text":"1,2,3,4"}"#,
            r#"{"v":1,"t":"ext","a":"open","text":"1,2,3"}"#,
            r#"{"v":1,"t":"ext","a":"open","text":"ext-0123456789abcdef"}"#,
            r#"{"v":1,"t":"ext","a":"open","text":"1,2,3,4","id":1}"#,
            r#"{"v":1,"t":"ext","a":"open","text":"1,2,3,4","url":"chrome-extension://a/p.html"}"#,
        ] {
            assert!(parse_command(raw).is_err(), "{raw}");
        }
    }

    #[test]
    fn downloads_commands_carry_exactly_their_own_fields() {
        // The toolbar button: a toggle with the button's rectangle.
        assert_eq!(
            ok(r#"{"v":1,"t":"dl","a":"toggle","text":"640,3,28,28"}"#),
            Command::DownloadsToggle { rect: HoverRect { x: 640, y: 3, w: 28, h: 28 } },
        );
        for raw in [
            r#"{"v":1,"t":"dl","a":"toggle"}"#,
            r#"{"v":1,"t":"dl","text":"1,2,3,4"}"#,
            r#"{"v":1,"t":"dl","a":"open","text":"1,2,3,4"}"#,
            r#"{"v":1,"t":"dl","a":"Toggle","text":"1,2,3,4"}"#,
            r#"{"v":1,"t":"dl","a":"toggle","text":"1,2,3"}"#,
            r#"{"v":1,"t":"dl","a":"toggle","text":"1,2,3,4,5"}"#,
            r#"{"v":1,"t":"dl","a":"toggle","text":"-1,2,3,4"}"#,
            r#"{"v":1,"t":"dl","a":"toggle","text":"01,2,3,4"}"#,
            r#"{"v":1,"t":"dl","a":"toggle","text":"1, 2,3,4"}"#,
            r#"{"v":1,"t":"dl","a":"toggle","text":"16385,0,1,1"}"#,
            r#"{"v":1,"t":"dl","a":"toggle","text":5}"#,
            r#"{"v":1,"t":"dl","a":"toggle","text":"1,2,3,4","id":1}"#,
        ] {
            assert!(parse_command(raw).is_err(), "{raw}");
        }
        // The bubble: entry actions 0..=7 and 11 name an entry, list actions 8..=10 name none.
        for n in (0..=7u8).chain([11]) {
            assert_eq!(
                ok(&format!(r#"{{"v":1,"t":"dlact","tok":4,"id":9,"n":{n}}}"#)),
                Command::DownloadsAct { tok: 4, id: 9, n },
            );
        }
        for n in 8..=10u8 {
            assert_eq!(
                ok(&format!(r#"{{"v":1,"t":"dlact","tok":4,"id":0,"n":{n}}}"#)),
                Command::DownloadsAct { tok: 4, id: 0, n },
            );
        }
        assert_eq!(
            ok(r#"{"v":1,"t":"dlact","tok":4294967295,"id":4294967295,"n":7}"#),
            Command::DownloadsAct { tok: u32::MAX, id: u32::MAX, n: 7 },
        );
        for raw in [
            r#"{"v":1,"t":"dlact","tok":4,"id":0,"n":3}"#,
            r#"{"v":1,"t":"dlact","tok":4,"id":9,"n":8}"#,
            r#"{"v":1,"t":"dlact","tok":4,"id":0,"n":11}"#,
            r#"{"v":1,"t":"dlact","tok":4,"id":9,"n":12}"#,
            r#"{"v":1,"t":"dlact","tok":4,"id":9,"n":-1}"#,
            r#"{"v":1,"t":"dlact","tok":4,"id":9,"n":1.5}"#,
            r#"{"v":1,"t":"dlact","tok":4,"id":9}"#,
            r#"{"v":1,"t":"dlact","id":9,"n":1}"#,
            r#"{"v":1,"t":"dlact","tok":4,"n":1}"#,
            r#"{"v":1,"t":"dlact","tok":"4","id":9,"n":1}"#,
            r#"{"v":1,"t":"dlact","tok":4,"id":4294967296,"n":1}"#,
            r#"{"v":1,"t":"dlact","tok":4,"id":9,"n":1,"on":true}"#,
            r#"{"v":1,"t":"dlact","tok":4,"id":9,"n":1,"url":"https://x.test/"}"#,
        ] {
            assert!(parse_command(raw).is_err(), "{raw}");
        }
        // Only the toggle counts toward the popup-command limit: a pause then a cancel in the bubble
        // must both get through.
        assert!(is_popup_command(&Command::DownloadsToggle { rect: HoverRect::default() }));
        assert!(is_popup_command(&Command::ExtensionsButton { rect: HoverRect::default() }));
        assert!(!is_popup_command(&Command::DownloadsAct { tok: 1, id: 1, n: 0 }));
        // The page family: the downloads page, not the history page or the rail panel.
        let page = |raw: &str| match ok(raw) {
            Command::Panel { kind, f } => (kind, f),
            other => panic!("{other:?}"),
        };
        let (kind, f) = page(r#"{"v":1,"t":"dpage","a":"remove","id":7}"#);
        assert_eq!((kind, f.a.as_str(), f.id), (PanelType::DownloadsPage, "remove", Some(7)));
        let (kind, f) = page(r#"{"v":1,"t":"dpage","a":"search","text":"zip"}"#);
        assert_eq!((kind, f.text.as_deref()), (PanelType::DownloadsPage, Some("zip")));
        assert!(parse_command(r#"{"v":1,"t":"dpage","a":"open","id":1,"extra":2}"#).is_err());
    }

    #[test]
    fn open_split_is_exact_and_strict() {
        for raw in [
            r#"{"v":1,"t":"open","a":"Split"}"#,
            r#"{"v":1,"t":"open","a":"split "}"#,
            r#"{"v":1,"t":"open","a":"toggleSplit"}"#,
            r#"{"v":1,"t":"open","a":"splitview"}"#,
            r#"{"v":1,"t":"open","a":""}"#,
        ] {
            assert_eq!(err(raw), ProtocolError::InvalidValue("a"), "{raw}");
        }
        assert_eq!(
            err(r#"{"v":1,"t":"open","a":null}"#),
            ProtocolError::UnsupportedValue("null")
        );
        assert_eq!(
            err(r#"{"v":1,"t":"open","a":1}"#),
            ProtocolError::WrongType("a")
        );
        assert_eq!(
            err(r#"{"v":1,"t":"open","a":"split","id":1}"#),
            ProtocolError::UnknownKey("id".to_string())
        );
        assert_eq!(
            err(r#"{"v":1,"t":"open"}"#),
            ProtocolError::MissingField("a")
        );
    }

    #[test]
    fn parses_drag() {
        assert_eq!(ok(r#"{"v":1,"t":"drag"}"#), Command::BeginDrag);
        assert_eq!(ok(r#"{"t":"drag","v":1}"#), Command::BeginDrag);
    }

    #[test]
    fn parses_every_caption_action() {
        assert_eq!(
            ok(r#"{"v":1,"t":"caption","a":"toggleMaximize"}"#),
            Command::Caption(CaptionAction::ToggleMaximize)
        );
        assert_eq!(
            ok(r#"{"v":1,"t":"caption","a":"systemMenu"}"#),
            Command::Caption(CaptionAction::SystemMenu)
        );
    }

    #[test]
    fn rejects_unknown_caption_values() {
        for raw in [
            r#"{"v":1,"t":"caption","a":"close"}"#,
            r#"{"v":1,"t":"caption","a":"ToggleMaximize"}"#,
            r#"{"v":1,"t":"caption","a":"toggle_maximize"}"#,
            r#"{"v":1,"t":"caption","a":""}"#,
        ] {
            assert_eq!(err(raw), ProtocolError::InvalidValue("a"), "{raw}");
        }
    }

    #[test]
    fn caption_requires_string_action() {
        assert_eq!(
            err(r#"{"v":1,"t":"caption"}"#),
            ProtocolError::MissingField("a")
        );
        assert_eq!(
            err(r#"{"v":1,"t":"caption","a":1}"#),
            ProtocolError::WrongType("a")
        );
        assert_eq!(
            err(r#"{"v":1,"t":"caption","a":null}"#),
            ProtocolError::UnsupportedValue("null")
        );
    }

    #[test]
    fn drag_and_caption_reject_extra_keys() {
        assert_eq!(
            err(r#"{"v":1,"t":"drag","a":"systemMenu"}"#),
            ProtocolError::UnknownKey("a".to_string())
        );
        assert_eq!(
            err(r#"{"v":1,"t":"drag","x":0}"#),
            ProtocolError::UnknownKey("x".to_string())
        );
        assert_eq!(
            err(r#"{"v":1,"t":"caption","a":"systemMenu","x":0}"#),
            ProtocolError::UnknownKey("x".to_string())
        );
        assert_eq!(
            err(r#"{"v":1,"t":"caption","a":"systemMenu","text":"x"}"#),
            ProtocolError::UnknownKey("text".to_string())
        );
    }

    #[test]
    fn parses_focus_both_ways() {
        assert_eq!(ok(r#"{"v":1,"t":"focus","on":true}"#), Command::Focus(true));
        assert_eq!(
            ok(r#"{"v":1,"t":"focus","on":false}"#),
            Command::Focus(false)
        );
    }

    #[test]
    fn parses_edit_and_submit() {
        assert_eq!(
            ok(r#"{"v":1,"t":"edit","seq":0,"text":""}"#),
            Command::Edit {
                seq: 0,
                text: String::new()
            }
        );
        assert_eq!(
            ok(r#"{"v":1,"t":"edit","seq":7,"text":"rust lang"}"#),
            Command::Edit {
                seq: 7,
                text: "rust lang".to_string()
            }
        );
        assert_eq!(
            ok(r#"{"v":1,"t":"submit","text":"https://a.example/?q=\"x\"&y=\\z"}"#),
            Command::Submit("https://a.example/?q=\"x\"&y=\\z".to_string())
        );
    }

    #[test]
    fn seq_accepts_full_u32_range_only() {
        assert_eq!(
            ok(r#"{"v":1,"t":"edit","seq":4294967295,"text":"x"}"#),
            Command::Edit {
                seq: u32::MAX,
                text: "x".to_string()
            }
        );
        assert_eq!(
            err(r#"{"v":1,"t":"edit","seq":4294967296,"text":"x"}"#),
            ProtocolError::InvalidValue("seq")
        );
        assert_eq!(
            err(r#"{"v":1,"t":"edit","seq":-1,"text":"x"}"#),
            ProtocolError::InvalidValue("seq")
        );
        assert_eq!(
            err(
                r#"{"v":1,"t":"edit","seq":99999999999999999999999999999999999999999999,"text":"x"}"#
            ),
            ProtocolError::InvalidValue("seq")
        );
    }

    #[test]
    fn seq_rejects_non_integers_and_wrong_types() {
        for raw in [
            r#"{"v":1,"t":"edit","seq":1.5,"text":""}"#,
            r#"{"v":1,"t":"edit","seq":1e2,"text":""}"#,
            r#"{"v":1,"t":"edit","seq":"1","text":""}"#,
            r#"{"v":1,"t":"edit","seq":true,"text":""}"#,
        ] {
            assert_eq!(err(raw), ProtocolError::WrongType("seq"), "{raw}");
        }
        assert_eq!(
            err(r#"{"v":1,"t":"edit","text":""}"#),
            ProtocolError::MissingField("seq")
        );
    }

    #[test]
    fn tolerates_whitespace_and_key_order() {
        assert_eq!(
            ok(" \t{ \"t\" : \"ready\" ,\r\n \"v\" : 1 }\n"),
            Command::Ready
        );
        assert_eq!(
            ok(r#"{"a":"back","t":"nav","v":1}"#),
            Command::Nav(NavAction::Back)
        );
    }

    #[test]
    fn rejects_unknown_nav_and_open_values() {
        assert_eq!(
            err(r#"{"v":1,"t":"nav","a":"home"}"#),
            ProtocolError::InvalidValue("a")
        );
        assert_eq!(
            err(r#"{"v":1,"t":"nav","a":"Back"}"#),
            ProtocolError::InvalidValue("a")
        );
        assert_eq!(
            err(r#"{"v":1,"t":"open","a":"devtools"}"#),
            ProtocolError::InvalidValue("a")
        );
        assert_eq!(
            err(r#"{"v":1,"t":"nav"}"#),
            ProtocolError::MissingField("a")
        );
        assert_eq!(
            err(r#"{"v":1,"t":"nav","a":3}"#),
            ProtocolError::WrongType("a")
        );
    }

    #[test]
    fn raw_size_boundary() {
        let prefix = r#"{"v":1,"t":"ready""#;
        let exact = format!("{prefix}{}}}", " ".repeat(MAX_RAW_BYTES - prefix.len() - 1));
        assert_eq!(exact.len(), MAX_RAW_BYTES);
        assert_eq!(ok(&exact), Command::Ready);

        let over = format!("{prefix}{}}}", " ".repeat(MAX_RAW_BYTES - prefix.len()));
        assert_eq!(over.len(), MAX_RAW_BYTES + 1);
        assert_eq!(err(&over), ProtocolError::TooLarge);
    }

    #[test]
    fn rejects_nested_object_and_array_values() {
        assert_eq!(
            err(r#"{"v":1,"t":"submit","text":{"a":"b"}}"#),
            ProtocolError::UnsupportedValue("nested object")
        );
        assert_eq!(
            err(r#"{"v":1,"t":"submit","text":["a"]}"#),
            ProtocolError::UnsupportedValue("array")
        );
        assert_eq!(
            err(r#"{"v":1,"t":"ready","x":{}}"#),
            ProtocolError::UnsupportedValue("nested object")
        );
    }

    #[test]
    fn rejects_top_level_non_object() {
        for raw in [
            r#"[{"v":1,"t":"ready"}]"#,
            r#""ready""#,
            "1",
            "null",
            "true",
            "",
        ] {
            assert!(matches!(err(raw), ProtocolError::Syntax(_)), "{raw}");
        }
    }

    #[test]
    fn rejects_null_values() {
        assert_eq!(
            err(r#"{"v":1,"t":"submit","text":null}"#),
            ProtocolError::UnsupportedValue("null")
        );
        assert!(matches!(
            err(r#"{"v":1,"t":"focus","on":nul}"#),
            ProtocolError::Syntax(_)
        ));
    }

    #[test]
    fn rejects_duplicate_keys() {
        assert_eq!(
            err(r#"{"v":1,"v":1,"t":"ready"}"#),
            ProtocolError::DuplicateKey("v".to_string())
        );
        assert_eq!(
            err(r#"{"v":1,"t":"ready","t":"escape"}"#),
            ProtocolError::DuplicateKey("t".to_string())
        );
        // An escaped key is the same key once decoded.
        assert_eq!(
            err(r#"{"v":1,"t":"ready","t":"escape"}"#),
            ProtocolError::DuplicateKey("t".to_string())
        );
    }

    #[test]
    fn rejects_unknown_keys_per_message_type() {
        assert_eq!(
            err(r#"{"v":1,"t":"ready","x":1}"#),
            ProtocolError::UnknownKey("x".to_string())
        );
        assert_eq!(
            err(r#"{"v":1,"t":"submit","text":"a","seq":1}"#),
            ProtocolError::UnknownKey("seq".to_string())
        );
        assert_eq!(
            err(r#"{"v":1,"t":"nav","a":"back","text":"a"}"#),
            ProtocolError::UnknownKey("text".to_string())
        );
        assert_eq!(
            err(r#"{"v":1,"t":"edit","seq":1,"text":"","on":true}"#),
            ProtocolError::UnknownKey("on".to_string())
        );
        assert_eq!(
            err(r#"{"v":1,"t":"focus","on":true,"a":"menu"}"#),
            ProtocolError::UnknownKey("a".to_string())
        );
    }

    #[test]
    fn rejects_unknown_message_type() {
        assert_eq!(
            err(r#"{"v":1,"t":"explode"}"#),
            ProtocolError::UnknownType("explode".to_string())
        );
        assert_eq!(
            err(r#"{"v":1,"t":"state"}"#),
            ProtocolError::UnknownType("state".to_string())
        );
        assert_eq!(
            err(r#"{"v":1,"t":"Ready"}"#),
            ProtocolError::UnknownType("Ready".to_string())
        );
    }

    #[test]
    fn enforces_version_one() {
        assert_eq!(
            err(r#"{"v":2,"t":"ready"}"#),
            ProtocolError::UnsupportedVersion
        );
        assert_eq!(
            err(r#"{"v":0,"t":"ready"}"#),
            ProtocolError::UnsupportedVersion
        );
        assert_eq!(
            err(r#"{"v":1.5,"t":"ready"}"#),
            ProtocolError::UnsupportedVersion
        );
        assert_eq!(
            err(r#"{"v":"1","t":"ready"}"#),
            ProtocolError::WrongType("v")
        );
        assert_eq!(
            err(r#"{"v":true,"t":"ready"}"#),
            ProtocolError::WrongType("v")
        );
        assert_eq!(err(r#"{"t":"ready"}"#), ProtocolError::MissingField("v"));
    }

    #[test]
    fn requires_string_type_tag() {
        assert_eq!(err(r#"{"v":1}"#), ProtocolError::MissingField("t"));
        assert_eq!(err(r#"{"v":1,"t":1}"#), ProtocolError::WrongType("t"));
        assert_eq!(
            err(r#"{"v":1,"t":null}"#),
            ProtocolError::UnsupportedValue("null")
        );
        assert_eq!(err("{}"), ProtocolError::MissingField("v"));
    }

    #[test]
    fn rejects_wrong_field_types() {
        assert_eq!(
            err(r#"{"v":1,"t":"focus","on":"yes"}"#),
            ProtocolError::WrongType("on")
        );
        assert_eq!(
            err(r#"{"v":1,"t":"focus","on":1}"#),
            ProtocolError::WrongType("on")
        );
        assert_eq!(
            err(r#"{"v":1,"t":"focus"}"#),
            ProtocolError::MissingField("on")
        );
        assert_eq!(
            err(r#"{"v":1,"t":"submit","text":42}"#),
            ProtocolError::WrongType("text")
        );
        assert_eq!(
            err(r#"{"v":1,"t":"submit"}"#),
            ProtocolError::MissingField("text")
        );
        assert_eq!(
            err(r#"{"v":1,"t":"edit","seq":1}"#),
            ProtocolError::MissingField("text")
        );
    }

    #[test]
    fn text_limit_counts_characters() {
        let max_ascii = "a".repeat(MAX_TEXT_CHARS);
        assert_eq!(
            ok(&format!(r#"{{"v":1,"t":"submit","text":"{max_ascii}"}}"#)),
            Command::Submit(max_ascii.clone())
        );
        let too_long = "a".repeat(MAX_TEXT_CHARS + 1);
        assert_eq!(
            err(&format!(r#"{{"v":1,"t":"submit","text":"{too_long}"}}"#)),
            ProtocolError::TooLong("text")
        );

        // Multi-byte characters count once each, not per byte.
        let max_euro = "€".repeat(MAX_TEXT_CHARS);
        assert_eq!(
            ok(&format!(
                r#"{{"v":1,"t":"edit","seq":0,"text":"{max_euro}"}}"#
            )),
            Command::Edit {
                seq: 0,
                text: max_euro.clone()
            }
        );
        let too_long_euro = "€".repeat(MAX_TEXT_CHARS + 1);
        assert_eq!(
            err(&format!(
                r#"{{"v":1,"t":"edit","seq":0,"text":"{too_long_euro}"}}"#
            )),
            ProtocolError::TooLong("text")
        );
    }

    #[test]
    fn rejects_raw_control_characters_in_strings() {
        assert_eq!(
            err("{\"v\":1,\"t\":\"submit\",\"text\":\"a\u{1}b\"}"),
            ProtocolError::Syntax("control character in string")
        );
        assert_eq!(
            err("{\"v\":1,\"t\":\"submit\",\"text\":\"a\tb\"}"),
            ProtocolError::Syntax("control character in string")
        );
        assert_eq!(
            err("{\"v\":1,\"t\":\"submit\",\"text\":\"a\nb\"}"),
            ProtocolError::Syntax("control character in string")
        );
        assert_eq!(
            err("{\"v\":1,\"t\":\"submit\",\"text\":\"a\u{7}\"}"),
            ProtocolError::Syntax("control character in string")
        );
    }

    #[test]
    fn rejects_invalid_escapes() {
        for raw in [
            r#"{"v":1,"t":"submit","text":"\x41"}"#,
            r#"{"v":1,"t":"submit","text":"\'"}"#,
            r#"{"v":1,"t":"submit","text":"\u12G4"}"#,
            r#"{"v":1,"t":"submit","text":"\u12"}"#,
            r#"{"v":1,"t":"submit","text":"\ud800"}"#,
            r#"{"v":1,"t":"submit","text":"\ud800A"}"#,
            r#"{"v":1,"t":"submit","text":"\ud800x"}"#,
            r#"{"v":1,"t":"submit","text":"\udc00"}"#,
            r#"{"v":1,"t":"submit","text":"\ud83d\ud83d"}"#,
        ] {
            assert!(matches!(err(raw), ProtocolError::Syntax(_)), "{raw}");
        }
    }

    #[test]
    fn accepts_all_standard_escapes() {
        assert_eq!(
            ok(r#"{"v":1,"t":"submit","text":"\" \\ \/ \b \f \n \r \t"}"#),
            Command::Submit("\" \\ / \u{8} \u{c} \n \r \t".to_string())
        );
        assert_eq!(
            ok(r#"{"v":1,"t":"submit","text":"A\u0001\u001Fé"}"#),
            Command::Submit("A\u{1}\u{1f}\u{e9}".to_string())
        );
    }

    #[test]
    fn decodes_surrogate_pairs() {
        assert_eq!(
            ok(r#"{"v":1,"t":"submit","text":"😀"}"#),
            Command::Submit("😀".to_string())
        );
        assert_eq!(
            ok(r#"{"v":1,"t":"submit","text":"😀�"}"#),
            Command::Submit("😀\u{fffd}".to_string())
        );
    }

    #[test]
    fn passes_raw_unicode_through() {
        assert_eq!(
            ok("{\"v\":1,\"t\":\"submit\",\"text\":\"héllo ✓ 😀 日本\"}"),
            Command::Submit("héllo ✓ 😀 日本".to_string())
        );
    }

    #[test]
    fn rejects_unterminated_and_trailing_input() {
        assert_eq!(
            err(r#"{"v":1,"t":"submit","text":"abc"#),
            ProtocolError::Syntax("unterminated string")
        );
        assert_eq!(
            err(r#"{"v":1,"t":"submit","text":"abc\"#),
            ProtocolError::Syntax("unterminated string")
        );
        assert_eq!(
            err(r#"{"v":1,"t":"ready"} x"#),
            ProtocolError::Syntax("trailing characters")
        );
        assert_eq!(
            err(r#"{"v":1,"t":"ready"}{"v":1,"t":"ready"}"#),
            ProtocolError::Syntax("trailing characters")
        );
    }

    #[test]
    fn rejects_structural_syntax_errors() {
        assert!(matches!(
            err(r#"{"v":1,"t":"ready",}"#),
            ProtocolError::Syntax(_)
        ));
        assert!(matches!(
            err(r#"{,"v":1,"t":"ready"}"#),
            ProtocolError::Syntax(_)
        ));
        assert!(matches!(
            err(r#"{"v" 1,"t":"ready"}"#),
            ProtocolError::Syntax(_)
        ));
        assert!(matches!(
            err(r#"{"v":1 "t":"ready"}"#),
            ProtocolError::Syntax(_)
        ));
        assert!(matches!(
            err(r#"{v:1,"t":"ready"}"#),
            ProtocolError::Syntax(_)
        ));
        assert!(matches!(
            err(r#"{"v":1,"t":"ready""#),
            ProtocolError::Syntax(_)
        ));
        assert!(matches!(err("   "), ProtocolError::Syntax(_)));
    }

    #[test]
    fn rejects_malformed_numbers_and_literals() {
        assert!(matches!(
            err(r#"{"v":01,"t":"ready"}"#),
            ProtocolError::Syntax(_)
        ));
        assert!(matches!(
            err(r#"{"v":1,"t":"edit","seq":-,"text":""}"#),
            ProtocolError::Syntax(_)
        ));
        assert!(matches!(
            err(r#"{"v":1,"t":"edit","seq":1.,"text":""}"#),
            ProtocolError::Syntax(_)
        ));
        assert!(matches!(
            err(r#"{"v":1,"t":"edit","seq":+1,"text":""}"#),
            ProtocolError::Syntax(_)
        ));
        assert!(matches!(
            err(r#"{"v":1,"t":"focus","on":tru}"#),
            ProtocolError::Syntax(_)
        ));
        assert!(matches!(
            err(r#"{"v":1,"t":"focus","on":True}"#),
            ProtocolError::Syntax(_)
        ));
    }

    #[test]
    fn json_string_round_trips_through_parser() {
        for text in [
            "",
            "plain",
            "a\"b\\c/d",
            "\u{0}\u{1f}\u{7f}",
            "line\nbreak\rtab\tbs\u{8}ff\u{c}",
            "<script>&</script>",
            "\u{2028}\u{2029}",
            "héllo ✓ 😀 日本",
            "\u{10ffff}",
        ] {
            let encoded = json_string(text);
            assert!(!encoded.bytes().any(|b| b < 0x20), "{encoded:?}");
            assert!(!encoded.contains('<'), "{encoded:?}");
            assert!(!encoded.contains('\u{2028}') && !encoded.contains('\u{2029}'));

            let mut parser = Parser {
                src: encoded.as_str(),
                pos: 0,
            };
            assert_eq!(parser.parse_string().unwrap(), text);
            assert_eq!(parser.pos, encoded.len());

            let raw = format!(r#"{{"v":1,"t":"submit","text":{encoded}}}"#);
            assert_eq!(ok(&raw), Command::Submit(text.to_string()));
        }
    }

    /// The encoder before it wrote into one buffer.
    fn tabs_json_by_format(active: u32, items: &[TabItem]) -> String {
        let mut out = format!("{{\"v\":1,\"t\":\"tabs\",\"active\":{active},\"items\":[");
        for (index, item) in capped_items(active, items).into_iter().enumerate() {
            if index > 0 {
                out.push(',');
            }
            out.push_str(&format!(
                "{{\"id\":{},\"title\":{},\"loading\":{},\"pinned\":{},\"muted\":{},\"private\":{},\"marker\":{},\"g\":{},\"gl\":{}",
                item.id,
                json_string(truncate_chars(&item.title, MAX_TAB_TITLE_CHARS)),
                item.loading,
                item.pinned,
                item.muted,
                item.private,
                item.marker,
                item.group,
                item.leader,
            ));
            if item.leader {
                out.push_str(&format!(
                    ",\"gname\":{},\"gcol\":{},\"gcollapsed\":{},\"gsize\":{}",
                    json_string(truncate_chars(&item.group_name, MAX_GROUP_NAME_CHARS)),
                    item.group_colour,
                    item.collapsed,
                    item.group_size,
                ));
            }
            out.push_str(&format!(",\"fav\":{}", item.has_favicon));
            // --- tab options --- only what is set.
            let marks = &item.marks;
            if marks.unread {
                out.push_str(",\"unread\":true");
            }
            if marks.notify > 0 {
                out.push_str(&format!(",\"notify\":{}", marks.notify.min(MAX_NOTIFY)));
            }
            if marks.asleep {
                out.push_str(",\"asleep\":true");
            }
            if let Some(progress) = marks.progress {
                out.push_str(&format!(",\"pct\":{}", progress.min(100)));
            }
            if let Some(reload) = marks.reload {
                out.push_str(&format!(",\"rl\":{}", reload.min(86_400)));
            }
            if marks.idle {
                out.push_str(",\"idle\":true");
            }
            // --- end tab options ---
            out.push('}');
        }
        out.push_str("]}");
        out
    }

    proptest::proptest! {
        #[test]
        fn tabs_json_writes_what_the_formatting_encoder_wrote(
            rows in proptest::collection::vec(
                (
                    (proptest::num::u32::ANY, "[a-c\"<\\\\\u{e9}\n]{0,6}", proptest::num::i32::ANY, proptest::num::u32::ANY, "[a-c\"<]{0,4}"),
                    (proptest::num::i32::ANY, proptest::num::u32::ANY, proptest::num::u32::ANY),
                    (proptest::option::of(proptest::num::u8::ANY), proptest::option::of(proptest::num::u32::ANY)),
                    proptest::collection::vec(proptest::bool::ANY, 9),
                ),
                0..6,
            ),
            active in proptest::num::u32::ANY,
        ) {
            let items: Vec<TabItem> = rows
                .into_iter()
                .map(|((id, title, marker, group, group_name), (group_colour, group_size, notify), (progress, reload), flags)| TabItem {
                    id,
                    title,
                    loading: flags[0],
                    pinned: flags[1],
                    muted: flags[2],
                    private: flags[3],
                    marker,
                    group,
                    leader: flags[4],
                    group_name,
                    group_colour,
                    collapsed: flags[5],
                    group_size,
                    has_favicon: flags[6],
                    marks: TabMarks { unread: flags[7], notify, asleep: flags[8], progress, reload, idle: flags[0] },
                })
                .collect();
            proptest::prop_assert_eq!(tabs_json(active, &items), tabs_json_by_format(active, &items));
        }
    }

    /// The encoder before it copied the text between escapes in one piece.
    fn json_string_by_character(text: &str) -> String {
        let mut out = String::with_capacity(text.len() + 2);
        out.push('"');
        for c in text.chars() {
            match c {
                '"' => out.push_str("\\\""),
                '\\' => out.push_str("\\\\"),
                '\n' => out.push_str("\\n"),
                '\r' => out.push_str("\\r"),
                '\t' => out.push_str("\\t"),
                '\u{8}' => out.push_str("\\b"),
                '\u{c}' => out.push_str("\\f"),
                '<' | '\u{2028}' | '\u{2029}' => out.push_str(&format!("\\u{:04x}", c as u32)),
                c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
                c => out.push(c),
            }
        }
        out.push('"');
        out
    }

    proptest::proptest! {
        #[test]
        fn json_string_writes_what_the_character_loop_wrote(text in "[a-c\"\\\\<>/\u{0}-\u{1f}\u{7f}\u{e9}\u{2027}-\u{202a}\u{1f600}]{0,24}") {
            proptest::prop_assert_eq!(json_string(&text), json_string_by_character(&text));
            let mut appended = String::from("x");
            push_json_string(&mut appended, &text);
            proptest::prop_assert_eq!(appended, format!("x{}", json_string_by_character(&text)));
        }
    }

    #[test]
    fn json_string_escapes_as_documented() {
        assert_eq!(json_string("a\"b\\c"), r#""a\"b\\c""#);
        assert_eq!(json_string("\n\r\t\u{8}\u{c}"), r#""\n\r\t\b\f""#);
        assert_eq!(json_string("\u{1}\u{1f}"), r#""\u0001\u001f""#);
        assert_eq!(json_string("<b>"), format!("\"{}u003cb>\"", '\\'));
        assert_eq!(
            json_string("\u{2028}\u{2029}"),
            format!("\"{b}u2028{b}u2029\"", b = '\\')
        );
        assert_eq!(json_string("é😀"), "\"é😀\"");
    }

    #[test]
    fn state_json_exact_output() {
        let state = ViewState {
            scale: 1.0,
            pillx: 0,
            pillw: 624,
            menux: 627,
            solid: true,
            dark: false,
            back: true,
            forward: false,
            loading: true,
            split: true,
            bookmarked: false,
            progress: 42,
            show_progress: false,
            security: Security::Secure,
            label: "Secure".to_string(),
            permblocked: true,
            zoom: 125,
            show_zoom: true,
            private: true,
            reader: crate::reader::Pill::Available,
            translate: crate::translate::Pill::On,
            font_scale: 115,
            ui_font: "Consolas".to_string(),
            density: crate::layout_prefs::UiDensity::Compact,
            compact_menus: true,
            look: crate::window_prefs::Look::default(), // --- window and panels (thread T9) ---
            bar: BarItems {
                items: Some("back,reload,cmd:new-tab".to_owned()),
                tools: vec![ToolButton { item: "cmd:new-tab".to_owned(), label: "New tab".to_owned(), index: 2, glyph: None }],
                extra: 32,
                feeds: 2,
            },
            theme: vec![
                ("bg", "#101010".to_string()),
                ("text", "rgba(1, 2, 3, 0.5)".to_string()),
            ],
        };
        assert_eq!(
            state.to_json(),
            r##"{"t":"state","scale":1,"pillx":0,"pillw":624,"menux":627,"solid":true,"dark":false,"back":true,"forward":false,"loading":true,"split":true,"bookmarked":false,"progress":42,"showProgress":false,"security":"secure","label":"Secure","permblocked":true,"zoom":125,"showZoom":true,"private":true,"reader":"available","translate":"on","fontScale":115,"uiFont":"Consolas","density":"compact","compactMenus":true,"look":{"motion":true,"scroll":false,"mono":false,"fade":false,"bg":false,"panelClose":true,"folderCounts":true},"items":"back,reload,cmd:new-tab","tools":[{"k":"cmd:new-tab","l":"New tab","i":2}],"extra":32,"feeds":2,"theme":{"bg":"#101010","text":"rgba(1, 2, 3, 0.5)"}}"##
        );
    }

    #[test]
    fn state_json_with_empty_theme() {
        let json = sample_state().to_json();
        assert!(json.ends_with(r#""label":"Secure","permblocked":false,"zoom":100,"showZoom":true,"private":false,"reader":"none","translate":"none","fontScale":100,"uiFont":"","density":"regular","compactMenus":false,"look":{"motion":true,"scroll":false,"mono":false,"fade":false,"bg":false,"panelClose":true,"folderCounts":true},"theme":{}}"#), "{json}");
        assert!(json.contains(r#""dark":true"#));
    }

    #[test]
    fn progress_is_clamped_to_100() {
        let mut state = sample_state();
        state.progress = 250;
        assert!(state.to_json().contains(r#""progress":100,"#));
        state.progress = 100;
        assert!(state.to_json().contains(r#""progress":100,"#));
        state.progress = 0;
        assert!(state.to_json().contains(r#""progress":0,"#));
        state.progress = u8::MAX;
        assert!(state.to_json().contains(r#""progress":100,"#));
    }

    #[test]
    fn security_wire_strings() {
        assert_eq!(Security::Secure.as_str(), "secure");
        assert_eq!(Security::NotSecure.as_str(), "notsecure");
        assert_eq!(Security::CertProblem.as_str(), "certproblem");
        assert_eq!(Security::Internal.as_str(), "internal");
        assert_eq!(Security::Unknown.as_str(), "unknown");
        assert_eq!(Security::None.as_str(), "none");
    }

    #[test]
    fn state_label_is_escaped() {
        let mut state = sample_state();
        state.label = "</script>\"x\"".to_string();
        let json = state.to_json();
        let expected = format!("\"label\":\"{b}u003c/script>{b}\"x{b}\"\"", b = '\\');
        assert!(json.contains(&expected), "{json}");
        assert!(!json.contains("</script"));
    }

    #[test]
    fn scale_formats_as_json_number() {
        let mut state = sample_state();
        state.scale = 1.25;
        assert!(state.to_json().starts_with(r#"{"t":"state","scale":1.25,"#));
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 0.0, -2.0] {
            state.scale = bad;
            assert!(
                state.to_json().starts_with(r#"{"t":"state","scale":1,"#),
                "scale {bad}"
            );
        }
    }

    #[test]
    fn theme_drops_unknown_tokens_and_unsafe_values() {
        let mut state = sample_state();
        state.theme = vec![
            ("bg", "#fff".to_string()),
            ("evil", "#000".to_string()),
            ("text", "url(http://x)".to_string()),
            ("fill", "#fff;background:red".to_string()),
            ("border", "rgb(0,0,0)}</style>".to_string()),
            ("hover", "expression(alert(1))".to_string()),
            ("selection", "rgba(10 20 30 50%)".to_string()),
            ("bg", "#000".to_string()),
        ];
        let json = state.to_json();
        assert!(
            json.ends_with(r##""theme":{"bg":"#fff","selection":"rgba(10 20 30 50%)"}}"##),
            "{json}"
        );
    }

    #[test]
    fn theme_keeps_every_whitelisted_token() {
        let mut state = sample_state();
        state.theme = THEME_TOKENS
            .iter()
            .map(|token| (*token, "#abcdef".to_string()))
            .collect();
        let json = state.to_json();
        for token in THEME_TOKENS {
            assert!(
                json.contains(&format!(r##""{token}":"#abcdef""##)),
                "{token}"
            );
        }
    }

    #[test]
    fn css_colour_accepts_hex_and_rgb_forms() {
        for good in [
            "#fff",
            "#ffff",
            "#ffffff",
            "#ffffffff",
            "#AbC123",
            "rgb(1, 2, 3)",
            "rgb(1,2,3)",
            "rgba(0,0,0,0.5)",
            "rgba(10 20 30 50%)",
            "rgb(100%, 50%, 0%)",
        ] {
            assert!(is_safe_css_colour(good), "{good} should be safe");
        }
    }

    #[test]
    fn css_colour_rejects_everything_else() {
        for bad in [
            "",
            "#",
            "#ff",
            "#fffff",
            "#fffffff",
            "#ggg",
            "#fff ",
            " #fff",
            "red",
            "url(x)",
            "rgb()",
            "rgb( )",
            "rgb(a,b,c)",
            "rgb(1,2,3",
            "rgb(1,2,3);",
            "rgb(0,0,0)}",
            "rgb(0,0,0)rgb(1,1,1)",
            "rgb(1,2,3)\n",
            "RGB(1,2,3)",
            "rgb(1/2/3)",
            "hsl(0, 0%, 0%)",
            "expression(alert(1))",
            "#fff; background:url(x)",
            "rgba(1,2,3,4,5,6,7,8,9,0,1,2,3,4,5,6,7,8,9,0,1,2,3,4,5,6,7,8,9,0,1,2,3,4,5,6,7)",
        ] {
            assert!(!is_safe_css_colour(bad), "{bad:?} should be rejected");
        }
    }

    #[test]
    fn set_text_focus_and_completion_messages() {
        assert_eq!(
            set_text_json("a\"b", true),
            r#"{"t":"setText","text":"a\"b","select":true}"#
        );
        assert_eq!(
            set_text_json("<x>", false),
            format!(
                r#"{{"t":"setText","text":"{}u003cx>","select":false}}"#,
                '\\'
            )
        );
        assert_eq!(focus_json(true), r#"{"t":"focusOmnibox","select":true}"#);
        assert_eq!(focus_json(false), r#"{"t":"focusOmnibox","select":false}"#);
        assert_eq!(
            completion_json(9, "ple.com/"),
            r#"{"t":"completion","seq":9,"suffix":"ple.com/"}"#
        );
        assert_eq!(
            completion_json(u32::MAX, "\u{2028}"),
            format!(
                r#"{{"t":"completion","seq":4294967295,"suffix":"{}u2028"}}"#,
                '\\'
            )
        );
    }

    #[test]
    fn set_text_full_carries_the_focused_address_only_when_it_differs() {
        assert_eq!(set_text_full_json("example.com", "example.com", false), set_text_json("example.com", false));
        assert_eq!(set_text_full_json("example.com", "", true), set_text_json("example.com", true));
        assert_eq!(
            set_text_full_json("example.com", "example.com/a?q=1#f", false),
            "{\"t\":\"setText\",\"text\":\"example.com\",\"select\":false,\"full\":\"example.com/a?q=1#f\"}"
        );
    }

    #[test]
    fn set_text_caps_utf16_without_splitting_a_code_point() {
        let exact = format!("{}😀", "a".repeat(MAX_TEXT_CHARS - 2));
        assert_eq!(set_text_json(&exact, false), format!("{{\"t\":\"setText\",\"text\":\"{exact}\",\"select\":false}}"));
        let split = format!("{}😀tail", "a".repeat(MAX_TEXT_CHARS - 1));
        assert_eq!(set_text_json(&split, true), format!("{{\"t\":\"setText\",\"text\":\"{}\",\"select\":true}}", "a".repeat(MAX_TEXT_CHARS - 1)));
        assert_eq!(set_text_json(&"😀".repeat(MAX_TEXT_CHARS / 2 + 1), false), format!("{{\"t\":\"setText\",\"text\":\"{}\",\"select\":false}}", "😀".repeat(MAX_TEXT_CHARS / 2)));
    }

    #[test]
    fn parses_every_tab_action() {
        for (wire, action) in [
            ("select", TabAction::Select),
            ("close", TabAction::Close),
            ("menu", TabAction::Menu),
            ("pin", TabAction::Pin),
            ("mute", TabAction::Mute),
        ] {
            assert_eq!(
                ok(&format!(r#"{{"v":1,"t":"tab","a":"{wire}","id":12}}"#)),
                Command::Tab { action, id: 12 },
                "{wire}"
            );
        }
    }

    #[test]
    fn parses_tab_id_across_the_full_u32_range() {
        assert_eq!(
            ok(r#"{"v":1,"t":"tab","a":"close","id":0}"#),
            Command::Tab {
                action: TabAction::Close,
                id: 0
            }
        );
        assert_eq!(
            ok(r#"{"id":4294967295,"a":"pin","t":"tab","v":1}"#),
            Command::Tab {
                action: TabAction::Pin,
                id: u32::MAX
            }
        );
    }

    #[test]
    fn rejects_unknown_tab_actions() {
        for raw in [
            r#"{"v":1,"t":"tab","a":"toggle","id":1}"#,
            r#"{"v":1,"t":"tab","a":"Select","id":1}"#,
            r#"{"v":1,"t":"tab","a":"move","id":1}"#,
            r#"{"v":1,"t":"tab","a":"","id":1}"#,
            r#"{"v":1,"t":"tab","a":"select ","id":1}"#,
        ] {
            assert_eq!(err(raw), ProtocolError::InvalidValue("a"), "{raw}");
        }
    }

    #[test]
    fn tab_requires_string_action_and_id() {
        assert_eq!(
            err(r#"{"v":1,"t":"tab","id":1}"#),
            ProtocolError::MissingField("a")
        );
        assert_eq!(
            err(r#"{"v":1,"t":"tab","a":"select"}"#),
            ProtocolError::MissingField("id")
        );
        assert_eq!(
            err(r#"{"v":1,"t":"tab","a":1,"id":1}"#),
            ProtocolError::WrongType("a")
        );
        assert_eq!(
            err(r#"{"v":1,"t":"tab","a":null,"id":1}"#),
            ProtocolError::UnsupportedValue("null")
        );
    }

    #[test]
    fn tab_id_must_be_a_u32() {
        assert_eq!(
            err(r#"{"v":1,"t":"tab","a":"select","id":4294967296}"#),
            ProtocolError::InvalidValue("id")
        );
        assert_eq!(
            err(r#"{"v":1,"t":"tab","a":"select","id":-1}"#),
            ProtocolError::InvalidValue("id")
        );
        assert_eq!(
            err(r#"{"v":1,"t":"tab","a":"select","id":99999999999999999999999999}"#),
            ProtocolError::InvalidValue("id")
        );
        for raw in [
            r#"{"v":1,"t":"tab","a":"select","id":1.5}"#,
            r#"{"v":1,"t":"tab","a":"select","id":1e3}"#,
            r#"{"v":1,"t":"tab","a":"select","id":"1"}"#,
            r#"{"v":1,"t":"tab","a":"select","id":true}"#,
        ] {
            assert_eq!(err(raw), ProtocolError::WrongType("id"), "{raw}");
        }
        assert_eq!(
            err(r#"{"v":1,"t":"tab","a":"select","id":{"n":1}}"#),
            ProtocolError::UnsupportedValue("nested object")
        );
    }

    #[test]
    fn tab_rejects_keys_it_does_not_use() {
        for (raw, key) in [
            (r#"{"v":1,"t":"tab","a":"select","id":1,"on":true}"#, "on"),
            (r#"{"v":1,"t":"tab","a":"select","id":1,"seq":1}"#, "seq"),
            (r#"{"v":1,"t":"tab","a":"select","id":1,"text":""}"#, "text"),
            (r#"{"v":1,"t":"tab","a":"select","id":1,"before":2}"#, "before"),
            (r#"{"v":1,"t":"tab","a":"select","id":1,"key":2}"#, "key"),
        ] {
            assert_eq!(err(raw), ProtocolError::UnknownKey(key.to_string()), "{raw}");
        }
    }

    #[test]
    fn parses_tab_move() {
        assert_eq!(
            ok(r#"{"v":1,"t":"tabmove","id":3,"before":9}"#),
            Command::TabMove { id: 3, before: 9 }
        );
        // `before` of 0 means the end of the strip.
        assert_eq!(
            ok(r#"{"before":0,"id":3,"t":"tabmove","v":1}"#),
            Command::TabMove { id: 3, before: 0 }
        );
    }

    /// --- tab stacks (T10) ---
    #[test]
    fn tab_stack_and_rail_wheel_carry_exactly_their_fields() {
        assert_eq!(ok(r#"{"v":1,"t":"tabstack","id":3,"onto":7}"#), Command::TabStack { id: 3, onto: 7 });
        assert_eq!(err(r#"{"v":1,"t":"tabstack","id":3}"#), ProtocolError::MissingField("onto"));
        assert_eq!(ok(r#"{"v":1,"t":"railwheel","d":-2}"#), Command::RailWheel { d: -2 });
        assert_eq!(ok(r#"{"v":1,"t":"railwheel","d":8}"#), Command::RailWheel { d: 8 });
        assert_eq!(err(r#"{"v":1,"t":"railwheel","d":0}"#), ProtocolError::InvalidValue("d"), "no turn, no message");
        assert_eq!(err(r#"{"v":1,"t":"railwheel","d":9}"#), ProtocolError::InvalidValue("d"));
        assert_eq!(err(r#"{"v":1,"t":"railwheel","d":1.5}"#), ProtocolError::WrongType("d"));
        assert_eq!(err(r#"{"v":1,"t":"railwheel","d":1,"x":2}"#), ProtocolError::UnknownKey("x".into()), "no extra fields");
    }

    #[test]
    fn tab_move_requires_both_ids_as_u32() {
        assert_eq!(
            err(r#"{"v":1,"t":"tabmove","id":3}"#),
            ProtocolError::MissingField("before")
        );
        assert_eq!(
            err(r#"{"v":1,"t":"tabmove","before":3}"#),
            ProtocolError::MissingField("id")
        );
        assert_eq!(
            err(r#"{"v":1,"t":"tabmove","id":3,"before":"9"}"#),
            ProtocolError::WrongType("before")
        );
        assert_eq!(
            err(r#"{"v":1,"t":"tabmove","id":-3,"before":9}"#),
            ProtocolError::InvalidValue("id")
        );
        assert_eq!(
            err(r#"{"v":1,"t":"tabmove","id":3,"before":4294967296}"#),
            ProtocolError::InvalidValue("before")
        );
        assert_eq!(
            err(r#"{"v":1,"t":"tabmove","id":3,"before":null}"#),
            ProtocolError::UnsupportedValue("null")
        );
    }

    #[test]
    fn tab_move_rejects_extra_keys() {
        assert_eq!(
            err(r#"{"v":1,"t":"tabmove","id":3,"before":9,"a":"select"}"#),
            ProtocolError::UnknownKey("a".to_string())
        );
        assert_eq!(
            err(r#"{"v":1,"t":"tabmove","id":3,"before":9,"key":1}"#),
            ProtocolError::UnknownKey("key".to_string())
        );
    }

    #[test]
    fn parses_every_group_action() {
        assert_eq!(
            ok(r#"{"v":1,"t":"group","a":"toggle","key":4}"#),
            Command::Group {
                action: GroupAction::Toggle,
                key: 4
            }
        );
        assert_eq!(
            ok(r#"{"key":0,"a":"menu","t":"group","v":1}"#),
            Command::Group {
                action: GroupAction::Menu,
                key: 0
            }
        );
        assert_eq!(
            ok(r#"{"v":1,"t":"group","a":"toggle","key":4294967295}"#),
            Command::Group {
                action: GroupAction::Toggle,
                key: u32::MAX
            }
        );
    }

    #[test]
    fn parses_a_group_move_with_exactly_its_fields() {
        assert_eq!(
            ok(r#"{"v":1,"t":"group","a":"move","key":4,"before":9}"#),
            Command::Group { action: GroupAction::Move { before: 9 }, key: 4 }
        );
        // `0` is the end of the strip, as for `tabmove`.
        assert_eq!(
            ok(r#"{"before":0,"key":4294967295,"a":"move","t":"group","v":1}"#),
            Command::Group { action: GroupAction::Move { before: 0 }, key: u32::MAX }
        );
        assert_eq!(err(r#"{"v":1,"t":"group","a":"move","key":4}"#), ProtocolError::MissingField("before"));
        for raw in [
            r#"{"v":1,"t":"group","a":"toggle","key":4,"before":9}"#,
            r#"{"v":1,"t":"group","a":"menu","key":4,"before":0}"#,
        ] {
            assert_eq!(err(raw), ProtocolError::UnknownKey("before".to_string()), "{raw}");
        }
        assert_eq!(err(r#"{"v":1,"t":"group","a":"move","key":4,"before":-1}"#), ProtocolError::InvalidValue("before"));
        assert_eq!(err(r#"{"v":1,"t":"group","a":"move","key":4,"before":"9"}"#), ProtocolError::WrongType("before"));
        assert_eq!(err(r#"{"v":1,"t":"group","a":"move","key":4,"before":4294967296}"#), ProtocolError::InvalidValue("before"));
        assert_eq!(err(r#"{"v":1,"t":"group","a":"move","before":9}"#), ProtocolError::MissingField("key"));
        assert_eq!(err(r#"{"v":1,"t":"group","a":"move","key":4,"before":9,"id":3}"#), ProtocolError::UnknownKey("id".to_string()));
        assert_eq!(err(r#"{"v":1,"t":"group","a":"move","key":4,"before":9,"before":3}"#), ProtocolError::DuplicateKey("before".to_string()));
        // Moving a group opens nothing: it is not rate-limited with the menus.
        assert!(!is_popup_command(&Command::Group { action: GroupAction::Move { before: 1 }, key: 4 }));
        // It arrives wrapped like every tab strip command, and only the tab strip may send it.
        let wrapped = parse_command(r#"{"v":1,"t":"chromeAction","view":"tabs","doc":"0123456789abcdef0123456789abcdef","text":"{\"v\":1,\"t\":\"group\",\"a\":\"move\",\"key\":4,\"before\":9}"}"#).unwrap();
        assert!(matches!(wrapped, Command::ChromeAction { ref command, .. } if **command == Command::Group { action: GroupAction::Move { before: 9 }, key: 4 }));
    }

    #[test]
    fn group_rejects_bad_action_key_and_extra_keys() {
        for raw in [
            r#"{"v":1,"t":"group","a":"select","key":4}"#,
            r#"{"v":1,"t":"group","a":"Toggle","key":4}"#,
            r#"{"v":1,"t":"group","a":"collapse","key":4}"#,
        ] {
            assert_eq!(err(raw), ProtocolError::InvalidValue("a"), "{raw}");
        }
        assert_eq!(
            err(r#"{"v":1,"t":"group","a":"toggle"}"#),
            ProtocolError::MissingField("key")
        );
        assert_eq!(
            err(r#"{"v":1,"t":"group","a":"toggle","key":-4}"#),
            ProtocolError::InvalidValue("key")
        );
        assert_eq!(
            err(r#"{"v":1,"t":"group","a":"toggle","key":"4"}"#),
            ProtocolError::WrongType("key")
        );
        assert_eq!(
            err(r#"{"v":1,"t":"group","a":"toggle","key":4,"id":1}"#),
            ProtocolError::UnknownKey("id".to_string())
        );
        assert_eq!(
            err(r#"{"v":1,"t":"group","key":4}"#),
            ProtocolError::MissingField("a")
        );
    }

    #[test]
    fn new_messages_enforce_version_and_duplicate_rules() {
        assert_eq!(
            err(r#"{"v":2,"t":"tab","a":"select","id":1}"#),
            ProtocolError::UnsupportedVersion
        );
        assert_eq!(
            err(r#"{"v":1,"t":"tabmove","id":1,"before":2,"before":3}"#),
            ProtocolError::DuplicateKey("before".to_string())
        );
        assert_eq!(
            err(r#"{"v":1,"t":"group","a":"toggle","a":"menu","key":1}"#),
            ProtocolError::DuplicateKey("a".to_string())
        );
        assert_eq!(
            err(r#"{"v":1,"t":"tabs"}"#),
            ProtocolError::UnknownType("tabs".to_string())
        );
    }

    fn plain_tab(id: u32, title: &str) -> TabItem {
        TabItem {
            id,
            title: title.to_string(),
            loading: false,
            pinned: false,
            muted: false,
            private: false,
            marker: -1,
            group: 0,
            leader: false,
            group_name: String::new(),
            group_colour: -1,
            collapsed: false,
            group_size: 0,
            has_favicon: false,
            marks: Default::default(),
        }
    }

    #[test]
    fn tabs_json_for_an_empty_strip() {
        assert_eq!(
            tabs_json(0, &[]),
            r#"{"v":1,"t":"tabs","active":0,"items":[]}"#
        );
    }

    #[test]
    fn tabs_json_for_one_tab() {
        let tab = TabItem {
            loading: true,
            pinned: true,
            muted: true,
            private: true,
            marker: 2,
            has_favicon: true,
            marks: Default::default(),
            ..plain_tab(7, "Home")
        };
        assert_eq!(
            tabs_json(7, &[tab]),
            concat!(
                r#"{"v":1,"t":"tabs","active":7,"items":["#,
                r#"{"id":7,"title":"Home","loading":true,"pinned":true,"muted":true,"private":true,"marker":2,"g":0,"gl":false,"fav":true}"#,
                "]}"
            )
        );
    }

    #[test]
    fn tabs_json_for_a_group_sends_group_fields_on_the_leader_only() {
        let leader = TabItem {
            group: 5,
            leader: true,
            group_name: "Work".to_string(),
            group_colour: 3,
            collapsed: true,
            group_size: 2,
            ..plain_tab(10, "Mail")
        };
        // Members carry the same group key but no group fields, even when the values are set.
        let member = TabItem {
            group: 5,
            group_name: "ignored".to_string(),
            group_colour: 9,
            collapsed: true,
            group_size: 2,
            ..plain_tab(11, "Calendar")
        };
        let loose = plain_tab(12, "Loose");
        assert_eq!(
            tabs_json(11, &[leader, member, loose]),
            concat!(
                r#"{"v":1,"t":"tabs","active":11,"items":["#,
                r#"{"id":10,"title":"Mail","loading":false,"pinned":false,"muted":false,"private":false,"marker":-1,"g":5,"gl":true,"gname":"Work","gcol":3,"gcollapsed":true,"gsize":2,"fav":false},"#,
                r#"{"id":11,"title":"Calendar","loading":false,"pinned":false,"muted":false,"private":false,"marker":-1,"g":5,"gl":false,"fav":false},"#,
                r#"{"id":12,"title":"Loose","loading":false,"pinned":false,"muted":false,"private":false,"marker":-1,"g":0,"gl":false,"fav":false}"#,
                "]}"
            )
        );
    }

    #[test]
    fn tabs_json_escapes_titles_and_group_names() {
        let tab = TabItem {
            leader: true,
            group: 1,
            group_name: "a\"</b>".to_string(),
            ..plain_tab(1, "x<\"y\\\n\u{2028}")
        };
        let json = tabs_json(1, &[tab]);
        assert!(json.contains("\"title\":\"x\\u003c\\\"y\\\\\\n\\u2028\""), "{json}");
        assert!(json.contains("\"gname\":\"a\\\"\\u003c/b>\""), "{json}");
        assert!(!json.contains("</b"), "{json}");
        assert!(!json.contains('\n'), "{json}");
    }

    #[test]
    fn tab_titles_are_capped_on_character_boundaries() {
        let long = "a".repeat(300);
        let json = tabs_json(0, &[plain_tab(1, &long)]);
        assert!(json.contains(&format!(r#""title":"{}""#, "a".repeat(200))), "{json}");
        assert!(!json.contains(&"a".repeat(201)));

        let accents = "é".repeat(250);
        let json = tabs_json(0, &[plain_tab(1, &accents)]);
        assert!(json.contains(&format!(r#""title":"{}""#, "é".repeat(200))), "{json}");

        let exact = "b".repeat(200);
        let json = tabs_json(0, &[plain_tab(1, &exact)]);
        assert!(json.contains(&format!(r#""title":"{exact}""#)), "{json}");
    }

    #[test]
    fn group_names_are_capped_at_64_characters() {
        let tab = TabItem {
            leader: true,
            group: 1,
            group_name: "g".repeat(100),
            ..plain_tab(1, "t")
        };
        let json = tabs_json(0, &[tab]);
        assert!(json.contains(&format!(r#""gname":"{}""#, "g".repeat(64))), "{json}");
        assert!(!json.contains(&"g".repeat(65)));
    }

    #[test]
    fn tabs_json_is_a_single_flat_line_of_valid_structure() {
        let items = [plain_tab(1, "one"), plain_tab(2, "two")];
        let json = tabs_json(2, &items);
        assert!(json.starts_with(r#"{"v":1,"t":"tabs","active":2,"items":["#));
        assert!(json.ends_with("]}"));
        assert_eq!(json.matches(r#""id":"#).count(), 2);
    }

    #[test]
    fn base64_matches_rfc4648_vectors() {
        for (input, encoded) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(base64_encode(input.as_bytes()), encoded, "{input:?}");
        }
        assert_eq!(base64_encode(&[0xFB, 0xFF]), "+/8=");
        assert_eq!(base64_encode(&[0xFB, 0xEF, 0xBE]), "++++");
        assert_eq!(base64_encode(&PNG_SIGNATURE), "iVBORw0KGgo=");
    }

    /// A PNG prefix: signature, then an IHDR chunk with the given size, padded with zeros to `len`.
    fn png_with_size(width: u32, height: u32, len: usize) -> Vec<u8> {
        let mut png = PNG_SIGNATURE.to_vec();
        png.extend_from_slice(&[0, 0, 0, 13]);
        png.extend_from_slice(b"IHDR");
        png.extend_from_slice(&width.to_be_bytes());
        png.extend_from_slice(&height.to_be_bytes());
        png.extend_from_slice(&[8, 6, 0, 0, 0]);
        png.resize(len.max(png.len()), 0);
        png
    }

    #[test]
    fn fav_json_wraps_a_valid_png() {
        let png = png_with_size(16, 16, 64);
        let json = fav_json(u32::MAX, &png).expect("png accepted");
        assert_eq!(
            json,
            format!(
                r#"{{"v":1,"t":"fav","id":4294967295,"uri":"data:image/png;base64,{}"}}"#,
                base64_encode(&png)
            )
        );
        assert!(json.starts_with(r#"{"v":1,"t":"fav","id":4294967295,"uri":"data:image/png;base64,"#));
    }

    #[test]
    fn fav_json_rejects_non_png_and_oversized_input() {
        assert_eq!(fav_json(1, &[]), None);
        assert_eq!(fav_json(1, &[0xFF, 0xD8, 0xFF]), None);
        assert_eq!(fav_json(1, b"GIF89a"), None);
        // One byte off the signature (0x0B instead of 0x0A at the end).
        let mut off = png_with_size(16, 16, 64);
        off[7] = 0x0B;
        assert_eq!(fav_json(1, &off), None);
        // Signature must be at the very start.
        let mut shifted = vec![0u8];
        shifted.extend_from_slice(&png_with_size(16, 16, 64));
        assert_eq!(fav_json(1, &shifted), None);

        let mut exact = png_with_size(16, 16, MAX_FAVICON_BYTES);
        assert_eq!(exact.len(), MAX_FAVICON_BYTES);
        assert!(fav_json(1, &exact).is_some());
        exact.push(0);
        assert_eq!(fav_json(1, &exact), None);
    }

    #[test]
    fn fav_json_checks_the_ihdr_size() {
        // Dimensions 1 to 256 pass; 0 and 257 fail on either side.
        for (width, height) in [(1, 1), (256, 256), (16, 256), (256, 1)] {
            assert!(fav_json(1, &png_with_size(width, height, 64)).is_some(), "{width}x{height}");
        }
        for (width, height) in [(0, 16), (16, 0), (0, 0), (257, 16), (16, 257), (u32::MAX, 16)] {
            assert_eq!(fav_json(1, &png_with_size(width, height, 64)), None, "{width}x{height}");
        }
        // The chunk type must be IHDR at bytes 12..16.
        let mut wrong_chunk = png_with_size(16, 16, 64);
        wrong_chunk[12..16].copy_from_slice(b"IDAT");
        assert_eq!(fav_json(1, &wrong_chunk), None);
        // A header cut off before the height is refused.
        assert_eq!(fav_json(1, &png_with_size(16, 16, 64)[..23]), None);
    }

    #[test]
    fn too_many_fields_fail_as_soon_as_the_seventh_key_starts() {
        assert_eq!(err(r#"{"v":1,"t":"tab","a":"select","id":1,"x":1,"y":2,"z":3}"#), ProtocolError::TooManyFields);
        // Exactly six keys: rejected for their names, not for the count.
        assert_eq!(
            err(r#"{"v":1,"t":"ready","a":"x","b":"y","c":"z","d":"w"}"#),
            ProtocolError::UnknownKey("a".to_string())
        );
        // A seventh key is refused even when the object is otherwise malformed later on.
        assert_eq!(
            err(r#"{"v":1,"t":"ready","a":1,"b":2,"c":3,"d":4,"e":5,"f":6,"g":"#),
            ProtocolError::TooManyFields
        );
    }

    #[test]
    fn tabs_json_sends_at_most_max_tabs_and_keeps_the_active_tab() {
        let items: Vec<TabItem> = (1..=600).map(|id| plain_tab(id, "t")).collect();
        let count = |json: &str| json.matches(r#""id":"#).count();
        let json = tabs_json(3, &items);
        assert_eq!(count(&json), MAX_TABS);
        assert!(json.contains(r#""id":1,"#) && json.contains(r#""id":512,"#));
        assert!(!json.contains(r#""id":513,"#));
        // Active tab beyond the cap replaces the last kept tab and keeps its place in order.
        let json = tabs_json(600, &items);
        assert_eq!(count(&json), MAX_TABS);
        assert!(json.contains(r#""id":600,"#));
        assert!(!json.contains(r#""id":512,"#));
        assert!(json.find(r#""id":511,"#) < json.find(r#""id":600,"#));
        // Exactly MAX_TABS items are all sent.
        assert_eq!(count(&tabs_json(1, &items[..MAX_TABS])), MAX_TABS);
    }

    #[test]
    fn token_bucket_allows_a_burst_then_refills_at_the_rate() {
        let t0 = Instant::now();
        let mut bucket = TokenBucket::new(60, 120);
        assert_eq!((0..60).filter(|_| bucket.take(t0)).count(), 60, "burst");
        assert!(!bucket.take(t0), "empty bucket drops");
        // 10 ms refills 1.2 tokens: one message passes.
        let t1 = t0 + Duration::from_millis(10);
        assert!(bucket.take(t1));
        assert!(!bucket.take(t1));
        // A long pause refills only up to the burst.
        let t2 = t1 + Duration::from_secs(60);
        assert_eq!((0..100).filter(|_| bucket.take(t2)).count(), 60);
    }

    #[test]
    fn token_bucket_sustains_the_configured_rate() {
        let t0 = Instant::now();
        let mut bucket = TokenBucket::new(MESSAGE_BURST, MESSAGE_RATE_PER_SEC);
        // Drain the burst, then one message every 10 ms (100 per second) never runs dry.
        for _ in 0..MESSAGE_BURST {
            assert!(bucket.take(t0));
        }
        for step in 1..=500u32 {
            assert!(bucket.take(t0 + Duration::from_millis(u64::from(step) * 10)), "step {step}");
        }
        // Clock going backwards neither refills nor breaks the bucket.
        let mut back = TokenBucket::new(1, 1);
        assert!(back.take(t0 + Duration::from_secs(5)));
        assert!(!back.take(t0));
    }

    #[test]
    fn throttle_passes_one_event_per_interval() {
        let t0 = Instant::now();
        let mut gate = Throttle::new(POPUP_COMMAND_INTERVAL);
        assert!(gate.allow(t0));
        assert!(!gate.allow(t0 + Duration::from_millis(249)));
        // Dropped events do not restart the interval.
        assert!(gate.allow(t0 + Duration::from_millis(250)));
        assert!(!gate.allow(t0 + Duration::from_millis(300)));
        assert!(gate.allow(t0 + Duration::from_millis(500)));
    }

    #[test]
    fn popup_commands_are_the_menu_caption_and_drag_set() {
        for command in [
            Command::BeginDrag,
            Command::Caption(CaptionAction::ToggleMaximize),
            Command::Caption(CaptionAction::SystemMenu),
            Command::Open(OpenTarget::Menu),
            Command::Open(OpenTarget::Site),
            Command::Open(OpenTarget::Split),
            Command::Open(OpenTarget::Reader),
            Command::Tab { action: TabAction::Menu, id: 2 },
            Command::Group { action: GroupAction::Menu, key: 2 },
        ] {
            assert!(is_popup_command(&command), "{command:?}");
        }
        for command in [
            Command::Ready,
            Command::Nav(NavAction::Back),
            Command::Open(OpenTarget::NewTab),
            Command::Open(OpenTarget::ZoomReset),
            Command::Tab { action: TabAction::Select, id: 2 },
            Command::Tab { action: TabAction::Close, id: 2 },
            Command::Group { action: GroupAction::Toggle, key: 2 },
            Command::TabMove { id: 2, before: 0 },
            Command::Rail { action: RailAction::Click, key: RailKeyWire::Home, rect: None },
            Command::Rail { action: RailAction::Hover, key: RailKeyWire::History, rect: None },
            Command::RailMove { key: RailKeyWire::Workspace(2), before: None },
        ] {
            assert!(!is_popup_command(&command), "{command:?}");
        }
        assert!(is_popup_command(&Command::Rail {
            action: RailAction::Menu,
            key: RailKeyWire::App(3),
            rect: None,
        }));
    }

    fn rail_item(key: &str, label: &str, accent: &str) -> RailItem {
        RailItem {
            key: key.to_owned(),
            icon: "letter".to_owned(),
            label: label.to_owned(),
            active: true,
            dot: false,
            accent: accent.to_owned(),
            has_favicon: false,
            count: 0,
            emoji: String::new(),
        }
    }

    #[test]
    fn rail_key_grammar_round_trips() {
        let keys = [
            RailKeyWire::Home,
            RailKeyWire::Customize,
            RailKeyWire::AddWorkspace,
            RailKeyWire::AddApp,
            RailKeyWire::Bookmarks,
            RailKeyWire::History,
            RailKeyWire::Menu,
            RailKeyWire::Workspace(0),
            RailKeyWire::Workspace(42),
            RailKeyWire::Workspace(u64::MAX),
            RailKeyWire::App(0),
            RailKeyWire::App(u32::MAX),
        ];
        for key in keys {
            let wire = key.to_wire();
            assert!(wire.len() <= MAX_RAIL_KEY_CHARS, "{wire}");
            assert_eq!(RailKeyWire::parse(&wire), Some(key), "{wire}");
        }
        assert_eq!(RailKeyWire::Workspace(7).to_wire(), "ws:7");
        assert_eq!(RailKeyWire::App(12).to_wire(), "app:12");
    }

    #[test]
    fn rail_key_grammar_is_strict() {
        for raw in [
            "", "Home", "home ", " home", "addWs", "ws", "ws:", "app:", "ws:-1", "app:-1", "ws:+1",
            "ws:1.5", "ws:1e3", "ws: 1", "ws:a", "app:x", "ws:0x1", "ws:01", "app:007",
            "app:4294967296", "app:99999999999", "ws:100000000000000000000",
            "ws:18446744073709551616", "app:1:2", "ws:1 ", "bookmark", "menu:1", "home:1",
            "ws:\u{0661}", "xx:1",
        ] {
            assert_eq!(RailKeyWire::parse(raw), None, "{raw:?}");
        }
        // Digit limits: 20 for workspaces, 10 for apps, both inclusive.
        assert!(RailKeyWire::parse("ws:18446744073709551615").is_some());
        assert!(RailKeyWire::parse("app:4294967295").is_some());
        assert!(RailKeyWire::parse(&format!("ws:{}", "9".repeat(20))).is_none());
        assert!(RailKeyWire::parse(&format!("ws:{}", "9".repeat(21))).is_none());
        assert!(RailKeyWire::parse(&format!("ws:{}", "9".repeat(18))).is_some());
        assert!(RailKeyWire::parse(&format!("app:{}", "9".repeat(11))).is_none());
    }

    #[test]
    fn parses_rail_click_and_menu() {
        assert_eq!(
            ok(r#"{"v":1,"t":"rail","a":"click","k":"ws:3"}"#),
            Command::Rail { action: RailAction::Click, key: RailKeyWire::Workspace(3), rect: None }
        );
        assert_eq!(
            ok(r#"{"v":1,"t":"rail","a":"menu","k":"app:9"}"#),
            Command::Rail { action: RailAction::Menu, key: RailKeyWire::App(9), rect: None }
        );
        let anchored = HoverRect { x: 4, y: 640, w: 28, h: 26 };
        assert_eq!(
            ok(r#"{"v":1,"t":"rail","a":"click","k":"history","r":"4,640,28,26"}"#),
            Command::Rail { action: RailAction::Click, key: RailKeyWire::History, rect: Some(anchored) }
        );
        assert_eq!(
            ok(r#"{"v":1,"t":"rail","a":"hover","k":"bookmarks","r":"4,640,28,26"}"#),
            Command::Rail { action: RailAction::Hover, key: RailKeyWire::Bookmarks, rect: Some(anchored) }
        );
        // A hover always carries its anchor; a malformed rectangle is refused.
        assert!(matches!(err(r#"{"v":1,"t":"rail","a":"hover","k":"history"}"#), ProtocolError::MissingField("r")));
        assert!(matches!(err(r#"{"v":1,"t":"rail","a":"click","k":"history","r":"-4,0,1,1"}"#), ProtocolError::InvalidValue("r")));
        for key in ["home", "customize", "addws", "addapp", "bookmarks", "history", "menu"] {
            let raw = format!(r#"{{"v":1,"t":"rail","a":"click","k":"{key}"}}"#);
            assert!(matches!(ok(&raw), Command::Rail { .. }), "{key}");
        }
    }

    #[test]
    fn rail_rejects_bad_actions_keys_and_fields() {
        assert!(matches!(
            err(r#"{"v":1,"t":"rail","a":"drag","k":"home"}"#),
            ProtocolError::InvalidValue("a")
        ));
        assert!(matches!(
            err(r#"{"v":1,"t":"rail","a":"click","k":"ws:01"}"#),
            ProtocolError::InvalidValue("k")
        ));
        assert!(matches!(
            err(r#"{"v":1,"t":"rail","a":"click","k":"unknown"}"#),
            ProtocolError::InvalidValue("k")
        ));
        assert!(matches!(
            err(r#"{"v":1,"t":"rail","a":"click"}"#),
            ProtocolError::MissingField("k")
        ));
        assert!(matches!(
            err(r#"{"v":1,"t":"rail","a":"click","k":5}"#),
            ProtocolError::WrongType("k")
        ));
        assert!(matches!(
            err(r#"{"v":1,"t":"rail","k":"home"}"#),
            ProtocolError::MissingField("a")
        ));
        assert!(matches!(
            err(r#"{"v":1,"t":"rail","a":"click","k":"home","x":1}"#),
            ProtocolError::UnknownKey(_)
        ));
        assert!(matches!(
            err(r#"{"v":2,"t":"rail","a":"click","k":"home"}"#),
            ProtocolError::UnsupportedVersion
        ));
    }

    #[test]
    fn parses_rail_move_with_and_without_a_target() {
        assert_eq!(
            ok(r#"{"v":1,"t":"railmove","k":"ws:2","before":"ws:5"}"#),
            Command::RailMove {
                key: RailKeyWire::Workspace(2),
                before: Some(RailKeyWire::Workspace(5)),
            }
        );
        assert_eq!(
            ok(r#"{"v":1,"t":"railmove","k":"app:1","before":""}"#),
            Command::RailMove { key: RailKeyWire::App(1), before: None }
        );
        // The target may be any key of the grammar; Rust checks it against the model later.
        assert_eq!(
            ok(r#"{"v":1,"t":"railmove","k":"app:1","before":"addapp"}"#),
            Command::RailMove { key: RailKeyWire::App(1), before: Some(RailKeyWire::AddApp) }
        );
    }

    #[test]
    fn rail_move_moves_only_workspaces_and_apps() {
        for key in ["home", "customize", "addws", "addapp", "bookmarks", "history", "menu"] {
            let raw = format!(r#"{{"v":1,"t":"railmove","k":"{key}","before":""}}"#);
            assert!(
                matches!(err(&raw), ProtocolError::InvalidValue("k")),
                "{key}"
            );
        }
        assert!(matches!(
            err(r#"{"v":1,"t":"railmove","k":"ws:1","before":"nope"}"#),
            ProtocolError::InvalidValue("before")
        ));
        assert!(matches!(
            err(r#"{"v":1,"t":"railmove","k":"ws:1"}"#),
            ProtocolError::MissingField("before")
        ));
        assert!(matches!(
            err(r#"{"v":1,"t":"railmove","k":"ws:1","before":null}"#),
            ProtocolError::UnsupportedValue("null")
        ));
        assert!(matches!(
            err(r#"{"v":1,"t":"railmove","k":"ws:1","before":"","a":"click"}"#),
            ProtocolError::UnknownKey(_)
        ));
    }

    #[test]
    fn rail_json_is_one_flat_versioned_object() {
        let items = vec![
            RailItem {
                key: "home".to_owned(),
                icon: "home".to_owned(),
                label: "Home".to_owned(),
                active: false,
                dot: true,
                accent: String::new(),
                has_favicon: false,
                count: 0,
                emoji: String::new(),
            },
            RailItem {
                key: "ws:4".to_owned(),
                icon: "g:code".to_owned(),
                label: "Work \"A\"".to_owned(),
                active: true,
                dot: false,
                accent: "#4385d1".to_owned(),
                has_favicon: false,
                count: 0,
                emoji: String::new(),
            },
        ];
        assert_eq!(
            rail_json(&items),
            concat!(
                r#"{"v":1,"t":"rail","items":["#,
                r#"{"k":"home","icon":"home","label":"Home","active":false,"dot":true,"accent":"","fav":false},"#,
                r##"{"k":"ws:4","icon":"g:code","label":"Work \"A\"","active":true,"dot":false,"accent":"#4385d1","fav":false}"##,
                "]}"
            )
        );
        assert_eq!(rail_json(&[]), r#"{"v":1,"t":"rail","items":[]}"#);
    }

    /// --- tab stacks and workspaces (T10) --- a workspace's tab count and emoji ride only when set.
    #[test]
    fn rail_items_carry_a_tab_count_and_an_emoji_only_when_they_have_one() {
        let mut work = rail_item("ws:4", "Work", "");
        work.count = 12;
        work.emoji = "🚀".to_owned();
        let json = rail_json(&[work.clone()]);
        assert!(json.ends_with(r#""fav":false,"n":12,"emoji":"🚀"}]}"#), "{json}");
        work.count = 100_000;
        work.emoji = "not an emoji at all".to_owned();
        let json = rail_json(&[work]);
        assert!(json.contains(r#""n":9999"#) && !json.contains("emoji"), "a capped count, and text no emoji check passes is left out: {json}");
        assert!(!rail_json(&[rail_item("home", "Home", "")]).contains("\"n\""));
    }

    #[test]
    fn rail_json_caps_labels_and_item_count() {
        let long = "x".repeat(MAX_RAIL_LABEL_CHARS + 30);
        let json = rail_json(&[rail_item("ws:1", &long, "")]);
        assert!(json.contains(&format!("\"label\":\"{}\"", "x".repeat(MAX_RAIL_LABEL_CHARS))));
        assert!(!json.contains(&"x".repeat(MAX_RAIL_LABEL_CHARS + 1)));

        // Multi-byte labels are cut on character boundaries.
        let accents = "é".repeat(MAX_RAIL_LABEL_CHARS + 1);
        let json = rail_json(&[rail_item("ws:1", &accents, "")]);
        assert!(json.contains(&format!("\"label\":\"{}\"", "é".repeat(MAX_RAIL_LABEL_CHARS))));

        let many: Vec<RailItem> = (0..MAX_RAIL_ITEMS + 10)
            .map(|index| rail_item(&format!("ws:{index}"), "w", ""))
            .collect();
        let json = rail_json(&many);
        assert_eq!(json.matches("\"k\":").count(), MAX_RAIL_ITEMS);
        assert!(json.contains("\"k\":\"ws:127\"") && !json.contains("\"k\":\"ws:128\""));
    }

    #[test]
    fn rail_json_drops_unsafe_accents_to_the_theme_accent() {
        for accent in [
            "url(http://x/)",
            "red;}",
            "expression(alert(1))",
            "#12345",
            "rgb(0,0,0) ",
            "\"",
        ] {
            let json = rail_json(&[rail_item("ws:1", "w", accent)]);
            assert!(json.contains("\"accent\":\"\""), "{accent:?} -> {json}");
        }
        let json = rail_json(&[rail_item("ws:1", "w", "rgba(1,2,3,0.5)")]);
        assert!(json.contains("\"accent\":\"rgba(1,2,3,0.5)\""), "{json}");
    }

    #[test]
    fn rail_json_escapes_labels_that_try_to_break_out() {
        let json = rail_json(&[rail_item("ws:1", "</script>\"}],\"x\":1", "")]);
        // `<` is written as a \u escape and the quotes are escaped, so the label stays one string.
        assert!(!json.contains("</script>"), "{json}");
        let escaped_lt = format!("\\u{:04x}/script>", u32::from('<'));
        assert!(json.contains(&format!("{escaped_lt}\\\"}}],\\\"x\\\":1")), "{json}");
        assert_eq!(json.matches("\"k\":").count(), 1);
    }

    #[test]
    fn railfav_json_uses_the_fav_gate() {
        let png = png_with_size(16, 16, 64);
        let json = railfav_json("app:5", &png).expect("png accepted");
        assert!(json.starts_with(r#"{"v":1,"t":"railfav","k":"app:5","uri":"data:image/png;base64,"#));
        assert!(json.ends_with("\"}"));
        assert_eq!(
            railfav_json("app:5", &png_with_size(16, 16, MAX_FAVICON_BYTES + 1)),
            None,
            "oversized"
        );
        assert_eq!(railfav_json("app:5", &png_with_size(300, 16, 64)), None, "wide");
        assert_eq!(railfav_json("app:5", b"GIF89a"), None, "not png");
        assert_eq!(railfav_json("app:5", &[]), None);
        // Same bytes as `fav`, so the two messages agree on what may be sent.
        assert!(fav_json(1, &png).is_some() && railfav_json("app:1", &png).is_some());
    }

    // --- hover layer ---
    #[test]
    fn hover_rect_is_four_canonical_bounded_decimals() {
        assert_eq!(HoverRect::parse("0,0,0,0"), Some(HoverRect::default()));
        assert_eq!(
            HoverRect::parse("12,6,28,34"),
            Some(HoverRect { x: 12, y: 6, w: 28, h: 34 })
        );
        assert_eq!(
            HoverRect::parse("16384,16384,16384,16384").map(|r| r.x),
            Some(MAX_HOVER_COORD)
        );
        for raw in [
            "", "1,2,3", "1,2,3,4,5", "-1,2,3,4", "01,2,3,4", "1, 2,3,4", "1,2,3,4 ",
            "16385,0,0,0", "0,0,0,99999", "1.5,2,3,4", "a,b,c,d", "1,,3,4", "+1,2,3,4",
            "1,2,3,4,", "100000,0,0,0",
        ] {
            assert_eq!(HoverRect::parse(raw), None, "{raw:?}");
        }
    }

    #[test]
    fn tip_and_hover_commands_parse_strictly() {
        assert_eq!(
            ok(r#"{"v":1,"t":"tip","text":"Back","r":"4,6,28,28"}"#),
            Command::Tip { text: "Back".into(), rect: HoverRect { x: 4, y: 6, w: 28, h: 28 } }
        );
        assert_eq!(ok(r#"{"v":1,"t":"tipoff"}"#), Command::TipOff);
        assert_eq!(
            ok(r#"{"v":1,"t":"hover","k":"tab","id":3,"r":"0,0,200,34"}"#),
            Command::Hover(HoverTarget::Tab { id: 3, rect: HoverRect { x: 0, y: 0, w: 200, h: 34 } })
        );
        assert_eq!(
            ok(r#"{"v":1,"t":"hover","k":"ball","id":77,"r":"5,5,10,10"}"#),
            Command::Hover(HoverTarget::Ball { key: 77, rect: HoverRect { x: 5, y: 5, w: 10, h: 10 } })
        );
        assert_eq!(ok(r#"{"v":1,"t":"hover","k":"none"}"#), Command::Hover(HoverTarget::None));
        let long = "x".repeat(MAX_TIP_CHARS + 1);
        assert_eq!(err(&format!(r#"{{"v":1,"t":"tip","text":"{long}","r":"0,0,1,1"}}"#)), ProtocolError::TooLong("text"));
        assert!(ok(&format!(r#"{{"v":1,"t":"tip","text":"{}","r":"0,0,1,1"}}"#, "x".repeat(MAX_TIP_CHARS))) != Command::TipOff);
        for raw in [
            r#"{"v":1,"t":"tip","text":"","r":"0,0,1,1"}"#,
            r#"{"v":1,"t":"tip","text":"   ","r":"0,0,1,1"}"#,
            r#"{"v":1,"t":"tip","text":"x"}"#,
            r#"{"v":1,"t":"tip","text":"x","r":"0,0,1"}"#,
            r#"{"v":1,"t":"tip","text":"x","r":"0,0,1,1","id":1}"#,
            r#"{"v":1,"t":"tipoff","x":1}"#,
            r#"{"v":1,"t":"hover","k":"tab","id":3}"#,
            r#"{"v":1,"t":"hover","k":"tab","r":"0,0,1,1"}"#,
            r#"{"v":1,"t":"hover","k":"none","id":1}"#,
            r#"{"v":1,"t":"hover","k":"none","r":"0,0,1,1"}"#,
            r#"{"v":1,"t":"hover","k":"card","id":1,"r":"0,0,1,1"}"#,
            r#"{"v":1,"t":"hover","k":"tab","id":-1,"r":"0,0,1,1"}"#,
            r#"{"v":1,"t":"hover","k":"tab","id":4294967296,"r":"0,0,1,1"}"#,
        ] {
            assert!(parse_command(raw).is_err(), "{raw}");
        }
    }

    #[test]
    fn hover_actions_take_exactly_their_fields() {
        let act = |raw: &str| match ok(raw) {
            Command::HoverAct { tok, action } => (tok, action),
            other => panic!("{other:?}"),
        };
        assert_eq!(act(r#"{"v":1,"t":"hact","tok":4,"a":"marker","n":4}"#), (4, HoverAction::Marker(4)));
        assert_eq!(act(r#"{"v":1,"t":"hact","tok":4,"a":"next"}"#).1, HoverAction::NextMarker);
        assert_eq!(act(r#"{"v":1,"t":"hact","tok":4,"a":"row","n":63}"#).1, HoverAction::Row(63));
        assert_eq!(act(r#"{"v":1,"t":"hact","tok":4,"a":"swatch","n":8}"#).1, HoverAction::Swatch(8));
        assert_eq!(act(r#"{"v":1,"t":"hact","tok":4,"a":"close"}"#).1, HoverAction::CloseIsland);
        assert_eq!(act(r#"{"v":1,"t":"hact","tok":4,"a":"name","text":"Docs"}"#).1, HoverAction::Name("Docs".into()));
        assert_eq!(act(r#"{"v":1,"t":"hact","tok":4,"a":"name","text":""}"#).1, HoverAction::Name(String::new()));
        assert_eq!(act(r#"{"v":1,"t":"hact","tok":4,"a":"focus"}"#).1, HoverAction::Focus);
        assert_eq!(act(r#"{"v":1,"t":"hact","tok":4,"a":"dismiss"}"#).1, HoverAction::Dismiss);
        let long = "n".repeat(MAX_GROUP_NAME_CHARS + 1);
        for raw in [
            r#"{"v":1,"t":"hact","tok":4,"a":"marker","n":5}"#.to_owned(),
            r#"{"v":1,"t":"hact","tok":4,"a":"marker"}"#.to_owned(),
            r#"{"v":1,"t":"hact","tok":4,"a":"row","n":64}"#.to_owned(),
            r#"{"v":1,"t":"hact","tok":4,"a":"swatch","n":32}"#.to_owned(),
            r#"{"v":1,"t":"hact","tok":4,"a":"next","n":1}"#.to_owned(),
            r#"{"v":1,"t":"hact","tok":4,"a":"close","text":"x"}"#.to_owned(),
            r#"{"v":1,"t":"hact","tok":4,"a":"name"}"#.to_owned(),
            r#"{"v":1,"t":"hact","tok":4,"a":"name","text":"x","n":1}"#.to_owned(),
            r#"{"v":1,"t":"hact","tok":4,"a":"pick"}"#.to_owned(),
            r#"{"v":1,"t":"hact","a":"next"}"#.to_owned(),
            r#"{"v":1,"t":"hact","tok":4,"a":"row","n":"1"}"#.to_owned(),
            format!(r#"{{"v":1,"t":"hact","tok":4,"a":"name","text":"{long}"}}"#),
        ] {
            assert!(parse_command(&raw).is_err(), "{raw}");
        }
    }

    #[test]
    fn hover_messages_cap_text_rows_and_colours() {
        let tooltip = tooltip_json(3, "A < B");
        assert!(tooltip.starts_with(r#"{"v":1,"t":"hover","tok":3,"kind":"tooltip","text":"A "#));
        assert!(!tooltip.contains('<'), "{tooltip}");
        assert_eq!(hover_hide_json(), r#"{"v":1,"t":"hoverhide"}"#);
        let rows: Vec<HoverRow> = (0..MAX_HOVER_ROWS + 3)
            .map(|i| HoverRow { title: format!("t{i}"), active: i == 0, png: None })
            .collect();
        let card = card_json(9, &HoverCard {
            title: "x".repeat(400),
            host: "example.com".into(),
            marker: Some(9),
            markers: vec!["#fff".into(), "url(x)".into()],
            sleeping: true,
            png: Some(vec![1, 2, 3]),
            ..HoverCard::default() // --- tab options ---
        });
        assert!(card.contains(&format!("\"title\":\"{}\"", "x".repeat(MAX_TAB_TITLE_CHARS))));
        assert!(card.contains("\"marker\":-1"));
        assert!(card.contains("\"markers\":[\"#fff\",\"\"]"));
        assert!(card.ends_with("\"fav\":\"\"}"), "the card lists no other tabs: {card}");
        let model = HoverIsland {
            name: "n".repeat(100),
            hint: "Docs".into(),
            slot: 40,
            swatches: vec!["#123456".into(), "rgb(1,2,3)".into()],
            rows,
            more: 0,
            close: "Close Tab Island · 1 Tab".into(),
        };
        let island = island_json(2, &model, false);
        assert!(island.contains(&format!("\"name\":\"{}\"", "n".repeat(MAX_GROUP_NAME_CHARS))));
        assert!(island.contains("\"slot\":1"));
        assert!(island.contains("\"more\":3"));
        assert!(!island.contains("\"edit\""), "a hover or a click on the ball leaves the keyboard alone");
        // Opened to edit the group ("Add tab to new group"): the page focuses the name field.
        let editing = island_json(2, &model, true);
        assert!(editing.ends_with(",\"edit\":true}"), "{editing}");
        assert_eq!(editing.replace(",\"edit\":true}", "}"), island);
    }

    #[test]
    fn hover_favicons_respect_the_gate_and_the_budget() {
        let mut png = vec![0u8; 33];
        png[..8].copy_from_slice(&PNG_SIGNATURE);
        png[12..16].copy_from_slice(b"IHDR");
        png[19] = 16;
        png[23] = 16;
        assert!(favicon_uri(&png).is_some_and(|uri| uri.starts_with("data:image/png;base64,")));
        assert_eq!(favicon_uri(b"GIF89a"), None);
        let mut budget = 10;
        assert_eq!(budgeted_uri(Some(&png), &mut budget), "");
        let mut budget = MAX_HOVER_FAV_TEXT;
        assert!(!budgeted_uri(Some(&png), &mut budget).is_empty());
        assert!(budget < MAX_HOVER_FAV_TEXT);
    }

    /// Writes the cross-language fixture read by `ui/test/hover.mjs`.
    #[test]
    fn hover_messages_write_the_ui_fixture() {
        let card = card_json(7, &HoverCard {
            title: "Docs".into(),
            host: "example.com".into(),
            marker: Some(2),
            markers: vec!["#e5484d".into(), "#f76b15".into(), "#ffc53d".into(), "#30a46c".into(), "#0090ff".into()],
            sleeping: false,
            png: None,
            ..HoverCard::default() // --- tab options ---
        });
        let island = island_json(8, &HoverIsland {
            name: String::new(),
            hint: "Example".into(),
            slot: 0,
            swatches: vec!["#0090ff".into(), "#e5484d".into()],
            rows: vec![HoverRow { title: "Docs".into(), active: false, png: None }],
            more: 0,
            close: "Close Tab Island · 1 Tab".into(),
        }, false);
        let fixture = format!(
            "{{\"tooltip\":{},\"card\":{card},\"island\":{island},\"hide\":{}}}\n",
            tooltip_json(6, "Back"),
            hover_hide_json()
        );
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("ui/test/fixtures/hover-messages.json");
        if std::env::var_os("BOWSER_WRITE_FIXTURES").is_some() {
            std::fs::write(&path, &fixture).expect("write hover fixture");
        }
        assert_eq!(
            std::fs::read_to_string(&path).expect("hover fixture"),
            fixture,
            "set BOWSER_WRITE_FIXTURES=1 cargo test hover_messages_write_the_ui_fixture --lib"
        );
    }
    // --- end hover layer ---

    // --- omnibox suggest ---
    fn item(kind: &str, text: &str, title: &str, url: &str) -> SuggestItem {
        SuggestItem { kind: kind.into(), text: text.into(), title: title.into(), url: url.into(), png: None, badge: false }
    }

    #[test]
    fn suggest_commands_parse_with_exact_fields() {
        let ok = |text: &str| parse_command(text).unwrap();
        assert_eq!(ok(r#"{"v":1,"t":"suggestPick","seq":9,"i":7}"#), Command::SuggestPick { seq: 9, i: 7 });
        assert_eq!(ok(r#"{"v":1,"t":"suggestPick","seq":9,"i":19}"#), Command::SuggestPick { seq: 9, i: 19 }, "the drop-down holds up to twenty rows");
        assert_eq!(ok(r#"{"v":1,"t":"suggestPreview","seq":0,"i":0}"#), Command::SuggestPreview { seq: 0, i: 0 });
        assert_eq!(ok(r#"{"v":1,"t":"suggestEnd"}"#), Command::SuggestEnd);
        for bad in [
            r#"{"v":1,"t":"suggestPick","seq":9,"i":20}"#,
            r#"{"v":1,"t":"suggestPick","seq":9,"i":-1}"#,
            r#"{"v":1,"t":"suggestPick","seq":9,"i":"1"}"#,
            r#"{"v":1,"t":"suggestPick","seq":9}"#,
            r#"{"v":1,"t":"suggestPick","i":1}"#,
            r#"{"v":1,"t":"suggestPick","seq":4294967296,"i":1}"#,
            r#"{"v":1,"t":"suggestPick","seq":9,"i":1,"x":1}"#,
            r#"{"v":1,"t":"suggestPreview","seq":9,"i":1.5}"#,
            r#"{"v":1,"t":"suggestEnd","seq":1}"#,
        ] {
            assert!(parse_command(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn suggest_json_is_one_flat_object_with_capped_fields() {
        let rows = [
            item("search", "rust", "rust", ""),
            item("tab", "example.com/a", "A \"quoted\" <title>", "example.com/a"),
            item("weird", &"x".repeat(MAX_SUGGEST_TEXT_CHARS + 50), &"t".repeat(MAX_TAB_TITLE_CHARS + 50), "u"),
        ];
        let json = suggest_json(4, 17, 600, 1, "exa", &rows);
        assert!(json.starts_with(r#"{"v":1,"t":"suggest","tok":4,"seq":17,"w":600,"sel":1,"q":"exa","items":[{"k":"search","text":"rust","title":"rust","url":""},"#), "{json}");
        assert!(json.contains(r#""title":"A \"quoted\" \u003ctitle>""#), "{json}");
        assert!(json.contains(r#""k":"url""#), "unknown kinds fall back to url");
        assert!(!json.contains(&"x".repeat(MAX_SUGGEST_TEXT_CHARS + 1)));
        assert!(!json.contains(&"t".repeat(MAX_TAB_TITLE_CHARS + 1)));
        assert!(!json.contains("fav"));
        assert!(!json.contains('\n'));
    }

    /// Every value of string field `key` in `json`, counted as the page counts it (UTF-16 units).
    fn field_units(json: &str, key: &str) -> Vec<usize> {
        let marker = format!("\"{key}\":\"");
        json.match_indices(&marker)
            .map(|(at, _)| {
                let rest = &json[at + marker.len()..];
                let end = rest.find('"').expect("closing quote");
                // The writer only escapes ASCII, so the raw text is the decoded text.
                rest[..end].encode_utf16().count()
            })
            .collect()
    }

    #[test]
    fn suggest_json_cuts_emoji_cjk_and_rtl_rows_to_what_the_page_accepts() {
        // The page validates text and url as JavaScript string length (UTF-16 units), so a row of
        // astral emoji must be cut in units, not characters, or the whole list is rejected.
        let emoji = "\u{1F600}".repeat(MAX_SUGGEST_TEXT_CHARS + 40);
        let cjk = "\u{6F22}\u{5B57}".repeat(MAX_SUGGEST_TEXT_CHARS);
        let rtl = "\u{5E9}\u{5DC}\u{5D5}\u{5DD}\u{5D0}".repeat(MAX_SUGGEST_TEXT_CHARS);
        let zwj = "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}".repeat(MAX_SUGGEST_TEXT_CHARS);
        let rows = [
            item("search", &emoji, &emoji, ""),
            item("hist", &cjk, &cjk, &cjk),
            item("bm", &rtl, &rtl, &rtl),
            item("tab", &zwj, &zwj, &zwj),
        ];
        let json = suggest_json(0, 1, 500, 0, &emoji.repeat(2), &rows);
        for key in ["text", "url"] {
            let units = field_units(&json, key);
            assert_eq!(units.len(), 4);
            assert!(units.iter().all(|n| *n <= MAX_SUGGEST_TEXT_CHARS), "{key}: {units:?}");
        }
        assert!(field_units(&json, "title").iter().all(|n| *n <= 512), "titles stay under the page limit");
        assert!(field_units(&json, "q").iter().all(|n| *n <= MAX_SUGGEST_TEXT_CHARS * 2));
        // Cut on a character boundary: the emoji row keeps whole emoji (128 of them, 256 units).
        assert!(json.contains(&format!(r#""text":"{}""#, "\u{1F600}".repeat(MAX_SUGGEST_TEXT_CHARS / 2))), "{json}");
        assert_eq!(json.matches(r#""k":"#).count(), 4, "no row is dropped");
        assert_eq!(truncate_utf16("a\u{1F600}", 2), "a", "a pair that does not fit is dropped whole");
        assert_eq!(truncate_utf16("\u{1F600}", 1), "");
        assert_eq!(truncate_utf16("\u{6F22}\u{5B57}", 1), "\u{6F22}");
    }

    #[test]
    fn suggest_json_caps_rows_clamps_selection_and_width() {
        let rows: Vec<SuggestItem> = (0..25).map(|i| item("hist", &format!("h{i}"), "t", "u")).collect();
        let json = suggest_json(1, 2, 999_999, 40, &"q".repeat(600), &rows);
        assert_eq!(json.matches(r#""k":"hist""#).count(), MAX_SUGGEST_ITEMS);
        assert!(json.contains(&format!(r#""w":{MAX_SUGGEST_WIDTH},"sel":{}"#, MAX_SUGGEST_ITEMS - 1)), "{json}");
        assert!(json.contains(&format!(r#""q":"{}""#, "q".repeat(MAX_SUGGEST_TEXT_CHARS * 2))), "the query is capped");
        let empty = suggest_json(0, 5, 0, 3, "", &[]);
        assert_eq!(empty, r#"{"v":1,"t":"suggest","tok":0,"seq":5,"w":0,"sel":0,"q":"","items":[]}"#);
        assert_eq!(suggest_sel_json(5, 99), r#"{"v":1,"t":"suggestSel","seq":5,"sel":19}"#);
    }

    #[test]
    fn suggest_json_carries_only_gated_favicons() {
        let mut png = PNG_SIGNATURE.to_vec();
        png.extend_from_slice(&[0, 0, 0, 13]);
        png.extend_from_slice(b"IHDR");
        png.extend_from_slice(&16u32.to_be_bytes());
        png.extend_from_slice(&16u32.to_be_bytes());
        png.extend_from_slice(&[8, 6, 0, 0, 0]);
        let mut with = item("tab", "a", "a", "a");
        with.png = Some(png);
        let mut bad = item("tab", "b", "b", "b");
        bad.png = Some(b"not a png".to_vec());
        let json = suggest_json(1, 1, 500, 0, "", &[with, bad]);
        assert_eq!(json.matches("\"fav\":\"data:image/png;base64,").count(), 1, "{json}");
    }

    #[test]
    fn suggest_open_json_is_a_flat_boolean_flag() {
        assert_eq!(suggest_open_json(true), r#"{"v":1,"t":"suggestOpen","on":true}"#);
        assert_eq!(suggest_open_json(false), r#"{"v":1,"t":"suggestOpen","on":false}"#);
    }

    /// Writes the cross-language fixture read by `ui/test/contract.mjs`.
    #[test]
    fn menu_open_messages_write_the_ui_fixture() {
        assert_eq!(menu_open_json(true), r#"{"v":1,"t":"menuOpen","on":true}"#);
        let fixture = format!("{{\"open\":{},\"shut\":{}}}\n", menu_open_json(true), menu_open_json(false));
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("ui/test/fixtures/menu-open-messages.json");
        if std::env::var_os("BOWSER_WRITE_FIXTURES").is_some() {
            std::fs::write(&path, &fixture).expect("write menu open fixture");
        }
        assert_eq!(
            std::fs::read_to_string(&path).expect("menu open fixture").replace("\r\n", "\n"),
            fixture,
            "set BOWSER_WRITE_FIXTURES=1 cargo test menu_open_messages_write_the_ui_fixture --lib"
        );
    }

    /// Writes the cross-language fixture read by `ui/test/suggest.mjs`.
    #[test]
    fn suggest_messages_write_the_ui_fixture() {
        let rows = [
            item("url", "example.com/", "example.com/", "example.com/"),
            item("tab", "docs.example.com/guide", "Guide <b>", "docs.example.com/guide"),
            item("bm", "example.org/", "Example", "example.org/"),
            item("hist", "example.net/a", "Net", "example.net/a"),
            item("search", "example", "example", ""),
        ];
        // Rows far past every limit, in scripts that count differently in UTF-16 units and bytes.
        let heavy: Vec<SuggestItem> = ["\u{1F600}", "\u{6F22}\u{5B57}", "\u{5E9}\u{5DC}\u{5D5}\u{5DD}", "\u{1F468}\u{200D}\u{1F469}"]
            .iter()
            .map(|unit| item("search", &unit.repeat(400), &unit.repeat(400), &unit.repeat(400)))
            .collect();
        let fixture = format!(
            "{{\"suggest\":{},\"toolbar\":{},\"sel\":{},\"close\":{},\"open\":{},\"shut\":{},\"heavy\":{}}}\n",
            suggest_json(3, 12, 560, 1, "Exa", &rows),
            suggest_json(0, 12, 0, 0, "", &rows),
            suggest_sel_json(12, 2),
            suggest_json(0, 13, 0, 0, "", &[]),
            suggest_open_json(true),
            suggest_open_json(false),
            suggest_json(0, 14, 0, 2, &"\u{1F600}".repeat(400), &heavy),
        );
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("ui/test/fixtures/suggest-messages.json");
        if std::env::var_os("BOWSER_WRITE_FIXTURES").is_some() {
            std::fs::write(&path, &fixture).expect("write suggest fixture");
        }
        assert_eq!(
            std::fs::read_to_string(&path).expect("suggest fixture").replace("\r\n", "\n"),
            fixture,
            "set BOWSER_WRITE_FIXTURES=1 cargo test suggest_messages_write_the_ui_fixture --lib"
        );
    }
    // --- end omnibox suggest ---

    // --- tab options ---
    #[test]
    fn a_tab_carries_only_the_marks_that_are_set() {
        let plain = tabs_json(1, &[plain_tab(1, "Plain")]);
        assert!(!plain.contains("unread") && !plain.contains("notify") && !plain.contains("asleep") && !plain.contains("\"pct\"") && !plain.contains("\"rl\"") && !plain.contains("idle"), "{plain}");
        let mut marked = plain_tab(2, "Marked");
        marked.marks = TabMarks { unread: true, notify: 1200, asleep: true, progress: Some(150), reload: Some(90_000), idle: true };
        let json = tabs_json(1, &[marked]);
        assert!(json.ends_with(r#""fav":false,"unread":true,"notify":999,"asleep":true,"pct":100,"rl":86400,"idle":true}]}"#), "counts and times are capped: {json}");
        let mut zero = plain_tab(3, "Zero");
        zero.marks = TabMarks { notify: 0, progress: Some(0), reload: Some(0), ..TabMarks::default() };
        let json = tabs_json(1, &[zero]);
        assert!(json.ends_with(r#""fav":false,"pct":0,"rl":0}]}"#), "no count of zero, but a progress of 0 and a reload due now are values: {json}");
    }

    #[test]
    fn the_strip_options_message_always_carries_every_key() {
        let json = tabopts_json(&StripOptions::default());
        assert_eq!(
            json,
            r#"{"v":1,"t":"tabopts","closeLeft":false,"closeAlways":false,"scroll":false,"minWidth":0,"indicator":"spinner","wheel":false,"separator":false,"alignClose":false,"selection":true,"selectionActive":true,"removeSpacing":false,"maximised":false,"closed":0,"closedButton":true,"tools":[]}"#
        );
        let set = StripOptions { close_left: true, min_width: 900, indicator: "bar", closed: 500, maximised: true, ..StripOptions::default() };
        let json = tabopts_json(&set);
        assert!(json.contains(r#""closeLeft":true"#) && json.contains(r#""minWidth":400"#) && json.contains(r#""indicator":"bar""#) && json.contains(r#""closed":99"#), "{json}");
    }

    #[test]
    fn tab_options_messages_match_committed_fixture() {
        let mut plain = plain_tab(1, "Plain");
        plain.has_favicon = false;
        let mut marked = plain_tab(2, "(3) Inbox");
        marked.marks = TabMarks { unread: true, notify: 3, asleep: true, progress: Some(45), reload: Some(30), idle: true };
        let mut bar = plain_tab(3, "Loading");
        bar.marks = TabMarks { progress: Some(75), ..TabMarks::default() };
        let options = StripOptions { close_left: true, close_always: true, scroll: true, min_width: 180, indicator: "bar", wheel: true, separator: true, align_close: true, selection: true, selection_active: false, remove_spacing: true, maximised: true, closed: 4, closed_button: true, tools: vec![ToolButton { item: "cmd:new-tab".to_owned(), label: "New tab".to_owned(), index: 1, glyph: None }] };
        let content = format!("{{\"tabs\":{},\"opts\":{},\"defaults\":{}}}\n", tabs_json(2, &[plain, marked, bar]), tabopts_json(&options), tabopts_json(&StripOptions::default()));
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("ui/test/fixtures/tab-options-messages.json");
        if std::env::var_os("BOWSER_WRITE_FIXTURES").is_some_and(|value| value == "1") {
            std::fs::write(&path, content).expect("write tab options fixture");
        } else {
            assert_eq!(std::fs::read_to_string(path).expect("committed tab options fixture").replace("\r\n", "\n"), content);
        }
    }

    #[test]
    fn the_hover_card_carries_a_thumbnail_and_memory_only_when_it_has_them() {
        let plain = HoverCard { title: "T".into(), host: "example.com".into(), ..HoverCard::default() };
        let json = card_json(3, &plain);
        assert!(!json.contains("thumb") && !json.contains("\"mem\""), "{json}");
        let jpeg = vec![0xFF, 0xD8, 1, 2, 3, 4, 0xFF, 0xD9];
        let full = HoverCard { thumb: Some(jpeg.clone()), memory_mb: Some(412), ..plain.clone() };
        let json = card_json(3, &full);
        assert!(json.contains(r#""thumb":"data:image/jpeg;base64,/9gBAgME/9k=""#), "{json}");
        assert!(json.ends_with(r#""fav":"","thumb":"data:image/jpeg;base64,/9gBAgME/9k=","mem":412}"#), "{json}");
        // Not a JPEG, or too big: no thumbnail rather than a broken one.
        let png = HoverCard { thumb: Some(vec![0x89, b'P', b'N', b'G']), ..plain.clone() };
        assert!(!card_json(3, &png).contains("thumb"));
        let mut big = vec![0xFF, 0xD8];
        big.resize(crate::thumbnail::MAX_THUMB_BYTES + 10, 0);
        big.extend([0xFF, 0xD9]);
        assert!(!card_json(3, &HoverCard { thumb: Some(big), ..plain.clone() }).contains("thumb"));
        assert!(card_json(3, &HoverCard { memory_mb: Some(10_000_000), ..plain.clone() }).contains(r#""mem":99999"#), "memory is capped");
        assert!(!card_json(3, &plain).contains("preview"));
        assert!(card_json(3, &HoverCard { preview: true, ..plain }).ends_with(r#""fav":"","preview":true}"#));
    }

    #[test]
    fn hover_preview_messages_match_committed_fixture() {
        let card = HoverCard { title: "Docs".into(), host: "example.com".into(), thumb: Some(vec![0xFF, 0xD8, 1, 2, 3, 4, 0xFF, 0xD9]), memory_mb: Some(412), ..HoverCard::default() };
        let memory_only = HoverCard { title: "Mail".into(), host: "mail.example".into(), memory_mb: Some(88), ..HoverCard::default() };
        let content = format!("{{\"card\":{},\"memory\":{}}}\n", card_json(5, &card), card_json(6, &memory_only));
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("ui/test/fixtures/hover-preview-messages.json");
        if std::env::var_os("BOWSER_WRITE_FIXTURES").is_some_and(|value| value == "1") {
            std::fs::write(&path, content).expect("write hover preview fixture");
        } else {
            assert_eq!(std::fs::read_to_string(path).expect("committed hover preview fixture").replace("\r\n", "\n"), content);
        }
    }

    #[test]
    fn the_strip_selection_and_closed_tabs_commands_are_validated() {
        assert_eq!(ok(r#"{"v":1,"t":"tabsel","ids":"3,9,12"}"#), Command::TabSelection { ids: vec![3, 9, 12] });
        assert_eq!(ok(r#"{"v":1,"t":"tabsel","ids":""}"#), Command::TabSelection { ids: vec![] }, "empty clears the selection");
        assert_eq!(ok(r#"{"v":1,"t":"closedtabs"}"#), Command::ClosedTabs);
        assert_eq!(ok(r#"{"v":1,"t":"tab","a":"dblclick","id":4}"#), Command::Tab { action: TabAction::DoubleClick, id: 4 });
        for bad in [r#"{"v":1,"t":"tabsel","ids":"1,,2"}"#, r#"{"v":1,"t":"tabsel","ids":"1,x"}"#, r#"{"v":1,"t":"tabsel","ids":"-1"}"#, r#"{"v":1,"t":"tabsel","ids":" 1"}"#, r#"{"v":1,"t":"tabsel","ids":"99999999999"}"#, r#"{"v":1,"t":"tabsel","ids":1}"#, r#"{"v":1,"t":"tabsel"}"#] {
            assert!(parse_command(bad).is_err(), "{bad}");
        }
        let many = (0..=MAX_TAB_SELECTION).map(|n| n.to_string()).collect::<Vec<_>>().join(",");
        assert!(parse_command(&format!(r#"{{"v":1,"t":"tabsel","ids":"{many}"}}"#)).is_err(), "more than the strip can show");
        let most = (0..MAX_TAB_SELECTION).map(|n| n.to_string()).collect::<Vec<_>>().join(",");
        assert!(parse_command(&format!(r#"{{"v":1,"t":"tabsel","ids":"{most}"}}"#)).is_ok());
        assert!(parse_command(r#"{"v":1,"t":"closedtabs","id":1}"#).is_err(), "no extra fields");
        assert!(parse_command(r#"{"v":1,"t":"tab","a":"rename","id":4}"#).is_err());
    }

    #[test]
    fn the_sessions_panel_family_is_its_own_kind() {
        assert_eq!(
            ok(r#"{"v":1,"t":"sess","a":"save","text":"Work","n":0}"#),
            Command::Panel { kind: PanelType::Sessions, f: PanelFields { a: "save".into(), text: Some("Work".into()), n: Some(0), ..PanelFields::default() } }
        );
        assert!(parse_command(r#"{"v":1,"t":"sess","a":"Save"}"#).is_err(), "actions are lower-case words");
    }
    // --- end tab options ---
}

// --- toolbars and feeds (thread T13) ---
#[cfg(test)]
mod toolbar_wire_tests {
    use super::*;

    #[test]
    fn a_tool_command_names_its_bar_item_and_place_and_nothing_else() {
        let ok = parse_command(r#"{"v":1,"t":"tool","b":"address","k":"cmd:new-tab","i":2}"#).unwrap();
        assert_eq!(ok, Command::Tool { bar: ToolBar::Address, item: "cmd:new-tab".into(), index: 2 });
        let far = parse_command(r#"{"v":1,"t":"tool","b":"address","k":"cmd:new-tab","i":98}"#).unwrap();
        assert_eq!(far, Command::Tool { bar: ToolBar::Address, item: "cmd:new-tab".into(), index: 98 }, "a long bar's last button");
        let tabs = parse_command(r#"{"v":1,"t":"tool","b":"tabs","k":"chain:3","i":0}"#).unwrap();
        assert_eq!(tabs, Command::Tool { bar: ToolBar::Tabs, item: "chain:3".into(), index: 0 });
        for bad in [
            r#"{"v":1,"t":"tool","b":"panel","k":"cmd:a","i":0}"#,
            r#"{"v":1,"t":"tool","b":"address","k":"Cmd:A","i":0}"#,
            r#"{"v":1,"t":"tool","b":"address","k":"","i":0}"#,
            r#"{"v":1,"t":"tool","b":"address","k":"a b","i":0}"#,
            r#"{"v":1,"t":"tool","b":"address","k":"cmd:a","i":99}"#,
            r#"{"v":1,"t":"tool","b":"address","k":"cmd:a","i":-1}"#,
            r#"{"v":1,"t":"tool","b":"address","k":"cmd:a"}"#,
            r#"{"v":1,"t":"tool","b":"address","k":"cmd:a","i":0,"x":1}"#,
        ] {
            assert!(parse_command(bad).is_err(), "{bad}");
        }
        assert!(is_popup_command(&ok), "rate limited like the other toolbar buttons that can open something");
    }

    #[test]
    fn the_feed_button_is_an_open_target_and_a_panel_family_of_its_own() {
        assert_eq!(parse_command(r#"{"v":1,"t":"open","a":"feeds"}"#).unwrap(), Command::Open(OpenTarget::Feeds));
        let panel = parse_command(r#"{"v":1,"t":"feed","a":"refresh"}"#).unwrap();
        assert!(matches!(panel, Command::Panel { kind: PanelType::Feeds, .. }));
        assert!(parse_command(r#"{"v":1,"t":"feed","a":"preview","text":"https://a.example/","extra":1}"#).is_err());
    }

    /// The exact bytes `ui/src/panels/toolbar.ts` posts for one switch. The `tbar` family once had its
    /// parse arm but no entry in the allowed-keys table, so every customiser command was dropped as an
    /// unknown type and no switch did anything.
    #[test]
    fn the_toolbar_customisers_commands_parse() {
        for (raw, text) in [
            (r#"{"v":1,"t":"tbar","a":"set","text":"toolbar_buttons=back,forward,reload,reader,site-info,split"}"#, "toolbar_buttons=back,forward,reload,reader,site-info,split"),
            (r#"{"v":1,"t":"tbar","a":"set","text":"toolbar_tabs=closed-tabs,cmd:history"}"#, "toolbar_tabs=closed-tabs,cmd:history"),
            (r#"{"v":1,"t":"tbar","a":"set","text":"toolbar_buttons="}"#, "toolbar_buttons="),
        ] {
            let Command::Panel { kind: PanelType::Toolbar, f } = parse_command(raw).unwrap_or_else(|error| panic!("{raw}: {error:?}")) else { panic!("{raw}") };
            assert_eq!((f.a.as_str(), f.text.as_deref()), ("set", Some(text)));
        }
        assert!(parse_command(r#"{"v":1,"t":"tbar"}"#).is_err(), "an action is required");
        assert!(parse_command(r#"{"v":1,"t":"tbar","a":"set","text":"toolbar_buttons=back","extra":1}"#).is_err());
    }

    #[test]
    fn the_panel_bars_extra_buttons_are_rail_keys_of_their_own() {
        for n in [0u8, 1, 13, 98] {
            let key = RailKeyWire::Tool(n);
            assert_eq!(key.to_wire(), format!("tool:{n}"));
            assert_eq!(RailKeyWire::parse(&key.to_wire()), Some(key));
        }
        for bad in ["tool:", "tool:99", "tool:01", "tool:-1", "tool:x", "tool:100", "tools:1"] {
            assert_eq!(RailKeyWire::parse(bad), None, "{bad}");
        }
        // A tool can be clicked but never dragged: a rail move names only workspaces and apps.
        assert!(parse_command(r#"{"v":1,"t":"railmove","k":"tool:1","before":""}"#).is_err());
        assert!(parse_command(r#"{"v":1,"t":"rail","a":"click","k":"tool:1"}"#).is_ok());
    }
}
// --- end toolbars and feeds ---
