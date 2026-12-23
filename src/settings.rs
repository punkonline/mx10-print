//! Настройки: хранение в mx10-settings.json рядом с программой.
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub address: String,
    pub energy: u32,
    pub speed: u32,
    pub feed: u32,
    pub port: u16,
    pub no_dither: bool,
    pub fake: bool,
    pub reverse_pages: bool,
    pub verbose: bool,
    pub log_file: String,
    pub font: String,
    pub size: u32,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            address: String::new(),
            energy: 0x3000,
            speed: 32,
            feed: 100,
            port: 8631,
            no_dither: false,
            fake: false,
            reverse_pages: cfg!(windows),
            verbose: false,
            log_file: String::new(),
            font: String::new(),
            size: 22,
        }
    }
}

/// Папка, где лежит exe.
pub fn app_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from("."))
}

impl Settings {
    fn file() -> PathBuf {
        app_dir().join("mx10-settings.json")
    }

    pub fn load() -> Self {
        let mut s: Settings = std::fs::read_to_string(Self::file())
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        // Файл могли исправить руками.
        s.size = s.size.clamp(8, 100);
        s.feed = s.feed.min(1000);
        s.speed = s.speed.clamp(4, 255);
        s.energy = s.energy.clamp(1, 0xFFFF);
        s
    }

    pub fn save(&self) -> std::io::Result<()> {
        std::fs::write(Self::file(), serde_json::to_string_pretty(self)?)
    }

    pub fn url(&self) -> String {
        format!("http://127.0.0.1:{}/ipp/print", self.port)
    }
}
