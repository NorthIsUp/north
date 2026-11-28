//! Alfred UI JSON actions: what a script run by an Alfred 6 UI prints to change that UI.
//!
//! Alfred silently drops anything but exactly one JSON object, so build output with [`Actions`].
//! See <https://www.alfredapp.com/help/alfredui/actions/json/>.

use std::collections::BTreeMap;

use serde::Serialize;
use serde_json::Value;

/// One JSON actions object; empty fields are left out, so `Actions::default()` is `{}`.
#[derive(Debug, Default, Clone, PartialEq, Serialize)]
pub struct Actions {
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
    pub fn stop_pulse(mut self) -> Self {
        self.pulse = Some(Pulse { interval: 0.0 });
        self
    }
}

impl std::fmt::Display for Actions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&serde_json::to_string(self).map_err(|_| std::fmt::Error)?)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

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
