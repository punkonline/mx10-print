//! Команды принтера. Изучены по проекту NaitLee/Cat-Printer.
use image::GrayImage;

/// Точек в строке (48 мм).
pub const WIDTH: u32 = 384;
pub const FLOW_PAUSE: [u8; 9] = [0x51, 0x78, 0xae, 0x01, 0x01, 0x00, 0x10, 0x70, 0xff];
pub const FLOW_RESUME: [u8; 9] = [0x51, 0x78, 0xae, 0x01, 0x01, 0x00, 0x00, 0x00, 0xff];

fn crc8(data: &[u8]) -> u8 {
    data.iter().fold(0, |mut crc, &byte| {
        crc ^= byte;
        for _ in 0..8 {
            crc = if crc & 0x80 != 0 { (crc << 1) ^ 0x07 } else { crc << 1 };
        }
        crc
    })
}

pub fn command(code: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = vec![0x51, 0x78, code, 0, payload.len() as u8, 0];
    out.extend_from_slice(payload);
    out.extend([crc8(payload), 0xff]);
    out
}

/// Чёрно-белая картинка (0 или 255) шириной 384 -> поток команд.
pub fn build_job(img: &GrayImage, energy: u32, speed: u32, feed: u32) -> Vec<u8> {
    assert_eq!(img.width(), WIDTH);
    let mut out = command(0xA3, &[0]); // состояние
    out.extend([0x51, 0x78, 0xa3, 0x00, 0x01, 0x00, 0x00, 0x00, 0xff]); // начало печати
    out.extend(command(0xA4, &[50])); // 200 dpi
    out.extend(command(0xBD, &[speed.min(255) as u8]));
    out.extend(command(0xAF, &(energy.min(0xFFFF) as u16).to_le_bytes())); // нагрев
    out.extend(command(0xBE, &[1]));
    out.extend(command(0xA9, &[0]));
    out.extend(command(0xA6, &[0xaa, 0x55, 0x17, 0x38, 0x44, 0x5f, 0x5f, 0x5f, 0x44, 0x38, 0x2c]));
    for row in img.as_raw().chunks(WIDTH as usize) {
        // Младший бит слева, 1 = чёрная точка.
        let bytes: Vec<u8> = row
            .chunks(8)
            .map(|p| p.iter().enumerate().fold(0, |b, (i, &v)| b | (u8::from(v < 128) << i)))
            .collect();
        out.extend(command(0xA2, &bytes));
    }
    out.extend(command(0xA6, &[0xaa, 0x55, 0x17, 0, 0, 0, 0, 0, 0, 0, 0x17]));
    out.extend(command(0xBD, &[8]));
    // У MX10 команда прогона бумаги работает плохо, поэтому печатаем пустые строки.
    let blank = command(0xA2, &[0; WIDTH as usize / 8]);
    for _ in 0..feed {
        out.extend(&blank);
    }
    out.extend(command(0xA3, &[0]));
    out
}
