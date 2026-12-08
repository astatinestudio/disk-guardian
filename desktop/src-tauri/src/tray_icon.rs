//! Windows cannot show text next to a tray icon, so the temperature is drawn into the icon
//! itself: big rounded "digital" digits that fill the icon, at the exact size the taskbar
//! shows it (no blurry scaling), in high contrast: lime on ink while all is fine, ink on
//! amber for a warning, white on red when critical.

#![cfg_attr(not(windows), allow(dead_code))]

use tauri::image::Image;

/// Seven segments a..g of each digit (bit 0 = a … bit 6 = g); index 10 = '-'.
///   aaa
///  f   b
///   ggg
///  e   c
///   ddd
const SEGMENTS: [u8; 11] = [
    0b011_1111, // 0
    0b000_0110, // 1
    0b101_1011, // 2
    0b100_1111, // 3
    0b110_0110, // 4
    0b110_1101, // 5
    0b111_1101, // 6
    0b000_0111, // 7
    0b111_1111, // 8
    0b110_1111, // 9
    0b100_0000, // -
];

fn digit_index(c: char) -> Option<usize> {
    match c {
        '0'..='9' => Some(c as usize - '0' as usize),
        '-' => Some(10),
        _ => None,
    }
}

/// [background, digits] of a temperature level.
pub fn level_color(level: &str) -> ([u8; 3], [u8; 3]) {
    match level {
        "ok" => ([0x0e, 0x0e, 0x10], [0xd4, 0xf2, 0x5a]),
        "warn" => ([0xff, 0xb7, 0x2b], [0x0e, 0x0e, 0x10]),
        "crit" => ([0xe5, 0x30, 0x45], [0xff, 0xff, 0xff]),
        _ => ([0x45, 0x47, 0x4d], [0xff, 0xff, 0xff]),
    }
}

/// Size of a small icon on the taskbar right now (16 px at 100 %, 24 at 150 %, 32 at 200 %).
fn tray_size() -> usize {
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSMICON};
        let s = unsafe { GetSystemMetrics(SM_CXSMICON) };
        if s > 0 {
            return (s as usize).clamp(16, 64);
        }
    }
    32
}

/// Distance from point p to the segment a–b.
fn dist(p: (f32, f32), a: (f32, f32), b: (f32, f32)) -> f32 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let len2 = dx * dx + dy * dy;
    let t = if len2 == 0.0 { 0.0 } else { (((p.0 - a.0) * dx + (p.1 - a.1) * dy) / len2).clamp(0.0, 1.0) };
    let (x, y) = (a.0 + t * dx - p.0, a.1 + t * dy - p.1);
    (x * x + y * y).sqrt()
}

/// `text`: up to three digits (e.g. "38", "104"); other characters are ignored.
pub fn render(text: &str, level: &str) -> Image<'static> {
    render_size(text, level, tray_size())
}

pub fn render_size(text: &str, level: &str, size: usize) -> Image<'static> {
    let s = size as f32;
    let ([br, bg, bb], [fr, fg, fb]) = level_color(level);
    let digits: Vec<usize> = text.chars().filter_map(digit_index).take(3).collect();
    let n = digits.len().max(1) as f32;

    // layout: the digits fill the icon, with a thin margin
    let pad = (s * 0.1).max(1.5);
    let gap = s * if n > 2.0 { 0.06 } else { 0.1 };
    let stroke = s * if n > 2.0 { 0.1 } else { 0.135 };
    let dw = (s - 2.0 * pad - (n - 1.0) * gap) / n;
    let dh = s - 2.0 * pad - s * 0.04;
    let top = (s - dh) / 2.0;
    let half = stroke / 2.0;
    let radius = s * 0.24;

    let mut px = vec![0u8; size * size * 4];
    for y in 0..size {
        for x in 0..size {
            // 4 × 4 samples per pixel: smooth edges at 16 px too
            let (mut cover_bg, mut cover_fg) = (0.0f32, 0.0f32);
            for sy in 0..4 {
                for sx in 0..4 {
                    let p = (x as f32 + (sx as f32 + 0.5) / 4.0, y as f32 + (sy as f32 + 0.5) / 4.0);
                    // rounded square
                    let cx = p.0.clamp(radius, s - radius);
                    let cy = p.1.clamp(radius, s - radius);
                    if (p.0 - cx).powi(2) + (p.1 - cy).powi(2) > radius * radius {
                        continue;
                    }
                    cover_bg += 1.0;
                    // digit strokes
                    for (i, d) in digits.iter().enumerate() {
                        let left = pad + i as f32 * (dw + gap);
                        if p.0 < left - stroke || p.0 > left + dw + stroke {
                            continue;
                        }
                        // a 1 is one centered stroke, not the right edge of an empty box
                        let (x0, x1) = if *d == 1 { (left + dw / 2.0, left + dw / 2.0) } else { (left + half, left + dw - half) };
                        let (y0, ym, y1) = (top + half, top + dh / 2.0, top + dh - half);
                        let segs = [
                            ((x0, y0), (x1, y0)), ((x1, y0), (x1, ym)), ((x1, ym), (x1, y1)), ((x0, y1), (x1, y1)),
                            ((x0, ym), (x0, y1)), ((x0, y0), (x0, ym)), ((x0, ym), (x1, ym)),
                        ];
                        let on = SEGMENTS[*d];
                        if segs.iter().enumerate().any(|(k, (a, b))| on & (1 << k) != 0 && dist(p, *a, *b) <= half) {
                            cover_fg += 1.0;
                            break;
                        }
                    }
                }
            }
            if cover_bg == 0.0 {
                continue;
            }
            let f = cover_fg / cover_bg;
            let mix = |b: u8, f_: u8| (b as f32 * (1.0 - f) + f_ as f32 * f).round() as u8;
            let i = (y * size + x) * 4;
            px[i..i + 4].copy_from_slice(&[mix(br, fr), mix(bg, fg), mix(bb, fb), (cover_bg / 16.0 * 255.0).round() as u8]);
        }
    }
    Image::new_owned(px, size as u32, size as u32)
}
