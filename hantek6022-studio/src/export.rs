//! 导出：CSV（逐样点）与 VCD（跳变沿，给 gtkwave / PulseView 看）。

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

pub fn default_dir() -> PathBuf {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let d = dir.join("captures");
            if fs::create_dir_all(&d).is_ok() {
                return d;
            }
        }
    }
    let d = PathBuf::from("captures");
    let _ = fs::create_dir_all(&d);
    d
}

pub fn stamp() -> String {
    // 不引 chrono，用系统时间凑一个够用的时间戳
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    format!("{now}")
}

fn path(dir: &Path, ext: &str) -> PathBuf {
    dir.join(format!("la-{}.{}", stamp(), ext))
}

pub fn write_csv(
    dir: &Path,
    samples: &[u16],
    rate: u32,
    lanes: usize,
) -> std::io::Result<PathBuf> {
    let p = path(dir, "csv");
    let mut s = String::with_capacity(samples.len() * (8 + lanes * 2));
    s.push_str("t_s");
    for l in 0..lanes {
        let _ = write!(s, ",D{l}");
    }
    s.push('\n');
    for (i, v) in samples.iter().enumerate() {
        let _ = write!(s, "{:.9}", i as f64 / rate as f64);
        for l in 0..lanes {
            let bit = 1u16 << l;
            s.push_str(if v & bit != 0 { ",1" } else { ",0" });
        }
        s.push('\n');
    }
    fs::write(&p, s)?;
    Ok(p)
}

pub fn write_vcd(
    dir: &Path,
    samples: &[u16],
    rate: u32,
    lanes: usize,
) -> std::io::Result<PathBuf> {
    let p = path(dir, "vcd");
    // 每个样点 = 1/rate 秒；用 fs 为时基，1 tick 尽量接近样点间隔
    let (timescale, ticks_per_sample) = match rate {
        rate if rate >= 1_000_000_000 => ("1fs", 1_000_000_000_000.0 / rate as f64),
        rate if rate >= 1_000_000 => ("1ps", 1_000_000_000.0 / rate as f64),
        rate if rate >= 1_000 => ("1ns", 1_000_000.0 / rate as f64),
        _ => ("1us", 1_000.0 / rate as f64),
    };
    let mut s = String::with_capacity(4096 + samples.len());
    s.push_str("$date today $end\n$version Hantek6022 LA (rust) $end\n");
    let _ = writeln!(s, "$timescale {timescale} $end");
    s.push_str("$scope module la $end\n");
    let names: Vec<String> = (0..lanes).map(|l| format!("D{l}")).collect();
    for (l, n) in names.iter().enumerate() {
        let _ = writeln!(s, "$var wire 1 {} {n} $end", id_char(l));
    }
    s.push_str("$upscope $end\n$enddefinitions $end\n");
    // 初始状态
    let _ = writeln!(s, "#0");
    for l in 0..lanes {
        let bit = 1u16 << l;
        let v = if samples.first().map(|s| s & bit != 0).unwrap_or(false) { 1 } else { 0 };
        let _ = writeln!(s, "{v}{}", id_char(l));
    }
    // 只在跳变时写
    let mut prev: Vec<bool> = (0..lanes)
        .map(|l| {
            let bit = 1u16 << l;
            samples.first().map(|s| s & bit != 0).unwrap_or(false)
        })
        .collect();
    for (i, smp) in samples.iter().enumerate().skip(1) {
        let tick = (i as f64 * ticks_per_sample).round() as u64;
        let mut wrote_any = false;
        for l in 0..lanes {
            let bit = 1u16 << l;
            let cur = smp & bit != 0;
            if cur != prev[l] {
                if !wrote_any {
                    let _ = writeln!(s, "#{tick}");
                    wrote_any = true;
                }
                let _ = writeln!(s, "{}{}", if cur { 1 } else { 0 }, id_char(l));
                prev[l] = cur;
            }
        }
    }
    fs::write(&p, s)?;
    Ok(p)
}

fn id_char(i: usize) -> char {
    // VCD 标识符：可打印 ASCII 33..126
    char::from_u32(33 + (i as u32 % 93)).unwrap_or('a')
}
#[cfg(test)]
mod tests {
    use super::*;

    /// 1 kHz 方波，占空比 1/4，16 位模式只有 D0 有信号
    fn square(n: usize, period: usize) -> Vec<u16> {
        (0..n)
            .map(|i| if i % period < period / 4 { 1u16 } else { 0 })
            .collect()
    }

    #[test]
    fn csv_shape() {
        let dir = std::env::temp_dir().join("hantek6022_csv_test");
        std::fs::create_dir_all(&dir).unwrap();
        let s = square(1000, 100);
        let p = write_csv(&dir, &s, 1_000_000, 16).unwrap();
        let txt = std::fs::read_to_string(&p).unwrap();
        let lines: Vec<&str> = txt.lines().collect();
        assert_eq!(lines.len(), 1001); // 表头 + 1000 行
        assert!(lines[0].starts_with("t_s,D0,D1"));
        assert_eq!(lines[0].split(',').count(), 17);
        assert_eq!(lines[1].split(',').count(), 17);
        let _ = std::fs::remove_file(p);
    }

    #[test]
    fn vcd_only_writes_edges() {
        let dir = std::env::temp_dir().join("hantek6022_vcd_test");
        std::fs::create_dir_all(&dir).unwrap();
        let s = square(2000, 100);
        let expect_edges = s.windows(2).filter(|w| w[0] != w[1]).count();
        let p = write_vcd(&dir, &s, 1_000_000, 4).unwrap();
        let txt = std::fs::read_to_string(&p).unwrap();
        assert!(txt.contains("$timescale 1ps $end"));
        assert!(txt.contains("$var wire 1"));
        let changes = txt
            .lines()
            .filter(|l| l.len() == 2 && (l.starts_with('0') || l.starts_with('1')))
            .count();
        // 初始 4 个 + D0 的跳变次数
        assert_eq!(changes, 4 + expect_edges);
        let _ = std::fs::remove_file(p);
    }

    #[test]
    fn trigger_and_measure() {
        let s = square(10_000, 1000);
        let t = super::super::trigger::Trig::default();
        let (ch, idx) = t.find(&s, 4).expect("应能找到上升沿");
        assert_eq!(ch, 0);
        assert_eq!(idx, 1000);
        let st = super::super::trigger::measure(&s, 0, 1_000_000);
        assert_eq!(st.edges, 19); // 10 个下跳 + 9 个上跳
        assert!((st.freq - 1000.0).abs() < 10.0, "freq={}", st.freq);
        assert!((st.high_pct - 25.0).abs() < 0.5);
    }
}
/// 示波器帧导出：时间 + 两路电压
pub fn write_scope_csv(
    dir: &Path,
    ch1: &[u8],
    ch2: &[u8],
    rate: u32,
    vdiv: [usize; 2],
) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let p = dir.join(format!("scope-{}.csv", stamp()));
    let mut s = String::with_capacity(ch1.len() * 32);
    s.push_str("time_s,ch1_v,ch2_v\n");
    for i in 0..ch1.len() {
        let t = i as f64 / rate as f64;
        let v1 = crate::scope::code_to_volt(ch1[i], vdiv[0]);
        let v2 = crate::scope::code_to_volt(ch2[i], vdiv[1]);
        s.push_str(&format!("{t:.9},{v1:.4},{v2:.4}\n"));
    }
    std::fs::write(&p, s)?;
    Ok(p)
}