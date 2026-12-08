//! Live disk throughput: the operating system's read / write counters of every disk, which
//! the Performance page samples once a second (rates and activity come from the
//! differences between two samples). Needs no admin rights and never touches the disk.
//!
//! * Windows: IOCTL_DISK_PERFORMANCE on \\.\PhysicalDriveN (the counters Task Manager shows)
//! * Linux:   /proc/diskstats
//! * macOS:   the "Statistics" of each IOBlockStorageDriver (ioreg)

use serde_json::{json, Map, Value};
use std::sync::OnceLock;
use std::time::Instant;

/// Milliseconds on a monotonic clock (only differences are meaningful).
#[cfg_attr(windows, allow(dead_code))]
fn now_ms() -> f64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_secs_f64() * 1000.0
}

/// One sample per requested disk: `{id: {r, w, rc, wc, busy, t}}` with bytes read / written,
/// read / write operations, busy time (ms) and the sample time (ms). `ids` are Windows disk
/// numbers, or device names (sda, nvme0n1, disk0) on Linux and macOS. A disk whose counters
/// cannot be read is left out.
pub fn counters(ids: &[String]) -> Value {
    let mut out = Map::new();
    #[cfg(windows)]
    for id in ids {
        let Ok(n) = id.parse::<u32>() else { continue };
        if let Some((r, w, rc, wc, busy, query)) = crate::windisk::io_counters(n) {
            // the driver's own clock (100 ns), so busy and elapsed time match exactly
            out.insert(id.clone(), json!({"r": r, "w": w, "rc": rc, "wc": wc, "busy": busy as f64 / 10_000.0, "t": query as f64 / 10_000.0}));
        }
    }
    #[cfg(target_os = "linux")]
    {
        let t = now_ms();
        let text = std::fs::read_to_string("/proc/diskstats").unwrap_or_default();
        for line in text.lines() {
            let f: Vec<&str> = line.split_whitespace().collect();
            if f.len() < 13 || !ids.iter().any(|i| i == f[2]) {
                continue;
            }
            let n = |i: usize| f[i].parse::<u64>().unwrap_or(0);
            // sectors are always 512 bytes here, whatever the disk's own sector size
            out.insert(f[2].to_string(), json!({"r": n(5) * 512, "w": n(9) * 512, "rc": n(3), "wc": n(7), "busy": n(12), "t": t}));
        }
    }
    #[cfg(target_os = "macos")]
    {
        let t = now_ms();
        for (name, s) in macos_stats() {
            if ids.iter().any(|i| *i == name) {
                let g = |k: &str| s.get(k).copied().unwrap_or(0);
                let busy = (g("Total Time (Read)") + g("Total Time (Write)")) as f64 / 1e6;
                out.insert(name, json!({"r": g("Bytes (Read)"), "w": g("Bytes (Write)"), "rc": g("Operations (Read)"), "wc": g("Operations (Write)"), "busy": busy, "t": t}));
            }
        }
    }
    Value::Object(out)
}

/// `[(bsd name, statistics)]` of every whole disk: ioreg lists each IOBlockStorageDriver with
/// its "Statistics" and, right below it, the IOMedia of the disk with its "BSD Name".
#[cfg(target_os = "macos")]
fn macos_stats() -> Vec<(String, std::collections::HashMap<String, u64>)> {
    let Ok(out) = std::process::Command::new("ioreg").args(["-r", "-c", "IOBlockStorageDriver", "-l", "-w", "0", "-d", "2"]).output() else {
        return Vec::new();
    };
    let text = String::from_utf8_lossy(&out.stdout);
    let mut res = Vec::new();
    let mut pending: Option<std::collections::HashMap<String, u64>> = None;
    for line in text.lines() {
        if let Some(i) = line.find("\"Statistics\" = {") {
            let body = &line[i + 16..];
            let body = body.trim_end().trim_end_matches('}');
            let mut map = std::collections::HashMap::new();
            for pair in body.split(',') {
                if let Some((k, v)) = pair.split_once('=') {
                    if let Ok(v) = v.trim().parse::<u64>() {
                        map.insert(k.trim().trim_matches('"').to_string(), v);
                    }
                }
            }
            pending = Some(map);
        } else if let Some(i) = line.find("\"BSD Name\" = \"") {
            let rest = &line[i + 14..];
            let name = rest.split('"').next().unwrap_or("").to_string();
            if let Some(map) = pending.take() {
                res.push((name, map));
            }
        }
    }
    res
}
