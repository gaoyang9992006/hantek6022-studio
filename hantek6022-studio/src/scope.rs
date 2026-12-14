//! 示波器（模拟通道）协议 —— 移植自 sigrok 的 hantek-6xxx 驱动。
//!
//! 与逻辑分析仪的区别：这版用的是 sigrok 自己编译的 `fx2lafw-hantek-6022bl.fw`
//! （开源，16 KB），灌进去后设备同样枚举成 1D50:608E，所以**不需要装原厂驱动**，
//! 现有 WinUSB 驱动直接能用，也就绕开了会蓝屏的 Hantek6022BLAMD64.SYS。
//!
//! 协议：
//!   0xE0 OUT  CH1 垂直档位（数据阶段 1 字节 = 档位寄存器值）
//!   0xE1 OUT  CH2 垂直档位
//!   0xE2 OUT  采样率（1 字节 = 寄存器值，见 RATE_TABLE）
//!   0xE3 OUT  1=开始采集 0=停止
//!   0xE4 OUT  通道数（1 或 2）
//!   0xE5 OUT  耦合（6022 不支持，跳过）
//! 数据：bulk IN EP 0x86，每样点 2 字节 = [CH1, CH2]，8 位无符号，
//!       电压 = code/255 * (档位 × 10 格) - 档位 × 5

use crate::usb;
use anyhow::{anyhow, Context, Result};
use nusb::transfer::{Bulk, In};
use nusb::{Device, Interface};
use std::time::{Duration, Instant};

pub const EP_IN: u8 = 0x86;
pub const REQ_VDIV1: u8 = 0xE0;
pub const REQ_VDIV2: u8 = 0xE1;
pub const REQ_RATE: u8 = 0xE2;
pub const REQ_TRIGGER: u8 = 0xE3;
pub const REQ_CHANNELS: u8 = 0xE4;

/// 采样率 → 寄存器值（sigrok 用的就是这张表）
pub const RATE_TABLE: [(u32, u8); 10] = [
    (48_000_000, 48),
    (30_000_000, 30),
    (24_000_000, 24),
    (16_000_000, 16),
    (8_000_000, 8),
    (4_000_000, 4),
    (1_000_000, 1),
    (500_000, 50),
    (200_000, 20),
    (100_000, 10),
];

/// 垂直档位（每格电压）→ 寄存器值；满量程 = 档位 × 10 格
pub const VDIV_VALUES: [(f64, f64); 4] = [
    (1.0, 1.0),      // 1 V/div
    (500.0, 1000.0), // 0.5 V/div
    (250.0, 1000.0), // 0.25 V/div
    (100.0, 1000.0), // 0.1 V/div
];
pub const VDIV_REGS: [u8; 4] = [1, 2, 5, 10];

pub fn vdiv_per_div(idx: usize) -> f64 {
    let (a, b) = VDIV_VALUES[idx.min(VDIV_VALUES.len() - 1)];
    a / b
}

/// 满量程（10 格）
pub fn full_scale(idx: usize) -> f64 {
    vdiv_per_div(idx) * 10.0
}

pub fn rate_reg(rate: u32) -> u8 {
    RATE_TABLE
        .iter()
        .find(|(r, _)| *r == rate)
        .map(|(_, g)| *g)
        .unwrap_or(8)
}

pub struct Scope {
    #[allow(dead_code)]
    pub dev: Device,
    pub iface: Interface,
    pub info_tag: String,
}

impl Scope {
    pub fn open(info: &usb::Info) -> Result<Self> {
        let (dev, iface) = usb::open_la(info)?;
        Ok(Self {
            dev,
            iface,
            info_tag: format!("{} {}", info.tag(), info.serial),
        })
    }

    fn reg(&self, req: u8, val: u8) -> Result<()> {
        usb::vendor_out(&self.iface, req, &[val], 0, 0)
    }

    /// 按当前设置把采样率/档位/通道数写进设备
    pub fn apply(&self, rate: u32, vdiv: [usize; 2]) -> Result<()> {
        self.reg(REQ_RATE, rate_reg(rate))?;
        self.reg(REQ_VDIV1, VDIV_REGS[vdiv[0].min(VDIV_REGS.len() - 1)])?;
        self.reg(REQ_VDIV2, VDIV_REGS[vdiv[1].min(VDIV_REGS.len() - 1)])?;
        self.reg(REQ_CHANNELS, 2)?;
        Ok(())
    }

    /// 采一帧：先丢掉一包（固件刚启动时头几个包是垃圾），再读 n 个样点。
    pub fn capture(
        &mut self,
        nsamples: usize,
        rate: u32,
        vdiv: [usize; 2],
        timeout_ms: u64,
    ) -> Result<(Vec<u8>, Vec<u8>)> {
        self.reg(REQ_TRIGGER, 0).ok();
        self.apply(rate, vdiv)?;
        self.reg(REQ_TRIGGER, 1).context("启动示波器采集失败")?;

        let mut ep = self
            .iface
            .endpoint::<Bulk, In>(EP_IN)
            .context("接口里没有 EP 0x86，固件可能不是 6022BL 示波器固件")?;

        // 丢弃 8192 字节冲刷缓冲。
        // 只丢 1024 字节不够：起点正好落在 FX2 FIFO 的启动瞬态上，
        // 头几个样点会串进一个尖峰（CH1 空载都能看到跳变），一路影响测量和触发。
        let buf = ep.allocate(8192);
        let _ = ep.transfer_blocking(buf, Duration::from_millis(1000));

        // WinUSB 对这路 bulk IN 只吃 512 的整数倍长度；sigrok 也是按 2 的幂（≥512）
        // 一块一块读的，长度不是整包会直接返回 InvalidArgument。
        const CHUNK: usize = 64 * 1024;
        let need = nsamples * 2;
        let mut raw: Vec<u8> = Vec::with_capacity(need);
        let deadline = Instant::now() + Duration::from_millis(timeout_ms);
        while raw.len() < need {
            let buf = ep.allocate(CHUNK);
            let comp = ep.transfer_blocking(buf, Duration::from_millis(1500));
            comp.status.map_err(|e| anyhow!("EP 0x86 读失败：{e:?}"))?;
            if comp.buffer.is_empty() {
                break;
            }
            raw.extend_from_slice(&comp.buffer[..]);
            if Instant::now() > deadline {
                break;
            }
        }
        if raw.len() < need {
            return Err(anyhow!(
                "只收到 {} / {} 字节，降采样率再试",
                raw.len(),
                need
            ));
        }

        let mut ch1 = Vec::with_capacity(nsamples);
        let mut ch2 = Vec::with_capacity(nsamples);
        for i in 0..nsamples {
            ch1.push(raw[i * 2]);
            ch2.push(raw[i * 2 + 1]);
        }
        Ok((ch1, ch2))
    }

    pub fn stop(&self) {
        let _ = self.reg(REQ_TRIGGER, 0);
    }
}

/// 8 位码 → 伏特（以档位满量程为基准，0 码 ≈ -半量程）
pub fn code_to_volt(code: u8, vdiv_idx: usize) -> f64 {
    let fs = full_scale(vdiv_idx);
    code as f64 / 255.0 * fs - fs / 2.0
}