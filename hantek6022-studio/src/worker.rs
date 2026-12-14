//! 采集线程：设备句柄归它独占，界面只发命令、收数据。
//!
//! 两种模式共用这条线程：逻辑分析仪走 fx2lafw 16ch 固件，示波器走
//! hantek-6022bl 模拟固件。设备同一时刻只能跑一套固件，所以「切模式」
//! 本质就是整片重灌 RAM —— 驱动不用换，还是那个 WinUSB。

use crate::{la, scope, usb};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::thread;
use std::time::Instant;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    La,
    Scope,
}

pub enum Cmd {
    Connect,
    /// 灌固件并重连；灌完跑的是哪套固件由固件本身决定
    Burn { bytes: Vec<u8> },
    Capture { rate: u32, wide: bool, n: usize },
    CaptureScope { rate: u32, vdiv: [usize; 2], n: usize },
}

pub enum Evt {
    State {
        text: String,
        ok: bool,
        connected: bool,
        mode: Option<Mode>,
        version: Option<(u8, u8)>,
    },
    Data {
        samples: Vec<u16>,
        rate: u32,
        wide: bool,
        ms: f64,
    },
    ScopeData {
        ch1: Vec<u8>,
        ch2: Vec<u8>,
        rate: u32,
        vdiv: [usize; 2],
        ms: f64,
    },
    Err(String),
    Note(String),
}

enum Dev {
    La(la::La),
    Scope(scope::Scope),
}

pub struct Worker {
    pub tx: Sender<Cmd>,
    pub rx: Receiver<Evt>,
}

impl Worker {
    pub fn spawn() -> Self {
        let (ctx, crx) = channel::<Cmd>();
        let (etx, erx) = channel::<Evt>();

        thread::spawn(move || {
            let mut dev: Option<Dev> = None;
            while let Ok(cmd) = crx.recv() {
                match cmd {
                    Cmd::Connect => {
                        dev = None;
                        dev = connect(&etx);
                    }
                    Cmd::Burn { bytes } => {
                        // 必须先放掉手里的设备句柄：WinUSB 接口还被自己占着时，
                        // 固件上传的批量写会被拒（之前"点模式没反应"就是这个）
                        dev = None;
                        match la::upload_firmware(&bytes) {
                        Ok(()) => {
                            let _ = etx.send(Evt::Note(format!(
                                "固件已灌入（{} 字节），设备重新枚举完成",
                                bytes.len()
                            )));
                            dev = connect(&etx);
                        }
                            Err(e) => {
                                let _ = etx.send(Evt::Err(format!("灌固件失败：{e:#}")));
                                dev = None;
                            }
                        }
                    }
                    Cmd::Capture { rate, wide, n } => {
                        if dev.is_none() {
                            dev = connect(&etx);
                        }
                        let mut drop_dev = false;
                        match dev.as_mut() {
                            Some(Dev::La(d)) => {
                                let t0 = Instant::now();
                                match d.capture(n, rate, wide, 4000) {
                                    Ok(samples) => {
                                        let _ = etx.send(Evt::Data {
                                            samples,
                                            rate,
                                            wide,
                                            ms: t0.elapsed().as_secs_f64() * 1000.0,
                                        });
                                    }
                                    Err(e) => {
                                        let _ = etx.send(Evt::Err(format!("采集失败：{e:#}")));
                                        drop_dev = true;
                                    }
                                }
                            }
                            Some(Dev::Scope(_)) => {
                                let _ = etx.send(Evt::Err(
                                    "现在是示波器固件，切回逻辑分析仪固件才能采数字通道".into(),
                                ));
                            }
                            None => {}
                        }
                        if drop_dev {
                            dev = None;
                        }
                    }
                    Cmd::CaptureScope { rate, vdiv, n } => {
                        if dev.is_none() {
                            dev = connect(&etx);
                        }
                        let mut drop_dev = false;
                        match dev.as_mut() {
                            Some(Dev::Scope(d)) => {
                                let t0 = Instant::now();
                                match d.capture(n, rate, vdiv, 4000) {
                                    Ok((ch1, ch2)) => {
                                        let _ = etx.send(Evt::ScopeData {
                                            ch1,
                                            ch2,
                                            rate,
                                            vdiv,
                                            ms: t0.elapsed().as_secs_f64() * 1000.0,
                                        });
                                    }
                                    Err(e) => {
                                        let _ = etx.send(Evt::Err(format!("采集失败：{e:#}")));
                                        drop_dev = true;
                                    }
                                }
                            }
                            Some(Dev::La(_)) => {
                                let _ = etx.send(Evt::Err(
                                    "现在是逻辑分析仪固件，切到示波器固件才能采模拟通道".into(),
                                ));
                            }
                            None => {}
                        }
                        if drop_dev {
                            dev = None;
                        }
                    }
                }
            }
        });

        Self { tx: ctx, rx: erx }
    }
}

fn connect(etx: &Sender<Evt>) -> Option<Dev> {
    match usb::probe() {
        Ok(usb::Found::La(info)) => match la::La::open(&info) {
            Ok(d) => {
                let v = d.version;
                let _ = etx.send(Evt::State {
                    text: format!("逻辑分析仪 {} · 固件 {}.{}", d.info_tag, v.0, v.1),
                    ok: true,
                    connected: true,
                    mode: Some(Mode::La),
                    version: Some(v),
                });
                Some(Dev::La(d))
            }
            Err(e) => {
                let _ = etx.send(Evt::State {
                    text: format!("打开失败：{e:#}"),
                    ok: false,
                    connected: false,
                    mode: None,
                    version: None,
                });
                None
            }
        },
        Ok(usb::Found::Scope(info)) => match scope::Scope::open(&info) {
            Ok(d) => {
                let _ = etx.send(Evt::State {
                    text: format!("示波器 {} · 双通道 8 位", d.info_tag),
                    ok: true,
                    connected: true,
                    mode: Some(Mode::Scope),
                    version: None,
                });
                Some(Dev::Scope(d))
            }
            Err(e) => {
                let _ = etx.send(Evt::State {
                    text: format!("示波器打开失败：{e:#}"),
                    ok: false,
                    connected: false,
                    mode: None,
                    version: None,
                });
                None
            }
        },
        Ok(usb::Found::Cold(info)) => {
            let _ = etx.send(Evt::State {
                text: format!("设备处于冷态 {}，点「灌固件」开始", info.tag()),
                ok: true,
                connected: false,
                mode: None,
                version: None,
            });
            None
        }
        Ok(usb::Found::Nothing) => {
            let _ = etx.send(Evt::State {
                text: "没找到设备：检查 USB 线、H/P 按钮位置、WinUSB 驱动".into(),
                ok: false,
                connected: false,
                mode: None,
                version: None,
            });
            None
        }
        Ok(usb::Found::Unknown(info)) => {
            let _ = etx.send(Evt::State {
                text: format!("未知设备 {}", info.tag()),
                ok: false,
                connected: false,
                mode: None,
                version: None,
            });
            None
        }
        Err(e) => {
            let _ = etx.send(Evt::State {
                text: format!("枚举失败：{e:#}"),
                ok: false,
                connected: false,
                mode: None,
                version: None,
            });
            None
        }
    }
}