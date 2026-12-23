//! Печать картинок с учётом настроек.
use crate::ble::{Ble, Link, print_once};
use crate::log::say;
use crate::protocol::build_job;
use crate::settings::{Settings, app_dir};
use crate::{raster, server};
use image::GrayImage;
use std::path::Path;

/// Отправляет готовую чёрно-белую страницу: в принтер или в test.png.
pub fn output(cfg: &Settings, link: Option<&Link>, img: &GrayImage) -> Result<(), String> {
    if cfg.fake {
        let path = app_dir().join("test.png");
        img.save(&path).map_err(|e| e.to_string())?;
        let data = build_job(img, cfg.energy, cfg.speed, cfg.feed);
        std::fs::write(path.with_extension("png.bin"), data).map_err(|e| e.to_string())?;
        say(format!("режим без принтера: test.png ({} строк)", img.height()));
        return Ok(());
    }
    let data = build_job(img, cfg.energy, cfg.speed, cfg.feed);
    match link {
        Some(link) => link.print(data),
        None => print_once(Ble::new(&cfg.address), &data),
    }?;
    say(format!("напечатано строк: {}", img.height()));
    Ok(())
}

/// Файл пользователя (картинка или .txt) в том виде, в каком он будет напечатан.
pub fn prepare(cfg: &Settings, file: &Path) -> Result<GrayImage, String> {
    let dither = !cfg.no_dither;
    if file.extension().is_some_and(|e| e.eq_ignore_ascii_case("txt")) {
        let text = std::fs::read_to_string(file).map_err(|e| format!("{}: {e}", file.display()))?;
        prepare_text(cfg, &text)
    } else {
        raster::scale(&raster::open(file)?, dither)
    }
}

pub fn prepare_text(cfg: &Settings, text: &str) -> Result<GrayImage, String> {
    let page = raster::render_text(text, cfg.size, &cfg.font)?;
    raster::fit(&page, !cfg.no_dither)?.ok_or_else(|| "Пустая страница, печатать нечего".into())
}

/// Через запущенный принтер, если он есть, иначе напрямую.
pub fn submit(cfg: &Settings, img: &GrayImage) -> Result<(), String> {
    if server::send(cfg.port, img)? {
        return Ok(());
    }
    output(cfg, None, img)
}
