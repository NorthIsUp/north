//! Alfred UI JSON actions: what a script run by an Alfred 6 UI prints to change that UI.
//!
//! Alfred silently drops anything but exactly one JSON object, so build output with [`Actions`].
//! See <https://www.alfredapp.com/help/alfredui/actions/json/>.

use std::collections::BTreeMap;

use serde::Serialize;
use serde_json::{Value, json};

use crate::Menu;

/// `ui-menu <keyword> <text>`: a workflow's answer as rows for `assets/docs.alfredui`.
pub const MENU_COMMAND: &str = "ui-menu";
/// The dataview the rows replace, and the variable holding the text they answer.
pub const MENU_LIST: &str = "we_love_results";
pub const MENU_QUERY: &str = "we_love_query";

/// One JSON actions object; empty fields are left out, so `Actions::default()` is `{}`.
#[derive(Debug, Default, Clone, PartialEq, Serialize)]
pub struct Actions {
    /// Applied before the commands, so they and the pulse can read them as `{var:name}`.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub variables: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub update: Option<Update>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pulse: Option<Pulse>,
}

/// New property values for components, by component `id`.
#[derive(Debug, Default, Clone, PartialEq, Serialize)]
pub struct Update {
    pub ids: BTreeMap<String, Value>,
}

/// Reconfigures the UI's pulse; an `interval` of 0 stops it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Pulse {
    pub interval: f64,
}

impl Actions {
    /// Set `properties` on the component `id`.
    #[must_use]
    pub fn set(mut self, id: &str, properties: Value) -> Self {
        self.update
            .get_or_insert_with(Update::default)
            .ids
            .insert(id.to_owned(), properties);
        self
    }

    #[must_use]
    pub fn stop_pulse(self) -> Self {
        self.pulse_every(0.0)
    }

    #[must_use]
    pub fn pulse_every(mut self, seconds: f64) -> Self {
        self.pulse = Some(Pulse { interval: seconds });
        self
    }
}

/// `menu` as [`MENU_LIST`] rows: title, subtitle, icon, and `url` from an `open <url>` arg.
///
/// While the menu reruns (an index still building), the pulse repeats the search for `text`.
#[must_use]
pub fn menu(menu: &Menu, text: &str) -> Actions {
    let rows: Vec<Value> = menu
        .items
        .iter()
        .enumerate()
        .map(|(n, item)| {
            let url = item.arg.strip_prefix("open ").unwrap_or_default().trim();
            // The UI resolves paths from its `.alfredui` folder, one level below the workflow.
            let icon = item.icon.as_ref().map(|icon| match icon.path.as_str() {
                path if path.starts_with('/') => path.to_owned(),
                path => format!("../{path}"),
            });
            json!({
                "uid": if item.uid.is_empty() { format!("{n}:{}", item.title) } else { item.uid.clone() },
                "we_love_title.text": item.title,
                "we_love_subtitle.text": item.subtitle,
                "we_love_icon.image.src": icon,
                "url": url,
            })
        })
        .collect();
    let mut actions = Actions::default().set(MENU_LIST, json!({ "data": { "src": rows } }));
    actions
        .variables
        .insert(MENU_QUERY.to_owned(), text.to_owned());
    match menu.rerun {
        Some(seconds) => actions.pulse_every(seconds.max(0.25)),
        None => actions.stop_pulse(),
    }
}

impl std::fmt::Display for Actions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&serde_json::to_string(self).map_err(|_| std::fmt::Error)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Item;

    #[test]
    fn menu_rows_carry_urls_icons_and_rerun() {
        let menu = Menu {
            rerun: Some(0.1),
            ..Menu::from_iter([
                Item {
                    title: "dict".into(),
                    subtitle: "Python · class".into(),
                    arg: "open https://docs.python.org/3.15/builtins/stdtypes.html#dict".into(),
                    icon: Some(crate::Icon::path("icons/python.png")),
                    ..Item::default()
                },
                Item::message("Building", ""),
            ])
        };
        let actions = serde_json::to_value(super::menu(&menu, "dict")).unwrap();
        let rows = &actions["update"]["ids"][MENU_LIST]["data"]["src"];
        assert_eq!(
            rows[0]["url"],
            "https://docs.python.org/3.15/builtins/stdtypes.html#dict"
        );
        assert_eq!(rows[0]["we_love_icon.image.src"], "../icons/python.png");
        assert_eq!(rows[1]["url"], "");
        assert_eq!(actions["variables"][MENU_QUERY], "dict");
        assert_eq!(actions["pulse"]["interval"], 0.25);
    }

    #[test]
    fn docs_package_uses_the_rust_ids() {
        let ui = include_str!("../assets/docs.alfredui/ui.json");
        serde_json::from_str::<Value>(ui).unwrap();
        for name in [
            MENU_LIST,
            MENU_QUERY,
            "we_love_title",
            "we_love_subtitle",
            "we_love_icon",
        ] {
            assert!(
                ui.contains(name),
                "{name} missing from docs.alfredui/ui.json"
            );
        }
    }

    #[test]
    fn serialises_only_what_is_set() {
        assert_eq!(Actions::default().to_string(), "{}");
        let actions = Actions::default()
            .set("bar", json!({ "progress": 0.5 }))
            .stop_pulse();
        assert_eq!(
            actions.to_string(),
            r#"{"update":{"ids":{"bar":{"progress":0.5}}},"pulse":{"interval":0.0}}"#
        );
    }
}
