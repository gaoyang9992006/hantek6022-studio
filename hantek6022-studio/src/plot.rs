//! 逻辑分析仪波形绘制：16 路数字通道 + 时间轴 + 触发线 + A/B 游标 + 测量浮层。
//!
//! 抽稀策略：屏幕每列像素覆盖一段样点，取"列内任一为高"作为该列电平，
//! 窄脉冲不会被吃掉；电平变化处补竖线。

use crate::trigger::{fmt_freq, fmt_time, ChanStat};
use eframe::egui;
use egui::{Align2, Color32, FontId, Pos2, Rect, Response, Stroke, Vec2};

const LANE_COLORS: [Color32; 4] = [
    Color32::from_rgb(126, 231, 135),
    Color32::from_rgb(121, 192, 255),
    Color32::from_rgb(210, 168, 255),
    Color32::from_rgb(255, 166, 87),
];

const C_TRIG: Color32 = Color32::from_rgb(255, 96, 96);
const C_A: Color32 = Color32::from_rgb(255, 214, 102);
const C_B: Color32 = Color32::from_rgb(102, 214, 255);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Drag {
    None,
    CursorA,
    CursorB,
}

pub struct PlotView {
    pub start: f64,
    pub span: f64,
    /// 触发点在缓冲里的索引
    pub trig: Option<usize>,
    pub a: Option<usize>,
    pub b: Option<usize>,
    drag: Drag,
}

impl Default for PlotView {
    fn default() -> Self {
        Self {
            start: 0.0,
            span: 1.0,
            trig: None,
            a: None,
            b: None,
            drag: Drag::None,
        }
    }
}

impl PlotView {
    pub fn reset(&mut self, len: usize) {
        self.start = 0.0;
        self.span = len.max(1) as f64;
    }

    /// 让触发点落在窗口的 pre 处，窗口=全长的 1/4
    pub fn align_to_trigger(&mut self, len: usize, pre: f64) {
        if let Some(t) = self.trig {
            let span = (len as f64 / 4.0).max(64.0);
            let start = t as f64 - pre * span;
            self.span = span;
            self.start = start.clamp(0.0, (len as f64 - span).max(0.0));
        }
    }
}

pub fn draw(
    ui: &egui::Ui,
    painter: &egui::Painter,
    resp: Response,
    samples: &[u16],
    stats: &[ChanStat],
    view: &mut PlotView,
    rate: u32,
    wide: bool,
    dec: &[crate::decode::Item],
    dec_sel: Option<usize>,
) {
    let rect = resp.rect;
    painter.rect_filled(rect, egui::CornerRadius::same(2), Color32::from_rgb(18, 20, 24));

    if samples.is_empty() {
        painter.text(
            rect.center(),
            Align2::CENTER_CENTER,
            "点「采集」采一帧；冷态设备先点「灌固件」",
            FontId::proportional(15.0),
            Color32::from_gray(120),
        );
        return;
    }

    let lanes = if wide { 16 } else { 8 };
    let total = samples.len() as f64;
    let label_w = 36.0;
    let plot = Rect::from_min_max(
        Pos2::new(rect.left() + label_w, rect.top() + 22.0),
        Pos2::new(rect.right() - 6.0, rect.bottom() - 6.0),
    );
    let lane_h = plot.height() / lanes as f32;
    let x_of = |s: f64, plot: &Rect, view: &PlotView| -> f32 {
        plot.left() + ((s - view.start) / view.span) as f32 * plot.width()
    };
    let s_of = |x: f32, plot: &Rect, view: &PlotView| -> f64 {
        view.start + ((x - plot.left()) / plot.width()) as f64 * view.span
    };

    // ---------- 交互 ----------
    let pointer = resp.hover_pos();
    let near = |s: Option<usize>| -> bool {
        match (s, pointer) {
            (Some(s), Some(p)) => (x_of(s as f64, &plot, view) - p.x).abs() < 7.0,
            _ => false,
        }
    };

    if resp.drag_started() {
        view.drag = if near(view.a) {
            Drag::CursorA
        } else if near(view.b) {
            Drag::CursorB
        } else {
            Drag::None
        };
    }
    if resp.drag_stopped() {
        view.drag = Drag::None;
    }

    if resp.dragged() {
        match view.drag {
            Drag::CursorA => {
                if let Some(p) = pointer {
                    view.a = Some(s_of(p.x, &plot, view).max(0.0) as usize);
                }
            }
            Drag::CursorB => {
                if let Some(p) = pointer {
                    view.b = Some(s_of(p.x, &plot, view).max(0.0) as usize);
                }
            }
            Drag::None => {
                let dx = resp.drag_delta().x as f64;
                let shift = dx / plot.width() as f64 * view.span;
                view.start = (view.start - shift).clamp(0.0, (total - view.span).max(0.0));
            }
        }
    }

    if resp.clicked() {
        if let Some(p) = pointer {
            let s = s_of(p.x, &plot, view).max(0.0) as usize;
            // 点空白处设 A；按住 Alt 设 B
            if ui.input(|i| i.modifiers.alt) {
                view.b = Some(s);
            } else {
                view.a = Some(s);
            }
        }
    }
    if resp.secondary_clicked() {
        if let Some(p) = pointer {
            view.b = Some(s_of(p.x, &plot, view).max(0.0) as usize);
        }
    }

    if resp.hovered() {
        let scroll = ui.input(|i| i.raw_scroll_delta.y);
        if scroll.abs() > 0.1 {
            let factor = if scroll > 0.0 { 1.0 / 1.3 } else { 1.3 };
            let new_span = (view.span * factor).clamp(64.0, total);
            if let Some(pos) = resp.hover_pos() {
                let t = ((pos.x - plot.left()) / plot.width()).clamp(0.0, 1.0) as f64;
                let anchor = view.start + t * view.span;
                view.start =
                    (anchor - t * new_span).clamp(0.0, (total - new_span).max(0.0));
            }
            view.span = new_span;
        }
    }
    if resp.double_clicked() {
        view.reset(samples.len());
    }

    // ---------- 标题行 ----------
    let t0 = view.start / rate as f64;
    let t1 = (view.start + view.span) / rate as f64;
    painter.text(
        Pos2::new(plot.left(), rect.top() + 3.0),
        Align2::LEFT_TOP,
        format!(
            "{} ~ {}  /  窗口 {}",
            fmt_time(t0),
            fmt_time(t1),
            fmt_time(t1 - t0)
        ),
        FontId::monospace(11.0),
        Color32::from_gray(150),
    );
    if let (Some(a), Some(b)) = (view.a, view.b) {
        let dt = (a as f64 - b as f64).abs() / rate as f64;
        painter.text(
            Pos2::new(plot.right(), rect.top() + 3.0),
            Align2::RIGHT_TOP,
            format!("Δt(A,B) = {}  ·  {}  ·  1/Δt = {}", fmt_time(dt), fmt_freq(1.0 / dt.max(1e-12)), {
                let n = (a as f64 - b as f64).abs();
                format!("{:.0} 样点", n)
            }),
            FontId::monospace(11.0),
            Color32::from_rgb(230, 210, 140),
        );
    }

    // ---------- 通道带 ----------
    for i in 0..lanes {
        let y = plot.top() + i as f32 * lane_h;
        if i % 2 == 0 {
            painter.rect_filled(
                Rect::from_min_size(Pos2::new(plot.left(), y), Vec2::new(plot.width(), lane_h)),
                0.0,
                Color32::from_rgb(23, 26, 31),
            );
        }
        painter.text(
            Pos2::new(rect.left() + 4.0, y + lane_h * 0.5),
            Align2::LEFT_CENTER,
            format!("D{i}"),
            FontId::monospace(10.0),
            Color32::from_gray(160),
        );
        painter.line_segment(
            [Pos2::new(plot.left(), y), Pos2::new(plot.right(), y)],
            Stroke::new(1.0_f32, Color32::from_rgb(40, 44, 50)),
        );
    }

    // ---------- 波形 ----------
    let cols = plot.width().max(1.0) as usize;
    for lane in 0..lanes {
        let bit = 1u16 << lane;
        let y_hi = plot.top() + lane as f32 * lane_h + lane_h * 0.22;
        let y_lo = plot.top() + (lane + 1) as f32 * lane_h - lane_h * 0.22;
        let stroke = Stroke::new(1.4_f32, LANE_COLORS[lane % LANE_COLORS.len()]);

        let mut pts: Vec<Pos2> = Vec::with_capacity(cols * 2 + 4);
        let mut prev: Option<bool> = None;
        for c in 0..cols {
            let s0 = view.start + view.span * (c as f64 / cols as f64);
            let s1 = view.start + view.span * ((c + 1) as f64 / cols as f64);
            let a = (s0.floor().max(0.0) as usize).min(samples.len() - 1);
            let b = (s1.ceil() as usize).clamp(a + 1, samples.len());
            let hi = samples[a..b].iter().any(|v| v & bit != 0);

            let x = plot.left() + c as f32;
            let y = if hi { y_hi } else { y_lo };
            if prev != Some(hi) {
                if let Some(p) = prev {
                    let yp = if p { y_hi } else { y_lo };
                    pts.push(Pos2::new(x, yp));
                }
                pts.push(Pos2::new(x, y));
                prev = Some(hi);
            }
            pts.push(Pos2::new(x, y));
        }
        if pts.len() >= 2 {
            painter.add(egui::Shape::line(pts, stroke));
        }
    }

    // ---------- 协议解码标注 ----------
    if !dec.is_empty() {
        for (i, it) in dec.iter().enumerate() {
            let s0 = it.t0 * rate as f64;
            let x = x_of(s0, &plot, view);
            if x < plot.left() - 2.0 || x > plot.right() + 2.0 {
                continue;
            }
            let (r, g, b) = it.tag.rgb();
            let col = Color32::from_rgb(r, g, b);
            painter.line_segment(
                [Pos2::new(x, plot.top()), Pos2::new(x, plot.bottom())],
                Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(r, g, b, 90)),
            );
            // 选中的那条：整段高亮 + 底部标签
            if dec_sel == Some(i) {
                let x1 = x_of(it.t1 * rate as f64, &plot, view).max(x + 2.0);
                painter.rect_filled(
                    Rect::from_min_max(
                        Pos2::new(x, plot.top()),
                        Pos2::new(x1.min(plot.right()), plot.bottom()),
                    ),
                    0.0,
                    Color32::from_rgba_unmultiplied(r, g, b, 38),
                );
                painter.text(
                    Pos2::new(x + 4.0, plot.bottom() - 16.0),
                    Align2::LEFT_TOP,
                    format!("{} {}", it.tag.label(), it.text),
                    FontId::monospace(11.0),
                    col,
                );
            }
        }
    }

    // ---------- 触发线 ----------
    if let Some(t) = view.trig {
        let x = x_of(t as f64, &plot, view);
        if x >= plot.left() - 1.0 && x <= plot.right() + 1.0 {
            let mut y = plot.top();
            while y < plot.bottom() {
                painter.line_segment(
                    [Pos2::new(x, y), Pos2::new(x, (y + 6.0).min(plot.bottom()))],
                    Stroke::new(1.2_f32, C_TRIG),
                );
                y += 10.0;
            }
            painter.text(
                Pos2::new(x + 3.0, plot.top() + 1.0),
                Align2::LEFT_TOP,
                "T",
                FontId::monospace(10.0),
                C_TRIG,
            );
        }
    }

    // ---------- 游标 ----------
    for (which, s, col, name) in [
        ("a", view.a, C_A, "A"),
        ("b", view.b, C_B, "B"),
    ] {
        let _ = which;
        if let Some(s) = s {
            let x = x_of(s as f64, &plot, view);
            if x >= plot.left() - 1.0 && x <= plot.right() + 1.0 {
                painter.line_segment(
                    [Pos2::new(x, plot.top()), Pos2::new(x, plot.bottom())],
                    Stroke::new(1.0_f32, col),
                );
                painter.text(
                    Pos2::new(x + 3.0, plot.bottom() - 13.0),
                    Align2::LEFT_TOP,
                    name,
                    FontId::monospace(10.0),
                    col,
                );
            }
        }
    }

    // ---------- 测量浮层 ----------
    let mut rows: Vec<String> = Vec::new();
    for (lane, st) in stats.iter().enumerate().take(lanes) {
        if st.edges > 0 {
            rows.push(format!(
                "D{lane}  {} 边沿  {} 高  {}",
                st.edges,
                format!("{:.1}%", st.high_pct),
                fmt_freq(st.freq)
            ));
        }
    }
    if !rows.is_empty() {
        let h = 8.0 + rows.len() as f32 * 14.0;
        let boxer = Rect::from_min_size(
            Pos2::new(plot.right() - 232.0, plot.bottom() - h - 8.0),
            Vec2::new(224.0, h),
        );
        painter.rect_filled(boxer, egui::CornerRadius::same(4), Color32::from_black_alpha(205));
        for (i, t) in rows.iter().enumerate() {
            painter.text(
                Pos2::new(boxer.left() + 8.0, boxer.top() + 5.0 + i as f32 * 14.0),
                Align2::LEFT_TOP,
                t,
                FontId::monospace(11.0),
                Color32::from_rgb(205, 214, 224),
            );
        }
    }
}