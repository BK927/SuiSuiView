//! Reading the app state document (the database's `app_state` row, or a 1.0
//! `state.json` being imported) written by a different build.
//!
//! A strict parse fails on a single value this build does not know, such as an
//! upscaler or command removed in this version or added in a newer one. Failing
//! the whole document would reset every setting and, because saves re-read it
//! first, block every later save. Instead, values this build cannot read fall
//! back to their defaults, list settings keep the entries it can read, and
//! everything else is preserved.

use super::{AppSettings, FastStartFailureNotice, PersistedState, WindowPlacement};
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::{Map, Value};

pub(super) fn parse_persisted_state(text: &str) -> serde_json::Result<PersistedState> {
    // Text editors may save a hand-edited file with a UTF-8 BOM.
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let strict_error = match serde_json::from_str::<PersistedState>(text) {
        Ok(state) => return Ok(state),
        Err(error) => error,
    };
    let Ok(Value::Object(mut root)) = serde_json::from_str::<Value>(text) else {
        return Err(strict_error);
    };
    if root
        .get("version")
        .is_some_and(|version| !parses_as::<u32>(version))
    {
        root.remove("version");
    }
    if let Some(settings) = root.get_mut("settings") {
        *settings = keep_readable_fields::<AppSettings>(settings.take());
    }
    if let Some(window) = root.get_mut("window") {
        *window = keep_readable_fields::<WindowPlacement>(window.take());
    }
    if root
        .get("fast_start_failure")
        .is_some_and(|notice| !parses_as::<FastStartFailureNotice>(notice))
    {
        root.remove("fast_start_failure");
    }
    serde_json::from_value(Value::Object(root)).map_err(|_| strict_error)
}

/// Starts from `T::default()` and adopts each input field whose value still
/// parses. A list field that fails as a whole keeps the entries that parse on
/// their own.
fn keep_readable_fields<T>(input: Value) -> Value
where
    T: DeserializeOwned + Serialize + Default,
{
    let default = serde_json::to_value(T::default()).unwrap_or(Value::Null);
    let (Value::Object(fields), Value::Object(mut accepted)) = (input, default.clone()) else {
        return default;
    };
    for (key, value) in fields {
        if let Some(object) = with_field::<T>(&accepted, &key, value.clone()) {
            accepted = object;
            continue;
        }
        if let Value::Array(items) = value {
            let readable = items
                .into_iter()
                .filter(|item| {
                    with_field::<T>(&accepted, &key, Value::Array(vec![item.clone()])).is_some()
                })
                .collect();
            if let Some(object) = with_field::<T>(&accepted, &key, Value::Array(readable)) {
                accepted = object;
            }
        } else if let (Value::Object(nested_fields), Some(Value::Object(mut nested_accepted))) =
            (value, accepted.get(&key).cloned())
        {
            for (nested_key, nested_value) in nested_fields {
                let mut candidate = nested_accepted.clone();
                candidate.insert(nested_key, nested_value);
                if with_field::<T>(&accepted, &key, Value::Object(candidate.clone())).is_some() {
                    nested_accepted = candidate;
                }
            }
            if let Some(object) = with_field::<T>(&accepted, &key, Value::Object(nested_accepted)) {
                accepted = object;
            }
        }
    }
    Value::Object(accepted)
}

fn with_field<T: DeserializeOwned>(
    accepted: &Map<String, Value>,
    key: &str,
    value: Value,
) -> Option<Map<String, Value>> {
    let mut trial = accepted.clone();
    trial.insert(key.to_owned(), value);
    let trial = Value::Object(trial);
    if !parses_as::<T>(&trial) {
        return None;
    }
    match trial {
        Value::Object(object) => Some(object),
        _ => None,
    }
}

fn parses_as<T: DeserializeOwned>(value: &Value) -> bool {
    T::deserialize(value).is_ok()
}

#[cfg(test)]
mod tests {
    use super::parse_persisted_state;
    use crate::state::{AppSettings, RendererMode, WgpuUpscaleMethod};

    fn settings_json(settings: serde_json::Value) -> String {
        serde_json::json!({ "version": 4, "settings": settings }).to_string()
    }

    #[test]
    fn a_utf8_bom_from_a_text_editor_is_accepted() {
        let mut settings = serde_json::to_value(AppSettings::default()).unwrap();
        settings["top_bar_pinned"] = false.into();
        let text = format!("\u{feff}{}", settings_json(settings));

        let state = parse_persisted_state(&text).unwrap();

        assert!(!state.settings.top_bar_pinned);
    }

    #[test]
    fn unknown_list_entries_are_dropped_and_other_settings_survive() {
        let mut settings = serde_json::to_value(AppSettings::default()).unwrap();
        settings["top_bar_pinned"] = false.into();
        settings["top_bar_wgpu_upscale_methods"] =
            serde_json::json!(["Auto", "RemovedInThisBuild"]);

        let state = parse_persisted_state(&settings_json(settings)).unwrap();

        assert!(!state.settings.top_bar_pinned);
        assert_eq!(
            state.settings.top_bar_wgpu_upscale_methods,
            vec![WgpuUpscaleMethod::Recommended]
        );
    }

    #[test]
    fn unknown_scalar_value_falls_back_to_its_default_only() {
        let mut settings = serde_json::to_value(AppSettings::default()).unwrap();
        settings["top_bar_pinned"] = false.into();
        settings["renderer_mode"] = "AddedInANewerBuild".into();

        let state = parse_persisted_state(&settings_json(settings)).unwrap();

        assert!(!state.settings.top_bar_pinned);
        assert_eq!(state.settings.renderer_mode, RendererMode::default());
    }

    #[test]
    fn missing_version_and_unreadable_notice_do_not_fail_the_file() {
        let text = serde_json::json!({
            "settings": { "top_bar_pinned": false },
            "fast_start_failure": "not an object"
        })
        .to_string();

        let state = parse_persisted_state(&text).unwrap();

        assert!(!state.settings.top_bar_pinned);
        assert!(state.fast_start_failure.is_none());
    }

    #[test]
    fn text_that_is_not_json_is_still_an_error() {
        assert!(parse_persisted_state("{ truncated").is_err());
    }

    #[test]
    fn invalid_version_and_nested_setting_values_preserve_sibling_fields() {
        let mut settings = serde_json::to_value(AppSettings::default()).unwrap();
        settings["decoder_preferences"]["jpeg"] = "RemovedDecoder".into();
        settings["decoder_preferences"]["png"] = "ImageCrate".into();
        let text = serde_json::json!({
            "version": "not-a-number",
            "settings": settings,
        })
        .to_string();

        let state = parse_persisted_state(&text).unwrap();

        assert_eq!(
            state.settings.decoder_preferences.png,
            crate::state::DecoderPreference::ImageCrate
        );
        assert_eq!(
            state.settings.decoder_preferences.jpeg,
            AppSettings::default().decoder_preferences.jpeg
        );
    }
}
