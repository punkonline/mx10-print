//! Маленькое окно «Быстрая печать» (mx10-gui.exe --quick-print).
use crate::settings::{self, Settings};
use crate::system;
use eframe::egui;
use std::process::Stdio;
use std::sync::mpsc::{Receiver, channel};

pub const TITLE: &str = "MX10 — быстрая печать";

#[derive(Default)]
struct Quick {
    text: String,
    error: String,
    sending: Option<Receiver<Result<(), String>>>,
    shown: bool,
}

/// Выполняет mx10.py и ждёт результата. `args` строится из настроек.
pub fn run_mx10(args: impl FnOnce(&Settings) -> Vec<String>) -> Result<(), String> {
    let cfg = Settings::load();
    let script = cfg.script_path();
    if !script.is_file() {
        return Err(format!("Не найден файл {}", script.display()));
    }
    let mut command = system::python(&cfg.python).ok_or("Python не найден")?;
    let out = command
        .arg(&script)
        .args(args(&cfg))
        .current_dir(settings::app_dir())
        .env("PYTHONUTF8", "1")
        .stdin(Stdio::null())
        .output()
        .map_err(|e| e.to_string())?;
    if out.status.success() {
        return Ok(());
    }
    // Последняя строка вывода Python содержит причину.
    let log = String::from_utf8_lossy(&out.stderr).into_owned();
    Err(log.trim().lines().last().unwrap_or("Не удалось напечатать").to_string())
}

/// Отдаёт текст в очередь запущенного принтера или прямо на MX10.
fn print(text: &str) -> Result<(), String> {
    let file = std::env::temp_dir().join(format!("mx10-quick-{}.txt", std::process::id()));
    std::fs::write(&file, text).map_err(|e| e.to_string())?;
    let result = run_mx10(|cfg| cfg.quick_args(&file.to_string_lossy()));
    let _ = std::fs::remove_file(&file);
    result
}

impl eframe::App for Quick {
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        if let Some(result) = self.sending.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.sending = None;
            match result {
                Ok(()) => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
                Err(e) => self.error = e,
            }
        }
        let busy = self.sending.is_some();
        let cancel = ctx.input(|i| i.key_pressed(egui::Key::Escape));
        let hotkey = ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::Enter));
        let ready = !busy && !self.text.trim().is_empty();
        let mut send = hotkey && ready;

        egui::TopBottomPanel::bottom("buttons").show(ctx, |ui| {
            ui.add_space(6.0);
            if !self.error.is_empty() {
                ui.colored_label(ui.visuals().error_fg_color, &self.error);
            }
            ui.horizontal(|ui| {
                let button = egui::Button::new(if busy { "Печатаю..." } else { "Печать" });
                send |= ui.add_enabled(ready, button).on_hover_text("Ctrl+Enter").clicked();
                if ui.button("Отмена").clicked() || cancel {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            });
            ui.add_space(6.0);
        });
        egui::CentralPanel::default().show(ctx, |ui| {
            egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                let field = ui.add_sized(
                    ui.available_size(),
                    egui::TextEdit::multiline(&mut self.text).hint_text("Введите текст"),
                );
                if !self.shown {
                    self.shown = true;
                    field.request_focus();
                    ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                }
            });
        });

        if send {
            self.error.clear();
            let (tx, rx) = channel();
            let (text, ctx) = (self.text.clone(), ctx.clone());
            std::thread::spawn(move || {
                let _ = tx.send(print(&text));
                ctx.request_repaint();
            });
            self.sending = Some(rx);
        }
    }
}

pub fn run() -> eframe::Result {
    if !system::single_instance("MX10QuickPrint", TITLE) {
        return Ok(());
    }
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([420.0, 260.0])
            .with_always_on_top()
            .with_maximize_button(false)
            .with_minimize_button(false),
        centered: true,
        ..Default::default()
    };
    eframe::run_native(TITLE, options, Box::new(|_| Ok(Box::<Quick>::default())))
}
