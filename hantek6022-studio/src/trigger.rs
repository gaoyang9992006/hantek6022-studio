//! 触发与测量。
//!
//! 触发是"软件触发"：先把一整帧采回来，再在缓冲区里找到满足条件的那一次边沿，
//! 用它作为时间零点。硬件上 fx2lafw 只有自由运行模式，没有可编程触发单元，
//! 所以对齐靠主机侧裁窗，这一点和 Python 版一致。

/// 触发条件
#[derive(Clone, Debug)]
pub struct Trig {
    /// None = 自动（取第一个有跳变的通道）
    pub ch: Option<u8>,
    pub rising: bool,
    /// 预触发比例 0~1，触发点落在窗口的这个位置
    pub pre: f64,
    /// 滤毛刺：跳变后电平至少要维持这么多个样点才算数
    pub glitch: usize,
    pub enabled: bool,
}

impl Default for Trig {
    fn default() -> Self {
        Self {
            ch: None,
            rising: true,
            pre: 0.5,
            glitch: 1,
            enabled: true,
        }
    }
}

impl Trig {
    /// 返回值：(命中的通道, 触发点在缓冲里的索引)
    pub fn find(&self, samples: &[u16], lanes: usize) -> Option<(usize, usize)> {
        if !self.enabled || samples.len() < 4 {
            return None;
        }
        let cands: Vec<usize> = match self.ch {
            Some(c) => vec![c as usize],
            None => (0..lanes).collect(),
        };
        for lane in cands {
            let bit = 1u16 << lane;
            let mut prev = samples[0] & bit != 0;
            for i in 1..samples.len() {
                let cur = samples[i] & bit != 0;
                if cur != prev {
                    let ok_dir = if self.rising { cur } else { !cur };
                    if ok_dir && holds(samples, i, cur, bit, self.glitch) {
                        return Some((lane, i));
                    }
                    prev = cur;
                }
            }
        }
        None
    }
}

/// i 起电平 hi 是否连续维持 need 个样点（到缓冲末尾就算成立）
fn holds(samples: &[u16], i: usize, hi: bool, bit: u16, need: usize) -> bool {
    let end = (i + need.max(1)).min(samples.len());
    for s in &samples[i..end] {
        if (*s & bit != 0) != hi {
            return false;
        }
    }
    true
}

/// 单通道统计
#[derive(Clone, Copy, Debug, Default)]
pub struct ChanStat {
    pub edges: usize,
    pub high_pct: f64,
    /// 平均频率（Hz），边沿少于 2 个时为 0
    pub freq: f64,
    pub period_s: f64,
}

pub fn measure(samples: &[u16], lane: usize, rate: u32) -> ChanStat {
    let mut st = ChanStat::default();
    if samples.len() < 2 {
        return st;
    }
    let bit = 1u16 << lane;
    let mut prev = samples[0] & bit != 0;
    if prev {
        st.high_pct += 1.0;
    }
    let mut last_edge: Option<usize> = None;
    let mut first_edge: Option<usize> = None;
    for (i, s) in samples.iter().enumerate().skip(1) {
        let cur = s & bit != 0;
        if cur {
            st.high_pct += 1.0;
        }
        if cur != prev {
            st.edges += 1;
            if first_edge.is_none() {
                first_edge = Some(i);
            }
            last_edge = Some(i);
            prev = cur;
        }
    }
    st.high_pct = st.high_pct * 100.0 / samples.len() as f64;
    if let (Some(a), Some(b)) = (first_edge, last_edge) {
        if st.edges >= 2 && b > a {
            // 首末边沿之间共有 (edges-1) 个半周期，拼成整周期更准
            let half = (b - a) as f64 / (st.edges - 1) as f64;
            st.period_s = 2.0 * half / rate as f64;
            if st.period_s > 0.0 {
                st.freq = 1.0 / st.period_s;
            }
        }
    }
    st
}

/// 人读的时间格式：自动选 ns / µs / ms / s
pub fn fmt_time(seconds: f64) -> String {
    let a = seconds.abs();
    if a == 0.0 {
        "0 s".to_string()
    } else if a < 1e-6 {
        format!("{:.1} ns", seconds * 1e9)
    } else if a < 1e-3 {
        format!("{:.2} µs", seconds * 1e6)
    } else if a < 1.0 {
        format!("{:.3} ms", seconds * 1e3)
    } else {
        format!("{:.3} s", seconds)
    }
}

pub fn fmt_freq(hz: f64) -> String {
    if hz <= 0.0 {
        "-".to_string()
    } else if hz < 1e3 {
        format!("{hz:.1} Hz")
    } else if hz < 1e6 {
        format!("{:.2} kHz", hz / 1e3)
    } else {
        format!("{:.2} MHz", hz / 1e6)
    }
}