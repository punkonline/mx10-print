//! Окно настроек и запуска для mx10.py
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod picture;
mod quick;
mod settings;
mod system;
#[cfg(windows)]
mod tray;

use eframe::egui;
use settings::Settings;
use std::io::{BufRead, BufReader, Read};
use std::process::{Child, Stdio};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

pub const TITLE: &str = "MX10 — настройки принтера";

struct App {
    cfg: Settings,
    saved: Settings,
    autostart: bool,
    server: Option<Child>,
    task: Option<Child>, // поиск или печать файла
    tx: Sender<String>,
    rx: Receiver<String>,
    log: String,
    minimize_in: u8, // через сколько кадров свернуться при автозапуске
    #[cfg(windows)]
    _tray: Option<tray_icon::TrayIcon>,
    ctx: egui::Context,
}

impl App {
    fn new(ctx: egui::Context, start_hidden: bool) -> Self {
        let cfg = Settings::load();
        let (tx, rx) = channel();
        let mut app = App {
            saved: cfg.clone(),
            cfg,
            autostart: system::autostart_enabled(),
            server: None,
            task: None,
            tx,
            rx,
            log: String::new(),
            // Не в первом кадре: после него eframe сам показывает окно.
            minimize_in: if start_hidden { 3 } else { 0 },
            #[cfg(windows)]
            _tray: None,
            ctx,
        };
        if app.autostart {
            // Если папку перенесли, запись в реестре должна указывать на новое место.
            let _ = system::set_autostart(true);
        }
        if start_hidden {
            app.start_server();
        }
        app
    }

    fn say(&mut self, line: impl AsRef<str>) {
        self.log.push_str(line.as_ref());
        self.log.push('\n');
        if self.log.len() > 20_000 {
            let mut cut = self.log.len() - 15_000;
            while !self.log.is_char_boundary(cut) {
                cut += 1;
            }
            self.log.drain(..cut);
        }
    }

    fn save(&mut self) {
        match self.cfg.save() {
            Ok(()) => self.saved = self.cfg.clone(),
            Err(e) => self.say(format!("Настройки не сохранены: {e}")),
        }
    }

    /// Запускает mx10.py и направляет его вывод в журнал окна.
    fn spawn(&mut self, args: Vec<String>) -> Option<Child> {
        let script = self.cfg.script_path();
        if !script.is_file() {
            self.say(format!("Не найден файл {}", script.display()));
            return None;
        }
        let Some(mut command) = system::python(&self.cfg.python) else {
            self.say("Python не найден. Установите Python 3 или укажите путь к python.exe.");
            return None;
        };
        command
            .arg(&script)
            .args(&args)
            .current_dir(settings::app_dir())
            .env("PYTHONUTF8", "1")
            .env("PYTHONUNBUFFERED", "1")
            // Закрытие stdin просит сервер отключиться от принтера и выйти.
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        match command.spawn() {
            Ok(mut child) => {
                system::kill_with_parent(&child);
                if let Some(out) = child.stdout.take() {
                    self.forward(out);
                }
                if let Some(err) = child.stderr.take() {
                    self.forward(err);
                }
                Some(child)
            }
            Err(e) => {
                self.say(format!("Не удалось запустить Python: {e}"));
                None
            }
        }
    }

    fn forward(&self, stream: impl Read + Send + 'static) {
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        std::thread::spawn(move || {
            for line in BufReader::new(stream).split(b'\n').map_while(Result::ok) {
                let _ = tx.send(String::from_utf8_lossy(&line).trim_end().to_string());
                ctx.request_repaint();
            }
        });
    }

    fn start_server(&mut self) {
        self.save();
        let args = self.cfg.serve_args();
        self.server = self.spawn(args);
    }

    fn stop_server(&mut self) {
        if let Some(mut child) = self.server.take() {
            drop(child.stdin.take());
            let deadline = Instant::now() + Duration::from_secs(10);
            while matches!(child.try_wait(), Ok(None)) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(50));
            }
            // Если не вышел сам, снимаем принудительно.
            let _ = child.kill();
            let _ = child.wait();
            self.poll();
            self.say("Принтер остановлен");
        }
    }

    fn poll(&mut self) {
        while let Ok(line) = self.rx.try_recv() {
            self.say(line);
        }
        if let Some(child) = &mut self.server
            && let Ok(Some(status)) = child.try_wait()
        {
            self.server = None;
            self.say(format!("Принтер остановился ({status}). Причина выше в журнале."));
        }
        if let Some(child) = &mut self.task
            && let Ok(Some(status)) = child.try_wait()
        {
            self.task = None;
            self.say(if status.success() { "Готово" } else { "Завершилось с ошибкой" });
        }
    }

    fn settings_ui(&mut self, ui: &mut egui::Ui) {
        let c = &mut self.cfg;
        egui::Grid::new("settings").num_columns(2).spacing([12.0, 6.0]).show(ui, |ui| {
            ui.label("Адрес принтера");
            ui.add(egui::TextEdit::singleline(&mut c.address).hint_text("пусто = искать MX10"));
            ui.end_row();

            ui.label("Нагрев, hex (больше = чернее)");
            ui.add(egui::Slider::new(&mut c.energy, 1..=65535).hexadecimal(4, false, true));
            ui.end_row();

            ui.label("Скорость (больше = медленнее)");
            ui.add(egui::Slider::new(&mut c.speed, 4..=255));
            ui.end_row();

            ui.label("Прогон после печати, точек");
            ui.add(egui::Slider::new(&mut c.feed, 0..=1000));
            ui.end_row();

            ui.label("Порт IPP");
            ui.add(egui::DragValue::new(&mut c.port).range(1..=65535));
            ui.end_row();

            ui.label("Полутона");
            ui.checkbox(&mut c.no_dither, "отключить (чётче текст)");
            ui.end_row();

            ui.label("Порядок страниц");
            ui.checkbox(&mut c.reverse_pages, "печатать в обратном порядке");
            ui.end_row();

            ui.label("Проверка без принтера");
            ui.checkbox(&mut c.fake, "сохранять в test.png");
            ui.end_row();

            ui.label("Подробный журнал");
            ui.checkbox(&mut c.verbose, "включить");
            ui.end_row();

            ui.label("Файл журнала");
            ui.add(egui::TextEdit::singleline(&mut c.log_file).hint_text("пусто = только в окне"));
            ui.end_row();

            ui.label("Шрифт для .txt");
            ui.add(egui::TextEdit::singleline(&mut c.font).hint_text("пусто = стандартный"));
            ui.end_row();

            ui.label("Размер шрифта для .txt");
            ui.add(egui::Slider::new(&mut c.size, 8..=100));
            ui.end_row();

            ui.label("Python");
            ui.add(egui::TextEdit::singleline(&mut c.python).hint_text("пусто = найти самому"));
            ui.end_row();

            ui.label("Программа");
            ui.add(egui::TextEdit::singleline(&mut c.script));
            ui.end_row();
        });
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        if self.minimize_in > 0 {
            self.minimize_in -= 1;
            if self.minimize_in == 0 {
                ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
            }
            ctx.request_repaint();
        }
        self.poll();
        // Сохраняем сразу, а не только при выходе: Windows может завершить работу без него.
        if self.cfg != self.saved && !ctx.input(|i| i.pointer.any_down()) {
            self.save();
        }

        egui::TopBottomPanel::bottom("log").resizable(true).default_height(150.0).show(ctx, |ui| {
            ui.label("Журнал");
            egui::ScrollArea::vertical().stick_to_bottom(true).auto_shrink(false).show(ui, |ui| {
                ui.add(
                    egui::TextEdit::multiline(&mut self.log.as_str())
                        .desired_width(f32::INFINITY)
                        .font(egui::TextStyle::Monospace),
                );
            });
        });

        egui::CentralPanel::default().show(ctx, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| {
                let running = self.server.is_some();
                if running {
                    ui.label("Принтер работает. Чтобы изменить настройки, остановите его.");
                }
                ui.add_enabled_ui(!running, |ui| self.settings_ui(ui));
                ui.separator();

                if ui.checkbox(&mut self.autostart, "Автозапуск при входе в Windows").changed() {
                    self.save();
                    if let Err(e) = system::set_autostart(self.autostart) {
                        self.say(format!("Автозапуск: {e}"));
                        self.autostart = system::autostart_enabled();
                    }
                }

                ui.horizontal_wrapped(|ui| {
                    if running {
                        if ui.button("■ Остановить").clicked() {
                            self.stop_server();
                        }
                    } else if ui.button("▶ Запустить принтер").clicked() {
                        self.start_server();
                    }
                    let free = self.task.is_none();
                    if ui.add_enabled(free, egui::Button::new("Найти принтер")).clicked() {
                        self.say("Поиск Bluetooth, около 8 секунд...");
                        let args = vec!["scan".to_string()];
                        self.task = self.spawn(args);
                    }
                    if ui.add_enabled(free, egui::Button::new("Напечатать файл...")).clicked()
                        && let Some(file) = rfd::FileDialog::new()
                            .add_filter("Картинки и текст", &["png", "jpg", "jpeg", "bmp", "gif", "txt"])
                            .pick_file()
                    {
                        self.save();
                        let args = self.cfg.quick_args(&file.to_string_lossy());
                        self.task = self.spawn(args);
                    }
                    let add = ui.add_enabled(running, egui::Button::new("Добавить в Windows"));
                    if add.on_disabled_hover_text("Сначала запустите принтер").clicked() {
                        match system::add_printer(self.cfg.port) {
                            Ok(()) => self.say(format!(
                                "Открыто окно PowerShell. Если там ошибка, добавьте принтер вручную по адресу {}",
                                self.cfg.url()
                            )),
                            Err(e) => self.say(format!("Не удалось: {e}")),
                        }
                    }
                });
            });
        });

        // Проверяем дочерние процессы, даже когда пользователь ничего не делает.
        ctx.request_repaint_after(Duration::from_millis(500));
    }

    fn on_exit(&mut self, _: Option<&eframe::glow::Context>) {
        if self.cfg != self.saved {
            self.save();
        }
        self.stop_server();
        if let Some(mut child) = self.task.take() {
            let _ = child.kill();
        }
    }
}

fn main() -> eframe::Result {
    if std::env::args().any(|a| a == "--quick-print") {
        return quick::run();
    }
    if std::env::args().any(|a| a == "--print-image") {
        return picture::run();
    }
    if !system::single_instance("MX10PrinterGui", TITLE) {
        return Ok(());
    }
    // С галкой «Автозапуск» любой запуск: сразу в трей и с работающим принтером.
    let autostart = std::env::args().any(|a| a == "--autostart") || system::autostart_enabled();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([560.0, 660.0])
            .with_min_inner_size([420.0, 400.0]),
        ..Default::default()
    };
    eframe::run_native(
        TITLE,
        options,
        Box::new(move |cc| {
            #[allow(unused_mut)]
            let mut app = App::new(cc.egui_ctx.clone(), autostart);
            #[cfg(windows)]
            {
                app._tray = tray::install(cc);
                if app._tray.is_none() {
                    app.say("Не удалось создать значок в трее");
                }
            }
            Ok(Box::new(app))
        }),
    )
}
