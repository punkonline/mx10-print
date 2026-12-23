//! Параметры mx10.py: хранение и превращение в командную строку.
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
    pub python: String,
    pub script: String,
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
            python: String::new(),
            script: "mx10.py".into(),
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
        std::fs::read_to_string(Self::file())
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) -> std::io::Result<()> {
        std::fs::write(Self::file(), serde_json::to_string_pretty(self)?)
    }

    /// Ищет скрипт рядом с exe и выше (для запуска из target\release).
    pub fn script_path(&self) -> PathBuf {
        app_dir()
            .ancestors()
            .map(|dir| dir.join(&self.script))
            .find(|p| p.is_file())
            .unwrap_or_else(|| app_dir().join(&self.script))
    }

    pub fn url(&self) -> String {
        format!("http://127.0.0.1:{}/ipp/print", self.port)
    }

    /// Общие параметры, которые идут перед командой.
    fn common(&self) -> Vec<String> {
        let mut a = vec![
            format!("--energy={}", self.energy),
            format!("--speed={}", self.speed),
            format!("--feed={}", self.feed),
        ];
        for (name, value) in [("--address", &self.address), ("--log", &self.log_file)] {
            if !value.trim().is_empty() {
                a.push(format!("{name}={}", value.trim()));
            }
        }
        if self.no_dither {
            a.push("--no-dither".into());
        }
        if self.reverse_pages {
            a.push("--reverse".into());
        }
        if self.fake {
            a.push("--fake=test.png".into());
        }
        if self.verbose {
            a.push("--verbose".into());
        }
        a
    }

    pub fn serve_args(&self) -> Vec<String> {
        let mut a = self.common();
        a.extend([
            "serve".into(),
            format!("--port={}", self.port),
            "--stop-on-stdin".into(),
        ]);
        a
    }

    /// Быстрая печать: через запущенный принтер, если он есть.
    pub fn quick_args(&self, file: &str) -> Vec<String> {
        let mut a = self.print_args(file);
        let at = a.len() - 2; // перед «-- файл»
        a.insert(at, format!("--port={}", self.port));
        a
    }

    /// Построить превью картинки, ничего не печатая.
    pub fn preview_args(&self, file: &str, png: &str) -> Vec<String> {
        let mut a = self.print_args(file);
        let at = a.len() - 2; // перед «-- файл»
        a.insert(at, format!("--preview={png}"));
        a
    }

    pub fn print_args(&self, file: &str) -> Vec<String> {
        let mut a = self.common();
        a.extend(["print".into(), format!("--size={}", self.size)]);
        if !self.font.trim().is_empty() {
            a.push(format!("--font={}", self.font.trim()));
        }
        a.extend(["--".into(), file.into()]);
        a
    }
}
