use std::env;
use std::error::Error;
use std::fs;
use std::path::PathBuf;

use serde::Deserialize;

/// Used when no `board.yml` is found on disk, so the bare executable works on its own.
const DEFAULT_CONFIG: &str = include_str!("../board.yml");

#[derive(Clone, Copy, Debug, Deserialize, PartialEq)]
pub enum YamlButtonType {
    Toggle,
    Hold,
    Knob,
    Encoder,
    Hotcue,
}

/// Two encoders share one byte of the USB report, each using 4 bits of it.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq)]
pub enum YamlReadPos {
    /// "Start": the 4 least significant bits.
    #[serde(rename = "s")]
    Start,
    /// "End": the 4 most significant bits.
    #[serde(rename = "e")]
    End,
}

#[derive(Clone, Debug, Deserialize)]
pub struct YamlButton {
    pub name: String,
    #[serde(rename = "type")]
    pub button_type: YamlButtonType,
    pub read_i: u8,
    pub read_j: Option<u8>,
    pub read_pos: Option<YamlReadPos>,
    pub write_idx: Option<u8>,
    pub midi_ctrl_ch: u8,
    #[serde(default)]
    pub hotcue_ignore: bool,
}

#[derive(Clone, Debug, Deserialize)]
pub struct YamlConfig {
    pub buttons: Vec<YamlButton>,
}

impl YamlConfig {
    pub fn load() -> Result<Self, Box<dyn Error>> {
        match config_paths().into_iter().find(|path| path.is_file()) {
            Some(path) => {
                println!("Using mapping from {}", path.display());
                let yaml = fs::read_to_string(&path)
                    .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
                Self::parse(&yaml).map_err(|e| format!("invalid {}: {e}", path.display()).into())
            }
            None => {
                println!("No board.yml found, using the built-in mapping");
                Ok(Self::parse(DEFAULT_CONFIG)?)
            }
        }
    }

    pub fn parse(yaml: &str) -> Result<Self, serde_yaml::Error> {
        serde_yaml::from_str(yaml)
    }
}

/// Where `board.yml` is looked for, by order of priority.
fn config_paths() -> Vec<PathBuf> {
    let exe = env::current_exe().unwrap_or_default();
    let exe_dir = exe.parent();
    [
        // macOS bundle: <app>/Contents/MacOS/<exe> and <app>/Contents/Resources/board.yml
        exe_dir
            .and_then(|dir| dir.parent())
            .map(|dir| dir.join("Resources/board.yml")),
        Some(PathBuf::from("board.yml")),
        exe_dir.map(|dir| dir.join("board.yml")),
    ]
    .into_iter()
    .flatten()
    .collect()
}

#[cfg(test)]
pub(crate) fn default_config() -> YamlConfig {
    YamlConfig::parse(DEFAULT_CONFIG).expect("the built-in board.yml must be valid")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_values_are_rejected() {
        let button = |button_type: &str, read_pos: &str| {
            YamlConfig::parse(&format!(
                "buttons: [{{name: A, type: {button_type}, read_i: 6, read_pos: {read_pos}, midi_ctrl_ch: 1}}]"
            ))
        };
        assert!(button("Encoder", "s").is_ok());
        assert!(button("Encoder", "x").is_err());
        assert!(button("Fader", "s").is_err());
    }
}
