//! Подготовка картинок, текста и PWG Raster для ленты.
use crate::protocol::WIDTH;
use ab_glyph::{Font, FontVec, ScaleFont, point};
use image::{DynamicImage, GrayImage, ImageDecoder, ImageReader, Luma, imageops};
use std::io::{BufRead, Cursor, Read, Seek};

pub const DPI: u32 = 203;
pub const PAPER_MM: u32 = 57;
const MAX_HEIGHT: u32 = 20_000; // защита от бесконечной ленты (~2,5 м)

fn decode<R: BufRead + Seek>(reader: ImageReader<R>) -> Result<GrayImage, String> {
    let fail = |e: image::ImageError| format!("не удалось открыть картинку: {e}");
    let mut decoder = reader
        .with_guessed_format()
        .map_err(|e| e.to_string())?
        .into_decoder()
        .map_err(fail)?;
    let orientation = decoder.orientation().map_err(fail)?;
    let mut img = DynamicImage::from_decoder(decoder).map_err(fail)?;
    img.apply_orientation(orientation);
    Ok(flatten(&img))
}

pub fn open(path: &std::path::Path) -> Result<GrayImage, String> {
    decode(ImageReader::open(path).map_err(|e| format!("{}: {e}", path.display()))?)
}

pub fn from_memory(data: &[u8]) -> Result<GrayImage, String> {
    decode(ImageReader::new(Cursor::new(data)))
}

/// Оттенки серого на белом фоне.
fn flatten(img: &DynamicImage) -> GrayImage {
    let rgba = img.to_rgba8();
    GrayImage::from_fn(rgba.width(), rgba.height(), |x, y| {
        let [r, g, b, a] = rgba.get_pixel(x, y).0.map(u32::from);
        let l = (r * 299 + g * 587 + b * 114) / 1000;
        Luma([((l * a + 255 * (255 - a) + 127) / 255) as u8])
    })
}

/// В чёрно-белое: с полутонами (Флойд-Стейнберг) или по порогу.
fn binarize(mut img: GrayImage, dither: bool) -> GrayImage {
    if !dither {
        img.pixels_mut().for_each(|p| p.0[0] = if p.0[0] > 160 { 255 } else { 0 });
        return img;
    }
    let width = img.width() as usize;
    let (mut now, mut next) = (vec![0i32; width + 2], vec![0i32; width + 2]);
    for row in img.chunks_mut(width.max(1)) {
        for (x, pixel) in row.iter_mut().enumerate() {
            let value = i32::from(*pixel) + now[x + 1] / 16;
            *pixel = if value > 127 { 255 } else { 0 };
            let error = value - i32::from(*pixel);
            now[x + 2] += error * 7;
            next[x] += error * 3;
            next[x + 1] += error * 5;
            next[x + 2] += error;
        }
        std::mem::swap(&mut now, &mut next);
        next.fill(0);
    }
    img
}

fn resize(img: &GrayImage) -> Result<GrayImage, String> {
    let height = (u64::from(img.height()) * u64::from(WIDTH) + u64::from(img.width()) / 2)
        / u64::from(img.width().max(1));
    if height > u64::from(MAX_HEIGHT) {
        return Err("слишком длинная картинка".into());
    }
    Ok(imageops::resize(img, WIDTH, (height as u32).max(1), imageops::FilterType::Lanczos3))
}

/// Картинка пользователя: вся целиком, по ширине ленты, без обрезки.
pub fn scale(img: &GrayImage, dither: bool) -> Result<GrayImage, String> {
    Ok(binarize(resize(img)?, dither))
}

/// Страница от системы: обрезать пустые поля и подогнать под ленту. None = пустая.
pub fn fit(img: &GrayImage, dither: bool) -> Result<Option<GrayImage>, String> {
    let (mut left, mut top, mut right, mut bottom) = (u32::MAX, u32::MAX, 0, 0);
    for (x, y, p) in img.enumerate_pixels() {
        if p.0[0] < 239 {
            (left, top) = (left.min(x), top.min(y));
            (right, bottom) = (right.max(x + 1), bottom.max(y + 1));
        }
    }
    if right == 0 {
        return Ok(None);
    }
    let paper = (PAPER_MM * DPI * 10 + 127) / 254;
    let page = if (WIDTH - 8..=paper + 8).contains(&img.width()) {
        // Страница под нашу ленту: масштаб сохраняем, боковые поля срезаем.
        let mut page = GrayImage::from_pixel(WIDTH, bottom - top, Luma([255]));
        let body = imageops::crop_imm(img, 0, top, img.width(), bottom - top).to_image();
        let x = (i64::from(WIDTH) - i64::from(img.width())).div_euclid(2);
        imageops::replace(&mut page, &body, x, 0);
        page
    } else {
        resize(&imageops::crop_imm(img, left, top, right - left, bottom - top).to_image())?
    };
    let height = page.height().min(MAX_HEIGHT);
    Ok(Some(binarize(imageops::crop_imm(&page, 0, 0, WIDTH, height).to_image(), dither)))
}

fn load_font(path: &str) -> Result<FontVec, String> {
    let path = path.trim().trim_matches('"');
    let data = if path.is_empty() {
        // Шрифт, встроенный в программу: есть кириллица.
        let fonts = eframe::egui::FontDefinitions::default();
        fonts.font_data.get("Hack").ok_or("нет встроенного шрифта")?.font.to_vec()
    } else {
        std::fs::read(path).map_err(|e| format!("шрифт {path}: {e}"))?
    };
    FontVec::try_from_vec(data).map_err(|_| "файл не похож на шрифт .ttf".into())
}

pub fn render_text(text: &str, size: u32, font: &str) -> Result<GrayImage, String> {
    let font = load_font(font)?;
    let units = font.units_per_em().ok_or("испорченный шрифт")?;
    let font = font.as_scaled(size as f32 * font.height_unscaled() / units);
    let advance = |c| font.h_advance(font.glyph_id(c));
    let text = text.trim_start_matches('\u{feff}').replace('\t', "    ");
    let mut lines = Vec::new();
    for line in text.lines() {
        let (mut current, mut width) = (String::new(), 0.0);
        for c in line.chars() {
            if !current.is_empty() && width + advance(c) > WIDTH as f32 {
                lines.push(std::mem::take(&mut current));
                width = 0.0;
            }
            current.push(c);
            width += advance(c);
        }
        lines.push(current);
    }
    let step = (font.ascent() - font.descent()).ceil() as u32 + 2;
    if lines.len() as u64 * u64::from(step) > u64::from(MAX_HEIGHT) {
        return Err("слишком длинный текст".into());
    }
    let mut img = GrayImage::from_pixel(WIDTH, step * lines.len().max(1) as u32, Luma([255]));
    for (i, line) in lines.iter().enumerate() {
        let mut x = 0.0;
        let baseline = (i as u32 * step) as f32 + font.ascent();
        for c in line.chars() {
            let mut glyph = font.scaled_glyph(c);
            glyph.position = point(x, baseline);
            x += advance(c);
            let Some(outline) = font.outline_glyph(glyph) else { continue };
            let bounds = outline.px_bounds();
            outline.draw(|dx, dy, coverage| {
                let (px, py) = (bounds.min.x as i64 + i64::from(dx), bounds.min.y as i64 + i64::from(dy));
                if px >= 0 && py >= 0 && px < i64::from(WIDTH) && py < i64::from(img.height()) {
                    let p = img.get_pixel_mut(px as u32, py as u32);
                    let value = (255.0 * (1.0 - coverage.clamp(0.0, 1.0))) as u8;
                    p.0[0] = p.0[0].min(value);
                }
            });
        }
    }
    Ok(img)
}

fn bytes<const N: usize>(r: &mut &[u8]) -> Result<[u8; N], String> {
    let mut b = [0; N];
    r.read_exact(&mut b).map_err(|_| "задание обрезано")?;
    Ok(b)
}

/// PWG Raster (его присылает система при печати). Страницы отдаются по одной.
pub fn parse_pwg(
    data: &[u8],
    mut page: impl FnMut(GrayImage) -> Result<(), String>,
) -> Result<(), String> {
    let mut r = data.strip_prefix(b"RaS2").ok_or("это не PWG Raster")?;
    while !r.is_empty() {
        let header: [u8; 1796] = bytes(&mut r)?;
        let field = |at: usize| u32::from_be_bytes(header[at..at + 4].try_into().unwrap());
        let (width, height) = (field(372), field(376));
        let (bpp, line_len, space) = (field(388), field(392), field(400));
        if !matches!(bpp, 8 | 24)
            || !matches!(space, 3 | 18 | 19)
            || !(1..=5000).contains(&width)
            || !(1..=MAX_HEIGHT).contains(&height)
            || line_len != width * bpp / 8
        {
            return Err(format!("неподдерживаемая страница {width}x{height}, {bpp} бит"));
        }
        let (pixel, line_len) = (bpp as usize / 8, line_len as usize);
        let white = if space == 3 { 0 } else { 255 }; // 3 = чернила (K)
        let mut gray = Vec::with_capacity(width as usize * height as usize);
        let mut done = 0;
        while done < height {
            let repeat = u32::from(bytes::<1>(&mut r)?[0]) + 1;
            let mut line = Vec::with_capacity(line_len);
            while line.len() < line_len {
                let code = usize::from(bytes::<1>(&mut r)?[0]);
                let (count, times) = match code {
                    0..128 => (pixel, code + 1),
                    128 => {
                        line.resize(line_len, white);
                        continue;
                    }
                    _ => ((257 - code) * pixel, 1),
                };
                let chunk = r.get(..count).ok_or("задание обрезано")?;
                r = &r[count..];
                for _ in 0..times {
                    line.extend_from_slice(chunk);
                }
            }
            if line.len() != line_len || done + repeat > height {
                return Err("повреждённые данные растра".into());
            }
            for _ in 0..repeat {
                gray.extend(line.chunks(pixel).map(|p| match *p {
                    [v] if space == 3 => 255 - v,
                    [v] => v,
                    _ => ((u32::from(p[0]) * 299 + u32::from(p[1]) * 587 + u32::from(p[2]) * 114)
                        / 1000) as u8,
                }));
            }
            done += repeat;
        }
        page(GrayImage::from_raw(width, height, gray).ok_or("неверный размер страницы")?)?;
    }
    Ok(())
}
