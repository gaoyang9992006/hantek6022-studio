//! 示波器波形绘制：8×10 网格、双通道模拟波形、触发线、A/B 游标、测量浮层。

use crate::trigger::{fmt_freq, fmt_time};
use eframe::egui;
use egui::{Align2, Color32, FontId, Pos2, Rect, Response, Stroke};

const C1: Color32 = Color32::from_rgb(255, 214, 102); // CH1 黄
const C2: Color32 = Color32::from_rgb(102, 214, 255); // CH2 青
const C_TRIG: Color32 = Color32::from_rgb(255, 96, 96);

#[derive(Clone, Copy, PartialEq)]
enum Drag {
    None,
    A,
    B,
}

pub struct ScopeView {
    pub start: f64,
    pub span: f64,
    pub trig: Option<usize>,
    pub a: Option<usize>,
    pub b: Option<usize>,
    drag: Drag,
}

impl Default for ScopeView {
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

impl ScopeView {
    pub fn reset(&mut self, len: usize) {
        self.start = 0.0;
        self.span = len.max(2) as f64;
    }

    /// 整屏显示，触发点摆在左侧 8% 处（示波器习惯：触发电平位置之前留一点预触发）
    pub fn align_to_trigger(&mut self, len: usize) {
        if let Some(t) = self.trig {
            let span = len.max(2) as f64;
            let start = t as f64 - 0.08 * span;
            self.span = span;
            self.start = start.clamp(0.0, (len as f64 - span).max(0.0));
        }
    }
}

pub struct Frame<'a> {
    pub ch1: &'a [u8],
    pub ch2: &'a [u8],
    pub rate: u32,
    pub vdiv: [usize; 2],
    pub ch_on: [bool; 2],
}

pub fn draw(
    ui: &egui::Ui,
    painter: &egui::Painter,
    resp: Response,
    fr: &Frame,
    view: &mut ScopeView,
) {
    let rect = resp.rect;
    painter.rect_filled(rect, egui::CornerRadius::same(2), Color32::from_rgb(16, 18, 22));

    let n = fr.ch1.len();
    if n == 0 {
        painter.text(
            rect.center(),
            Align2::CENTER_CENTER,
            "点「采集」采一帧；示波器模式需要先切到示波器固件",
            FontId::proportional(15.0),
            Color32::from_gray(120),
        );
        return;
    }

    let label_w = 46.0;
    let plot = Rect::from_min_max(
        Pos2::new(rect.left() + label_w, rect.top() + 22.0),
        Pos2::new(rect.right() - 8.0, rect.bottom() - 8.0),
    );
    // 注意：这里不能用捕获 view 的闭包，否则后面改 view.start 会被借用检查挡住
    let x_of = |s: f64, v: &ScopeView| {
        plot.left() + ((s - v.start) / v.span) as f32 * plot.width()
    };
    let s_of = |x: f32, v: &ScopeView| {
        v.start + ((x - plot.left()) / plot.width()) as f64 * v.span
    };

    // ---------- 交互 ----------
    let pointer = resp.hover_pos();
    let near = |s: Option<usize>| match (s, pointer) {
        (Some(s), Some(p)) => (x_of(s as f64, &view) - p.x).abs() < 7.0,
        _ => false,
    };
    if resp.drag_started() {
        view.drag = if near(view.a) {
            Drag::A
        } else if near(view.b) {
            Drag::B
        } else {
            Drag::None
        };
    }
    if resp.drag_stopped() {
        view.drag = Drag::None;
    }
    if resp.dragged() {
        match view.drag {
            Drag::A => {
                if let Some(p) = pointer {
                    view.a = Some(s_of(p.x, &view).clamp(0.0, n as f64 - 1.0) as usize)
                }
            }
            Drag::B => {
                if let Some(p) = pointer {
                    view.b = Some(s_of(p.x, &view).clamp(0.0, n as f64 - 1.0) as usize)
                }
            }
            Drag::None => {
                let dx = resp.drag_delta().x as f64;
                let shift = dx / plot.width() as f64 * view.span;
                view.start = (view.start - shift).clamp(0.0, (n as f64 - view.span).max(0.0));
            }
        }
    }
    if resp.clicked() {
        if let Some(p) = pointer {
            let s = s_of(p.x, &view).clamp(0.0, n as f64 - 1.0) as usize;
            if ui.input(|i| i.modifiers.alt) {
                view.b = Some(s);
            } else {
                view.a = Some(s);
            }
        }
    }
    if resp.hovered() {
        let scroll = ui.input(|i| i.raw_scroll_delta.y);
        if scroll.abs() > 0.1 {
            let factor = if scroll > 0.0 { 1.0 / 1.3 } else { 1.3 };
            let new_span = (view.span * factor).clamp(32.0, n as f64);
            if let Some(pos) = resp.hover_pos() {
                let t = ((pos.x - plot.left()) / plot.width()).clamp(0.0, 1.0) as f64;
                let anchor = view.start + t * view.span;
                view.start = (anchor - t * new_span).clamp(0.0, (n as f64 - new_span).max(0.0));
            }
            view.span = new_span;
        }
    }
    if resp.double_clicked() {
        view.reset(n);
    }

    // ---------- 网格 ----------
    let div_x = 10;
    let div_y = 10;
    for i in 0..=div_x {
        let x = plot.left() + plot.width() * i as f32 / div_x as f32;
        let strong = i == 0 || i == div_x;
        painter.line_segment(
            [Pos2::new(x, plot.top()), Pos2::new(x, plot.bottom())],
            Stroke::new(1.0_f32, Color32::from_rgb(38, 42, 48)),
        );
        if !strong && i % 5 != 0 {
            continue;
        }
    }
    for j in 0..=div_y {
        let y = plot.top() + plot.height() * j as f32 / div_y as f32;
        painter.line_segment(
            [Pos2::new(plot.left(), y), Pos2::new(plot.right(), y)],
            Stroke::new(1.0_f32, Color32::from_rgb(38, 42, 48)),
        );
    }
    // 0V 中心线
    let y0 = plot.top() + plot.height() / 2.0;
    painter.line_segment(
        [Pos2::new(plot.left(), y0), Pos2::new(plot.right(), y0)],
        Stroke::new(1.0_f32, Color32::from_rgb(70, 76, 84)),
    );

    // ---------- 标题 ----------
    let t0 = view.start / fr.rate as f64;
    let t1 = (view.start + view.span) / fr.rate as f64;
    let dt = (t1 - t0) / div_x as f64;
    painter.text(
        Pos2::new(plot.left(), rect.top() + 3.0),
        Align2::LEFT_TOP,
        format!(
            "{} ~ {}  ·  {}/格  ·  窗口 {}",
            fmt_time(t0),
            fmt_time(t1),
            fmt_time(dt),
            fmt_time(t1 - t0)
        ),
        FontId::monospace(11.0),
        Color32::from_gray(150),
    );
    if let (Some(a), Some(b)) = (view.a, view.b) {
        let dt = (a as f64 - b as f64).abs() / fr.rate as f64;
        painter.text(
            Pos2::new(plot.right(), rect.top() + 3.0),
            Align2::RIGHT_TOP,
            format!("Δt = {}  ·  {}", fmt_time(dt), fmt_freq(1.0 / dt.max(1e-12))),
            FontId::monospace(11.0),
            Color32::from_rgb(230, 210, 140),
        );
    }

    // ---------- 波形 ----------
    let px_per_div = plot.height() / div_y as f32;
    let cols = plot.width().max(1.0) as usize;
    for (ci, data) in [fr.ch1, fr.ch2].iter().enumerate() {
        if !fr.ch_on[ci] {
            continue;
        }
        let vdiv = crate::scope::vdiv_per_div(fr.vdiv[ci]) as f32;
        let col = if ci == 0 { C1 } else { C2 };
        let mut pts: Vec<Pos2> = Vec::with_capacity(cols * 2);
        for c in 0..cols {
            let s0 = view.start + view.span * (c as f64 / cols as f64);
            let s1 = view.start + view.span * ((c + 1) as f64 / cols as f64);
            let i0 = (s0.floor().max(0.0) as usize).min(data.len() - 1);
            let i1 = (s1.ceil() as usize).clamp(i0 + 1, data.len());
            // 一列里取最小/最大，画成一段竖线，等效于示波器的峰值检波
            let seg = &data[i0..i1];
            let mn = *seg.iter().min().unwrap() as f32;
            let mx = *seg.iter().max().unwrap() as f32;
            // 8 位码 → 格数：满量程 255 码正好 10 格（前端增益由 V/格 决定，
            // 换档后同一电压在屏上占的格数会变，这里不用再乘 V/格）
            let _ = vdiv;
            let div_of = |code: f32| (code - 127.5) / 255.0 * 10.0;
            let y_min = plot.top() + plot.height() / 2.0 - div_of(mx) * px_per_div;
            let y_max = plot.top() + plot.height() / 2.0 - div_of(mn) * px_per_div;
            let x = plot.left() + c as f32 + 0.5;
            if (y_min - y_max).abs() > 1.0 {
                pts.push(Pos2::new(x, y_min));
                pts.push(Pos2::new(x, y_max));
            } else {
                pts.push(Pos2::new(x, (y_min + y_max) * 0.5));
            }
        }
        painter.add(egui::Shape::line(pts, Stroke::new(1.3_f32, col)));
        painter.text(
            Pos2::new(rect.left() + 4.0, plot.top() + 2.0 + ci as f32 * 14.0),
            Align2::LEFT_TOP,
            format!("CH{}", ci + 1),
            FontId::monospace(11.0),
            col,
        );
    }

    // ---------- 触发线 ----------
    if let Some(t) = view.trig {
        let x = x_of(t as f64, view);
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
    for (s, col, name) in [(view.a, C1, "A"), (view.b, C2, "B")] {
        if let Some(s) = s {
            let x = x_of(s as f64, view);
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
}