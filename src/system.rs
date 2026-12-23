//! Всё, что зависит от операционной системы.
use std::io;
use std::process::{Command, Stdio};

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

    #[test]
    fn base64_matches_rfc() {
        for (i, o) in [("", ""), ("f", "Zg=="), ("fo", "Zm8="), ("foo", "Zm9v"), ("foob", "Zm9vYg==")] {
            assert_eq!(base64(i.as_bytes()), o);
        }
    }
}
