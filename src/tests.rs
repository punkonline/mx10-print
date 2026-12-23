//! Сквозные проверки: картинки, растр и сервер.
use crate::protocol::{WIDTH, build_job};
use crate::raster;
use crate::server::{self, Server};
use crate::settings::{Settings, app_dir};
use image::{GrayImage, Luma};

fn sample() -> GrayImage {
    GrayImage::from_fn(WIDTH, 37, |x, y| Luma([if (x * 7 + y * 3) % 11 < 4 { 0 } else { 255 }]))
}

/// Поток команд совпадает байт в байт с проверенной версией на Python (FNV-1a).
#[test]
fn job_matches_reference() {
    let job = build_job(&sample(), 0x3000, 32, 5);
    let hash = job.iter().fold(14695981039346656037u64, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(1099511628211)
    });
    assert_eq!((job.len(), hash), (2472, 14468194926487351830));
}

#[test]
fn pwg_pages() {
    let mut data = b"RaS2".to_vec();
    let mut header = [0u8; 1796];
    for (at, v) in [(372, 4u32), (376, 3), (388, 8), (392, 4), (400, 18)] {
        header[at..at + 4].copy_from_slice(&v.to_be_bytes());
    }
    data.extend(header);
    // Две одинаковые строки «чёрный x4», затем «128 = до конца белым».
    data.extend([1, 3, 0, 0, 128]);
    let mut pages = Vec::new();
    raster::parse_pwg(&data, |p| {
        pages.push(p);
        Ok(())
    })
    .unwrap();
    assert_eq!(pages[0].as_raw(), &[0, 0, 0, 0, 0, 0, 0, 0, 255, 255, 255, 255]);
    for cut in 5..data.len() {
        assert!(raster::parse_pwg(&data[..cut], |_| Ok(())).is_err());
    }
}

#[test]
fn pages_keep_scale_and_pictures_are_not_cropped() {
    let mut page = GrayImage::from_pixel(449, 100, Luma([255]));
    page.put_pixel(40, 10, Luma([0]));
    page.put_pixel(40, 29, Luma([0]));
    let out = raster::fit(&page, false).unwrap().unwrap();
    assert_eq!(out.dimensions(), (WIDTH, 20));
    assert_eq!(out.get_pixel(40 - 33, 0).0[0], 0);
    assert!(raster::fit(&GrayImage::from_pixel(100, 100, Luma([255])), true).unwrap().is_none());
    let picture = GrayImage::from_pixel(400, 600, Luma([0]));
    assert_eq!(raster::scale(&picture, true).unwrap().dimensions(), (WIDTH, 576));
}

#[test]
fn text_is_drawn_and_wrapped() {
    let one = raster::render_text("Привет ₽", 22, "").unwrap();
    assert!(one.pixels().any(|p| p.0[0] < 128));
    let long = raster::render_text(&"ж".repeat(100), 22, "").unwrap();
    assert!(long.height() >= 3 * one.height());
}

#[test]
fn server_accepts_job_and_stops() {
    let cfg = Settings { fake: true, port: 8655, ..Settings::default() };
    let png = app_dir().join("test.png");
    let _ = std::fs::remove_file(&png);
    let _ = std::fs::remove_file(png.with_extension("png.bin"));
    assert!(!server::send(cfg.port, &sample()).unwrap());
    let running = Server::start(&cfg).unwrap();
    assert!(Server::start(&cfg).is_err(), "порт должен быть занят");
    assert!(server::send(cfg.port, &sample()).unwrap());
    for _ in 0..50 {
        if png.with_extension("png.bin").exists() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    assert!(png.exists());
    drop(running);
    Server::start(&cfg).expect("порт освобождён");
}
