//! Windows: disk health on the drives in File Explorer ("This PC").
//!
//! Per-user shell overrides, no admin rights needed:
//!   HKCU\Software\Classes\Applications\Explorer.exe\Drives\<L>\DefaultIcon   .ico path
//! The icon is our own drive drawing (the system drive carries the Windows logo,
//! removable drives are a USB stick) with the health score in a green / yellow /
//! red circle (bottom right) and a check / ! / x mark (top left). Every letter we touch gets a `DiskGuardian` marker
//! value, so `clear_all` only ever removes our own overrides.

use serde::Deserialize;
use std::path::PathBuf;
use std::ptr::null_mut;
use std::sync::Mutex;

use windows_sys::Win32::Foundation::ERROR_SUCCESS;
use windows_sys::Win32::Storage::FileSystem::GetDriveTypeW;
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteKeyW, RegDeleteTreeW, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW,
    RegSetValueExW, HKEY, HKEY_CURRENT_USER, KEY_ALL_ACCESS, REG_DWORD, REG_OPTION_NON_VOLATILE, REG_SZ,
};
use windows_sys::Win32::UI::Shell::{SHChangeNotify, SHCNE_ASSOCCHANGED, SHCNE_UPDATEITEM, SHCNF_IDLIST, SHCNF_PATHW};

const DRIVES_KEY: &str = r"Software\Classes\Applications\Explorer.exe\Drives";
const MARKER: &str = "DiskGuardian";
/// bump when the badge drawing changes: Explorer caches icons by path
const ICON_VERSION: u32 = 7;
const SIZES: [usize; 10] = [16, 20, 24, 32, 40, 48, 64, 96, 128, 256];
const DRIVE_REMOVABLE: u32 = 2;

#[derive(Deserialize, Clone, PartialEq, Debug)]
pub struct Drive {
    /// "C" (a trailing ':' is accepted)
    pub letter: String,
    /// good | warning | critical
    pub level: String,
    /// health score 0-100 (None: only a level is known)
    pub score: Option<u32>,
    /// disk kind from the collector ("nvme", "ssd", "hdd", "sas", "flash", ...), for the drive picture
    #[serde(default)]
    pub kind: Option<String>,
    /// how the disk is attached ("usb", "sas", "nvme", "sata", ...)
    #[serde(default)]
    pub bus: Option<String>,
}

/// What is currently written, so the three windows sending the same list cost nothing.
static APPLIED: Mutex<Option<Vec<Drive>>> = Mutex::new(None);

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn letter_of(s: &str) -> Option<char> {
    let c = s.trim().chars().next()?.to_ascii_uppercase();
    c.is_ascii_uppercase().then_some(c)
}

// ------------------------------------------------------------------ registry

struct Key(HKEY);

impl Drop for Key {
    fn drop(&mut self) {
        unsafe { RegCloseKey(self.0) };
    }
}

fn create_key(path: &str) -> Option<Key> {
    let mut h: HKEY = null_mut();
    let p = wide(path);
    let rc = unsafe {
        RegCreateKeyExW(HKEY_CURRENT_USER, p.as_ptr(), 0, null_mut(), REG_OPTION_NON_VOLATILE, KEY_ALL_ACCESS,
            null_mut(), &mut h, null_mut())
    };
    (rc == ERROR_SUCCESS).then_some(Key(h))
}

fn open_key(path: &str) -> Option<Key> {
    let mut h: HKEY = null_mut();
    let p = wide(path);
    let rc = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, p.as_ptr(), 0, KEY_ALL_ACCESS, &mut h) };
    (rc == ERROR_SUCCESS).then_some(Key(h))
}

fn set_default_sz(path: &str, value: &str) -> bool {
    let Some(k) = create_key(path) else { return false };
    let v = wide(value);
    unsafe { RegSetValueExW(k.0, null_mut(), 0, REG_SZ, v.as_ptr().cast(), (v.len() * 2) as u32) == ERROR_SUCCESS }
}

fn letter_key(l: char) -> String {
    format!(r"{DRIVES_KEY}\{l}")
}

fn is_ours(l: char) -> bool {
    let Some(k) = open_key(&letter_key(l)) else { return false };
    let name = wide(MARKER);
    unsafe { RegQueryValueExW(k.0, name.as_ptr(), null_mut(), null_mut(), null_mut(), null_mut()) == ERROR_SUCCESS }
}

fn write_letter(l: char, icon: Option<&PathBuf>) {
    let base = letter_key(l);
    let Some(k) = create_key(&base) else { return };
    let one: u32 = 1;
    let name = wide(MARKER);
    unsafe { RegSetValueExW(k.0, name.as_ptr(), 0, REG_DWORD, (&one as *const u32).cast(), 4) };
    // the drive keeps its own name (the first version wrote the score into it)
    delete_subkey(&k, "DefaultLabel");
    match icon {
        Some(p) => {
            set_default_sz(&format!(r"{base}\DefaultIcon"), &p.to_string_lossy());
        }
        None => delete_subkey(&k, "DefaultIcon"),
    }
}

fn delete_subkey(k: &Key, name: &str) {
    let n = wide(name);
    unsafe { RegDeleteTreeW(k.0, n.as_ptr()) };
    unsafe { RegDeleteKeyW(k.0, n.as_ptr()) };
}

fn remove_letter(l: char) {
    if !is_ours(l) {
        return;
    }
    {
        let Some(k) = open_key(&letter_key(l)) else { return };
        delete_subkey(&k, "DefaultLabel");
        delete_subkey(&k, "DefaultIcon");
        let name = wide(MARKER);
        unsafe { RegDeleteValueW(k.0, name.as_ptr()) };
    }
    // the letter key itself only if nothing else (user's own overrides) is left in it
    if let Some(parent) = open_key(DRIVES_KEY) {
        let n = wide(&l.to_string());
        unsafe { RegDeleteKeyW(parent.0, n.as_ptr()) }; // fails when not empty: fine
    }
}

fn notify(letters: &[char]) {
    unsafe {
        for l in letters {
            let root = wide(&format!("{l}:\\"));
            SHChangeNotify(SHCNE_UPDATEITEM as i32, SHCNF_PATHW, root.as_ptr().cast(), null_mut());
        }
        SHChangeNotify(SHCNE_ASSOCCHANGED as i32, SHCNF_IDLIST, null_mut(), null_mut());
    }
}

// ------------------------------------------------------------------ public

/// Write the labels / icons of `drives`, remove ours from letters no longer listed.
pub fn apply(drives: Vec<Drive>) {
    let mut drives: Vec<Drive> = drives.into_iter().filter(|d| letter_of(&d.letter).is_some()).collect();
    drives.sort_by(|a, b| a.letter.cmp(&b.letter));
    drives.dedup_by(|a, b| letter_of(&a.letter) == letter_of(&b.letter));
    let mut applied = APPLIED.lock().unwrap();
    if applied.as_ref() == Some(&drives) {
        return;
    }
    let mut changed = Vec::new();
    let wanted: Vec<char> = drives.iter().filter_map(|d| letter_of(&d.letter)).collect();
    for l in 'A'..='Z' {
        if !wanted.contains(&l) && is_ours(l) {
            remove_letter(l);
            changed.push(l);
        }
    }
    for d in &drives {
        let l = letter_of(&d.letter).unwrap();
        let old = applied.as_ref().and_then(|a| a.iter().find(|x| letter_of(&x.letter) == Some(l)));
        if old == Some(d) {
            continue;
        }
        let icon = icon_for(l, d);
        write_letter(l, icon.as_ref());
        changed.push(l);
    }
    *applied = Some(drives);
    if !changed.is_empty() {
        notify(&changed);
    }
}

/// Remove every override we wrote (setting turned off, app quitting, uninstall).
pub fn clear_all() {
    let mut changed = Vec::new();
    for l in 'A'..='Z' {
        if is_ours(l) {
            remove_letter(l);
            changed.push(l);
        }
    }
    *APPLIED.lock().unwrap() = None;
    if !changed.is_empty() {
        notify(&changed);
    }
}

// ------------------------------------------------------------------ icons

fn icon_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    base.join("DiskGuardian").join("explorer")
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    /// the drive Windows runs from: drive with the Windows logo
    System,
    Fixed,
    /// USB stick
    Removable,
    /// a whole disk in a USB enclosure (portable hard disk or SSD)
    External,
    /// enterprise SAS drive
    Sas,
}

fn drive_kind(l: char, d: &Drive) -> Kind {
    if std::env::var("SystemDrive").ok().and_then(|s| letter_of(&s)) == Some(l) {
        return Kind::System;
    }
    let root = wide(&format!("{l}:\\"));
    let is = |v: &Option<String>, want: &str| v.as_deref().is_some_and(|x| x.eq_ignore_ascii_case(want));
    if unsafe { GetDriveTypeW(root.as_ptr()) } == DRIVE_REMOVABLE || is(&d.kind, "flash") {
        Kind::Removable
    } else if is(&d.bus, "usb") {
        Kind::External
    } else if is(&d.kind, "sas") || is(&d.bus, "sas") {
        Kind::Sas
    } else {
        Kind::Fixed
    }
}

fn icon_for(l: char, d: &Drive) -> Option<PathBuf> {
    let (level, score) = (d.level.as_str(), d.score);
    let color = match level {
        "good" => VOLT,
        "warning" => [0xff, 0xb7, 0x2b],
        "critical" => [0xff, 0x4d, 0x5e],
        _ => return None,
    };
    let kind = drive_kind(l, d);
    let base = match kind {
        Kind::System => "system",
        Kind::Fixed => "fixed",
        Kind::Removable => "removable",
        Kind::External => "external",
        Kind::Sas => "sas",
    };
    let path = icon_dir().join(format!("v{ICON_VERSION}-{base}-{level}-{}.ico", score.map(|n| n.min(100).to_string()).unwrap_or_else(|| "x".into())));
    if path.exists() {
        return Some(path);
    }
    let images: Vec<(usize, Vec<u8>)> = SIZES.iter().map(|&s| {
        let mut px = vec![0u8; s * s * 4];
        draw_drive(&mut px, s, kind);
        draw_badges(&mut px, s, color, level, score);
        (s, px)
    }).collect();
    std::fs::create_dir_all(icon_dir()).ok()?;
    // icons of older drawing versions are no longer referenced
    let prefix = format!("v{ICON_VERSION}-");
    for e in std::fs::read_dir(icon_dir()).into_iter().flatten().flatten() {
        if !e.file_name().to_string_lossy().starts_with(&prefix) {
            let _ = std::fs::remove_file(e.path());
        }
    }
    std::fs::write(&path, ico_bytes(&images)).ok()?;
    Some(path)
}

// ------------------------------------------------------------------ drive drawing
// Coordinates are fractions of the icon size; the bottom right stays free for the score badge.

/// Signed distance to a rounded rectangle (pixels).
fn rrect_dist(fx: f32, fy: f32, (x0, y0, x1, y1): (f32, f32, f32, f32), r: f32) -> f32 {
    let (cx, cy) = ((x0 + x1) / 2.0, (y0 + y1) / 2.0);
    let qx = (fx - cx).abs() - ((x1 - x0) / 2.0 - r);
    let qy = (fy - cy).abs() - ((y1 - y0) / 2.0 - r);
    (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt() + qx.max(qy).min(0.0) - r
}

fn mix(a: [u8; 3], b: [u8; 3], t: f32) -> [u8; 3] {
    let t = t.clamp(0.0, 1.0);
    [0, 1, 2].map(|i| (a[i] as f32 + (b[i] as f32 - a[i] as f32) * t).round() as u8)
}

/// Rounded rectangle (fractions of `size`) with a vertical gradient `top` -> `bottom`.
/// `blur` > 0 gives a soft edge (shadows).
#[allow(clippy::too_many_arguments)]
fn rrect(px: &mut [u8], size: usize, rect: (f32, f32, f32, f32), r: f32, top: [u8; 3], bottom: [u8; 3], alpha: f32, blur: f32) {
    let s = size as f32;
    let rect = (rect.0 * s, rect.1 * s, rect.2 * s, rect.3 * s);
    let r = (r * s).min((rect.2 - rect.0) / 2.0).min((rect.3 - rect.1) / 2.0);
    let blur = blur * s;
    let reach = blur + 1.0;
    let x0 = (rect.0 - reach).floor().max(0.0) as usize;
    let y0 = (rect.1 - reach).floor().max(0.0) as usize;
    let x1 = ((rect.2 + reach).ceil() as usize).min(size);
    let y1 = ((rect.3 + reach).ceil() as usize).min(size);
    for y in y0..y1 {
        for x in x0..x1 {
            let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
            let d = rrect_dist(fx, fy, rect, r);
            let cov = if blur > 0.0 { ((blur - d) / (2.0 * blur)).clamp(0.0, 1.0) } else { (0.5 - d).clamp(0.0, 1.0) };
            let c = mix(top, bottom, (fy - rect.1) / (rect.3 - rect.1));
            blend(px, (y * size + x) * 4, c, cov * alpha);
        }
    }
}

fn dot(px: &mut [u8], size: usize, (cx, cy): Pt, r: f32, color: [u8; 3], alpha: f32) {
    let s = size as f32;
    let r = r * s;
    rrect(px, size, (cx - r / s, cy - r / s, cx + r / s, cy + r / s), r / s, color, color, alpha, 0.0);
}

// the app's palette (Lime theme)
const INK: [u8; 3] = [0x0e, 0x0e, 0x10];
const GRAPHITE_TOP: [u8; 3] = [0x3a, 0x3b, 0x41];
const GRAPHITE_BOTTOM: [u8; 3] = [0x17, 0x17, 0x1a];
const VOLT: [u8; 3] = [0xd4, 0xf2, 0x5a];

fn draw_drive(px: &mut [u8], size: usize, kind: Kind) {
    let small = size <= 20;
    let s = size as f32;
    match kind {
        Kind::Removable => {
            // USB stick lying on its side, connector to the right
            rrect(px, size, (0.09, 0.42, 0.92, 0.76), 0.08, [0, 0, 0], [0, 0, 0], 0.28, 0.03);
            rrect(px, size, (0.62, 0.40, 0.94, 0.64), 0.03, [0xe8, 0xea, 0xee], [0xa9, 0xae, 0xb6], 1.0, 0.0);
            if !small {
                rrect(px, size, (0.72, 0.465, 0.79, 0.51), 0.008, INK, INK, 0.75, 0.0);
                rrect(px, size, (0.83, 0.465, 0.90, 0.51), 0.008, INK, INK, 0.75, 0.0);
            }
            rrect(px, size, (0.055, 0.325, 0.685, 0.715), 0.105, [255, 255, 255], [255, 255, 255], 0.14, 0.0);
            rrect(px, size, (0.06, 0.33, 0.68, 0.71), 0.10, GRAPHITE_TOP, GRAPHITE_BOTTOM, 1.0, 0.0);
            if !small {
                rrect(px, size, (0.10, 0.345, 0.64, 0.36), 0.01, [255, 255, 255], [255, 255, 255], 0.16, 0.0);
            }
            dot(px, size, (0.17, 0.52), if small { 0.045 } else { 0.03 }, VOLT, 1.0);
            if !small {
                dot(px, size, (0.17, 0.52), 0.065, VOLT, 0.22);
            }
        }
        Kind::External => {
            // portable drive: a rounded box with its USB cable leaving at the top right
            rrect(px, size, (0.12, 0.26, 0.74, 0.88), 0.14, [0, 0, 0], [0, 0, 0], 0.28, 0.035);
            let cable: Vec<Pt> = [(0.70, 0.36), (0.80, 0.36), (0.84, 0.30), (0.84, 0.22)].iter().map(|&(x, y)| (x * s, y * s)).collect();
            let mut segs = Vec::new();
            polyline(&mut segs, &cable);
            strokes(px, size, &segs, (s * 0.04).max(1.5), [0x5a, 0x5c, 0x63]);
            rrect(px, size, (0.79, 0.08, 0.89, 0.22), 0.02, [0xe8, 0xea, 0xee], [0xa9, 0xae, 0xb6], 1.0, 0.0);
            rrect(px, size, (0.095, 0.195, 0.725, 0.825), 0.165, [255, 255, 255], [255, 255, 255], 0.14, 0.0);
            rrect(px, size, (0.10, 0.20, 0.72, 0.82), 0.16, GRAPHITE_TOP, GRAPHITE_BOTTOM, 1.0, 0.0);
            if !small {
                rrect(px, size, (0.17, 0.215, 0.65, 0.23), 0.01, [255, 255, 255], [255, 255, 255], 0.18, 0.0);
                // recessed band across the front with the light and the pulse line
                rrect(px, size, (0.16, 0.44, 0.66, 0.56), 0.05, INK, INK, 1.0, 0.0);
                dot(px, size, (0.225, 0.50), 0.028, VOLT, 1.0);
                dot(px, size, (0.225, 0.50), 0.06, VOLT, 0.22);
                let pts: Vec<Pt> = [(0.29, 0.50), (0.34, 0.50), (0.37, 0.465), (0.405, 0.535), (0.435, 0.485), (0.455, 0.50), (0.52, 0.50)]
                    .iter().map(|&(x, y)| (x * s, y * s)).collect();
                let mut segs = Vec::new();
                polyline(&mut segs, &pts);
                strokes(px, size, &segs, (s * 0.02).max(1.2), VOLT);
            } else {
                dot(px, size, (0.25, 0.50), 0.05, VOLT, 1.0);
            }
        }
        Kind::Sas => {
            // enterprise drive in its hot-swap caddy: a vented handle on the left, the drive behind it
            rrect(px, size, (0.07, 0.36, 0.93, 0.82), 0.08, [0, 0, 0], [0, 0, 0], 0.30, 0.035);
            rrect(px, size, (0.055, 0.245, 0.945, 0.765), 0.085, [255, 255, 255], [255, 255, 255], 0.14, 0.0);
            rrect(px, size, (0.06, 0.25, 0.94, 0.76), 0.08, GRAPHITE_TOP, GRAPHITE_BOTTOM, 1.0, 0.0);
            rrect(px, size, (0.06, 0.25, 0.40, 0.76), 0.08, [0x24, 0x25, 0x29], INK, 1.0, 0.0);
            if !small {
                rrect(px, size, (0.42, 0.265, 0.91, 0.28), 0.01, [255, 255, 255], [255, 255, 255], 0.18, 0.0);
                // vents on the handle
                for i in 0..4 {
                    let y = 0.33 + i as f32 * 0.075;
                    rrect(px, size, (0.12, y, 0.34, y + 0.03), 0.015, [0x4a, 0x4c, 0x53], [0x4a, 0x4c, 0x53], 1.0, 0.0);
                }
                // latch line between handle and drive
                rrect(px, size, (0.395, 0.29, 0.41, 0.72), 0.005, VOLT, VOLT, 0.85, 0.0);
                // status window high on the drive, clear of the score badge
                rrect(px, size, (0.46, 0.32, 0.89, 0.46), 0.05, INK, INK, 1.0, 0.0);
                dot(px, size, (0.52, 0.39), 0.028, VOLT, 1.0);
                dot(px, size, (0.52, 0.39), 0.06, VOLT, 0.22);
                let pts: Vec<Pt> = [(0.58, 0.39), (0.63, 0.39), (0.66, 0.355), (0.695, 0.425), (0.725, 0.375), (0.745, 0.39), (0.84, 0.39)]
                    .iter().map(|&(x, y)| (x * s, y * s)).collect();
                let mut segs = Vec::new();
                polyline(&mut segs, &pts);
                strokes(px, size, &segs, (s * 0.02).max(1.2), VOLT);
            } else {
                dot(px, size, (0.23, 0.50), 0.05, VOLT, 1.0);
            }
        }
        Kind::System | Kind::Fixed => {
            // soft shadow, graphite body with a light top edge, ink front panel with
            // the activity light and the app's pulse line
            rrect(px, size, (0.07, 0.36, 0.93, 0.82), 0.10, [0, 0, 0], [0, 0, 0], 0.30, 0.035);
            // faint light outline: keeps the dark body apart from a dark Explorer background
            rrect(px, size, (0.055, 0.245, 0.945, 0.765), 0.125, [255, 255, 255], [255, 255, 255], 0.14, 0.0);
            rrect(px, size, (0.06, 0.25, 0.94, 0.76), 0.12, GRAPHITE_TOP, GRAPHITE_BOTTOM, 1.0, 0.0);
            if !small {
                rrect(px, size, (0.11, 0.265, 0.89, 0.28), 0.01, [255, 255, 255], [255, 255, 255], 0.18, 0.0);
            }
            rrect(px, size, (0.12, 0.54, 0.88, 0.69), 0.05, INK, INK, 1.0, 0.0);
            dot(px, size, (0.19, 0.615), if small { 0.045 } else { 0.03 }, VOLT, 1.0);
            if !small {
                dot(px, size, (0.19, 0.615), 0.065, VOLT, 0.22); // glow
                // heartbeat on the front panel, left of where the score badge sits
                let pts: Vec<Pt> = [(0.26, 0.615), (0.33, 0.615), (0.365, 0.575), (0.405, 0.66), (0.44, 0.595), (0.465, 0.615), (0.55, 0.615)]
                    .iter()
                    .map(|&(x, y)| (x * s, y * s))
                    .collect();
                let mut segs = Vec::new();
                polyline(&mut segs, &pts);
                strokes(px, size, &segs, (s * 0.022).max(1.2), VOLT);
            }
            if kind == Kind::System {
                // the Windows logo, in the theme's lime, whole and in clear space on the body
                let (x, y, w, gap) = (0.14, 0.32, 0.17, if small { 0.03 } else { 0.016 });
                let h = (w - gap) / 2.0;
                for (i, j) in [(0.0, 0.0), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0)] {
                    let x0 = x + i * (h + gap);
                    let y0 = y + j * (h + gap);
                    rrect(px, size, (x0, y0, x0 + h, y0 + h), 0.01, VOLT, VOLT, 1.0, 0.0);
                }
            }
        }
    }
}

fn seg_dist(px: f32, py: f32, (ax, ay): (f32, f32), (bx, by): (f32, f32)) -> f32 {
    let (dx, dy) = (bx - ax, by - ay);
    let len2 = dx * dx + dy * dy;
    let t = if len2 > 0.0 { (((px - ax) * dx + (py - ay) * dy) / len2).clamp(0.0, 1.0) } else { 0.0 };
    ((px - ax - t * dx).powi(2) + (py - ay - t * dy).powi(2)).sqrt()
}

/// Paint `src` (straight alpha, coverage `a`) over pixel `i`.
fn blend(px: &mut [u8], i: usize, src: [u8; 3], a: f32) {
    if a <= 0.0 {
        return;
    }
    let a = a.min(1.0);
    let da = px[i + 3] as f32 / 255.0;
    let oa = a + da * (1.0 - a);
    for c in 0..3 {
        let v = (src[c] as f32 * a + px[i + c] as f32 * da * (1.0 - a)) / oa;
        px[i + c] = v.round() as u8;
    }
    px[i + 3] = (oa * 255.0).round() as u8;
}

type Pt = (f32, f32);
type Seg = (Pt, Pt);

/// Anti-aliased round-capped strokes.
fn strokes(px: &mut [u8], size: usize, segs: &[Seg], width: f32, color: [u8; 3]) {
    if segs.is_empty() {
        return;
    }
    let pad = width / 2.0 + 1.0;
    let (mut xmin, mut ymin, mut xmax, mut ymax) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    for &(a, b) in segs {
        for p in [a, b] {
            xmin = xmin.min(p.0);
            xmax = xmax.max(p.0);
            ymin = ymin.min(p.1);
            ymax = ymax.max(p.1);
        }
    }
    let x0 = (xmin - pad).floor().max(0.0) as usize;
    let y0 = (ymin - pad).floor().max(0.0) as usize;
    let x1 = ((xmax + pad).ceil() as usize).min(size);
    let y1 = ((ymax + pad).ceil() as usize).min(size);
    for y in y0..y1 {
        for x in x0..x1 {
            let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
            let d = segs.iter().map(|&(a, b)| seg_dist(fx, fy, a, b)).fold(f32::MAX, f32::min);
            blend(px, (y * size + x) * 4, color, (width / 2.0 + 0.5 - d).clamp(0.0, 1.0));
        }
    }
}

fn polyline(out: &mut Vec<Seg>, pts: &[Pt]) {
    out.extend(pts.windows(2).map(|w| (w[0], w[1])));
}

/// Elliptic arc, angles in degrees (0 = right, 90 = down).
fn arc(cx: f32, cy: f32, rx: f32, ry: f32, from: f32, to: f32) -> Vec<Pt> {
    let n = (((to - from).abs() / 10.0).ceil() as usize).max(2);
    (0..=n)
        .map(|i| {
            let t = (from + (to - from) * i as f32 / n as f32).to_radians();
            (cx + rx * t.cos(), cy + ry * t.sin())
        })
        .collect()
}

fn bezier(p0: Pt, c: Pt, p1: Pt) -> Vec<Pt> {
    (0..=14)
        .map(|i| {
            let t = i as f32 / 14.0;
            let u = 1.0 - t;
            (u * u * p0.0 + 2.0 * u * t * c.0 + t * t * p1.0, u * u * p0.1 + 2.0 * u * t * c.1 + t * t * p1.1)
        })
        .collect()
}

/// Stroke font: digit `d` in a 4 x 6 box (y down).
fn digit(d: u32) -> Vec<Seg> {
    let mut s = Vec::new();
    match d {
        0 => polyline(&mut s, &arc(2.0, 3.0, 1.75, 3.0, 0.0, 360.0)),
        1 => polyline(&mut s, &[(0.9, 1.2), (2.4, 0.0), (2.4, 6.0)]),
        2 => {
            let mut p = arc(2.0, 1.75, 1.75, 1.75, -180.0, 35.0);
            p.extend([(0.25, 6.0), (3.85, 6.0)]);
            polyline(&mut s, &p);
        }
        3 => {
            polyline(&mut s, &arc(2.0, 1.5, 1.6, 1.5, -165.0, 90.0));
            polyline(&mut s, &arc(2.0, 4.4, 1.75, 1.6, -90.0, 165.0));
        }
        4 => polyline(&mut s, &[(2.9, 6.0), (2.9, 0.0), (0.2, 4.2), (3.9, 4.2)]),
        5 => {
            let mut p = vec![(3.6, 0.0), (0.7, 0.0), (0.45, 2.75)];
            p.extend(arc(2.0, 4.1, 1.8, 1.9, -130.0, 150.0));
            polyline(&mut s, &p);
        }
        6 => {
            polyline(&mut s, &arc(2.0, 4.15, 1.75, 1.85, 0.0, 360.0));
            polyline(&mut s, &bezier((3.2, 0.2), (0.25, 0.6), (0.25, 4.15)));
        }
        7 => polyline(&mut s, &[(0.2, 0.0), (3.8, 0.0), (1.4, 6.0)]),
        8 => {
            polyline(&mut s, &arc(2.0, 1.45, 1.45, 1.45, 0.0, 360.0));
            polyline(&mut s, &arc(2.0, 4.4, 1.75, 1.6, 0.0, 360.0));
        }
        _ => {
            polyline(&mut s, &arc(2.0, 1.85, 1.75, 1.85, 0.0, 360.0));
            polyline(&mut s, &bezier((3.75, 1.85), (3.75, 5.4), (0.8, 5.8)));
        }
    }
    s
}

/// Number centered at `c`, fitted into a `w` x `h` box.
fn number(px: &mut [u8], size: usize, n: u32, c: Pt, w: f32, h: f32, color: [u8; 3]) {
    let text = n.to_string();
    const GAP: f32 = 1.2; // between digits, font units
    const STROKE: f32 = 1.0; // font units
    let count = text.len() as f32;
    let total_w = count * 4.0 + (count - 1.0) * GAP + STROKE;
    let k = (w / total_w).min(h / (6.0 + STROKE));
    let ox = c.0 - total_w * k / 2.0 + STROKE * k / 2.0;
    let oy = c.1 - 3.0 * k;
    let mut segs = Vec::new();
    for (i, ch) in text.chars().enumerate() {
        let dx = ox + i as f32 * (4.0 + GAP) * k;
        segs.extend(
            digit(ch.to_digit(10).unwrap_or(0))
                .into_iter()
                .map(|((ax, ay), (bx, by))| ((dx + ax * k, oy + ay * k), (dx + bx * k, oy + by * k))),
        );
    }
    strokes(px, size, &segs, STROKE * k, color);
}

/// A pill (rounded both ends) centered at `c`, `w` x `h` pixels, with an ink outline.
fn pill(px: &mut [u8], size: usize, c: Pt, w: f32, h: f32, ring: f32, color: [u8; 3]) {
    let s = size as f32;
    let rect = |pad: f32| ((c.0 - w / 2.0 - pad) / s, (c.1 - h / 2.0 - pad) / s, (c.0 + w / 2.0 + pad) / s, (c.1 + h / 2.0 + pad) / s);
    rrect(px, size, rect(ring), (h / 2.0 + ring) / s, INK, INK, 1.0, 0.0);
    rrect(px, size, rect(0.0), h / 2.0 / s, color, color, 1.0, 0.0);
}

/// The health score on a pill colored by the level, at the bottom right: lime when healthy,
/// amber for a warning, red when critical (the same colors as the app).
fn draw_badges(px: &mut [u8], size: usize, color: [u8; 3], level: &str, score: Option<u32>) {
    let s = size as f32;
    let ring = (s / 40.0).max(1.0);
    let text = if level == "critical" { [255, 255, 255] } else { INK };

    if size < 32 {
        // too small for digits: a colored dot is the status
        let r = if size <= 16 { 4.0 } else { s * 0.21 };
        pill(px, size, (s - r - ring, s - r - ring), 2.0 * r, 2.0 * r, ring, color);
        return;
    }
    let h = s * 0.40;
    let wide = matches!(score, Some(n) if n >= 100);
    let w = if wide { h * 1.42 } else { h };
    let c = (s - w / 2.0 - ring, s - h / 2.0 - ring);
    pill(px, size, c, w, h, ring, color);
    match score {
        Some(n) => {
            let n = n.min(100);
            number(px, size, n, c, if wide { w * 0.70 } else { w * 0.62 }, h * 0.50, text);
        }
        None => {
            let segs = [((c.0, c.1 - h * 0.24), (c.0, c.1 + h * 0.06)), ((c.0, c.1 + h * 0.24), (c.0, c.1 + h * 0.24))];
            strokes(px, size, &segs, h * 0.13, text);
        }
    }
}

/// .ico with uncompressed 32-bit images (RGBA top-down in).
fn ico_bytes(images: &[(usize, Vec<u8>)]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&[0, 0, 1, 0]);
    out.extend_from_slice(&(images.len() as u16).to_le_bytes());
    let mut data = Vec::new();
    let mut offset = 6 + 16 * images.len();
    for (s, px) in images {
        let mask_row = s.div_ceil(32) * 4;
        let mut img = Vec::with_capacity(40 + s * s * 4 + mask_row * s);
        img.extend_from_slice(&40u32.to_le_bytes());
        img.extend_from_slice(&(*s as i32).to_le_bytes());
        img.extend_from_slice(&((*s * 2) as i32).to_le_bytes());
        img.extend_from_slice(&1u16.to_le_bytes());
        img.extend_from_slice(&32u16.to_le_bytes());
        img.extend_from_slice(&[0; 24]); // compression .. clr_important
        for y in (0..*s).rev() {
            for x in 0..*s {
                let i = (y * s + x) * 4;
                img.extend_from_slice(&[px[i + 2], px[i + 1], px[i], px[i + 3]]);
            }
        }
        img.resize(img.len() + mask_row * s, 0);

        let dim = if *s >= 256 { 0 } else { *s as u8 };
        out.extend_from_slice(&[dim, dim, 0, 0]);
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&32u16.to_le_bytes());
        out.extend_from_slice(&(img.len() as u32).to_le_bytes());
        out.extend_from_slice(&(offset as u32).to_le_bytes());
        offset += img.len();
        data.extend_from_slice(&img);
    }
    out.extend_from_slice(&data);
    out
}
