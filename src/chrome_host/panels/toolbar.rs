use crate::chrome_host::protocol::{self, PanelFields};

/// The command buttons among `items`, with the names the registry gives them. A chain that was deleted
/// since the button was placed, or a command that no longer exists, simply shows no button.
pub(crate) fn tool_buttons(items: &[String]) -> Vec<protocol::ToolButton> {
    if !items
        .iter()
        .any(|item| crate::toolbar_prefs::command_of(item).is_some())
    {
        return Vec::new();
    }
    let live = crate::commands::live();
    let entries = live.store.entries();
    items
        .iter()
        .enumerate()
        .filter_map(|(index, item)| {
            let id = crate::toolbar_prefs::command_of(item)?;
            let entry = entries.iter().find(|entry| entry.id == id)?;
            Some(protocol::ToolButton {
                item: item.clone(),
                label: entry.label.clone(),
                index: index as u8,
                glyph: crate::toolbar_prefs::command_glyph(id),
            })
        })
        .collect()
}

/// The customiser's `toolbar` snapshot: both lists and every command a button can run.
pub(crate) fn snapshot_json(settings: &crate::settings::Settings) -> Option<String> {
    let live = crate::commands::live();
    let entries = live.store.entries();
    protocol::snap_json("toolbar", |out| {
        out.string("address", &settings.toolbar_buttons.join(","));
        out.string("tabs", &settings.toolbar_tabs.join(","));
        out.array("commands", |list| {
            for entry in &entries {
                // Shortcut-only commands are never offered as a button (as in the settings page).
                if entry.id.starts_with("select-") {
                    continue;
                }
                let chain = entry.id.starts_with("chain:");
                list.object(|item| {
                    item.string("id", &entry.id);
                    item.string("label", &entry.label);
                    item.bool("chain", chain);
                    if let Some(glyph) = crate::toolbar_prefs::command_glyph(&entry.id) {
                        item.string("glyph", glyph);
                    }
                });
            }
        });
    })
}

/// What a `tbar` command asks, checked. Pure.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Action {
    /// `toolbar_buttons=...` or `toolbar_tabs=...`, already accepted by `apply_assignment` on a probe.
    Set(String),
}

pub(crate) fn action_of(f: &PanelFields) -> Option<Action> {
    let bare = f.id.is_none()
        && f.parent.is_none()
        && f.before.is_none()
        && f.n.is_none()
        && f.on.is_none()
        && f.url.is_none();
    match f.a.as_str() {
        "set" if bare => {
            let text = f.text.as_deref()?;
            if !(text.starts_with("toolbar_buttons=") || text.starts_with("toolbar_tabs="))
                || text.len() > 1024
            {
                return None;
            }
            let mut probe = crate::settings::Settings::default();
            crate::toolbar_prefs::apply_assignment(&mut probe, text)
                .then(|| Action::Set(text.to_owned()))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fields(a: &str, text: Option<&str>) -> PanelFields {
        PanelFields {
            a: a.to_owned(),
            text: text.map(str::to_owned),
            ..PanelFields::default()
        }
    }

    #[test]
    fn only_whole_valid_lists_of_the_two_bars_are_accepted() {
        assert_eq!(
            action_of(&fields("set", Some("toolbar_buttons=back,reload"))),
            Some(Action::Set("toolbar_buttons=back,reload".into()))
        );
        assert_eq!(
            action_of(&fields("set", Some("toolbar_tabs=closed-tabs,cmd:new-tab"))),
            Some(Action::Set("toolbar_tabs=closed-tabs,cmd:new-tab".into()))
        );
        assert_eq!(
            action_of(&fields("set", Some("toolbar_buttons="))),
            Some(Action::Set("toolbar_buttons=".into())),
            "an empty bar is allowed"
        );
        for bad in [
            "toolbar_panel=feeds",
            "toolbar_buttons=back,back",
            "toolbar_buttons=bogus",
            "feeds_detect=false",
            "toolbar_tabs=back",
            "",
        ] {
            assert_eq!(action_of(&fields("set", Some(bad))), None, "{bad}");
        }
        assert_eq!(action_of(&fields("set", None)), None);
        assert_eq!(
            action_of(&PanelFields {
                n: Some(1),
                ..fields("set", Some("toolbar_buttons=back"))
            }),
            None,
            "no stray fields"
        );
        assert_eq!(
            action_of(&fields("reset", Some("toolbar_buttons=back"))),
            None
        );
    }
}
