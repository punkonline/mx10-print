//! Окно «Печать изображения» (mx10-gui.exe --print-image).
use crate::quick::run_mx10;
use crate::system;
use eframe::egui;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, channel};

const TITLE: &str = "MX10 — печать изображения";

enum Done {
    Preview(Result<egui::ColorImage, String>),
    Print(Result<(), String>),
}

struct Picture {
    file: PathBuf,
    texture: Option<egui::TextureHandle>,
    error: String,
    work: Option<Receiver<Done>>,
}

/// Картинка такой, какой её напечатает mx10.py.
fn preview(file: &str) -> Result<egui::ColorImage, String> {
    let png = std::env::temp_dir().join(format!("mx10-preview-{}.png", std::process::id()));
    let result = run_mx10(|cfg| cfg.preview_args(file, &png.to_string_lossy())).and_then(|()| {
        let img = image::open(&png).map_err(|e| e.to_string())?.to_rgba8();
        let size = [img.width() as usize, img.height() as usize];
        Ok(egui::ColorImage::from_rgba_unmultiplied(size, img.as_raw()))
    });
    let _ = std::fs::remove_file(&png);
    result
}

impl Picture {
    fn start(&mut self, ctx: &egui::Context, job: impl FnOnce(&str) -> Done + Send + 'static) {
        let (tx, rx) = channel();
        let (file, ctx) = (self.file.to_string_lossy().into_owned(), ctx.clone());
        std::thread::spawn(move || {
            let _ = tx.send(job(&file));
            ctx.request_repaint();
        });
        self.error.clear();
        self.work = Some(rx);
    }

    fn load(&mut self, ctx: &egui::Context) {
        self.texture = None;
        self.start(ctx, |file| Done::Preview(preview(file)));
    }

    /// Высокая картинка может не влезть в текстуру целиком: ужимаем только показ.
    fn show_preview(&mut self, ctx: &egui::Context, mut img: egui::ColorImage) {
        let max = ctx.input(|i| i.max_texture_side);
        let [w, h] = img.size;
        let step = h.div_ceil(max);
        if step > 1 {
            let pixels = (0..h)
                .step_by(step)
                .flat_map(|y| (0..w).step_by(step).map(move |x| y * w + x))
                .map(|i| img.pixels[i])
                .collect();
            img = egui::ColorImage::new([w.div_ceil(step), h.div_ceil(step)], pixels);
        }
        self.texture = Some(ctx.load_texture("preview", img, egui::TextureOptions::NEAREST));
    }
}

fn choose() -> Option<PathBuf> {
    rfd::FileDialog::new()
        .set_title("Выберите картинку")
        .add_filter("Картинки", &["png", "jpg", "jpeg", "bmp", "gif", "webp", "tif", "tiff"])
        .pick_file()
}

impl eframe::App for Picture {
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        match self.work.as_ref().and_then(|rx| rx.try_recv().ok()) {
            Some(Done::Preview(Ok(img))) => {
                self.work = None;
                self.show_preview(ctx, img);
            }
            Some(Done::Print(Ok(()))) => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            Some(Done::Preview(Err(e)) | Done::Print(Err(e))) => {
                self.work = None;
                self.error = e;
            }
            None => {}
        }
        let busy = self.work.is_some();
        let cancel = ctx.input(|i| i.key_pressed(egui::Key::Escape));
        let mut print = false;
        let mut other = None;

        egui::TopBottomPanel::bottom("buttons").show(ctx, |ui| {
            ui.add_space(6.0);
            if !self.error.is_empty() {
                ui.colored_label(ui.visuals().error_fg_color, &self.error);
            }
            ui.horizontal(|ui| {
                let ready = !busy && self.texture.is_some();
                let label = if busy && self.texture.is_some() { "Печатаю..." } else { "Печать" };
                print = ui.add_enabled(ready, egui::Button::new(label)).clicked();
                if ui.add_enabled(!busy, egui::Button::new("Другая картинка")).clicked() {
                    other = choose();
                }
                if ui.button("Отмена").clicked() || cancel {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            });
            ui.add_space(6.0);
        });
        egui::CentralPanel::default().show(ctx, |ui| {
            let name = self.file.file_name().map(Path::new).unwrap_or(&self.file);
            ui.label(name.display().to_string());
            let Some(texture) = &self.texture else {
                if busy {
                    ui.spinner();
                }
                return;
            };
            let size = texture.size_vec2();
            let width = ui.available_width().min(384.0);
            let millimetres = 48.0 * size.y / size.x;
            ui.label(format!("Ширина 48 мм, длина около {millimetres:.0} мм"));
            egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                ui.vertical_centered(|ui| {
                    let shown = egui::vec2(width, width * size.y / size.x);
                    ui.image((texture.id(), shown));
                });
            });
        });

        if print {
            self.start(ctx, |file| Done::Print(run_mx10(|cfg| cfg.quick_args(file))));
        }
        if let Some(file) = other {
            self.file = file;
            self.load(ctx);
        }
    }
}

pub fn run() -> eframe::Result {
    if !system::single_instance("MX10PrintImage", TITLE) {
        return Ok(());
    }
    // Сначала выбор файла, потом окно с превью. Путь можно передать аргументом.
    let given = std::env::args_os().skip_while(|a| a != "--print-image").nth(1);
    let Some(file) = given.map(PathBuf::from).or_else(choose) else {
        return Ok(());
    };
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([420.0, 600.0])
            .with_min_inner_size([320.0, 300.0]),
        centered: true,
        ..Default::default()
    };
    eframe::run_native(
        TITLE,
        options,
        Box::new(move |cc| {
            let mut app = Picture { file, texture: None, error: String::new(), work: None };
            app.load(&cc.egui_ctx);
            Ok(Box::new(app))
        }),
    )
}
