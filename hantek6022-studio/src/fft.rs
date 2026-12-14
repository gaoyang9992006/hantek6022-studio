//! 频谱分析：Hann 窗 + radix-2 FFT。
//!
//! 只做"看一眼基波与谐波在哪"这件事，不做窗函数选择、不做平均、不做重叠。
//! 幅度按单边谱折算：`A = 2|X[k]| / sum(w)`，再乘码→伏特的比例。

use eframe::egui;
use egui::{Align2, Color32, FontId, Pos2, Rect, Stroke};

/// 参与 FFT 的最大点数（2 的幂，上限 32768）。
///
/// 分辨率 = 采样率 / 点数，所以点数要按实际记录长度取：
/// 8 MSa/s 下 2048 点只有 3.9 kHz 分辨率，1 kHz 方波会整个挤在直流邻 bin 里，
/// 屏上只剩噪声底。取到 32768 点后有 244 Hz 分辨率，基波和低次谐波才看得见。
pub const N_FFT_MAX: usize = 32768;

pub struct Spectrum {
    /// 单边幅度谱，单位 V，下标即 bin
    pub amp: Vec<f32>,
    /// 每个 bin 的频率间隔
    pub df: f64,
    pub peak_hz: f64,
    pub peak_v: f64,
    pub floor_db: f64,
    pub top_db: f64,
}

fn hann(n: usize) -> Vec<f64> {
    (0..n)
        .map(|i| {
            let x = std::f64::consts::TAU * i as f64 / (n - 1).max(1) as f64;
            0.5 - 0.5 * x.cos()
        })
        .collect()
}

/// 原地 radix-2 基 2 FFT，长度必须是 2 的幂
fn fft(re: &mut [f64], im: &mut [f64]) {
    let n = re.len();
    // 位反转置换
    let mut j = 0usize;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j |= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }
    // 蝶形
    let mut len = 2usize;
    while len <= n {
        let ang = -std::f64::consts::TAU / len as f64;
        let (wr, wi) = (ang.cos(), ang.sin());
        let mut i = 0usize;
        while i < n {
            let (mut cur_r, mut cur_i) = (1.0f64, 0.0f64);
            for k in 0..len / 2 {
                let (ar, ai) = (re[i + k], im[i + k]);
                let (br, bi) = (re[i + k + len / 2], im[i + k + len / 2]);
                let (tr, ti) = (br * cur_r - bi * cur_i, br * cur_i + bi * cur_r);
                re[i + k] = ar + tr;
                im[i + k] = ai + ti;
                re[i + k + len / 2] = ar - tr;
                im[i + k + len / 2] = ai - ti;
                let nr = cur_r * wr - cur_i * wi;
                cur_i = cur_r * wi + cur_i * wr;
                cur_r = nr;
            }
            i += len;
        }
        len <<= 1;
    }
}

/// `code`：8 位采样；`full_scale`：当前档位满量程伏特数
pub fn compute(code: &[u8], rate: u32, full_scale: f64) -> Option<Spectrum> {
    if code.len() < 64 {
        return None;
    }
    // 取不超过记录长度的最大 2 的幂
    let mut n = 1usize;
    while n * 2 <= code.len().min(N_FFT_MAX) {
        n *= 2;
    }
    // 取开头 n 个点，去直流
    let seg = &code[..n];
    let mean = seg.iter().map(|&v| v as f64).sum::<f64>() / n as f64;
    let w = hann(n);
    let wsum: f64 = w.iter().sum();
    let mut re: Vec<f64> = seg
        .iter()
        .zip(&w)
        .map(|(&v, &wi)| (v as f64 - mean) * wi)
        .collect();
    let mut im = vec![0.0; n];
    fft(&mut re, &mut im);

    let k_scale = 2.0 / wsum * (full_scale / 255.0);
    let half = n / 2;
    let amp: Vec<f32> = (0..half)
        .map(|k| ((re[k] * re[k] + im[k] * im[k]).sqrt() * k_scale) as f32)
        .collect();

    // 峰值：跳过最低两个 bin（直流残留与 Hann 主瓣泄漏）
    let mut pk = 2usize;
    for k in 2..half {
        if amp[k] > amp[pk] {
            pk = k;
        }
    }
    let df = rate as f64 / n as f64;
    let db = |v: f32| 20.0 * (v.max(1e-9) as f64).log10();
    let top_db = (db(amp[pk]) + 12.0).max(-40.0);
    Some(Spectrum {
        peak_hz: pk as f64 * df,
        peak_v: amp[pk] as f64,
        floor_db: top_db - 80.0,
        top_db,
        df,
        amp,
    })
}

const C1: Color32 = Color32::from_rgb(255, 214, 102);
const C2: Color32 = Color32::from_rgb(102, 214, 255);

/// 在给定矩形里画频谱，`chans` 为 (幅度谱, 颜色) 列表
pub fn draw(
    ui: &mut egui::Ui,
    spectra: &[(Spectrum, Color32)],
    rate: u32,
    height: f32,
    log_x: bool,
) {
    let (resp, painter) = ui.allocate_painter(
        egui::Vec2::new(ui.available_width(), height),
        egui::Sense::hover(),
    );
    let rect = resp.rect;
    painter.rect_filled(rect, egui::CornerRadius::same(2), Color32::from_rgb(16, 18, 22));
    if spectra.is_empty() {
        painter.text(
            rect.center(),
            Align2::CENTER_CENTER,
            "频谱：先采一帧",
            FontId::proportional(13.0),
            Color32::from_gray(120),
        );
        return;
    }
    let label_w = 52.0;
    let plot = Rect::from_min_max(
        Pos2::new(rect.left() + label_w, rect.top() + 16.0),
        Pos2::new(rect.right() - 8.0, rect.bottom() - 14.0),
    );
    // 纵轴范围按所有通道里最强的峰值定，不能只看第一路：
    // 一路空载只有噪声时会把范围压到底，另一路的大信号直接顶出屏幕
    let peak_db = spectra
        .iter()
        .map(|(s, _)| 20.0 * (s.peak_v.max(1e-9) as f64).log10())
        .fold(f64::MIN, f64::max);
    let top_db = (peak_db + 12.0).max(-40.0);
    let floor_db = top_db - 80.0;
    let nyq = rate as f64 / 2.0;
    // 低频段用线性轴会被挤在最左边（1 kHz 在 2 MHz 的轴上只占 0.5 像素），
    // 所以默认对数轴：从第一个 bin 一直到奈奎斯特
    let f_lo = (spectra[0].0.df * 1.5).max(1.0);
    let f_hi = nyq.max(f_lo * 10.0);
    let x_of = |hz: f64| {
        let t = if log_x {
            (hz.max(f_lo) / f_lo).log10() / (f_hi / f_lo).log10()
        } else {
            hz / f_hi
        };
        plot.left() + t.clamp(0.0, 1.0) as f32 * plot.width()
    };
    let f_of_x = |x: f32| {
        let t = ((x - plot.left()) / plot.width()).clamp(0.0, 1.0) as f64;
        if log_x {
            f_lo * (f_hi / f_lo).powf(t)
        } else {
            t * f_hi
        }
    };
    let y_of = |db: f64| {
        let t = ((db - floor_db) / (top_db - floor_db)).clamp(0.0, 1.0) as f32;
        plot.bottom() - t * plot.height()
    };

    // 网格：每 20 dB 一条
    for i in 0..=4 {
        let db = floor_db + (top_db - floor_db) * i as f64 / 4.0;
        let y = y_of(db);
        painter.line_segment(
            [Pos2::new(plot.left(), y), Pos2::new(plot.right(), y)],
            Stroke::new(1.0_f32, Color32::from_rgb(38, 42, 48)),
        );
        painter.text(
            Pos2::new(plot.left() - 4.0, y),
            Align2::RIGHT_CENTER,
            format!("{db:.0}"),
            FontId::monospace(10.0),
            Color32::from_gray(120),
        );
    }
    // 频率刻度：对数轴按十倍频程，线性轴分 8 段
    let mut freq_ticks: Vec<f64> = Vec::new();
    if log_x {
        let mut decade = 10f64.powf(f_lo.log10().ceil());
        let mults = [1.0, 2.0, 5.0];
        while decade < f_hi {
            for m in mults {
                let hz = decade * m;
                if hz >= f_lo && hz <= f_hi {
                    freq_ticks.push(hz);
                }
            }
            decade *= 10.0;
        }
    } else {
        for i in 0..=8 {
            freq_ticks.push(f_hi * i as f64 / 8.0);
        }
    }
    for hz in freq_ticks {
        let x = x_of(hz);
        painter.line_segment(
            [Pos2::new(x, plot.top()), Pos2::new(x, plot.bottom())],
            Stroke::new(1.0_f32, Color32::from_rgb(30, 34, 40)),
        );
        painter.text(
            Pos2::new(x, plot.bottom() + 2.0),
            Align2::CENTER_TOP,
            crate::trigger::fmt_freq(hz),
            FontId::monospace(10.0),
            Color32::from_gray(120),
        );
    }

    // 曲线：每个像素列取该列所有 bin 的最大值，
    // 否则 bin 比像素多得多，连线会在相邻 bin 之间上下折返，整屏糊成一片
    let cols = plot.width().max(1.0) as usize;
    for (spec, col) in spectra {
        let half = spec.amp.len();
        let mut pts = Vec::with_capacity(cols);
        for c in 0..cols {
            let x0 = plot.left() + c as f32;
            let x1 = x0 + 1.0;
            let k0 = ((f_of_x(x0) / spec.df) as usize).min(half - 1);
            let k1 = (((f_of_x(x1) / spec.df) as usize) + 1).clamp(k0 + 1, half);
            let mut mx = 0.0f32;
            for &a in &spec.amp[k0..k1] {
                if a > mx {
                    mx = a;
                }
            }
            let db = 20.0 * (mx.max(1e-9) as f64).log10();
            pts.push(Pos2::new(x0, y_of(db)));
        }
        painter.add(egui::Shape::line(pts, Stroke::new(1.2_f32, *col)));
    }

    // 峰值标注
    let mut text = String::new();
    for (i, (spec, _)) in spectra.iter().enumerate() {
        if i > 0 {
            text.push_str("   ");
        }
        text.push_str(&format!(
            "峰值 {} @ {:.1} mV",
            crate::trigger::fmt_freq(spec.peak_hz),
            spec.peak_v * 1000.0
        ));
    }
    painter.text(
        Pos2::new(plot.left(), rect.top() + 1.0),
        Align2::LEFT_TOP,
        format!(
            "dBV（满量程参考）  分辨率 {}  {text}",
            crate::trigger::fmt_freq(spectra[0].0.df)
        ),
        FontId::monospace(10.0),
        Color32::from_gray(150),
    );
}

/// 给外部用的颜色常量（跟波形颜色保持一致）
pub fn chan_color(i: usize) -> Color32 {
    if i == 0 { C1 } else { C2 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fft_peak_of_sine() {
        // 8 MSa/s 下 1 MHz 正弦，1 kHz 分辨率
        let rate = 8_000_000u32;
        let n = 16384usize;
        let code: Vec<u8> = (0..n)
            .map(|i| {
                let t = i as f64 / rate as f64;
                let v = 2.0 * (std::f64::consts::TAU * 1_000_000.0 * t).sin(); // 2 V 幅度
                let fs = 5.0; // 0.5 V/格 → ±2.5 V
                (((v + fs / 2.0) / fs) * 255.0).clamp(0.0, 255.0) as u8
            })
            .collect();
        let s = compute(&code, rate, 5.0).expect("spectrum");
        assert!((s.peak_hz - 1_000_000.0).abs() < 8000.0, "peak {}", s.peak_hz);
        assert!((s.peak_v - 2.0).abs() < 0.35, "amp {}", s.peak_v);
    }

    #[test]
    fn fft_dc_only_has_no_fake_peak() {
        let code = vec![128u8; 8192];
        let s = compute(&code, 1_000_000, 5.0).unwrap();
        assert!(s.peak_v < 0.05, "peak {}", s.peak_v);
    }
}