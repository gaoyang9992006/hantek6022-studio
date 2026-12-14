//! fx2lafw 协议：固件上传、启动采集、bulk 读、解码成 16 位样点。
//!
//! 协议（厂商请求）：
//!   0xA0 OUT  写片内 RAM，value=地址低 16 位，index=地址高 16 位（灌固件用）
//!   0xB0 IN   2 字节 固件版本 (major, minor)
//!   0xB1 OUT  3 字节 {flags, delay_h, delay_l}
//!             flags bit4=CLK_CTL2 bit5=16bit bit6=48MHz
//!             采样周期 ≈ (delay+1) 个 48MHz 时钟
//! 数据：bulk IN EP 0x82，16 位模式 2 字节/样点小端（低=PB=D0~D7，高=PD=D8~D15）

use crate::usb;
use anyhow::{anyhow, Context, Result};
use nusb::transfer::{Bulk, In};
use nusb::{Device, Interface, MaybeFuture};
use std::time::{Duration, Instant};

pub const CMD_RAM: u8 = 0xA0;
pub const CMD_VERSION: u8 = 0xB0;
pub const CMD_START: u8 = 0xB1;

pub const FLAG_16BIT: u8 = 1 << 5;
pub const FLAG_CLK48: u8 = 1 << 6;

pub const CLK: u32 = 48_000_000;
pub const EP_IN: u8 = 0x82;
pub const CPUCS: u16 = 0xE600;

/// USB 2.0 bulk 实测天花板 22~25 MB/s，超过就喂不满 FIFO
pub const MAX_MBPS: f64 = 25_000_000.0;

pub struct La {
    #[allow(dead_code)]
    pub dev: Device,
    pub iface: Interface,
    pub version: (u8, u8),
    pub info_tag: String,
}

impl La {
    pub fn open(info: &usb::Info) -> Result<Self> {
        let (dev, iface) = usb::open_la(info)?;
        let version = match usb::vendor_in(&iface, CMD_VERSION, 2) {
            Ok(v) if v.len() >= 2 => (v[0], v[1]),
            _ => (0, 0),
        };
        Ok(Self {
            dev,
            iface,
            version,
            info_tag: format!("{} {}", info.tag(), info.serial),
        })
    }

    fn start(&self, rate: u32, wide: bool) -> Result<()> {
        let flags = FLAG_CLK48 | if wide { FLAG_16BIT } else { 0 };
        let n = ((CLK as f64 / rate as f64).round().max(1.0) as u32).clamp(1, 0xFFFF);
        let period = n - 1;
        usb::vendor_out(
            &self.iface,
            CMD_START,
            &[flags, (period >> 8) as u8, (period & 0xFF) as u8],
            0,
            0,
        )
    }

    /// 采 n 个样点。一次 bulk 传输尽量拿满：固件里 GPIF 在 FIFO 满时会停，
    /// 小块循环读会卡在第一块，必须一次性要大块。
    pub fn capture(
        &mut self,
        n: usize,
        rate: u32,
        wide: bool,
        timeout_ms: u64,
    ) -> Result<Vec<u16>> {
        let step = if wide { 2 } else { 1 };
        let need = n * step;
        let mbps = rate as f64 * step as f64;
        if mbps > MAX_MBPS {
            return Err(anyhow!(
                "{} MHz × {} 位 = {:.1} MB/s，超过 USB 实测上限 25 MB/s；降采样率或切 8 位",
                rate / 1_000_000,
                if wide { 16 } else { 8 },
                mbps / 1e6
            ));
        }

        // 上一轮没收干净时（比如软件触发没等到边沿就放弃），残留 IRP 会让首读挂住；
        // 重开 EP、重新 start 一次基本都能成功，和 Python 版的重试策略一致。
        let mut raw: Vec<u8> = Vec::new();
        let mut last_err: Option<anyhow::Error> = None;
        for attempt in 0..2 {
            self.start(rate, wide)?;
            let mut ep = self
                .iface
                .endpoint::<Bulk, In>(EP_IN)
                .context("接口里没有 EP 0x82，固件可能不是 fx2lafw")?;
            raw.clear();
            raw.reserve(need);
            let deadline = Instant::now() + Duration::from_millis(timeout_ms);
            let mut err: Option<anyhow::Error> = None;
            while raw.len() < need {
                let left = need - raw.len();
                let buf = ep.allocate(left);
                let comp = ep.transfer_blocking(buf, Duration::from_millis(1500));
                match comp.status {
                    Ok(()) => {}
                    Err(e) => {
                        err = Some(anyhow!("EP 0x82 读失败：{e:?}（多半是 FIFO 溢出）"));
                        break;
                    }
                }
                let got = comp.buffer.len();
                if got == 0 {
                    break;
                }
                raw.extend_from_slice(&comp.buffer[..]);
                if Instant::now() > deadline {
                    break;
                }
            }
            if err.is_none() && raw.len() >= need {
                last_err = None;
                break;
            }
            last_err = err;
            if attempt == 0 {
                drop(ep);
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        if let Some(e) = last_err {
            if raw.len() < need {
                return Err(e);
            }
        }

        if raw.len() < need {
            return Err(anyhow!(
                "只收到 {} / {} 字节（{:.0}%），降采样率或切 8 位模式再试",
                raw.len(),
                need,
                raw.len() as f64 * 100.0 / need as f64
            ));
        }

        let mut out = Vec::with_capacity(n);
        if wide {
            for i in (0..need).step_by(2) {
                out.push(u16::from_le_bytes([raw[i], raw[i + 1]]));
            }
        } else {
            for b in raw.iter().take(n) {
                out.push(*b as u16);
            }
        }
        Ok(out)
    }
}

// ---------------- 固件上传 ----------------

/// 把 fx2lafw 固件灌进冷态 FX2，然后等它重新枚举。
pub fn upload_firmware(fw: &[u8]) -> Result<()> {
    // 已经在跑固件也能灌：先写 CPUCS 停 8051，再整片覆盖 RAM，等于原地换固件。
    // 换示波器固件 / 换回逻辑分析仪固件都走这里。
    let info = match usb::probe()? {
        usb::Found::La(i) | usb::Found::Scope(i) | usb::Found::Cold(i) => i,
        usb::Found::Nothing => {
            return Err(anyhow!(
                "没找到设备。把 H/P 按钮拨到 P 位，拔插一次 USB 线再试"
            ))
        }
        usb::Found::Unknown(i) => return Err(anyhow!("找到未知设备 {}，不是 6022BL", i.tag())),
    };

    let dev = usb::open(info.vid, info.pid, Some(&info.serial))?;
    let iface = dev.claim_interface(0).wait().context("占用接口 0 失败")?;

    // sigrok 的 .fw 有的版本带 8 字节头，Python 侧同款判断
    let body: &[u8] = if fw.first() == Some(&0x02) {
        fw
    } else {
        &fw[8.min(fw.len())..]
    };

    usb::vendor_out(&iface, CMD_RAM, &[0x01], CPUCS, 0).context("停 8051 失败")?;
    let mut addr: u32 = 0;
    for chunk in body.chunks(64) {
        usb::vendor_out(
            &iface,
            CMD_RAM,
            chunk,
            (addr & 0xFFFF) as u16,
            ((addr >> 16) & 0xFFFF) as u16,
        )?;
        addr += chunk.len() as u32;
    }
    // 启动那一刻设备会重新枚举，句柄失效属正常
    let _ = usb::vendor_out(&iface, CMD_RAM, &[0x00], CPUCS, 0);
    drop(iface);
    drop(dev);

    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(8) {
        match usb::probe()? {
            usb::Found::La(_) | usb::Found::Scope(_) => {
                std::thread::sleep(Duration::from_millis(300));
                return Ok(());
            }
            _ => {}
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    Err(anyhow!("固件写进去了，但 8 秒内没等到设备重新枚举"))
}