//! Значок в области уведомлений. Окно при сворачивании прячется туда.
//!
//! Всё делается напрямую через Win32: у скрытого окна eframe не вызывает
//! `update`, поэтому вернуть его изнутри интерфейса было бы нельзя.
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use tray_icon::menu::{Menu, MenuEvent, MenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

unsafe extern "system" fn hide_on_minimize(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    _data: usize,
) -> LRESULT {
    // SAFETY: вызывается системой для нашего окна с её же аргументами.
    unsafe {
        let result = DefSubclassProc(hwnd, msg, wparam, lparam);
        if msg == WM_SIZE && wparam == SIZE_MINIMIZED as usize {
            ShowWindow(hwnd, SW_HIDE);
        }
        result
    }
}

pub fn show(hwnd: isize) {
    // SAFETY: функции Win32 безопасно отвергают недействительный описатель.
    unsafe {
        ShowWindow(hwnd as HWND, SW_SHOW);
        ShowWindow(hwnd as HWND, SW_RESTORE);
        SetForegroundWindow(hwnd as HWND);
    }
}

fn picture() -> Option<Icon> {
    // Белый чек на синем квадрате.
    let mut rgba = Vec::with_capacity(32 * 32 * 4);
    for y in 0..32 {
        for x in 0..32 {
            let paper = (7..25).contains(&x) && (4..28).contains(&y);
            let line = paper && (10..22).contains(&x) && [9, 10, 15, 16, 21, 22].contains(&y);
            let color: [u8; 4] = if paper && !line { [255; 4] } else { [30, 90, 200, 255] };
            rgba.extend(color);
        }
    }
    Icon::from_rgba(rgba, 32, 32).ok()
}

/// Значок живёт, пока не уничтожено возвращённое значение.
pub fn install(window: &impl HasWindowHandle) -> Option<TrayIcon> {
    let RawWindowHandle::Win32(handle) = window.window_handle().ok()?.as_raw() else {
        return None;
    };
    let hwnd = handle.hwnd.get();

    let menu = Menu::new();
    let open = MenuItem::new("Открыть", true, None);
    let quick = MenuItem::new("Быстрая печать", true, None);
    let image = MenuItem::new("Печать изображения", true, None);
    let quit = MenuItem::new("Выход", true, None);
    menu.append_items(&[&open, &quick, &image, &quit]).ok()?;
    let tray = TrayIconBuilder::new()
        .with_tooltip("Принтер MX10")
        .with_icon(picture()?)
        .with_menu(Box::new(menu))
        .with_menu_on_left_click(false)
        .build()
        .ok()?;

    let (open, quick) = (open.id().clone(), quick.id().clone());
    let (image, quit) = (image.id().clone(), quit.id().clone());
    MenuEvent::set_event_handler(Some(move |event: MenuEvent| {
        if event.id == open {
            show(hwnd);
        } else if event.id == quick || event.id == image {
            // Отдельный процесс: у спрятанного главного окна интерфейс не обновляется.
            if let Ok(exe) = std::env::current_exe() {
                let mode = if event.id == quick { "--quick-print" } else { "--print-image" };
                let _ = std::process::Command::new(exe).arg(mode).spawn();
            }
        } else if event.id == quit {
            show(hwnd);
            // SAFETY: обычное сообщение о закрытии нашему окну.
            unsafe { PostMessageW(hwnd as HWND, WM_CLOSE, 0, 0) };
        }
    }));
    TrayIconEvent::set_event_handler(Some(move |event| {
        if let TrayIconEvent::Click {
            button: MouseButton::Left,
            button_state: MouseButtonState::Up,
            ..
        } = event
        {
            show(hwnd);
        }
    }));

    // Прятать окно только когда значок точно создан, иначе его не вернуть.
    // SAFETY: окно принадлежит этому потоку и живёт до конца программы.
    unsafe { SetWindowSubclass(hwnd as HWND, Some(hide_on_minimize), 1, 0) };
    Some(tray)
}
