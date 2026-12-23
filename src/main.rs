//! Принтер MX10: окно настроек, трей и IPP-сервер.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod ble;
mod ipp;
mod log;
mod picture;
mod printer;
mod protocol;
mod quick;
mod raster;
mod server;
mod settings;
mod system;
#[cfg(test)]
mod tests;
#[cfg(windows)]
mod tray;

use eframe::egui;
use settings::Settings;
use std::sync::mpsc::{Receiver, channel};
use std::thread::JoinHandle;
use std::time::Duration;

pub const TITLE: &str = "MX10 — настройки принтера";

struct App {
    cfg: Settings,
    saved: Settings,
    autostart: bool,
    server: Option<server::Server>,
    task: Option<JoinHandle<()>>, // поиск или печать файла
    rx: Receiver<String>,
    log: String,
    minimize_in: u8, // через сколько кадров свернуться при автозапуске
    #[cfg(windows)]
    _tray: Option<tray_icon::TrayIcon>,
}

impl App {
    fn new(ctx: egui::Context, start_hidden: bool) -> Self {
        let cfg = Settings::load();
        let (tx, rx) = channel();
        log::set_sink(move |line| {
            let _ = tx.send(line);
            ctx.request_repaint();
        });
        log::configure(cfg.verbose, &cfg.log_file);
        let mut app = App {
            saved: cfg.clone(),
            cfg,
            autostart: system::autostart_enabled(),
            server: None,
            task: None,
            rx,
            log: String::new(),
            // Не в первом кадре: после него eframe сам показывает окно.
            minimize_in: if start_hidden { 3 } else { 0 },
            #[cfg(windows)]
            _tray: None,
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

    fn start_server(&mut self) {
        self.save();
        match server::Server::start(&self.cfg) {
            Ok(server) => self.server = Some(server),
            Err(e) => log::say(e),
        }
    }

    fn stop_server(&mut self) {
        if self.server.take().is_some() {
            log::say("Принтер остановлен");
        }
    }

    /// Долгое действие в отдельном потоке, чтобы окно не замирало.
    fn run_task(&mut self, work: impl FnOnce() -> Result<(), String> + Send + 'static) {
        self.task = Some(std::thread::spawn(move || match work() {
            Ok(()) => log::say("Готово"),
            Err(e) => log::say(e),
        }));
    }

    fn poll(&mut self) {
        while let Ok(line) = self.rx.try_recv() {
            self.say(line);
        }
        if self.task.as_ref().is_some_and(JoinHandle::is_finished) {
            self.task = None;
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
        log::configure(self.cfg.verbose, &self.cfg.log_file);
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
                        log::say("Поиск Bluetooth, около 8 секунд...");
                        self.run_task(ble::scan);
                    }
                    if ui.add_enabled(free, egui::Button::new("Напечатать файл...")).clicked()
                        && let Some(file) = rfd::FileDialog::new()
                            .add_filter("Картинки и текст", &["png", "jpg", "jpeg", "bmp", "gif", "webp", "tif", "tiff", "txt"])
                            .pick_file()
                    {
                        self.save();
                        let cfg = self.cfg.clone();
                        self.run_task(move || printer::submit(&cfg, &printer::prepare(&cfg, &file)?));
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

        // Проверяем фоновые задачи, даже когда пользователь ничего не делает.
        ctx.request_repaint_after(Duration::from_millis(500));
    }

    fn on_exit(&mut self, _: Option<&eframe::glow::Context>) {
        if self.cfg != self.saved {
            self.save();
        }
        self.stop_server();
    }
}

fn main() -> eframe::Result {
    // Только сервер, без окна: для проверки и для Linux/macOS.
    if std::env::args().any(|a| a == "--serve") {
        let cfg = Settings::load();
        log::configure(cfg.verbose, &cfg.log_file);
        match server::Server::start(&cfg) {
            Ok(_server) => loop {
                std::thread::park();
            },
            Err(e) => {
                log::say(e);
                std::process::exit(1);
            }
        }
    }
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
