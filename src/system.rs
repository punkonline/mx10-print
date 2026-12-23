//! Всё, что зависит от операционной системы.
use std::io;
use std::process::{Child, Command, Stdio};

const RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_NAME: &str = "MX10Printer";

/// Command без мигающего чёрного окна.
fn quiet(program: &str) -> Command {
    #[allow(unused_mut)]
    let mut c = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    c
}

fn works(command: &mut Command) -> bool {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// Находит Python 3: указанный пользователем, затем py, python, python3.
pub fn python(custom: &str) -> Option<Command> {
    let custom = custom.trim().trim_matches('"');
    if !custom.is_empty() {
        return Some(quiet(custom));
    }
    [("py", Some("-3")), ("python", None), ("python3", None)]
        .into_iter()
        .find_map(|(name, flag)| {
            let make = || {
                let mut c = quiet(name);
                c.args(flag);
                c
            };
            works(make().args(["-c", "import sys; sys.exit(sys.version_info < (3, 8))"]))
                .then(make)
        })
}

pub fn autostart_enabled() -> bool {
    cfg!(windows) && works(quiet("reg").args(["query", RUN_KEY, "/v", RUN_NAME]))
}

pub fn set_autostart(on: bool) -> io::Result<()> {
    if !cfg!(windows) {
        return Err(io::Error::other("поддерживается только в Windows"));
    }
    let mut c = quiet("reg");
    if on {
        let value = format!("\"{}\" --autostart", std::env::current_exe()?.display());
        c.args(["add", RUN_KEY, "/v", RUN_NAME, "/t", "REG_SZ", "/d", &value, "/f"]);
    } else {
        c.args(["delete", RUN_KEY, "/v", RUN_NAME, "/f"]);
    }
    if works(&mut c) { Ok(()) } else { Err(io::Error::other("reg.exe вернул ошибку")) }
}

fn base64(data: &[u8]) -> String {
    const T: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in data.chunks(3) {
        let n = chunk.iter().enumerate().fold(0u32, |n, (i, &b)| n | (b as u32) << (16 - 8 * i));
        for i in 0..4 {
            out.push(if i <= chunk.len() { T[(n >> (18 - 6 * i)) as usize & 63] as char } else { '=' });
        }
    }
    out
}

/// Добавляет IPP-принтер из PowerShell с правами администратора (будет запрос UAC).
pub fn add_printer(port: u16) -> io::Result<()> {
    if !cfg!(windows) {
        return Err(io::Error::other("поддерживается только в Windows"));
    }
    let script = format!(
        "try {{ Add-Printer -IppURL 'http://127.0.0.1:{port}/ipp/print' -ErrorAction Stop; \
         Write-Host 'Принтер добавлен' }} catch {{ Write-Host $_ }}; Read-Host 'Нажмите Enter'"
    );
    let utf16: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let launch = format!(
        "Start-Process powershell -Verb RunAs -ArgumentList '-NoProfile','-EncodedCommand','{}'",
        base64(&utf16)
    );
    quiet("powershell").args(["-NoProfile", "-Command", &launch]).spawn().map(|_| ())
}

/// Чтобы Python не остался висеть, если окно сняли через диспетчер задач.
#[cfg(windows)]
pub fn kill_with_parent(child: &Child) {
    use std::os::windows::io::AsRawHandle;
    use std::sync::OnceLock;
    use windows_sys::Win32::System::JobObjects::*;

    static JOB: OnceLock<usize> = OnceLock::new();
    // SAFETY: структура заполнена нулями и передаётся с правильным размером;
    // описатель задания живёт до конца процесса.
    unsafe {
        let job = *JOB.get_or_init(|| {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                (&raw const info).cast(),
                size_of_val(&info) as u32,
            );
            job as usize
        });
        AssignProcessToJobObject(job as _, child.as_raw_handle() as _);
    }
}

#[cfg(not(windows))]
pub fn kill_with_parent(_: &Child) {}

/// false, если программа уже запущена.
pub fn single_instance(mutex: &str, title: &str) -> bool {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError};
        use windows_sys::Win32::System::Threading::CreateMutexW;
        use windows_sys::Win32::UI::WindowsAndMessaging::FindWindowW;
        let name: Vec<u16> = format!("Local\\{mutex}\0").encode_utf16().collect();
        // SAFETY: имя оканчивается нулём; мьютекс намеренно не закрывается.
        unsafe {
            let handle = CreateMutexW(std::ptr::null(), 0, name.as_ptr());
            if handle.is_null() || GetLastError() != ERROR_ALREADY_EXISTS {
                return true;
            }
            // Уже запущена и, возможно, спрятана в трей: показываем то окно.
            let title: Vec<u16> = format!("{title}\0").encode_utf16().collect();
            let hwnd = FindWindowW(std::ptr::null(), title.as_ptr());
            if !hwnd.is_null() {
                crate::tray::show(hwnd as isize);
            }
            return false;
        }
    }
    #[allow(unreachable_code)]
    {
        let _ = (mutex, title);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::base64;
    use crate::settings::Settings;

    #[test]
    fn base64_matches_rfc() {
        for (i, o) in [("", ""), ("f", "Zg=="), ("fo", "Zm8="), ("foo", "Zm9v"), ("foob", "Zm9vYg==")] {
            assert_eq!(base64(i.as_bytes()), o);
        }
    }

    /// Все сочетания параметров должны приниматься настоящим mx10.py.
    #[test]
    fn python_accepts_arguments() {
        let s = Settings {
            address: "AA:BB:CC:DD:EE:FF".into(),
            no_dither: true,
            fake: true,
            reverse_pages: true,
            verbose: true,
            log_file: "a b.log".into(),
            font: "C:\\Windows\\Fonts\\a b.ttf".into(),
            ..Settings::default()
        };
        for mut args in [s.serve_args(), s.print_args("-x y.png"), s.quick_args("a.txt"), s.preview_args("a.png", "b c.png")] {
            // Разбираем аргументы парсером mx10.py, не выполняя команду.
            let code = "import sys,argparse,runpy\n\
                orig=argparse.ArgumentParser.parse_args\n\
                def p(self,*a):\n    orig(self,*a); sys.exit(0)\n\
                argparse.ArgumentParser.parse_args=p\n\
                sys.argv=sys.argv[1:]\n\
                runpy.run_path(sys.argv[0],run_name='__main__')";
            args.insert(0, concat!(env!("CARGO_MANIFEST_DIR"), "/mx10.py").into());
            let ok = super::python("").unwrap().arg("-c").arg(code).args(&args).status().unwrap();
            assert!(ok.success(), "{args:?}");
        }
    }
}
