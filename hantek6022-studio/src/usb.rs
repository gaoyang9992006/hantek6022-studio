//! USB 层：设备枚举、打开、厂商请求。
//! 只负责"把字节送进送出"，协议语义在 la.rs。

use anyhow::{anyhow, Context, Result};
use nusb::transfer::{ControlIn, ControlOut, ControlType, Recipient};
use nusb::{Device, Interface, MaybeFuture};
use std::time::Duration;

pub const VID_SIGROK: u16 = 0x1D50;
pub const PID_LA: u16 = 0x608E; // 改装过 PID 的 fx2lafw 16 通道
pub const PID_LA_ALT: u16 = 0x608D; // 原版 fx2lafw 16 通道
pub const VID_CYPRESS: u16 = 0x04B4;
pub const PID_COLD: u16 = 0x8613; // 冷态 FX2，等主机灌固件
pub const PID_VENDOR: u16 = 0x602A; // 厂商固件（示波器）
pub const VID_SALEASE: u16 = 0x0925;
pub const PID_SALEASE: u16 = 0x3881;

pub const SERIAL_LA: &str = "sigrok_fx2_16ch";
pub const SERIAL_SCOPE: &str = "hantek_6022bl";

const TIMEOUT: Duration = Duration::from_millis(2000);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Info {
    pub vid: u16,
    pub pid: u16,
    pub serial: String,
    pub product: String,
    /// bcdDevice：6022BL 的示波器固件报 0x0003，逻辑分析仪固件报 0x0001
    pub dev_version: u16,
}

impl Info {
    pub fn tag(&self) -> String {
        format!("{:04X}:{:04X}", self.vid, self.pid)
    }

    /// 这个 1D50:608E 跑的是哪套固件：示波器固件 bcdDevice=3，逻辑分析仪=1
    pub fn is_scope_fw(&self) -> bool {
        self.vid == VID_SIGROK && self.dev_version == 0x0003
    }
}

pub fn list() -> Result<Vec<Info>> {
    let it = nusb::list_devices().wait().context("枚举 USB 设备失败")?;
    Ok(it
        .map(|d| Info {
            vid: d.vendor_id(),
            pid: d.product_id(),
            serial: d.serial_number().unwrap_or("").to_string(),
            product: d.product_string().unwrap_or("").to_string(),
            dev_version: d.device_version(),
        })
        .collect())
}

/// 当前接的是哪种状态
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Found {
    /// 逻辑分析仪固件已就绪
    La(Info),
    /// 示波器固件在跑（H 位），要拨到 P 再拔插
    Scope(Info),
    /// 冷态，可以灌固件
    Cold(Info),
    /// 什么都没找到
    Nothing,
    Unknown(Info),
}

pub fn probe() -> Result<Found> {
    Ok(classify(&list()?))
}

fn classify(devs: &[Info]) -> Found {
    // WinUSB 下 serial_number() 常常读不到，所以不能靠序列号判类型：
    // 1D50:608E 既可能是 LA 固件也可能是 6022BL 示波器固件，先当 LA 打开，
    // 用 0xB0 版本请求去验证（示波器固件不会回版本）。
    for d in devs {
        if (d.vid == VID_SIGROK && (d.pid == PID_LA || d.pid == PID_LA_ALT))
            || (d.vid == VID_SALEASE && d.pid == PID_SALEASE)
        {
            if d.is_scope_fw() {
                return Found::Scope(d.clone());
            }
            return Found::La(d.clone());
        }
    }
    for d in devs {
        if (d.vid == VID_CYPRESS && d.pid == PID_COLD)
            || (d.vid == VID_CYPRESS && d.pid == PID_VENDOR)
        {
            return Found::Cold(d.clone());
        }
    }
    // 只把 Hantek / FX2 相关的陌生设备报成 Unknown，别把键盘鼠标也算进来
    for d in devs {
        if d.vid == VID_SIGROK || d.vid == VID_CYPRESS || d.vid == VID_SALEASE {
            return Found::Unknown(d.clone());
        }
    }
    Found::Nothing
}

pub fn open(vid: u16, pid: u16, serial: Option<&str>) -> Result<Device> {
    let it = nusb::list_devices().wait().context("枚举 USB 设备失败")?;
    for d in it {
        if d.vendor_id() == vid && d.product_id() == pid {
            if let Some(s) = serial {
                if d.serial_number().unwrap_or("") != s {
                    continue;
                }
            }
            return d.open().wait().context("打开设备失败");
        }
    }
    Err(anyhow!("找不到设备 {vid:04X}:{pid:04X}，可能已拔出"))
}

pub fn open_la(info: &Info) -> Result<(Device, Interface)> {
    let dev = open(info.vid, info.pid, Some(&info.serial))?;
    let iface = dev.claim_interface(0).wait().context("占用接口 0 失败")?;
    Ok((dev, iface))
}

/// 厂商请求 OUT（Windows 上控制传输走 Interface，Device 上没有这些方法）
pub fn vendor_out(
    iface: &Interface,
    request: u8,
    data: &[u8],
    value: u16,
    index: u16,
) -> Result<()> {
    iface
        .control_out(
            ControlOut {
                control_type: ControlType::Vendor,
                recipient: Recipient::Device,
                request,
                value,
                index,
                data,
            },
            TIMEOUT,
        )
        .wait()
        .with_context(|| format!("厂商请求 0x{request:02X} 失败"))
}

/// 厂商请求 IN
pub fn vendor_in(iface: &Interface, request: u8, len: u16) -> Result<Vec<u8>> {
    iface
        .control_in(
            ControlIn {
                control_type: ControlType::Vendor,
                recipient: Recipient::Device,
                request,
                value: 0,
                index: 0,
                length: len,
            },
            TIMEOUT,
        )
        .wait()
        .with_context(|| format!("厂商请求 0x{request:02X} 读失败"))
}