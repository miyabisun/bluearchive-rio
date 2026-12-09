//! What the user chose in the window, kept for the next start in `settings.json` beside the
//! database: the theme, and where the window was left. A file missing or unreadable, or a
//! value this version does not know, means the default for that choice (as Aoi's).

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::sheet::{self, SheetBiasPolicy};

/// The theme: light, dark, or the OS's (自動, the default).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemeChoice {
    Light,
    Dark,
    #[default]
    Auto,
}

impl ThemeChoice {
    /// The settings page's choices, in order, with their names.
    pub const ALL: [(Self, &'static str); 3] = [
        (Self::Auto, "自動"),
        (Self::Light, "ライト"),
        (Self::Dark, "ダーク"),
    ];
}

/// Whether the transparent overlay shows over the Windows game window.
pub const OVERLAY: [(bool, &str); 2] = [(true, "表示する"), (false, "表示しない")];

/// Where the window was left: the monitor, by the id GPUI gives it, and the window's place
/// and size in that monitor's logical pixels.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Placement {
    pub display: String,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub theme: ThemeChoice,
    /// Whether the transparent overlay shows over the Windows game window.
    pub overlay: bool,
    pub window: Option<Placement>,
    /// Public spreadsheet URL to import reference battles from; `None` disables sheet sync.
    pub sheet_url: Option<String>,
    /// Optional local CSV path (`正式名,略称`) extending or overriding student nicknames.
    pub sheet_alias_csv: Option<String>,
    /// How `統計 = FALSE` (win-only biased) spreadsheet rows are handled in counsel.
    pub sheet_bias: SheetBiasPolicy,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: ThemeChoice::default(),
            overlay: false,
            window: None,
            sheet_url: Some(sheet::DEFAULT_URL.to_owned()),
            sheet_alias_csv: None,
            sheet_bias: SheetBiasPolicy::default(),
        }
    }
}

impl Settings {
    /// The settings `text` holds, each choice that cannot be read at its default.
    pub fn parse(text: &str) -> Self {
        let Ok(serde_json::Value::Object(fields)) = serde_json::from_str(text) else {
            return Self::default();
        };
        let mut settings = Self::default();
        if let Some(theme) = fields.get("theme") {
            settings.theme = ThemeChoice::deserialize(theme.clone()).unwrap_or_default();
        }
        if let Some(serde_json::Value::Bool(overlay)) = fields.get("overlay") {
            settings.overlay = *overlay;
        }
        if let Some(window) = fields.get("window") {
            settings.window = Placement::deserialize(window.clone())
                .ok()
                .filter(|placement| placement.width > 0 && placement.height > 0);
        }
        if let Some(url) = fields.get("sheet_url") {
            match url {
                serde_json::Value::Null => settings.sheet_url = None,
                serde_json::Value::String(text) => {
                    let trimmed = text.trim();
                    if trimmed.is_empty() {
                        settings.sheet_url = None;
                    } else if sheet::export_url(trimmed).is_ok() {
                        settings.sheet_url = Some(trimmed.to_owned());
                    }
                }
                _ => {}
            }
        }
        if let Some(path) = fields.get("sheet_alias_csv") {
            match path {
                serde_json::Value::Null => settings.sheet_alias_csv = None,
                serde_json::Value::String(text) => {
                    let trimmed = text.trim();
                    settings.sheet_alias_csv = (!trimmed.is_empty()).then(|| trimmed.to_owned());
                }
                _ => {}
            }
        }
        if let Some(bias) = fields.get("sheet_bias") {
            settings.sheet_bias = SheetBiasPolicy::deserialize(bias.clone()).unwrap_or_default();
        }
        settings
    }

    /// The settings kept at `path`, the defaults when there are none.
    pub fn load(path: &Path) -> Self {
        std::fs::read_to_string(path).map_or_else(|_| Self::default(), |text| Self::parse(&text))
    }

    /// Keeps the settings at `path` for the next start: written whole through a file beside
    /// it, or not at all.
    pub fn save(&self, path: &Path) -> Result<(), String> {
        let fail = |error: std::io::Error| format!("{}: {error}", path.display());
        let text = serde_json::to_string_pretty(self).map_err(|error| error.to_string())?;
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(fail)?;
        }
        let part = path.with_extension("part");
        std::fs::write(&part, text).map_err(fail)?;
        std::fs::rename(&part, path).map_err(fail)
    }
}

#[cfg(test)]
mod tests {
    use super::{Placement, Settings, ThemeChoice};
    use crate::sheet::{DEFAULT_URL, SheetBiasPolicy};

    #[test]
    fn what_was_chosen_comes_back() {
        let dir = std::env::temp_dir().join(format!("rio-settings-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("settings.json");
        assert_eq!(Settings::load(&path), Settings::default(), "no file yet");
        let chosen = Settings {
            theme: ThemeChoice::Light,
            overlay: true,
            window: Some(Placement {
                display: "monitor".to_owned(),
                x: -1200,
                y: 40,
                width: 720,
                height: 820,
            }),
            sheet_url: Some("https://example.com/pvp.csv".to_owned()),
            sheet_alias_csv: Some("C:\\data\\aliases.csv".to_owned()),
            sheet_bias: SheetBiasPolicy::Weighted,
        };
        chosen.save(&path).unwrap();
        assert_eq!(Settings::load(&path), chosen);
        // Clearing sheet_url to None persists as null and reloads as None (not DEFAULT_URL).
        let cleared = Settings {
            overlay: false,
            sheet_url: None,
            sheet_alias_csv: None,
            sheet_bias: SheetBiasPolicy::Exclude,
            ..chosen
        };
        cleared.save(&path).unwrap();
        assert_eq!(Settings::load(&path), cleared);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_choice_that_does_not_read_is_the_default() {
        let read = Settings::parse(
            r#"{"theme": "sepia", "overlay": 123, "window": {"display": "m", "x": 0}}"#,
        );
        assert_eq!(read, Settings::default());
        assert!(!Settings::default().overlay, "overlay defaults to off");
        assert_eq!(Settings::parse("not json"), Settings::default());
        assert_eq!(
            Settings::parse(r#"{"theme": "dark", "later": 1}"#).theme,
            ThemeChoice::Dark,
            "a field of a later version is passed over"
        );
        // Invalid sheet_url falls back to default, while explicit null disables it.
        assert_eq!(
            Settings::parse(r#"{"sheet_url": "file:///C:/a.csv", "sheet_bias": "bad"}"#),
            Settings {
                sheet_url: Some(DEFAULT_URL.to_owned()),
                sheet_bias: SheetBiasPolicy::ReferenceOnly,
                ..Settings::default()
            }
        );
        assert_eq!(Settings::parse(r#"{"sheet_url": null}"#).sheet_url, None);
    }
}
