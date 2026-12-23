//! Журнал: в окно (или stderr) и, если задано, в файл.
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

type Sink = Box<dyn Fn(String) + Send>;

static SINK: Mutex<Option<Sink>> = Mutex::new(None);
static FILE: Mutex<Option<PathBuf>> = Mutex::new(None);
static VERBOSE: AtomicBool = AtomicBool::new(false);

pub fn set_sink(sink: impl Fn(String) + Send + 'static) {
    *SINK.lock().unwrap() = Some(Box::new(sink));
}

pub fn configure(verbose: bool, file: &str) {
    VERBOSE.store(verbose, Ordering::Relaxed);
    let file = file.trim();
    // Относительный путь считаем от папки программы.
    *FILE.lock().unwrap() = (!file.is_empty()).then(|| crate::settings::app_dir().join(file));
}

fn time() -> String {
    #[cfg(windows)]
    {
        // SAFETY: функция только заполняет структуру.
        let t = unsafe {
            let mut t = std::mem::zeroed();
            windows_sys::Win32::System::SystemInformation::GetLocalTime(&mut t);
            t
        };
        format!("{:02}:{:02}:{:02}", t.wHour, t.wMinute, t.wSecond)
    }
    #[cfg(not(windows))]
    {
        let s = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        format!("{:02}:{:02}:{:02} UTC", s / 3600 % 24, s / 60 % 60, s % 60)
    }
}

pub fn say(message: impl AsRef<str>) {
    let line = format!("{} {}", time(), message.as_ref());
    if let Some(path) = FILE.lock().unwrap().as_ref()
        && let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path)
    {
        let _ = writeln!(f, "{line}");
    }
    match SINK.lock().unwrap().as_ref() {
        Some(sink) => sink(line),
        None => {
            let _ = writeln!(std::io::stderr(), "{line}");
        }
    }
}

pub fn debug(message: impl AsRef<str>) {
    if VERBOSE.load(Ordering::Relaxed) {
        say(message);
    }
}
