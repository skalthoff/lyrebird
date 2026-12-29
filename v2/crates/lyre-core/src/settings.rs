//! What the listener has chosen for this Mac. A small JSON file, written
//! whole, so it survives a library rebuild and a sign-out.

use std::path::{Path, PathBuf};
use std::time::Duration;

use lyre_engine::{DeviceId, EngineConfig};
use lyre_signal::OutputMode;
use lyre_signal::eq::{Band, BandKind, EqCurve};
use lyre_signal::gain::Loudness;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LoudnessMode {
    Off,
    Track,
    Album,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FilterKind {
    Peak,
    LowShelf,
    HighShelf,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct EqBand {
    pub kind: FilterKind,
    pub hz: f64,
    pub gain_db: f64,
    pub q: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// None follows the system's default device.
    pub device: Option<String>,
    /// None follows each track's own rate.
    pub fixed_rate: Option<u32>,
    pub exclusive: bool,
    pub loudness: LoudnessMode,
    pub eq_enabled: bool,
    pub eq: Vec<EqBand>,
    pub crossfade_ms: u32,
    pub volume: f32,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            device: None,
            fixed_rate: None,
            exclusive: false,
            loudness: LoudnessMode::Off,
            eq_enabled: false,
            eq: Vec::new(),
            crossfade_ms: 0,
            volume: 1.0,
        }
    }
}

impl Settings {
    pub(crate) fn file(data_dir: &Path) -> PathBuf {
        data_dir.join("settings.json")
    }

    /// Defaults when the file is missing or unreadable: a player that starts
    /// with the wrong EQ is better than one that doesn't start.
    pub fn load(data_dir: &Path) -> Self {
        let file = Self::file(data_dir);
        let Ok(text) = std::fs::read(&file) else {
            return Self::default();
        };
        serde_json::from_slice(&text).unwrap_or_else(|error| {
            tracing::warn!(%error, "settings unreadable; using defaults");
            Self::default()
        })
    }

    pub fn save(&self, data_dir: &Path) -> std::io::Result<()> {
        let file = Self::file(data_dir);
        let part = file.with_extension("part");
        std::fs::write(&part, serde_json::to_vec_pretty(self)?)?;
        std::fs::rename(part, file)
    }

    pub fn loudness(&self) -> Loudness {
        match self.loudness {
            LoudnessMode::Off => Loudness::Off,
            LoudnessMode::Track => Loudness::Track,
            LoudnessMode::Album => Loudness::Album,
        }
    }

    pub fn engine_config(&self) -> EngineConfig {
        let mut eq = EqCurve::default();
        if self.eq_enabled {
            eq.bands = self
                .eq
                .iter()
                .map(|b| Band {
                    kind: match b.kind {
                        FilterKind::Peak => BandKind::Peak,
                        FilterKind::LowShelf => BandKind::LowShelf,
                        FilterKind::HighShelf => BandKind::HighShelf,
                    },
                    hz: b.hz,
                    gain_db: b.gain_db,
                    q: b.q,
                })
                .collect();
            // The curve's peak barely moves between output rates.
            eq.preamp_db = eq.safe_preamp_db(48_000);
        }
        EngineConfig {
            device: self.device.clone().map(DeviceId),
            mode: self
                .fixed_rate
                .map_or(OutputMode::MatchSource, OutputMode::Fixed),
            exclusive: self.exclusive,
            eq,
            volume: self.volume.clamp(0.0, 1.0),
            buffer: Duration::from_secs(2),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_from_an_older_version_keep_what_they_have() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(Settings::file(dir.path()), r#"{"volume":0.5,"gone":true}"#).unwrap();
        let read = Settings::load(dir.path());
        assert_eq!(
            read,
            Settings {
                volume: 0.5,
                ..Settings::default()
            }
        );
    }

    #[test]
    fn a_damaged_file_gives_defaults_and_can_be_replaced() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(Settings::file(dir.path()), "{").unwrap();
        assert_eq!(Settings::load(dir.path()), Settings::default());
        let changed = Settings {
            exclusive: true,
            ..Settings::default()
        };
        changed.save(dir.path()).unwrap();
        assert_eq!(Settings::load(dir.path()), changed);
    }
}
