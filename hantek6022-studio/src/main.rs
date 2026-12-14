//! Hantek 6022BL 逻辑分析仪 —— Rust + egui
//!
//! 结构：UI（本文件）─命令→ worker（独占设备）─数据→ UI。
//! 协议见 la.rs，触发/测量见 trigger.rs，导出见 export.rs，绘制见 plot.rs。

mod decode;
mod export;
mod fft;
mod fw;
mod la;
mod plot;
mod scope;
mod scope_plot;
mod trigger;
mod usb;
mod worker;

use eframe::egui;
use egui::Color32;
use std::path::PathBuf;
use std::time::Instant;
use trigger::{fmt_freq, fmt_time, measure, ChanStat, Trig};
use worker::Mode;

const VERSION: &str = "0.7.0";

fn main() -> eframe::Result {
    // 只列一下设备当前跑的是哪套固件（排障用）
    if std::env::args().any(|a| a == "--list") {
        match usb::list() {
            Ok(v) => {
                for i in v.iter() {
                    println!("{} bcdDevice=0x{:04X} {}", i.tag(), i.dev_version, i.serial);
                }
            }
            Err(e) => println!("枚举失败：{e:#}"),
        }
        return Ok(());
    }
    // 无界面自测：hantek6022-studio.exe --bench [帧数]
    if std::env::args().any(|a| a == "--bench") {
        bench();
        return Ok(());
    }
    // 联调：把固件换回逻辑分析仪
    if std::env::args().any(|a| a == "--burn-la") {
        match load_fw("fx2lafw-16ch-608e.fw") {
            Some(b) => match la::upload_firmware(&b) {
                Ok(()) => println!("已切回逻辑分析仪固件"),
                Err(e) => println!("失败：{e:#}"),
            },
            None => println!("找不到逻辑分析仪固件"),
        }
        return Ok(());
    }
    // 硬件联调：hantek6022-studio.exe --scope-test [样点数]
    if std::env::args().any(|a| a == "--scope-test") {
        scope_test();
        return Ok(());
    }
    // 解码联调：--dec-test uart 0 115200 / --dec-test i2c / --dec-test spi
    if std::env::args().any(|a| a == "--dec-test") {
        dec_test();
        return Ok(());
    }
    let opts = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1240.0, 800.0])
            .with_min_inner_size([900.0, 560.0])
            .with_title(format!("Hantek 6022BL 示波器·逻辑分析仪 {VERSION} (Rust)")),
        ..Default::default()
    };
    eframe::run_native(
        "hantek6022-la",
        opts,
        Box::new(|cc| Ok(Box::new(App::new(cc)))),
    )
}

pub fn setup_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    let cands = [
        "C:\\Windows\\Fonts\\msyh.ttc",
        "C:\\Windows\\Fonts\\msyh.ttf",
        "C:\\Windows\\Fonts\\simhei.ttf",
        "C:\\Windows\\Fonts\\simsun.ttc",
    ];
    for p in cands {
        if let Ok(bytes) = std::fs::read(p) {
            fonts
                .font_data
                .insert("cjk".to_owned(), egui::FontData::from_owned(bytes).into());
            fonts
                .families
                .entry(egui::FontFamily::Proportional)
                .or_default()
                .insert(0, "cjk".to_owned());
            fonts
                .families
                .entry(egui::FontFamily::Monospace)
                .or_default()
                .push("cjk".to_owned());
            break;
        }
    }
    ctx.set_fonts(fonts);
}

/// 造一段 1-Wire 波形：复位 + 存在脉冲 + 0xCC + 0xBE + 9 字节暂存器（25.0625 ℃）
/// 只给 `--demo-dec ow` 预览界面用
fn demo_ow() -> Vec<u16> {
    let rate = 4_000_000u32; // 4 MSa/s → 1 µs = 4 样点
    let mut v: Vec<u16> = Vec::new();
    let mut lvl = |hi: bool, us: usize| {
        v.extend(std::iter::repeat_n(if hi { 1u16 } else { 0 }, us * 4));
    };
    lvl(true, 20);
    lvl(false, 480); // 复位
    lvl(true, 30);
    lvl(false, 120); // 从机存在脉冲
    lvl(true, 30);
    let mut byte = |b: u8| {
        for k in 0..8 {
            if b >> k & 1 == 1 {
                lvl(false, 6);
                lvl(true, 64);
            } else {
                lvl(false, 60);
                lvl(true, 10);
            }
        }
    };
    byte(0xCC); // 跳过 ROM
    byte(0xBE); // 读暂存器
    for b in [0x91u8, 0x01, 0x4B, 0x46, 0x7F, 0xFF, 0x0C, 0x10, 0x1E] {
        byte(b);
    }
    lvl(true, 100);
    let _ = rate;
    v
}

/// 造一段 UART 波形，只给 `--demo-dec` 预览界面用（不是真实采集）
fn demo_uart(text: &str, rate: u32, baud: u32, ch: u8) -> Vec<u16> {
    let spb = rate as f64 / baud as f64;
    let mut v: Vec<u16> = Vec::new();
    let mask = 1u16 << ch;
    let mut push = |hi: bool, n: usize| {
        v.extend(std::iter::repeat_n(if hi { mask } else { 0u16 }, n.max(1)));
    };
    push(true, (spb * 4.0) as usize);
    for byte in text.bytes() {
        push(false, spb.round() as usize);
        for b in 0..8 {
            push(byte >> b & 1 == 1, spb.round() as usize);
        }
        push(true, spb.round() as usize);
    }
    push(true, (spb * 6.0) as usize);
    // 补到 16 路都有的宽样点格式（其它通道保持低电平）
    v
}

/// 通道下拉框（必选）
fn ch_pick(ui: &mut egui::Ui, id: &str, label: &str, ch: &mut u8, lanes: usize) {
    ui.label(label);
    egui::ComboBox::from_id_salt(id)
        .selected_text(format!("D{ch}"))
        .show_ui(ui, |ui| {
            for c in 0..lanes as u8 {
                ui.selectable_value(ch, c, format!("D{c}"));
            }
        });
}

/// 通道下拉框（可关掉）
fn ch_pick_opt(ui: &mut egui::Ui, id: &str, label: &str, ch: &mut Option<u8>, lanes: usize) {
    ui.label(label);
    egui::ComboBox::from_id_salt(id)
        .selected_text(match ch {
            None => "不用".to_string(),
            Some(c) => format!("D{c}"),
        })
        .show_ui(ui, |ui| {
            ui.selectable_value(ch, None, "不用");
            for c in 0..lanes as u8 {
                ui.selectable_value(ch, Some(c), format!("D{c}"));
            }
        });
}

fn find_fw() -> Option<String> {
    let mut cands: Vec<std::path::PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            cands.push(dir.join("data/fw/fx2lafw-16ch-608e.fw"));
        }
    }
    cands.push("data/fw/fx2lafw-16ch-608e.fw".into());
    cands.push("../../data/fw/fx2lafw-16ch-608e.fw".into());
    cands.push("D:/Hantek6022Host/dist/Hantek6022Studio/data/fw/fx2lafw-16ch-608e.fw".into());
    cands
        .into_iter()
        .find(|p| p.exists())
        .map(|p| p.to_string_lossy().to_string())
}

struct App {
    wk: worker::Worker,
    connected: bool,
    conn: String,
    conn_err: bool,
    pending: bool,

    rate: u32,
    wide: bool,
    n_points: usize,

    samples: Vec<u16>,
    stats: Vec<ChanStat>,
    view: plot::PlotView,
    trig: Trig,

    auto: bool,
    last_ms: f64,
    capture_count: u64,
    msg: String,
    msg_err: bool,
    fw_path: Option<String>,
    /// 点「截图」后等一帧渲染完成再取图
    shot_wait: bool,
    /// 上次写盘的设置快照，用于自动保存
    cfg_saved: String,
    /// 设了环境变量 HANTEK_AUTOSHOT=1 时，采到第一帧就自动截一张（供文档/自动测试用）
    auto_shot: bool,

    // ---------- 示波器 ----------
    mode: Mode,
    sc_rate: u32,
    sc_vdiv: [usize; 2],
    sc_on: [bool; 2],
    sc_frame: Option<ScopeFrame>,
    sc_view: scope_plot::ScopeView,
    /// 触发：通道、边沿上升、电平占满量程比例、开关
    sc_trig_ch: usize,
    sc_trig_rise: bool,
    sc_trig_level: f64,
    sc_trig_on: bool,
    /// 电平还没被手动调过时，自动放到信号中点
    sc_level_auto: bool,
    /// 通道还没手动选过时，自动选幅度大的那一路
    sc_ch_auto: bool,
    /// 画频谱面板
    show_fft: bool,
    /// 画右侧测量面板
    show_meas: bool,
    /// 配置文件里要求启动后进入的模式，连上设备后用一次
    cfg_mode: Option<Mode>,
    /// 频谱横轴用对数刻度
    fft_log: bool,

    // ---------- 协议解码 ----------
    dec: decode::Cfg,
    dec_items: Vec<decode::Item>,
    dec_key: String,
    dec_sel: Option<usize>,
    show_dec: bool,
}

struct ScopeFrame {
    ch1: Vec<u8>,
    ch2: Vec<u8>,
    rate: u32,
    vdiv: [usize; 2],
    ms: f64,
    st: [ScStat; 2],
}

#[derive(Clone, Copy, Default)]
struct ScStat {
    min: f64,
    max: f64,
    mean: f64,
    rms: f64,
    freq: f64,
    /// 高/低电平的平均值（占空比、上升沿的参考）
    vtop: f64,
    vbase: f64,
    /// 周期（秒），取前两个上升沿过中点的间隔
    period: f64,
    /// 占空比 0~1
    duty: f64,
    /// 10%~90% 上升/下降时间（秒）
    rise: f64,
    fall: f64,
}

impl App {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        setup_fonts(&cc.egui_ctx);
        let wk = worker::Worker::spawn();
        let _ = wk.tx.send(worker::Cmd::Connect);
        let mut app = Self {
            wk,
            connected: false,
            conn: "正在检测设备…".into(),
            conn_err: false,
            pending: false,
            rate: 1_000_000,
            wide: true,
            n_points: 262_144,
            samples: Vec::new(),
            stats: Vec::new(),
            view: plot::PlotView::default(),
            trig: Trig::default(),
            auto: false,
            last_ms: 0.0,
            capture_count: 0,
            msg: String::new(),
            msg_err: false,
            fw_path: find_fw(),
            shot_wait: false,
            cfg_saved: String::new(),
            auto_shot: std::env::var("HANTEK_AUTOSHOT").is_ok(),
            mode: Mode::La,
            sc_rate: 8_000_000,
            sc_vdiv: [1, 1],
            sc_on: [true, true],
            sc_frame: None,
            sc_view: scope_plot::ScopeView::default(),
            sc_trig_ch: 0,
            sc_trig_rise: true,
            sc_trig_level: 0.5,
            sc_trig_on: true,
            sc_level_auto: true,
            sc_ch_auto: true,
            show_fft: true,
            show_meas: true,
            cfg_mode: None,
            fft_log: true,
            dec: decode::Cfg::default(),
            dec_items: Vec::new(),
            dec_key: String::new(),
            dec_sel: None,
            show_dec: false,
        };
        app.load_cfg();
        // 无硬件时预览解码面板：造一段 UART 波形（D0 输出 "Hantek 6022BL\r\n"，115200 8N1）
        if std::env::args().any(|a| a == "--demo-dec") {
            let ow = std::env::args().any(|a| a == "ow");
            if ow {
                app.rate = 4_000_000;
                app.samples = demo_ow();
                app.dec.proto = decode::Proto::OneWire;
                app.dec.ow_ch = 0;
            } else {
                app.rate = 1_000_000;
                app.samples = demo_uart("Hantek 6022BL\r\n", 1_000_000, 115_200, 0);
                app.dec.proto = decode::Proto::Uart;
                app.dec.uart_ch = 0;
                app.dec.uart_baud = 115_200;
            }
            app.stats = (0..16).map(|l| measure(&app.samples, l, app.rate)).collect();
            app.view.reset(app.samples.len());
            app.show_dec = true;
            app.capture_count = 1;
            // 演示模式别去动真设备（不然会把固件切来切去）
            app.cfg_mode = None;
        }
        app
    }

    /// 右侧自动测量面板
    fn meas_panel(&self, ui: &mut egui::Ui) {
        ui.add_space(4.0);
        ui.strong("自动测量");
        ui.separator();
        let Some(fr) = &self.sc_frame else {
            ui.label("还没有数据，先点「采集」");
            return;
        };
        for ci in 0..2 {
            ui.horizontal(|ui| {
                ui.colored_label(fft::chan_color(ci), format!("CH{}", ci + 1));
                ui.weak(format!(
                    "{:.2} V/格{}",
                    scope::vdiv_per_div(fr.vdiv[ci]),
                    if self.sc_on[ci] { "" } else { "（已隐藏）" }
                ));
            });
            let st = fr.st[ci];
            let rows: [(&str, String); 12] = [
                ("Vpp", format!("{:.3} V", st.max - st.min)),
                ("Vmax", format!("{:+.3} V", st.max)),
                ("Vmin", format!("{:+.3} V", st.min)),
                ("Vavg", format!("{:+.3} V", st.mean)),
                ("Vrms", format!("{:.3} V", st.rms)),
                ("频率", fmt_freq(st.freq)),
                ("周期", fmt_time(st.period)),
                ("占空比", format!("{:.1} %", st.duty * 100.0)),
                ("上升时间", fmt_time(st.rise)),
                ("下降时间", fmt_time(st.fall)),
                ("Vtop", format!("{:+.3} V", st.vtop)),
                ("Vbase", format!("{:+.3} V", st.vbase)),
            ];
            egui::Grid::new(format!("meas{ci}"))
                .num_columns(2)
                .spacing([10.0, 2.0])
                .show(ui, |ui| {
                    for (k, v) in rows {
                        ui.weak(k);
                        ui.monospace(v);
                        ui.end_row();
                    }
                });
            ui.add_space(8.0);
        }
    }

    /// 采样数据或解码参数变了就重新解一次
    fn refresh_decode(&mut self) {
        let key = format!("{}|{}|{:?}", self.capture_count, self.rate, self.dec);
        if key == self.dec_key {
            return;
        }
        self.dec_key = key;
        self.dec_items = decode::decode(&self.samples, self.rate, &self.dec);
        self.dec_sel = None;
    }

    fn export_dec(&mut self) {
        if self.dec_items.is_empty() {
            self.msg = "还没有解码结果".into();
            self.msg_err = true;
            return;
        }
        let dir = export::default_dir();
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join(format!("decode-{}.csv", export::stamp()));
        match std::fs::write(&path, decode::to_csv(&self.dec_items, self.dec.proto)) {
            Ok(()) => {
                self.msg = format!("解码结果 {} 条已导出到 {}", self.dec_items.len(), path.display());
                self.msg_err = false;
            }
            Err(e) => {
                self.msg = format!("导出失败：{e}");
                self.msg_err = true;
            }
        }
    }

    /// 右侧协议解码面板
    fn dec_panel(&mut self, ui: &mut egui::Ui) {
        let lanes = if self.wide { 16 } else { 8 };
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.strong("协议解码");
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("CSV").on_hover_text("把解码结果导出成 CSV").clicked() {
                    self.export_dec();
                }
            });
        });
        ui.separator();
        ui.horizontal(|ui| {
            for p in decode::Proto::all() {
                if ui.selectable_label(self.dec.proto == p, p.name()).clicked() {
                    self.dec.proto = p;
                }
            }
        });
        ui.add_space(2.0);

        match self.dec.proto {
            decode::Proto::Uart => {
                ui.horizontal_wrapped(|ui| {
                    ch_pick(ui, "d_uch", "数据线", &mut self.dec.uart_ch, lanes);
                    ui.checkbox(&mut self.dec.uart_inv, "反相");
                });
                ui.horizontal(|ui| {
                    ui.label("波特率");
                    egui::ComboBox::from_id_salt("d_baud")
                        .selected_text(self.dec.uart_baud.to_string())
                        .show_ui(ui, |ui| {
                            for b in [
                                9600u32, 19200, 38400, 57600, 115200, 230400, 460800, 921_600,
                                1_000_000, 2_000_000,
                            ] {
                                ui.selectable_value(&mut self.dec.uart_baud, b, b.to_string());
                            }
                        });
                    ui.add(
                        egui::DragValue::new(&mut self.dec.uart_baud)
                            .range(300..=10_000_000)
                            .speed(200),
                    );
                });
                ui.horizontal(|ui| {
                    ui.label("数据位");
                    egui::ComboBox::from_id_salt("d_bits")
                        .selected_text(self.dec.uart_bits.to_string())
                        .show_ui(ui, |ui| {
                            for b in 5u8..=9 {
                                ui.selectable_value(&mut self.dec.uart_bits, b, b.to_string());
                            }
                        });
                    ui.label("校验");
                    egui::ComboBox::from_id_salt("d_par")
                        .selected_text(self.dec.uart_par.name())
                        .show_ui(ui, |ui| {
                            for p in [decode::Parity::None, decode::Parity::Even, decode::Parity::Odd] {
                                ui.selectable_value(&mut self.dec.uart_par, p, p.name());
                            }
                        });
                    ui.label("停止位");
                    egui::ComboBox::from_id_salt("d_stop")
                        .selected_text(self.dec.uart_stop.to_string())
                        .show_ui(ui, |ui| {
                            for b in [1u8, 2] {
                                ui.selectable_value(&mut self.dec.uart_stop, b, b.to_string());
                            }
                        });
                });
                let spb = self.rate as f64 / self.dec.uart_baud.max(1) as f64;
                let warn = if spb < 4.0 {
                    "（偏低，把采样率调高）"
                } else {
                    ""
                };
                ui.weak(format!(
                    "{} Sa/s ÷ {} Bd = {:.1} 样点/位{}",
                    self.rate, self.dec.uart_baud, spb, warn
                ));
            }
            decode::Proto::I2c => {
                ui.horizontal_wrapped(|ui| {
                    ch_pick(ui, "d_scl", "SCL", &mut self.dec.i2c_scl, lanes);
                    ch_pick(ui, "d_sda", "SDA", &mut self.dec.i2c_sda, lanes);
                    ui.checkbox(&mut self.dec.i2c_inv, "反相");
                });
                ui.weak("起始=SCL 高时 SDA 下降，停止=SCL 高时 SDA 上升，数据在 SCL 上升沿采样");
            }
            decode::Proto::Spi => {
                ui.horizontal_wrapped(|ui| {
                    ch_pick(ui, "d_sck", "SCK", &mut self.dec.spi_sck, lanes);
                    ch_pick(ui, "d_mosi", "MOSI", &mut self.dec.spi_mosi, lanes);
                });
                ui.horizontal_wrapped(|ui| {
                    ch_pick_opt(ui, "d_miso", "MISO", &mut self.dec.spi_miso, lanes);
                    ch_pick_opt(ui, "d_cs", "CS", &mut self.dec.spi_cs, lanes);
                });
                ui.horizontal(|ui| {
                    ui.checkbox(&mut self.dec.spi_cpol, "CPOL");
                    ui.checkbox(&mut self.dec.spi_cpha, "CPHA");
                    ui.checkbox(&mut self.dec.spi_msb, "MSB 先发");
                    ui.label("位宽");
                    ui.add(egui::DragValue::new(&mut self.dec.spi_bits).range(1..=32));
                });
                ui.weak("CS 低有效；不选 CS 就按连续时钟解");
            }
            decode::Proto::OneWire => {
                ui.horizontal_wrapped(|ui| {
                    ch_pick(ui, "d_ow", "数据线（DQ）", &mut self.dec.ow_ch, lanes);
                });
                ui.weak("复位 ≥480 µs，存在脉冲 60~240 µs，位时隙低 ≤15 µs 记 1、≥45 µs 记 0");
                let need = "采样率建议 ≥ 4 MSa/s（读时隙只有 1~15 µs，1 MSa/s 会漏掉短脉冲）";
                if self.rate < 4_000_000 {
                    ui.colored_label(Color32::from_rgb(255, 166, 87), need);
                } else {
                    ui.weak(need);
                }
                ui.weak("必须是上拉接法（4.7 kΩ 到 3.3/5 V），否则空闲电平不是高");
            }
        }

        // 两根信号选了同一路时给个提示（很容易犯，解出来全是 0）
        let mut used: Vec<u8> = Vec::new();
        match self.dec.proto {
            decode::Proto::Uart => used.push(self.dec.uart_ch),
            decode::Proto::I2c => {
                used.push(self.dec.i2c_scl);
                used.push(self.dec.i2c_sda);
            }
            decode::Proto::OneWire => used.push(self.dec.ow_ch),
            decode::Proto::Spi => {
                used.push(self.dec.spi_sck);
                used.push(self.dec.spi_mosi);
                if let Some(c) = self.dec.spi_miso {
                    used.push(c);
                }
                if let Some(c) = self.dec.spi_cs {
                    used.push(c);
                }
            }
        }
        let dup = (0..used.len()).any(|i| (i + 1..used.len()).any(|j| used[i] == used[j]));
        if dup {
            ui.colored_label(
                Color32::from_rgb(255, 123, 114),
                "⚠ 同一路被选成了两个信号，解码结果会不对",
            );
        }

        ui.separator();
        if self.dec_items.is_empty() {
            ui.weak("没识别到数据：先确认接线和共地，再核通道、波特率、时钟极性。");
            return;
        }
        ui.weak(format!(
            "共 {} 条（时间从本次采集起点算，点一行跳到波形上）",
            self.dec_items.len()
        ));

        let items = self.dec_items.clone();
        let mut goto: Option<f64> = None;
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for (i, it) in items.iter().enumerate() {
                    let (r, g, b) = it.tag.rgb();
                    let sel = self.dec_sel == Some(i);
                    let row = ui
                        .horizontal(|ui| {
                            ui.monospace(fmt_time(it.t0));
                            ui.colored_label(Color32::from_rgb(r, g, b), it.tag.label());
                            ui.label(&it.text);
                        })
                        .response;
                    if row.interact(egui::Sense::click()).clicked() {
                        self.dec_sel = Some(i);
                        goto = Some(it.t0);
                    }
                    if sel {
                        ui.separator();
                    }
                }
            });

        if let Some(t) = goto {
            let idx = t * self.rate as f64;
            let span = self.view.span;
            self.view.start = (idx - span / 2.0).clamp(0.0, (self.samples.len() as f64 - span).max(0.0));
        }
    }

    fn cfg_path() -> PathBuf {
        std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.join("hantek6022.ini")))
            .unwrap_or_else(|| PathBuf::from("hantek6022.ini"))
    }

    fn cfg_text(&self) -> String {
        format!(
            "rate={}\nwide={}\nn={}\ntrig={}\ntch={}\nrising={}\npre={:.3}\nglitch={}\nauto={}\n\
             mode={}\nsc_rate={}\nsc_vdiv={},{}\nsc_on={},{}\nsc_trig={}\nsc_tch={}\n\
             sc_rise={}\nsc_lvl={:.4}\nsc_lvl_auto={}\nsc_ch_auto={}\nfft={}\nmeas={}\nfft_log={}\n\
             dec_on={}\ndec_proto={}\nuart_ch={}\nuart_baud={}\nuart_inv={}\nuart_bits={}\n\
             uart_par={}\nuart_stop={}\ni2c_scl={}\ni2c_sda={}\ni2c_inv={}\n\
             spi_sck={}\nspi_mosi={}\nspi_miso={}\nspi_cs={}\nspi_cpol={}\nspi_cpha={}\n\
             spi_msb={}\nspi_bits={}\now_ch={}\n",
            self.rate,
            self.wide as u8,
            self.n_points,
            self.trig.enabled as u8,
            self.trig.ch.map(|c| c as i32).unwrap_or(-1),
            self.trig.rising as u8,
            self.trig.pre,
            self.trig.glitch,
            self.auto as u8,
            match self.mode {
                Mode::La => "la",
                Mode::Scope => "scope",
            },
            self.sc_rate,
            self.sc_vdiv[0],
            self.sc_vdiv[1],
            self.sc_on[0] as u8,
            self.sc_on[1] as u8,
            self.sc_trig_on as u8,
            self.sc_trig_ch,
            self.sc_trig_rise as u8,
            self.sc_trig_level,
            self.sc_level_auto as u8,
            self.sc_ch_auto as u8,
            self.show_fft as u8,
            self.show_meas as u8,
            self.fft_log as u8,
            self.show_dec as u8,
            match self.dec.proto {
                decode::Proto::Uart => "uart",
                decode::Proto::I2c => "i2c",
                decode::Proto::Spi => "spi",
                decode::Proto::OneWire => "1wire",
            },
            self.dec.uart_ch,
            self.dec.uart_baud,
            self.dec.uart_inv as u8,
            self.dec.uart_bits,
            match self.dec.uart_par {
                decode::Parity::None => "n",
                decode::Parity::Even => "e",
                decode::Parity::Odd => "o",
            },
            self.dec.uart_stop,
            self.dec.i2c_scl,
            self.dec.i2c_sda,
            self.dec.i2c_inv as u8,
            self.dec.spi_sck,
            self.dec.spi_mosi,
            self.dec.spi_miso.map(|c| c as i32).unwrap_or(-1),
            self.dec.spi_cs.map(|c| c as i32).unwrap_or(-1),
            self.dec.spi_cpol as u8,
            self.dec.spi_cpha as u8,
            self.dec.spi_msb as u8,
            self.dec.spi_bits,
            self.dec.ow_ch
        )
    }

    /// 读上一次的采样率/点数/触发设置，省得每次开软件都重调
    fn load_cfg(&mut self) {
        if let Ok(t) = std::fs::read_to_string(Self::cfg_path()) {
            for line in t.lines() {
                let Some((k, v)) = line.split_once('=') else {
                    continue;
                };
                let v = v.trim();
                match k.trim() {
                    "rate" => {
                        if let Ok(x) = v.parse() {
                            self.rate = x;
                        }
                    }
                    "wide" => self.wide = v != "0",
                    "n" => {
                        if let Ok(x) = v.parse() {
                            self.n_points = x;
                        }
                    }
                    "trig" => self.trig.enabled = v != "0",
                    "tch" => {
                        if let Ok(x) = v.parse::<i32>() {
                            self.trig.ch = if x >= 0 { Some(x as u8) } else { None };
                        }
                    }
                    "rising" => self.trig.rising = v != "0",
                    "pre" => {
                        if let Ok(x) = v.parse() {
                            self.trig.pre = x;
                        }
                    }
                    "glitch" => {
                        if let Ok(x) = v.parse() {
                            self.trig.glitch = x;
                        }
                    }
                    "auto" => self.auto = v != "0",
                    // ---------- 示波器 ----------
                    "mode" => {
                        // 只在有设备时按配置定向，避免连不上还硬切
                        self.cfg_mode = match v {
                            "scope" => Some(Mode::Scope),
                            "la" => Some(Mode::La),
                            _ => None,
                        };
                    }
                    "sc_rate" => {
                        if let Ok(x) = v.parse::<u32>() {
                            if scope::RATE_TABLE.iter().any(|(r, _)| *r == x) {
                                self.sc_rate = x;
                            }
                        }
                    }
                    "sc_vdiv" => {
                        for (i, p) in v.split(',').take(2).enumerate() {
                            if let Ok(x) = p.trim().parse::<usize>() {
                                if x < scope::VDIV_VALUES.len() {
                                    self.sc_vdiv[i] = x;
                                }
                            }
                        }
                    }
                    "sc_on" => {
                        for (i, p) in v.split(',').take(2).enumerate() {
                            self.sc_on[i] = p.trim() != "0";
                        }
                    }
                    "sc_trig" => self.sc_trig_on = v != "0",
                    "sc_tch" => {
                        if let Ok(x) = v.parse::<usize>() {
                            if x < 2 {
                                self.sc_trig_ch = x;
                            }
                        }
                    }
                    "sc_rise" => self.sc_trig_rise = v != "0",
                    "sc_lvl" => {
                        if let Ok(x) = v.parse::<f64>() {
                            self.sc_trig_level = x.clamp(0.0, 1.0);
                        }
                    }
                    "sc_lvl_auto" => self.sc_level_auto = v != "0",
                    "sc_ch_auto" => self.sc_ch_auto = v != "0",
                    "fft" => self.show_fft = v != "0",
                    "meas" => self.show_meas = v != "0",
                    "fft_log" => self.fft_log = v != "0",
                    // ---------- 协议解码 ----------
                    "dec_on" => self.show_dec = v != "0",
                    "dec_proto" => {
                        self.dec.proto = match v {
                            "i2c" => decode::Proto::I2c,
                            "spi" => decode::Proto::Spi,
                            "1wire" => decode::Proto::OneWire,
                            _ => decode::Proto::Uart,
                        }
                    }
                    "uart_ch" => {
                        if let Ok(x) = v.parse::<u8>() {
                            self.dec.uart_ch = x.min(15);
                        }
                    }
                    "uart_baud" => {
                        if let Ok(x) = v.parse::<u32>() {
                            self.dec.uart_baud = x.clamp(300, 10_000_000);
                        }
                    }
                    "uart_inv" => self.dec.uart_inv = v != "0",
                    "uart_bits" => {
                        if let Ok(x) = v.parse::<u8>() {
                            self.dec.uart_bits = x.clamp(5, 9);
                        }
                    }
                    "uart_par" => {
                        self.dec.uart_par = match v {
                            "e" => decode::Parity::Even,
                            "o" => decode::Parity::Odd,
                            _ => decode::Parity::None,
                        }
                    }
                    "uart_stop" => {
                        if let Ok(x) = v.parse::<u8>() {
                            self.dec.uart_stop = if x >= 2 { 2 } else { 1 };
                        }
                    }
                    "i2c_scl" => {
                        if let Ok(x) = v.parse::<u8>() {
                            self.dec.i2c_scl = x.min(15);
                        }
                    }
                    "i2c_sda" => {
                        if let Ok(x) = v.parse::<u8>() {
                            self.dec.i2c_sda = x.min(15);
                        }
                    }
                    "i2c_inv" => self.dec.i2c_inv = v != "0",
                    "spi_sck" => {
                        if let Ok(x) = v.parse::<u8>() {
                            self.dec.spi_sck = x.min(15);
                        }
                    }
                    "spi_mosi" => {
                        if let Ok(x) = v.parse::<u8>() {
                            self.dec.spi_mosi = x.min(15);
                        }
                    }
                    "spi_miso" => {
                        if let Ok(x) = v.parse::<i32>() {
                            self.dec.spi_miso = if x >= 0 { Some(x as u8) } else { None };
                        }
                    }
                    "spi_cs" => {
                        if let Ok(x) = v.parse::<i32>() {
                            self.dec.spi_cs = if x >= 0 { Some(x as u8) } else { None };
                        }
                    }
                    "spi_cpol" => self.dec.spi_cpol = v != "0",
                    "spi_cpha" => self.dec.spi_cpha = v != "0",
                    "spi_msb" => self.dec.spi_msb = v != "0",
                    "spi_bits" => {
                        if let Ok(x) = v.parse::<u8>() {
                            self.dec.spi_bits = x.clamp(1, 32);
                        }
                    }
                    "ow_ch" => {
                        if let Ok(x) = v.parse::<u8>() {
                            self.dec.ow_ch = x.min(15);
                        }
                    }
                    _ => {}
                }
            }
        }
        self.cfg_saved = self.cfg_text();
    }

    fn save_cfg(&mut self) {
        let t = self.cfg_text();
        if t == self.cfg_saved && Self::cfg_path().exists() {
            return;
        }
        if std::fs::write(Self::cfg_path(), &t).is_ok() {
            self.cfg_saved = t;
        }
    }

    fn save_shot(&mut self, img: &egui::ColorImage) {
        let dir = export::default_dir().join("shots");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join(format!("shot-{}.png", export::stamp()));
        match write_png(&path, img) {
            Ok(()) => {
                self.msg = format!("已保存截图 {}", path.display());
                self.msg_err = false;
            }
            Err(e) => {
                self.msg = format!("截图失败：{e}");
                self.msg_err = true;
            }
        }
    }
    fn request_capture(&mut self) {
        if self.pending {
            return; // 上一帧还没回来，别堆命令
        }
        self.pending = true;
        let _ = self.wk.tx.send(worker::Cmd::Capture {
            rate: self.rate,
            wide: self.wide,
            n: self.n_points,
        });
    }

    fn request_scope_capture(&mut self) {
        if self.pending {
            return;
        }
        self.pending = true;
        let _ = self.wk.tx.send(worker::Cmd::CaptureScope {
            rate: self.sc_rate,
            vdiv: self.sc_vdiv,
            n: 20_000,
        });
    }

    /// 8 位码 → 电压，再算 Vpp/Vrms/频率/周期/占空比/上升下降时间
    fn measure_scope(all: &[u8], vdiv: usize, rate: u32) -> ScStat {
        let fs = scope::full_scale(vdiv);
        let f = |c: u8| c as f64 / 255.0 * fs - fs / 2.0;
        // 掐掉开头一段：采集刚启动时的样点不可信（FIFO 启动瞬态）
        const SKIP: usize = 2048;
        let ch = if all.len() > SKIP * 3 { &all[SKIP..] } else { all };
        let n = ch.len().max(1) as f64;
        let mut min = f64::MAX;
        let mut max = f64::MIN;
        let mut sum = 0.0;
        let mut sq = 0.0;
        for c in ch {
            let v = f(*c);
            min = min.min(v);
            max = max.max(v);
            sum += v;
            sq += v * v;
        }
        let mean = sum / n;
        let rms = (sq / n).sqrt();
        if ch.len() < 8 {
            return ScStat {
                min,
                max,
                mean,
                rms,
                ..Default::default()
            };
        }

        // 用直方图取 5% / 95% 分位当作低/高电平，别看单点的 min/max：
        // 一个毛刺就能把中点顶到高电平上，频率会变成噪声跳变的计数（真机踩过）
        let mut hist = [0u32; 256];
        for c in ch {
            hist[*c as usize] += 1;
        }
        let total = ch.len() as u32;
        let pct = |q: f64| -> u8 {
            let target = (total as f64 * q).max(1.0) as u32;
            let mut acc = 0u32;
            for (i, &h) in hist.iter().enumerate() {
                acc += h;
                if acc >= target {
                    return i as u8;
                }
            }
            255
        };
        let lo_code = pct(0.05);
        let hi_code = pct(0.95);
        // 高低电平差不到 4 个码就当没信号（开路小信号不该报出几百 kHz）
        if hi_code.saturating_sub(lo_code) < 4 {
            return ScStat {
                min,
                max,
                mean,
                rms,
                ..Default::default()
            };
        }
        let v_lo = f(lo_code);
        let v_hi = f(hi_code);
        let pp = v_hi - v_lo;
        let mid = v_lo + pp / 2.0;
        let lvl10 = v_lo + pp * 0.1;
        let lvl90 = v_lo + pp * 0.9;

        // 上升/下降沿过中点的位置
        let mut rises: Vec<usize> = Vec::new();
        let mut falls: Vec<usize> = Vec::new();
        for i in 1..ch.len() {
            let a = f(ch[i - 1]);
            let b = f(ch[i]);
            if a < mid && b >= mid {
                rises.push(i);
            } else if a >= mid && b < mid {
                falls.push(i);
            }
        }

        // 周期：取前 8 个间隔的中位数，单个毛刺边沿不会把结果带跑
        let period = {
            let mut d: Vec<f64> = rises
                .windows(2)
                .take(8)
                .map(|w| (w[1] - w[0]) as f64 / rate as f64)
                .collect();
            d.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
            d.get(d.len() / 2).copied().unwrap_or(0.0)
        };
        let freq = if period > 0.0 {
            1.0 / period
        } else {
            // 没有两个上升沿时退回"过中点次数"估计
            let win = ch.len() as f64 / rate as f64;
            (rises.len() + falls.len()) as f64 / 2.0 / win.max(1e-12)
        };

        // 占空比：第一个上升沿到其后的第一个下降沿
        let duty = match rises.first() {
            Some(&r) => match falls.iter().find(|&&x| x > r) {
                Some(&fl) if period > 0.0 => (fl - r) as f64 / rate as f64 / period,
                _ => 0.0,
            },
            None => 0.0,
        };

        // 10%~90% 边沿时间：从前沿往前后各找一头
        let edge_time = |from: usize, rising: bool| -> f64 {
            let span = ((rate as f64 * 0.02) as usize).max(16); // 最多前后各找 20 ms
            let lo = from.saturating_sub(span);
            let hi = (from + span).min(ch.len());
            // 起点：往前找到还在 10%（上升沿）或 90%（下降沿）的位置
            let mut a = from;
            while a > lo {
                let v = f(ch[a]);
                if if rising { v <= lvl10 } else { v >= lvl90 } {
                    break;
                }
                a -= 1;
            }
            // 终点：往后找到第一次进入 90%（上升沿）或 10%（下降沿）的位置
            let mut b = from;
            while b + 1 < hi {
                b += 1;
                let v = f(ch[b]);
                if if rising { v >= lvl90 } else { v <= lvl10 } {
                    break;
                }
            }
            if b > a {
                (b - a) as f64 / rate as f64
            } else {
                0.0
            }
        };
        let rise = rises.first().map(|&r| edge_time(r, true)).unwrap_or(0.0);
        let fall = falls
            .iter()
            .find(|&&x| rises.first().is_some_and(|&r| x > r))
            .map(|&fl| edge_time(fl, false))
            .unwrap_or(0.0);

        // 高/低电平：上升沿后 30% 周期取样，下降沿后同样取样
        let (mut vtop, mut vbase) = (0.0, 0.0);
        if let Some(&r) = rises.first() {
            let hold = ((period * rate as f64 * 0.3) as usize).max(4);
            let a = r + hold / 2;
            let b = (a + hold).min(ch.len());
            if a < b {
                vtop = ch[a..b].iter().map(|&c| f(c)).sum::<f64>() / (b - a) as f64;
            }
        }
        if let Some(&fl) = falls.iter().find(|&&x| rises.first().is_some_and(|&r| x > r)) {
            let hold = ((period * rate as f64 * 0.3) as usize).max(4);
            let a = fl + hold / 2;
            let b = (a + hold).min(ch.len());
            if a < b {
                vbase = ch[a..b].iter().map(|&c| f(c)).sum::<f64>() / (b - a) as f64;
            }
        }

        ScStat {
            min,
            max,
            mean,
            rms,
            freq,
            vtop,
            vbase,
            period,
            duty,
            rise,
            fall,
        }
    }

    /// 软件触发：在选定通道里找第一个越过电平的指定边沿
    fn find_scope_trigger(&self, ch: &[u8], vdiv: usize) -> Option<usize> {
        let fs = scope::full_scale(vdiv);
        let lvl = (self.sc_trig_level * 255.0).clamp(0.0, 255.0);
        let _ = fs;
        // 迟滞：边沿前后各 8 个点要稳稳在电平两侧，挡掉毛刺误触发
        const H: usize = 8;
        let hi = lvl as u8;
        let lo = (lvl as u8).saturating_sub(2);
        for i in 1..ch.len() {
            let a = ch[i - 1];
            let b = ch[i];
            let cross = if self.sc_trig_rise {
                a < hi && b >= hi
            } else {
                a > hi && b <= lo
            };
            if !cross {
                continue;
            }
            let back = i.saturating_sub(H);
            let fwd = (i + H).min(ch.len());
            let before_ok = if self.sc_trig_rise {
                ch[back..i].iter().all(|&v| v < lo)
            } else {
                ch[back..i].iter().all(|&v| v > hi)
            };
            let after_ok = if self.sc_trig_rise {
                ch[i..fwd].iter().all(|&v| v >= lo)
            } else {
                ch[i..fwd].iter().all(|&v| v <= hi)
            };
            if before_ok && after_ok {
                return Some(i);
            }
        }
        None
    }

    fn pump(&mut self) {
        while let Ok(evt) = self.wk.rx.try_recv() {
            match evt {
                worker::Evt::State {
                    text,
                    ok,
                    connected,
                    mode,
                    version,
                } => {
                    self.conn = text;
                    self.conn_err = !ok;
                    self.connected = connected;
                    if let Some(m) = mode {
                        self.mode = m;
                    }
                    if connected {
                        let _ = version;
                        // 配置文件里指定了模式就先切过去，切完会再报一次状态
                        dbg_log(&format!("state: connected mode={:?} want={:?}", self.mode, self.cfg_mode));
                        if let Some(want) = self.cfg_mode.take() {
                            if want != self.mode {
                                self.switch_mode(want);
                                continue;
                            }
                        }
                        match self.mode {
                            Mode::La => self.request_capture(),
                            Mode::Scope => self.request_scope_capture(),
                        }
                    }
                }
                worker::Evt::ScopeData {
                    ch1,
                    ch2,
                    rate,
                    vdiv,
                    ms,
                } => {
                    self.pending = false;
                    self.capture_count += 1;
                    self.sc_rate = rate;
                    self.sc_vdiv = vdiv;
                    let st0 = Self::measure_scope(&ch1, vdiv[0], rate);
                    let st1 = Self::measure_scope(&ch2, vdiv[1], rate);
                    let len = ch1.len();
                    // 触发：按选定通道找边沿，把触发点摆到窗口 30% 处
                    if self.sc_trig_on && self.sc_ch_auto {
                        let pp = |c: &[u8]| {
                            let mn = *c.iter().min().unwrap_or(&0) as i32;
                            let mx = *c.iter().max().unwrap_or(&255) as i32;
                            mx - mn
                        };
                        if pp(&ch2) > pp(&ch1) + 3 {
                            self.sc_trig_ch = 1;
                        }
                    }
                    if self.sc_trig_on && self.sc_level_auto {
                        let ch = if self.sc_trig_ch == 0 { &ch1 } else { &ch2 };
                        let mn = *ch.iter().min().unwrap_or(&0) as f64;
                        let mx = *ch.iter().max().unwrap_or(&255) as f64;
                        self.sc_trig_level = (((mn + mx) / 2.0) / 255.0).clamp(0.02, 0.98);
                    }
                    // 选定通道没边沿时自动去另一路找，省得手动切
                    let trig = if self.sc_trig_on {
                        let (a, b) = if self.sc_trig_ch == 0 {
                            (&ch1, &ch2)
                        } else {
                            (&ch2, &ch1)
                        };
                        match self.find_scope_trigger(a, vdiv[self.sc_trig_ch]) {
                            Some(i) => Some((self.sc_trig_ch, i)),
                            None => self
                                .find_scope_trigger(b, vdiv[1 - self.sc_trig_ch])
                                .map(|i| (1 - self.sc_trig_ch, i)),
                        }
                    } else {
                        None
                    };
                    self.sc_view.trig = trig.map(|(_, i)| i);
                    self.sc_frame = Some(ScopeFrame {
                        ch1,
                        ch2,
                        rate,
                        vdiv,
                        ms,
                        st: [st0, st1],
                    });
                    self.sc_view.span = len as f64;
                    self.sc_view.start = 0.0;
                    self.sc_view.align_to_trigger(len);
                    self.msg = format!(
                        "{len} 点 · 窗口 {} · 采样 {} MSa/s · 耗时 {:.0} ms · {}",
                        fmt_time(len as f64 / rate as f64),
                        rate / 1_000_000,
                        ms,
                        match trig {
                            Some((c, i)) => format!(
                                "触发于 CH{} {} @ {}",
                                c + 1,
                                if self.sc_trig_rise { "上升沿" } else { "下降沿" },
                                fmt_time(i as f64 / rate as f64)
                            ),
                            None => "未触发（自由运行）".to_string(),
                        }
                    );
                    self.msg_err = trig.is_none() && self.sc_trig_on;
                }
                worker::Evt::Data {
                    samples,
                    rate,
                    wide,
                    ms,
                } => {
                    self.pending = false;
                    self.last_ms = ms;
                    self.capture_count += 1;
                    let lanes = if wide { 16 } else { 8 };
                    // 软件触发：先在全帧里找边沿，再决定显示窗口
                    let hit = self.trig.find(&samples, lanes);
                    self.view.trig = hit.map(|(_, i)| i);
                    self.samples = samples;
                    self.rate = rate;
                    self.wide = wide;
                    // 统计只在拿到新数据时算一次，绘制时直接用，避免每帧重扫 26 万点 × 16 路
                    self.stats = (0..lanes)
                        .map(|l| measure(&self.samples, l, rate))
                        .collect();
                    let len = self.samples.len();
                    self.view.span = len as f64;
                    self.view.start = 0.0;
                    self.view.align_to_trigger(len, self.trig.pre);
                    let bytes_per = if wide { 2.0 } else { 1.0 };
                    let tline = match hit {
                        Some((ch, i)) => format!(
                            "触发于 D{ch} {} @ {}",
                            if self.trig.rising { "上升沿" } else { "下降沿" },
                            fmt_time(i as f64 / rate as f64)
                        ),
                        None => "未触发（自由运行）".to_string(),
                    };
                    self.msg = format!(
                        "{} 点 · 窗口 {} · 采集 {:.0} ms ({:.1} MB/s) · {tline}",
                        len,
                        fmt_time(len as f64 / rate as f64),
                        ms,
                        rate as f64 * bytes_per / 1e6
                    );
                    self.msg_err = hit.is_none() && self.trig.enabled;
                }
                worker::Evt::Err(t) => {
                    self.pending = false;
                    self.msg = t;
                    self.msg_err = true;
                    self.connected = false;
                }
                worker::Evt::Note(t) => {
                    self.msg = t;
                    self.msg_err = false;
                }
            }
        }
    }

    fn sc_trig_vdiv(&self) -> usize {
        self.sc_vdiv[self.sc_trig_ch.min(1)]
    }

    /// 切模式 = 原地重灌另一套固件（驱动不变，还是 WinUSB）
    fn switch_mode(&mut self, m: Mode) {
        dbg_log(&format!("switch_mode({m:?})"));
        let name = match m {
            Mode::La => "fx2lafw-16ch-608e.fw",
            Mode::Scope => "fx2lafw-hantek-6022bl.fw",
        };
        match load_fw(name) {
            Some(bytes) => {
                self.msg = format!(
                    "正在切换到{}固件，约 2 秒…",
                    if m == Mode::Scope { "示波器" } else { "逻辑分析仪" }
                );
                self.msg_err = false;
                self.pending = false;
                let _ = self.wk.tx.send(worker::Cmd::Burn { bytes });
            }
            None => {
                self.msg = format!("找不到固件 {name}");
                self.msg_err = true;
            }
        }
    }

    fn do_export_scope(&mut self) {
        let Some(f) = &self.sc_frame else {
            self.msg = "没有数据可导出".into();
            self.msg_err = true;
            return;
        };
        let dir = export::default_dir();
        match export::write_scope_csv(&dir, &f.ch1, &f.ch2, f.rate, f.vdiv) {
            Ok(p) => {
                self.msg = format!("已导出 {}", p.display());
                self.msg_err = false;
            }
            Err(e) => {
                self.msg = format!("导出失败：{e}");
                self.msg_err = true;
            }
        }
    }

    fn do_export(&mut self, vcd: bool) {
        if self.samples.is_empty() {
            self.msg = "没有数据可导出".into();
            self.msg_err = true;
            return;
        }
        let dir = export::default_dir();
        let lanes = if self.wide { 16 } else { 8 };
        let r = if vcd {
            export::write_vcd(&dir, &self.samples, self.rate, lanes)
        } else {
            export::write_csv(&dir, &self.samples, self.rate, lanes)
        };
        match r {
            Ok(p) => {
                self.msg = format!("已导出 {}", p.display());
                self.msg_err = false;
            }
            Err(e) => {
                self.msg = format!("导出失败：{e}");
                self.msg_err = true;
            }
        }
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.pump();
        self.refresh_decode();

        // 上一帧请求的截图在这里拿到
        let shot = ctx.input(|i| {
            i.events.iter().find_map(|e| match e {
                egui::Event::Screenshot { image, .. } => Some(image.clone()),
                _ => None,
            })
        });
        if let Some(img) = shot {
            self.save_shot(&img);
        }

        egui::TopBottomPanel::top("bar").show(ctx, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label("模式");
                let la_sel = self.mode == Mode::La;
                if ui.selectable_label(la_sel, "逻辑分析仪").clicked() && !la_sel {
                    self.switch_mode(Mode::La);
                }
                let sc_sel = self.mode == Mode::Scope;
                if ui.selectable_label(sc_sel, "示波器").clicked() && !sc_sel {
                    self.switch_mode(Mode::Scope);
                }
                ui.separator();
                if ui.button("重连").clicked() {
                    let _ = self.wk.tx.send(worker::Cmd::Connect);
                }
                if ui.button("截图").clicked() {
                    self.shot_wait = true;
                }
                ui.label(match self.mode {
                    Mode::La => "（16 路数字，fx2lafw 固件）",
                    Mode::Scope => "（双通道模拟 8 位，6022BL 示波器固件）",
                });
            });

            match self.mode {
                Mode::La => {
                    ui.horizontal_wrapped(|ui| {
                        ui.label("采样率");
                        let rates = if self.wide {
                            [500_000u32, 1_000_000, 2_000_000, 4_000_000, 6_000_000, 8_000_000, 12_000_000]
                        } else {
                            [1_000_000u32, 2_000_000, 4_000_000, 8_000_000, 12_000_000, 16_000_000, 24_000_000]
                        };
                        egui::ComboBox::from_id_salt("rate")
                            .selected_text(format!("{} MHz", self.rate as f64 / 1e6))
                            .show_ui(ui, |ui| {
                                for r in rates {
                                    ui.selectable_value(
                                        &mut self.rate,
                                        r,
                                        format!("{} MHz", r as f64 / 1e6),
                                    );
                                }
                            });

                        ui.label("位宽");
                        ui.selectable_value(&mut self.wide, true, "16");
                        ui.selectable_value(&mut self.wide, false, "8");

                        ui.label("点数");
                        egui::ComboBox::from_id_salt("n")
                            .selected_text(format!("{}", self.n_points))
                            .show_ui(ui, |ui| {
                                for n in [65_536usize, 131_072, 262_144, 524_288, 1_048_576] {
                                    ui.selectable_value(&mut self.n_points, n, n.to_string());
                                }
                            });

                        if ui.button("采集").clicked() {
                            self.request_capture();
                        }
                        ui.checkbox(&mut self.auto, "连续");
                        if ui.button("全览").clicked() {
                            self.view.reset(self.samples.len());
                        }
                        ui.separator();
                        ui.checkbox(&mut self.show_dec, "解码");
                        if ui.button("CSV").clicked() {
                            self.do_export(false);
                        }
                        if ui.button("VCD").clicked() {
                            self.do_export(true);
                        }
                    });

                    ui.horizontal_wrapped(|ui| {
                        ui.checkbox(&mut self.trig.enabled, "触发");
                        egui::ComboBox::from_id_salt("tch")
                            .selected_text(match self.trig.ch {
                                None => "自动".to_string(),
                                Some(c) => format!("D{c}"),
                            })
                            .show_ui(ui, |ui| {
                                ui.selectable_value(
                                    &mut self.trig.ch,
                                    None,
                                    "自动（第一个有跳变的）",
                                );
                                for c in 0..(if self.wide { 16 } else { 8 }) {
                                    ui.selectable_value(&mut self.trig.ch, Some(c), format!("D{c}"));
                                }
                            });
                        ui.selectable_value(&mut self.trig.rising, true, "上升沿");
                        ui.selectable_value(&mut self.trig.rising, false, "下降沿");

                        ui.label("预触发");
                        ui.add(
                            egui::Slider::new(&mut self.trig.pre, 0.0..=0.95)
                                .show_value(true)
                                .custom_formatter(|v, _| format!("{:.0}%", v * 100.0)),
                        );
                        ui.label("滤毛刺");
                        ui.add(egui::Slider::new(&mut self.trig.glitch, 1..=64).suffix(" 样点"));
                        if ui.button("对齐触发").clicked() {
                            self.view.align_to_trigger(self.samples.len(), self.trig.pre);
                        }
                    });
                }
                Mode::Scope => {
                    ui.horizontal_wrapped(|ui| {
                        ui.label("采样率");
                        egui::ComboBox::from_id_salt("sc_rate")
                            .selected_text(fmt_sample_rate(self.sc_rate))
                            .show_ui(ui, |ui| {
                                for (r, _) in scope::RATE_TABLE {
                                    ui.selectable_value(&mut self.sc_rate, r, fmt_sample_rate(r));
                                }
                            });

                        for ci in 0..2 {
                            ui.label(format!("CH{} 档位", ci + 1));
                            egui::ComboBox::from_id_salt(format!("vdiv{ci}"))
                                .selected_text(format!(
                                    "{:.2} V/格",
                                    scope::vdiv_per_div(self.sc_vdiv[ci])
                                ))
                                .show_ui(ui, |ui| {
                                    for (i, _) in scope::VDIV_VALUES.iter().enumerate() {
                                        ui.selectable_value(
                                            &mut self.sc_vdiv[ci],
                                            i,
                                            format!("{:.2} V/格", scope::vdiv_per_div(i)),
                                        );
                                    }
                                });
                            ui.checkbox(&mut self.sc_on[ci], "开");
                        }

                        if ui.button("采集").clicked() {
                            self.request_scope_capture();
                        }
                        ui.checkbox(&mut self.auto, "连续");
                        if ui.button("全览").clicked() {
                            if let Some(f) = &self.sc_frame {
                                let n = f.ch1.len();
                                self.sc_view.reset(n);
                            }
                        }
                        ui.separator();
                        ui.checkbox(&mut self.show_meas, "测量");
                        ui.checkbox(&mut self.show_fft, "频谱");
                        if ui.button("CSV").clicked() {
                            self.do_export_scope();
                        }
                    });

                    ui.horizontal_wrapped(|ui| {
                        ui.checkbox(&mut self.sc_trig_on, "触发");
                        ui.label("通道");
                        ui.selectable_value(&mut self.sc_trig_ch, 0, "CH1");
                        ui.selectable_value(&mut self.sc_trig_ch, 1, "CH2");
                        ui.selectable_value(&mut self.sc_trig_rise, true, "上升沿");
                        ui.selectable_value(&mut self.sc_trig_rise, false, "下降沿");
                        ui.label("电平");
                        let trig_fs = scope::full_scale(self.sc_trig_vdiv());
                        let r = ui.add(
                            egui::Slider::new(&mut self.sc_trig_level, 0.0..=1.0)
                                .show_value(true)
                                .custom_formatter(move |v, _| {
                                    format!("{:+.2} V", v * trig_fs - trig_fs / 2.0)
                                }),
                        );
                        if r.changed() && ui.input(|i| i.pointer.any_down()) {
                            // 只有真的手动拖过才关掉自动电平；
                            // 程序自己每帧算出来的电平不该被当成"用户改过"
                            self.sc_level_auto = false;
                        }
                        if ui.button("对齐触发").clicked() {
                            if let Some(f) = &self.sc_frame {
                                let n = f.ch1.len();
                                self.sc_view.align_to_trigger(n);
                            }
                        }
                    });
                }
            }
        });
        egui::TopBottomPanel::bottom("status").show(ctx, |ui| {
            ui.horizontal(|ui| {
                let col = if self.conn_err {
                    Color32::from_rgb(255, 123, 114)
                } else {
                    Color32::from_rgb(126, 231, 135)
                };
                ui.colored_label(col, &self.conn);
                ui.separator();
                let mc = if self.msg_err {
                    Color32::from_rgb(255, 123, 114)
                } else {
                    Color32::GRAY
                };
                ui.colored_label(mc, &self.msg);
                if self.mode == Mode::Scope {
                    if let Some(fr) = &self.sc_frame {
                        for ci in 0..2 {
                            let st = fr.st[ci];
                            ui.separator();
                            ui.label(format!(
                                "CH{} {:.2}Vpp {:.2}Vrms {}",
                                ci + 1,
                                st.max - st.min,
                                st.rms,
                                fmt_freq(st.freq)
                            ));
                        }
                    }
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if self.pending {
                        ui.spinner();
                    }
                    ui.label(format!("#{}", self.capture_count));
                });
            });
        });

        if self.mode == Mode::La && self.show_dec {
            egui::SidePanel::right("dec")
                .resizable(true)
                .default_width(268.0)
                .show(ctx, |ui| self.dec_panel(ui));
        }

        if self.mode == Mode::Scope {
            if self.show_meas {
                egui::SidePanel::right("meas")
                    .resizable(true)
                    .default_width(212.0)
                    .show(ctx, |ui| self.meas_panel(ui));
            }
            if self.show_fft {
                egui::TopBottomPanel::bottom("fft")
                    .resizable(true)
                    .default_height(190.0)
                    .min_height(90.0)
                    .show(ctx, |ui| {
                        ui.horizontal(|ui| {
                            ui.checkbox(&mut self.fft_log, "对数频率轴");
                            ui.weak("（线性轴上 1 kHz 只剩半个像素，看不出基波）");
                        });
                        let h = (ui.available_height() - 4.0).max(70.0);
                        let mut specs: Vec<(fft::Spectrum, Color32)> = Vec::new();
                        if let Some(fr) = &self.sc_frame {
                            for ci in 0..2 {
                                if !self.sc_on[ci] {
                                    continue;
                                }
                                let ch = if ci == 0 { &fr.ch1 } else { &fr.ch2 };
                                if let Some(sp) =
                                    fft::compute(ch, fr.rate, scope::full_scale(fr.vdiv[ci]))
                                {
                                    specs.push((sp, fft::chan_color(ci)));
                                }
                            }
                            fft::draw(ui, &specs, fr.rate, h, self.fft_log);
                        } else {
                            fft::draw(ui, &specs, self.sc_rate, h, self.fft_log);
                        }
                    });
            }
        }

        egui::CentralPanel::default().show(ctx, |ui| {
            let h = ui.available_height();
            let (resp, painter) = ui.allocate_painter(
                egui::Vec2::new(ui.available_width(), h),
                egui::Sense::click_and_drag(),
            );
            match self.mode {
                Mode::La => plot::draw(
                    ui,
                    &painter,
                    resp,
                    &self.samples,
                    &self.stats,
                    &mut self.view,
                    self.rate,
                    self.wide,
                    &self.dec_items,
                    self.dec_sel,
                ),
                Mode::Scope => {
                    let ch_on = self.sc_on;
                    let frame = self.sc_frame.take();
                    if let Some(fr) = frame.as_ref() {
                        let sf = scope_plot::Frame {
                            ch1: &fr.ch1,
                            ch2: &fr.ch2,
                            rate: fr.rate,
                            vdiv: fr.vdiv,
                            ch_on,
                        };
                        scope_plot::draw(ui, &painter, resp, &sf, &mut self.sc_view);
                    } else {
                        let sf = scope_plot::Frame {
                            ch1: &[],
                            ch2: &[],
                            rate: self.sc_rate,
                            vdiv: self.sc_vdiv,
                            ch_on,
                        };
                        scope_plot::draw(ui, &painter, resp, &sf, &mut self.sc_view);
                    }
                    self.sc_frame = frame;
                }
            }
        });

        // 快捷键：空格采集 / F 全览 / C CSV / V VCD / S 截图 / Esc 清游标
        let keys = ctx.input(|i| {
            (
                i.key_pressed(egui::Key::Space),
                i.key_pressed(egui::Key::F),
                i.key_pressed(egui::Key::C),
                i.key_pressed(egui::Key::V),
                i.key_pressed(egui::Key::S),
                i.key_pressed(egui::Key::Escape),
            )
        });
        if keys.0 {
            match self.mode {
                Mode::La => self.request_capture(),
                Mode::Scope => self.request_scope_capture(),
            }
        }
        if keys.1 {
            match self.mode {
                Mode::La => self.view.reset(self.samples.len()),
                Mode::Scope => {
                    if let Some(f) = &self.sc_frame {
                        let n = f.ch1.len();
                        self.sc_view.reset(n);
                    }
                }
            }
        }
        if keys.2 {
            match self.mode {
                Mode::La => self.do_export(false),
                Mode::Scope => self.do_export_scope(),
            }
        }
        if keys.3 && self.mode == Mode::La {
            self.do_export(true);
        }
        if keys.4 {
            self.shot_wait = true;
        }
        if keys.5 {
            self.view.a = None;
            self.view.b = None;
            self.sc_view.a = None;
            self.sc_view.b = None;
        }

        if self.auto_shot && self.capture_count > 0 {
            self.auto_shot = false;
            self.shot_wait = true;
        }
        if self.shot_wait {
            self.shot_wait = false;
            ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::UserData::default()));
            // 截图由后端在帧末抓取，事件下一帧才到；主动要求重绘，否则事件会一直等着
            ctx.request_repaint();
        }
        self.save_cfg();

        if self.auto && self.connected {
            match self.mode {
                Mode::La => self.request_capture(),
                Mode::Scope => self.request_scope_capture(),
            }
            ctx.request_repaint_after(std::time::Duration::from_millis(16));
        } else if self.pending {
            ctx.request_repaint_after(std::time::Duration::from_millis(16));
        }
    }
}

/// 供测试/命令行用：把一帧的统计打到 stdout（--stats 模式）
pub fn print_stats(samples: &[u16], rate: u32, lanes: usize) {
    let t = Instant::now();
    for lane in 0..lanes {
        let st = measure(samples, lane, rate);
        if st.edges > 0 {
            println!(
                "D{lane}: {} 边沿, {:.1}% 高, {}",
                st.edges,
                st.high_pct,
                fmt_freq(st.freq)
            );
        }
    }
    println!("统计耗时 {:.1} ms", t.elapsed().as_secs_f64() * 1000.0);
}
/// 命令行基准：连采集 n 帧，报每帧耗时与吞吐
fn bench() {
    let n: usize = std::env::args()
        .nth(2)
        .and_then(|s| s.parse().ok())
        .unwrap_or(20);
    let info = match usb::probe() {
        Ok(usb::Found::La(i)) => i,
        Ok(other) => {
            println!("设备状态不对：{other:?}");
            return;
        }
        Err(e) => {
            println!("枚举失败：{e:#}");
            return;
        }
    };
    let mut dev = match la::La::open(&info) {
        Ok(d) => d,
        Err(e) => {
            println!("打开失败：{e:#}");
            return;
        }
    };
    println!("设备 {} · 固件 {}.{}", dev.info_tag, dev.version.0, dev.version.1);

    for (rate, wide, pts) in [
        (1_000_000u32, true, 262_144usize),
        (12_000_000, true, 262_144),
        (24_000_000, false, 262_144),
        (1_000_000, true, 1_048_576),
    ] {
        let mut ok = 0;
        let mut worst = 0.0f64;
        let mut total = 0.0f64;
        let t_all = Instant::now();
        for _ in 0..n {
            let t0 = Instant::now();
            match dev.capture(pts, rate, wide, 4000) {
                Ok(s) => {
                    let ms = t0.elapsed().as_secs_f64() * 1000.0;
                    worst = worst.max(ms);
                    total += ms;
                    ok += 1;
                    if ok == 1 {
                        let lanes = if wide { 16 } else { 8 };
                        print_stats(&s, rate, lanes);
                    }
                }
                Err(e) => {
                    println!("  失败：{e:#}");
                }
            }
        }
        if ok > 0 {
            let mbps = rate as f64 * if wide { 2.0 } else { 1.0 } / 1e6;
            println!(
                "{} MHz × {} 位 × {} 点：{} 帧成功，平均 {:.0} ms/帧，最慢 {:.0} ms，{:.1} MB/s，总 {:.1} s",
                rate / 1_000_000,
                if wide { 16 } else { 8 },
                pts,
                ok,
                total / ok as f64,
                worst,
                mbps,
                t_all.elapsed().as_secs_f64()
            );
        }
    }
}
/// 把 egui 抓到的 RGBA 帧写成 PNG
fn write_png(path: &std::path::Path, img: &egui::ColorImage) -> anyhow::Result<()> {
    let file = std::fs::File::create(path)?;
    let mut enc = png::Encoder::new(
        std::io::BufWriter::new(file),
        img.width() as u32,
        img.height() as u32,
    );
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    let mut wr = enc.write_header()?;
    let mut buf = Vec::with_capacity(img.pixels.len() * 4);
    for p in &img.pixels {
        buf.extend_from_slice(&[p.r(), p.g(), p.b(), p.a()]);
    }
    wr.write_image_data(&buf)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn png_roundtrip() {
        let dir = std::env::temp_dir().join("hantek6022-png-test");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.png");
        let img = egui::ColorImage::new([4, 3], Color32::from_rgb(10, 20, 30));
        write_png(&path, &img).unwrap();
        let dec = png::Decoder::new(std::fs::File::open(&path).unwrap());
        let mut rd = dec.read_info().unwrap();
        let mut buf = vec![0; rd.output_buffer_size()];
        let info = rd.next_frame(&mut buf).unwrap();
        assert_eq!((info.width, info.height), (4, 3));
        assert_eq!(&buf[0..3], &[10, 20, 30]);
    }
}
/// 把固件换成示波器固件并试采一帧（联调用）
/// 解码联调：真机采一帧然后解码，把结果打到 stdout
fn dec_test() {
    let args: Vec<String> = std::env::args().collect();
    let proto = args.get(2).cloned().unwrap_or_else(|| "uart".into());
    let ch: u8 = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(0);
    let baud: u32 = args.get(4).and_then(|s| s.parse().ok()).unwrap_or(115_200);

    println!("{:?}", usb::list().map(|v| v.iter().map(|i| (i.tag(), i.dev_version)).collect::<Vec<_>>()));
    if !matches!(usb::probe(), Ok(usb::Found::La(_))) {
        let Some(fw) = load_fw("fx2lafw-16ch-608e.fw") else {
            println!("找不到逻辑分析仪固件");
            return;
        };
        println!("灌逻辑分析仪固件（{} 字节）", fw.len());
        if let Err(e) = la::upload_firmware(&fw) {
            println!("灌固件失败：{e:#}");
            return;
        }
    }
    let info = match usb::probe() {
        Ok(usb::Found::La(i)) => i,
        Ok(o) => {
            println!("不是逻辑分析仪模式：{o:?}");
            return;
        }
        Err(e) => {
            println!("枚举失败：{e:#}");
            return;
        }
    };
    let mut dev = match la::La::open(&info) {
        Ok(d) => d,
        Err(e) => {
            println!("打开失败：{e:#}");
            return;
        }
    };
    let rate = 1_000_000u32;
    let n = 131_072usize;
    let samples = match dev.capture(n, rate, true, 4000) {
        Ok(s) => s,
        Err(e) => {
            println!("采集失败：{e:#}");
            return;
        }
    };
    let mut cfg = decode::Cfg {
        uart_ch: ch,
        uart_baud: baud,
        i2c_scl: 1,
        i2c_sda: 0,
        spi_sck: 1,
        spi_mosi: 0,
        spi_miso: Some(2),
        spi_cs: Some(3),
        ..decode::Cfg::default()
    };
    cfg.proto = match proto.as_str() {
        "i2c" => decode::Proto::I2c,
        "spi" => decode::Proto::Spi,
        "ow" | "1wire" => decode::Proto::OneWire,
        _ => decode::Proto::Uart,
    };
    let items = decode::decode(&samples, rate, &cfg);
    println!(
        "{} / {} 采样 {} 点 @ {} Sa/s → 解出 {} 条",
        cfg.proto.name(),
        baud,
        samples.len(),
        rate,
        items.len()
    );
    for it in items.iter().take(40) {
        println!("  {:>12}  {:<5} {}", fmt_time(it.t0), it.tag.label(), it.text);
    }
}

fn scope_test() {
    let n: usize = std::env::args()
        .nth(2)
        .and_then(|s| s.parse().ok())
        .unwrap_or(100_000);

    println!("{:?}", usb::list().map(|v| v.iter().map(|i| (i.tag(), i.dev_version, i.serial.clone())).collect::<Vec<_>>()));

    // 已经在跑示波器固件就别再灌一遍，重复灌写会让设备掉一会儿
    let already = matches!(usb::probe(), Ok(usb::Found::Scope(_)));
    if !already {
    let Some(fw) = load_fw("fx2lafw-hantek-6022bl.fw") else {
        println!("找不到示波器固件");
        return;
    };
    println!("灌示波器固件（{} 字节）", fw.len());
    if let Err(e) = la::upload_firmware(&fw) {
        println!("灌固件失败：{e:#}");
        return;
    }
    }

    let info = match usb::probe() {
        Ok(usb::Found::Scope(i)) | Ok(usb::Found::La(i)) => i,
        Ok(other) => {
            println!("枚举结果不对：{other:?}");
            return;
        }
        Err(e) => {
            println!("枚举失败：{e:#}");
            return;
        }
    };
    println!("设备 {} bcdDevice=0x{:04X}", info.tag(), info.dev_version);

    let mut sc = match scope::Scope::open(&info) {
        Ok(s) => s,
        Err(e) => {
            println!("打开失败：{e:#}");
            return;
        }
    };
    let rate = 8_000_000u32;
    let vdiv = [0usize, 0usize];
    let t0 = Instant::now();
    match sc.capture(n, rate, vdiv, 4000) {
        Ok((ch1, ch2)) => {
            let ms = t0.elapsed().as_secs_f64() * 1000.0;
            for (name, ch) in [("CH1", &ch1), ("CH2", &ch2)] {
                let mn = *ch.iter().min().unwrap();
                let mx = *ch.iter().max().unwrap();
                let avg: f64 = ch.iter().map(|v| *v as f64).sum::<f64>() / ch.len() as f64;
                let fs = scope::full_scale(vdiv[0]);
                println!(
                    "{name}: min={mn} max={mx} avg={avg:.1} → {:.2} Vpp, 中点 {:.3} V",
                    (mx - mn) as f64 / 255.0 * fs,
                    (avg / 255.0 * fs) - fs / 2.0
                );
            }
            // 过中点次数 → 粗略频率
            let mid = (ch1.iter().map(|v| *v as u32).sum::<u32>() / ch1.len() as u32) as u8;
            let cross = ch1.windows(2).filter(|w| (w[0] < mid) != (w[1] < mid)).count();
            let win = n as f64 / rate as f64;
            println!(
                "{} 样点 @ {} MHz，窗口 {:.3} ms，耗时 {:.0} ms，过中点 {} 次 → 约 {:.1} Hz",
                n,
                rate / 1_000_000,
                win * 1000.0,
                ms,
                cross,
                cross as f64 / 2.0 / win
            );
            // 自动测量结果 + 边沿诊断
            for (name, ch) in [("CH1", &ch1), ("CH2", &ch2)] {
                let st = App::measure_scope(ch, vdiv[0], rate);
                println!(
                    "{name} 测量: Vpp={:.3} Vtop={:+.3} Vbase={:+.3} 频率={:.1} Hz 周期={:.1} µs 占空比={:.1}% 上升={:.2} µs 下降={:.2} µs",
                    st.max - st.min,
                    st.vtop,
                    st.vbase,
                    st.freq,
                    st.period * 1e6,
                    st.duty * 100.0,
                    st.rise * 1e6,
                    st.fall * 1e6
                );
                let mid_code = ((st.min + st.max) / 2.0 / scope::full_scale(vdiv[0])
                    * 255.0
                    + 127.5) as u8;
                let cross_idx: Vec<usize> = ch
                    .windows(2)
                    .enumerate()
                    .filter(|(_, w)| w[0] < mid_code && w[1] >= mid_code)
                    .map(|(i, _)| i)
                    .take(12)
                    .collect();
                println!("{name} 中点码={mid_code} 前 12 个上升沿: {cross_idx:?}");
                // 大幅跳变位置（真正的边沿），看间距就知道真实周期
                let jumps: Vec<usize> = ch
                    .windows(2)
                    .enumerate()
                    .filter(|(_, w)| {
                        (w[0] as i32 - w[1] as i32).abs() >= 15
                    })
                    .map(|(i, _)| i)
                    .take(20)
                    .collect();
                println!("{name} 大幅跳变位置: {jumps:?}");
            }
        }
        Err(e) => println!("采集失败：{e:#}"),
    }
    sc.stop();
}

/// 排障日志：写到 exe 同级的 debug.log（无控制台时也能看）
fn dbg_log(s: &str) {
    use std::io::Write;
    if std::env::var("HANTEK_DEBUG").is_err() {
        return;
    }
    let p = std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(|d| d.join("debug.log")))
        .unwrap_or_else(|| std::path::PathBuf::from("debug.log"));
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(p) {
        let _ = writeln!(f, "{s}");
    }
}

/// 取固件：优先用 exe 旁的 data/fw（现场替换用），没有就用编进 exe 的那份
fn load_fw(name: &str) -> Option<Vec<u8>> {
    if let Some(p) = find_fw_named(name) {
        if let Ok(b) = std::fs::read(&p) {
            return Some(b);
        }
    }
    fw::by_name(name).map(|b| b.to_vec())
}

/// 按文件名在常见位置找固件
fn find_fw_named(name: &str) -> Option<String> {
    let mut cands: Vec<std::path::PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            cands.push(dir.join("data/fw").join(name));
        }
    }
    cands.push(std::path::PathBuf::from("data/fw").join(name));
    cands.push(std::path::PathBuf::from("../../data/fw").join(name));
    cands.push(
        std::path::PathBuf::from("D:/Hantek6022Host/dist/Hantek6022Studio/data/fw").join(name),
    );
    cands
        .into_iter()
        .find(|p| p.exists())
        .map(|p| p.to_string_lossy().to_string())
}
/// 采样率显示：>=1 MHz 用 MSa/s，否则 kSa/s
fn fmt_sample_rate(r: u32) -> String {
    if r >= 1_000_000 {
        format!("{} MSa/s", r / 1_000_000)
    } else {
        format!("{} kSa/s", r / 1000)
    }
}