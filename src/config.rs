//! What the user asked for, saved between runs. OS-agnostic.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::backend::DeviceId;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct DeviceConfig {
    /// Last name the device was seen with, to show it while disconnected.
    pub name: String,
    /// Play the group on this device.
    pub selected: bool,
    pub delay_ms: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// The group output is on.
    pub enabled: bool,
    /// Make the group the system default output while it is on.
    pub make_default: bool,
    pub devices: BTreeMap<DeviceId, DeviceConfig>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            enabled: false,
            make_default: true,
            devices: BTreeMap::new(),
        }
    }
}

impl Config {
    fn path() -> Option<PathBuf> {
        Some(dirs::config_dir()?.join("multiout").join("config.json"))
    }

    /// Load the saved configuration; anything missing or unreadable falls
    /// back to defaults.
    pub fn load() -> Self {
        Self::path()
            .and_then(|p| fs::read_to_string(p).ok())
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) -> std::io::Result<()> {
        let Some(path) = Self::path() else {
            return Ok(());
        };
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        let text = serde_json::to_string_pretty(self).map_err(std::io::Error::other)?;
        fs::write(path, text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_through_json() {
        let mut config = Config {
            enabled: true,
            ..Config::default()
        };
        config.devices.insert(
            DeviceId("bluez_output.AA.1".into()),
            DeviceConfig {
                name: "Buds".into(),
                selected: true,
                delay_ms: 40,
            },
        );
        let text = serde_json::to_string(&config).unwrap();
        let back: Config = serde_json::from_str(&text).unwrap();
        assert!(back.enabled && back.make_default);
        assert_eq!(back.devices[&DeviceId("bluez_output.AA.1".into())].delay_ms, 40);
    }

    #[test]
    fn missing_fields_use_defaults() {
        let config: Config = serde_json::from_str("{}").unwrap();
        assert!(!config.enabled);
        assert!(config.make_default);
        assert!(config.devices.is_empty());
    }
}
