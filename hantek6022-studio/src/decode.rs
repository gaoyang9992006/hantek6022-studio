//! 常用串行协议解码：UART / I²C / SPI。
//!
//! 输入是 fx2lafw 采到的 16 位样点（bit n = Dn），时间是 `样点索引 / 采样率`。
//! 输出是一串 `Item`，每条带起止时间和要显示的文字；UI 只负责画和导出。

use std::fmt::Write as _;

pub const MAX_ITEMS: usize = 5000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Proto {
    Uart,
    I2c,
    Spi,
    OneWire,
}

impl Proto {
    pub fn name(self) -> &'static str {
        match self {
            Proto::Uart => "UART",
            Proto::I2c => "I²C",
            Proto::Spi => "SPI",
            Proto::OneWire => "1-Wire",
        }
    }

    pub fn all() -> [Proto; 4] {
        [Proto::Uart, Proto::I2c, Proto::Spi, Proto::OneWire]
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Parity {
    None,
    Even,
    Odd,
}

impl Parity {
    pub fn name(self) -> &'static str {
        match self {
            Parity::None => "无",
            Parity::Even => "偶",
            Parity::Odd => "奇",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Cfg {
    pub proto: Proto,
    pub uart_ch: u8,
    pub uart_baud: u32,
    pub uart_inv: bool,
    pub uart_bits: u8,
    pub uart_par: Parity,
    pub uart_stop: u8,
    pub i2c_scl: u8,
    pub i2c_sda: u8,
    pub i2c_inv: bool,
    pub spi_sck: u8,
    pub spi_mosi: u8,
    pub spi_miso: Option<u8>,
    pub spi_cs: Option<u8>,
    pub spi_cpol: bool,
    pub spi_cpha: bool,
    pub spi_msb: bool,
    pub spi_bits: u8,
    pub ow_ch: u8,
}

impl Default for Cfg {
    fn default() -> Self {
        Self {
            proto: Proto::Uart,
            uart_ch: 0,
            uart_baud: 115_200,
            uart_inv: false,
            uart_bits: 8,
            uart_par: Parity::None,
            uart_stop: 1,
            i2c_scl: 1,
            i2c_sda: 0,
            i2c_inv: false,
            spi_sck: 1,
            spi_mosi: 0,
            spi_miso: None,
            spi_cs: None,
            spi_cpol: false,
            spi_cpha: false,
            spi_msb: true,
            spi_bits: 8,
            ow_ch: 0,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tag {
    Start,
    Stop,
    Addr,
    Data,
    Ack,
    Nack,
    Err,
}

impl Tag {
    pub fn label(self) -> &'static str {
        match self {
            Tag::Start => "起始",
            Tag::Stop => "停止",
            Tag::Addr => "地址",
            Tag::Data => "数据",
            Tag::Ack => "应答",
            Tag::Nack => "未应答",
            Tag::Err => "错误",
        }
    }

    /// 波形标注和表格里用的颜色
    pub fn rgb(self) -> (u8, u8, u8) {
        match self {
            Tag::Start => (126, 231, 135),
            Tag::Stop => (255, 123, 114),
            Tag::Addr => (210, 168, 255),
            Tag::Data => (121, 192, 255),
            Tag::Ack => (140, 200, 150),
            Tag::Nack => (255, 166, 87),
            Tag::Err => (255, 96, 96),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Item {
    pub t0: f64,
    pub t1: f64,
    pub tag: Tag,
    pub text: String,
}

impl Item {
    fn at(t: f64, tag: Tag, text: String) -> Self {
        Self { t0: t, t1: t, tag, text }
    }
}

pub fn decode(s: &[u16], rate: u32, c: &Cfg) -> Vec<Item> {
    if s.is_empty() || rate == 0 {
        return Vec::new();
    }
    match c.proto {
        Proto::Uart => uart(s, rate, c),
        Proto::I2c => i2c(s, rate, c),
        Proto::Spi => spi(s, rate, c),
        Proto::OneWire => onewire(s, rate, c),
    }
}

#[inline]
fn bit(s: &[u16], i: usize, ch: u8) -> bool {
    (s[i] >> ch) & 1 != 0
}

fn hex(v: u32, bits: u8) -> String {
    let w = ((bits as usize).div_ceil(4)).max(2);
    let mut o = String::new();
    let _ = write!(o, "0x{v:0w$X}");
    o
}

// ---------------- UART ----------------

pub fn uart(s: &[u16], rate: u32, c: &Cfg) -> Vec<Item> {
    let mut out = Vec::new();
    let n = s.len();
    if n < 8 {
        return out;
    }
    let spb = rate as f64 / c.uart_baud.max(1) as f64;
    if spb < 3.0 {
        out.push(Item::at(
            0.0,
            Tag::Err,
            format!(
                "采样率不够：{} Sa/s ÷ {} Bd = {:.1} 样点/位（至少 3，建议 ≥ 8）",
                rate, c.uart_baud, spb
            ),
        ));
        return out;
    }

    let lv = |i: usize| -> bool { ((s[i] >> c.uart_ch) & 1 != 0) ^ c.uart_inv };
    let frame_bits = 1.0
        + c.uart_bits as f64
        + if c.uart_par == Parity::None { 0.0 } else { 1.0 }
        + c.uart_stop as f64;

    let mut i = 1usize;
    while i < n && out.len() < MAX_ITEMS {
        if !(lv(i - 1) && !lv(i)) {
            i += 1;
            continue;
        }
        // 找到空闲→起始位的下降沿，开始按位中心采样
        let start = i;
        i = start + 1;
        let at = |k: f64| -> Option<usize> {
            let idx = (start as f64 + k * spb).round();
            if idx >= 0.0 && (idx as usize) < n {
                Some(idx as usize)
            } else {
                None
            }
        };
        // 起始位中点必须是低（否则是毛刺）
        match at(0.5) {
            Some(mid) if !lv(mid) => {}
            _ => continue,
        }

        let mut val: u32 = 0;
        let mut cut = false;
        for b in 0..c.uart_bits as usize {
            match at(1.5 + b as f64) {
                Some(idx) => {
                    if lv(idx) {
                        val |= 1 << b; // UART 低位先发
                    }
                }
                None => {
                    cut = true;
                    break;
                }
            }
        }
        if cut {
            break;
        }

        let mut pos = 1.5 + c.uart_bits as f64;
        let mut par_bad = false;
        if c.uart_par != Parity::None {
            let odd = val.count_ones() % 2 == 1;
            if let Some(idx) = at(pos) {
                let pb = lv(idx);
                par_bad = match c.uart_par {
                    Parity::Even => pb != odd,
                    Parity::Odd => pb == odd,
                    Parity::None => false,
                };
            }
            pos += 1.0;
        }
        let stop_ok = at(pos).map(|idx| lv(idx)).unwrap_or(false);

        let t0 = start as f64 / rate as f64;
        let t1 = (start as f64 + frame_bits * spb) / rate as f64;
        if !stop_ok {
            out.push(Item {
                t0,
                t1,
                tag: Tag::Err,
                text: format!("帧错（停止位不是空闲） {}", hex(val, c.uart_bits)),
            });
        } else if par_bad {
            out.push(Item {
                t0,
                t1,
                tag: Tag::Err,
                text: format!("校验错 {}", hex(val, c.uart_bits)),
            });
        } else {
            let mut text = hex(val, c.uart_bits);
            if c.uart_bits == 8 && (0x20..=0x7e).contains(&val) {
                let _ = write!(text, " '{}'", val as u8 as char);
            }
            out.push(Item { t0, t1, tag: Tag::Data, text });
        }

        // 跳过整帧，别把帧内的数据位当成新的起始沿
        let next = (start as f64 + frame_bits * spb).round() as usize;
        i = next.max(start + 1);
    }
    out
}

// ---------------- I²C ----------------

pub fn i2c(s: &[u16], rate: u32, c: &Cfg) -> Vec<Item> {
    let mut out = Vec::new();
    let n = s.len();
    if n < 8 {
        return out;
    }
    let scl = |i: usize| bit(s, i, c.i2c_scl) ^ c.i2c_inv;
    let sda = |i: usize| bit(s, i, c.i2c_sda) ^ c.i2c_inv;

    let mut in_frame = false;
    let mut bits = 0u8;
    let mut acc = 0u8;
    let mut first = false;

    for i in 1..n {
        if out.len() >= MAX_ITEMS {
            break;
        }
        let (psc, pda) = (scl(i - 1), sda(i - 1));
        let (sc, da) = (scl(i), sda(i));
        let t = i as f64 / rate as f64;

        // 起始位：SCL 高时 SDA 下降
        if psc && sc && pda && !da {
            out.push(Item::at(
                t,
                Tag::Start,
                if in_frame { "Sr".to_string() } else { "S".to_string() },
            ));
            in_frame = true;
            bits = 0;
            acc = 0;
            first = true;
            continue;
        }
        // 停止位：SCL 高时 SDA 上升
        if psc && sc && !pda && da {
            out.push(Item::at(t, Tag::Stop, "P".to_string()));
            in_frame = false;
            bits = 0;
            acc = 0;
            continue;
        }
        // SCL 上升沿采样
        if in_frame && !psc && sc {
            if bits < 8 {
                acc = (acc << 1) | da as u8;
                bits += 1;
                if bits == 8 {
                    if first {
                        let addr = acc >> 1;
                        let rw = if acc & 1 == 1 { "R" } else { "W" };
                        out.push(Item::at(t, Tag::Addr, format!("0x{addr:02X} {rw}")));
                    } else {
                        out.push(Item::at(t, Tag::Data, format!("0x{acc:02X}")));
                    }
                }
            } else {
                // 第 9 个时钟：应答位
                out.push(Item::at(
                    t,
                    if da { Tag::Nack } else { Tag::Ack },
                    if da { "NACK" } else { "ACK" }.to_string(),
                ));
                bits = 0;
                acc = 0;
                first = false;
            }
        }
    }
    if in_frame {
        out.push(Item::at(
            n as f64 / rate as f64,
            Tag::Err,
            "帧未结束（没有 STOP）".to_string(),
        ));
    }
    out
}

// ---------------- SPI ----------------

pub fn spi(s: &[u16], rate: u32, c: &Cfg) -> Vec<Item> {
    let mut out = Vec::new();
    let n = s.len();
    if n < 8 {
        return out;
    }
    let sck = |i: usize| bit(s, i, c.spi_sck);
    // CS 低有效；不指定 CS 就一直解
    let cs_on = |i: usize| match c.spi_cs {
        Some(ch) => !bit(s, i, ch),
        None => true,
    };
    // CPOL==CPHA 时在上升沿采样，否则在下降沿
    let sample_rise = c.spi_cpol == c.spi_cpha;
    let width = c.spi_bits.max(1) as u32;

    let mut active = cs_on(0);
    let mut cnt: u32 = 0;
    let mut mosi_v: u32 = 0;
    let mut miso_v: u32 = 0;
    let mut t_start = 0.0;

    for i in 1..n {
        if out.len() >= MAX_ITEMS {
            break;
        }
        let t = i as f64 / rate as f64;
        let now = cs_on(i);
        if !now {
            if active && cnt > 0 && cnt < width {
                out.push(Item::at(
                    t,
                    Tag::Err,
                    format!("CS 拉高时只收到 {cnt} 位"),
                ));
            }
            active = false;
            cnt = 0;
            mosi_v = 0;
            miso_v = 0;
            continue;
        }
        if !active {
            active = true;
            cnt = 0;
            mosi_v = 0;
            miso_v = 0;
            t_start = t;
        }

        let (p, q) = (sck(i - 1), sck(i));
        let edge = if sample_rise { !p && q } else { p && !q };
        if !edge {
            continue;
        }

        let m = bit(s, i, c.spi_mosi) as u32;
        let mi = c.spi_miso.map(|ch| bit(s, i, ch) as u32).unwrap_or(0);
        if c.spi_msb {
            mosi_v = (mosi_v << 1) | m;
            miso_v = (miso_v << 1) | mi;
        } else {
            mosi_v |= m << cnt;
            miso_v |= mi << cnt;
        }
        cnt += 1;
        if cnt == width {
            let text = match c.spi_miso {
                Some(_) => format!(
                    "MOSI {}  MISO {}",
                    hex(mosi_v, c.spi_bits),
                    hex(miso_v, c.spi_bits)
                ),
                None => hex(mosi_v, c.spi_bits),
            };
            out.push(Item { t0: t_start, t1: t, tag: Tag::Data, text });
            cnt = 0;
            mosi_v = 0;
            miso_v = 0;
            t_start = t;
        }
    }
    out
}

/// 单线上的 ROM / 功能命令名（DS18B20 与 1-Wire 器件通用）
fn ow_cmd_name(b: u8) -> Option<&'static str> {
    match b {
        0x33 => Some("读 ROM"),
        0xCC => Some("跳过 ROM"),
        0x55 => Some("匹配 ROM"),
        0xF0 => Some("搜索 ROM"),
        0xEC => Some("报警搜索"),
        0x44 => Some("启动温度转换"),
        0xBE => Some("读暂存器"),
        0x4E => Some("写暂存器"),
        0x48 => Some("复制暂存器"),
        0xB8 => Some("回读暂存器"),
        0xB4 => Some("读供电方式"),
        _ => None,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum OwStage {
    Rom,
    Func,
    Data,
}

/// 1-Wire（DS18B20）：复位脉冲 ≥480 µs、存在脉冲 60~240 µs、
/// 位时隙低 ≤15 µs 记 1、≥45 µs 记 0，字节低位先发。
///
/// 单线上主机和从机都拉这根线，所以只能报"总线上出现了什么位"，
/// 分不清是写还是读；但结合命令上下文（0xBE 之后 9 字节暂存器）照样能算出温度。
/// 1-Wire 解字节的三个阶段
const OW_ROM: u8 = 0;   // 等 ROM 命令
const OW_FUNC: u8 = 1;  // 等功能命令
const OW_DATA: u8 = 2;  // 收数据

pub fn onewire(s: &[u16], rate: u32, c: &Cfg) -> Vec<Item> {
    let mut out = Vec::new();
    let n = s.len();
    if n < 8 || rate == 0 {
        return out;
    }
    let lv = |i: usize| bit(s, i, c.ow_ch);

    // 先把所有低电平段拎出来（空闲是高，靠上拉电阻）
    let mut runs: Vec<(usize, usize)> = Vec::new();
    let mut i = 0usize;
    while i < n {
        if lv(i) {
            i += 1;
            continue;
        }
        let st = i;
        while i < n && !lv(i) {
            i += 1;
        }
        runs.push((st, i - st));
    }

    // 整段没低脉冲 / 整段都是低 —— 都是接线或上拉问题，比"解出 0 条"有用得多
    if runs.is_empty() {
        out.push(Item::at(
            0.0,
            Tag::Err,
            "整段都是高电平：没接信号线，或器件完全没动作".into(),
        ));
        return out;
    }
    if runs.len() == 1 && runs[0].1 as f64 > n as f64 * 0.5 {
        out.push(Item::at(
            0.0,
            Tag::Err,
            "数据线一直是低电平：多半是悬空没上拉（DQ 要 4.7 kΩ 拉到 3.3/5 V）".into(),
        ));
        return out;
    }

    let mut bit_cnt = 0u8;
    let mut byte = 0u8;
    let mut bit_t0 = 0.0f64;
    let mut cmd: Option<u8> = None;
    let mut stage = OW_ROM;
    let mut data: Vec<u8> = Vec::new();
    let mut presence_until = -1.0f64; // 秒；-1 = 不期待存在脉冲

    for (st, len) in runs {
        if out.len() >= MAX_ITEMS {
            break;
        }
        let t0 = st as f64 / rate as f64;
        let dur = len as f64 * 1e6 / rate as f64; // µs
        let t1 = t0 + len as f64 / rate as f64;

        // 复位脉冲
        if dur >= 400.0 {
            out.push(Item { t0, t1, tag: Tag::Start, text: "复位".into() });
            bit_cnt = 0;
            byte = 0;
            cmd = None;
            data.clear();
            stage = OW_ROM;
            presence_until = t1 + 100e-6;
            continue;
        }
        // 存在脉冲：复位释放后 100 µs 内起跳、低 40~300 µs
        if presence_until > 0.0 && t0 <= presence_until && (40.0..=300.0).contains(&dur) {
            out.push(Item {
                t0,
                t1,
                tag: Tag::Ack,
                text: format!("存在脉冲 {dur:.0} µs"),
            });
            presence_until = -1.0;
            continue;
        }
        if presence_until > 0.0 {
            out.push(Item {
                t0,
                t1: t0,
                tag: Tag::Err,
                text: "没有存在脉冲：器件没接、没供电或线太长".into(),
            });
            presence_until = -1.0;
        }

        // 位时隙
        let bs = if dur <= 20.0 { 1u8 } else { 0u8 };
        if bit_cnt == 0 {
            bit_t0 = t0;
        }
        byte |= bs << bit_cnt;
        bit_cnt += 1;
        if bit_cnt < 8 {
            continue;
        }
        let b = byte;
        bit_cnt = 0;
        byte = 0;

        match stage {
            // 复位后第一个字节：ROM 命令
            OW_ROM => {
                match ow_cmd_name(b) {
                    Some(name) => out.push(Item {
                        t0: bit_t0,
                        t1,
                        tag: Tag::Addr,
                        text: format!("0x{b:02X} {name}"),
                    }),
                    None => out.push(Item {
                        t0: bit_t0,
                        t1,
                        tag: Tag::Data,
                        text: format!("0x{b:02X}（不像 ROM 命令，可能位对齐错了）"),
                    }),
                }
                cmd = Some(b);
                data.clear();
                // 0x33 读 ROM / 0x55 匹配 ROM 后面跟 8 字节 ROM 码，其余直接进功能命令
                stage = if b == 0x33 || b == 0x55 {
                    OW_DATA
                } else {
                    OW_FUNC
                };
            }
            // ROM 命令之后的字节也是命令：0xCC 后面就是 0x44 / 0xBE 这些
            OW_FUNC => {
                match ow_cmd_name(b) {
                    Some(name) => out.push(Item {
                        t0: bit_t0,
                        t1,
                        tag: Tag::Addr,
                        text: format!("0x{b:02X} {name}"),
                    }),
                    None => out.push(Item {
                        t0: bit_t0,
                        t1,
                        tag: Tag::Data,
                        text: format!("0x{b:02X}（不像功能命令）"),
                    }),
                }
                cmd = Some(b);
                data.clear();
                stage = OW_DATA;
            }
            OW_DATA => match cmd {
                Some(0xBE) => {
                    data.push(b);
                    let k = data.len();
                    let mut text = format!("暂存器[{k}] 0x{b:02X}");
                    match k {
                        1 => text.push_str("  温度低字节"),
                        2 => {
                            let raw = u16::from_le_bytes([data[0], data[1]]) as i16;
                            text = format!(
                                "暂存器[2] 0x{b:02X}  →  {:+.4} ℃（原始 {raw}）",
                                raw as f32 * 0.0625
                            );
                        }
                        3 => text.push_str("  上限 TH"),
                        4 => text.push_str("  下限 TL"),
                        5 => text.push_str("  配置（分辨率）"),
                        6..=8 => text.push_str("  保留"),
                        9 => text.push_str("  CRC（整帧结束）"),
                        _ => {}
                    }
                    out.push(Item { t0: bit_t0, t1, tag: Tag::Data, text });
                }
                Some(0x33) | Some(0x55) => {
                    data.push(b);
                    let text = if data.len() == 8 {
                        let rom: Vec<String> = data.iter().map(|x| format!("{x:02X}")).collect();
                        format!("ROM {}", rom.join("-"))
                    } else {
                        format!("ROM[{}] 0x{b:02X}", data.len())
                    };
                    out.push(Item { t0: bit_t0, t1, tag: Tag::Data, text });
                    if data.len() >= 8 {
                        stage = OW_FUNC;
                    }
                }
                Some(0x4E) => {
                    data.push(b);
                    let lab = match data.len() {
                        1 => "  上限 TH",
                        2 => "  下限 TL",
                        3 => "  配置（分辨率）",
                        _ => "",
                    };
                    out.push(Item {
                        t0: bit_t0,
                        t1,
                        tag: Tag::Data,
                        text: format!("写暂存器[{}] 0x{b:02X}{lab}", data.len()),
                    });
                    if data.len() >= 3 {
                        cmd = None;
                        stage = OW_FUNC;
                    }
                }
                _ => out.push(Item {
                    t0: bit_t0,
                    t1,
                    tag: Tag::Data,
                    text: format!("0x{b:02X}（命令后没有数据，可能只是转换脉冲）"),
                }),
            },
            _ => {}
        }
    }
    out
}

/// 导出成 CSV 文本（时间单位秒）
pub fn to_csv(items: &[Item], proto: Proto) -> String {
    let mut o = String::from("time_s,type,text\n");
    for it in items {
        let _ = writeln!(o, "{:.9},{},{}", it.t0, it.tag.label(), it.text.replace(',', " "));
    }
    o.insert_str(0, &format!("# {}\n", proto.name()));
    o
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> Cfg {
        Cfg::default()
    }

    /// 造一条 UART 波形：8N1，低位先发
    fn uart_wave(byte: u8, spb: usize, idle: usize) -> Vec<u16> {
        let mut v = vec![1u16; idle];
        let mut push = |hi: bool, n: usize| v.extend(std::iter::repeat_n(if hi { 1u16 } else { 0 }, n));
        push(false, spb); // 起始位
        for b in 0..8 {
            push(byte >> b & 1 == 1, spb);
        }
        push(true, spb); // 停止位
        push(true, spb * 3); // 空闲
        v
    }

    #[test]
    fn uart_one_byte() {
        let s = uart_wave(0x41, 10, 40);   // 10 样点/位 = 100 kBd @ 1 MSa/s
        let c = Cfg { uart_baud: 100_000, ..base() };
        let items = decode(&s, 1_000_000, &c);
        assert_eq!(items.len(), 1, "{items:?}");
        assert_eq!(items[0].tag, Tag::Data);
        assert!(items[0].text.contains("41"), "{}", items[0].text);
    }

    #[test]
    fn uart_two_bytes_and_error() {
        let mut s = uart_wave(0x55, 20, 60);
        let s2 = uart_wave(0xAA, 20, 20);
        s.extend_from_slice(&s2);
        let c = Cfg { uart_baud: 50_000, ..base() };
        let items = decode(&s, 1_000_000, &c);
        assert_eq!(items.len(), 2, "{items:?}");
        assert!(items[0].text.contains("55"));
        assert!(items[1].text.contains("AA"));
    }

    /// I²C：SCL=D1、SDA=D0，每半位 4 个样点
    fn i2c_wave(bytes: &[u8], acks: &[bool]) -> Vec<u16> {
        let mut v: Vec<u16> = Vec::new();
        let half = 4;
        let mut put = |scl: bool, sda: bool| {
            let mut w = 0u16;
            if sda {
                w |= 1;
            }
            if scl {
                w |= 2;
            }
            v.extend(std::iter::repeat_n(w, half));
        };
        // 空闲：两条线都高
        for _ in 0..3 {
            put(true, true);
        }
        // 起始：SCL 高，SDA 下降
        put(true, false);
        put(false, false);
        for (bi, &b) in bytes.iter().enumerate() {
            for k in (0..8).rev() {
                put(false, b >> k & 1 == 1);
                put(true, b >> k & 1 == 1);
            }
            // 第 9 个时钟：ACK=0 / NACK=1
            let ack = *acks.get(bi).unwrap_or(&true);
            put(false, ack);
            put(true, ack);
        }
        // 停止：先 SCL 低→高且 SDA 低，再 SDA 上升
        put(false, false);
        put(true, false);
        put(true, true);
        for _ in 0..3 {
            put(true, true);
        }
        v
    }

    #[test]
    fn i2c_addr_and_data() {
        let s = i2c_wave(&[0x50, 0x2A], &[false, false]);
        let c = Cfg { proto: Proto::I2c, ..base() };
        let items = decode(&s, 1_000_000, &c);
        let txt: Vec<&str> = items.iter().map(|x| x.text.as_str()).collect();
        assert_eq!(txt[0], "S");
        assert_eq!(txt[1], "0x28 W", "{txt:?}");
        assert_eq!(txt[2], "ACK");
        assert_eq!(txt[3], "0x2A", "{txt:?}");
        assert_eq!(txt[4], "ACK");
        assert_eq!(txt[5], "P");
    }

    #[test]
    fn i2c_nack() {
        let s = i2c_wave(&[0x51], &[true]);
        let c = Cfg { proto: Proto::I2c, ..base() };
        let items = decode(&s, 1_000_000, &c);
        assert!(items.iter().any(|x| x.text == "NACK"));
        assert!(items.iter().any(|x| x.text == "0x28 R"));
    }

    /// SPI：CS=D0、SCK=D1、MOSI=D2、MISO=D3，每半位 4 样点
    fn spi_wave(mosi: u8, miso: u8) -> Vec<u16> {
        let half = 4;
        let mut v: Vec<u16> = Vec::new();
        let mut put = |cs: bool, sck: bool, mo: bool, mi: bool| {
            let mut w = 0u16;
            if cs {
                w |= 1;
            }
            if sck {
                w |= 2;
            }
            if mo {
                w |= 4;
            }
            if mi {
                w |= 8;
            }
            v.extend(std::iter::repeat_n(w, half));
        };
        put(true, false, false, false); // CS 高，空闲
        for k in (0..8).rev() {
            let mo = mosi >> k & 1 == 1;
            let mi = miso >> k & 1 == 1;
            put(false, false, mo, mi); // CS 拉低，SCK 低
            put(false, true, mo, mi); // 上升沿（CPOL=0/CPHA=0 采样点）
        }
        put(false, false, false, false);
        put(true, false, false, false);
        v
    }

    #[test]
    fn spi_word() {
        let s = spi_wave(0xA5, 0x3C);
        let c = Cfg {
            proto: Proto::Spi,
            spi_cs: Some(0),
            spi_mosi: 2,
            spi_miso: Some(3),
            ..base()
        };
        let items = decode(&s, 1_000_000, &c);
        assert_eq!(items.len(), 1, "{items:?}");
        assert!(items[0].text.contains("A5"), "{}", items[0].text);
        assert!(items[0].text.contains("3C"), "{}", items[0].text);
    }

    #[test]
    fn empty_input_is_safe() {
        let c = base();
        assert!(decode(&[], 1_000_000, &c).is_empty());
        assert!(decode(&[0u16; 10], 0, &c).is_empty());
    }

    // ---------- 1-Wire ----------

    const OW_RATE: u32 = 4_000_000; // 4 MSa/s → 1 µs = 4 样点

    fn us(n: usize) -> usize {
        n * 4
    }

    fn lvl(v: &mut Vec<u16>, hi: bool, n: usize) {
        v.extend(std::iter::repeat_n(if hi { 1u16 } else { 0 }, n));
    }

    fn ow_reset(v: &mut Vec<u16>, presence_us: Option<usize>) {
        lvl(v, true, us(20));
        lvl(v, false, us(480)); // 复位
        lvl(v, true, us(30)); // 释放
        if let Some(p) = presence_us {
            lvl(v, false, us(p)); // 从机存在脉冲
            lvl(v, true, us(30));
        } else {
            // 没器件时主机也要等够复位恢复时间（≥480 µs）才发第一个时隙
            lvl(v, true, us(250));
        }
    }

    fn ow_bit(v: &mut Vec<u16>, b: u8) {
        if b == 1 {
            lvl(v, false, us(6));
            lvl(v, true, us(64));
        } else {
            lvl(v, false, us(60));
            lvl(v, true, us(10));
        }
    }

    fn ow_byte(v: &mut Vec<u16>, b: u8) {
        for k in 0..8 {
            ow_bit(v, b >> k & 1);
        }
    }

    #[test]
    fn ow_reset_presence_and_skip_rom() {
        let mut s = Vec::new();
        ow_reset(&mut s, Some(120));
        ow_byte(&mut s, 0xCC);
        let c = Cfg { proto: Proto::OneWire, ow_ch: 0, ..base() };
        let items = decode(&s, OW_RATE, &c);
        let txt: Vec<&str> = items.iter().map(|x| x.text.as_str()).collect();
        assert_eq!(txt[0], "复位");
        assert!(txt[1].starts_with("存在脉冲"), "{txt:?}");
        assert_eq!(txt[2], "0xCC 跳过 ROM");
    }

    #[test]
    fn ow_convert_t() {
        let mut s = Vec::new();
        ow_reset(&mut s, Some(120));
        ow_byte(&mut s, 0xCC);
        ow_byte(&mut s, 0x44);
        let c = Cfg { proto: Proto::OneWire, ow_ch: 0, ..base() };
        let items = decode(&s, OW_RATE, &c);
        assert!(items.iter().any(|x| x.text.contains("启动温度转换")), "{items:?}");
    }

    #[test]
    fn ow_scratchpad_temperature() {
        let mut s = Vec::new();
        ow_reset(&mut s, Some(120));
        ow_byte(&mut s, 0xCC);
        ow_byte(&mut s, 0xBE);
        // 25.0625 ℃ → 0x0191，低位先发
        for b in [0x91u8, 0x01, 0x4B, 0x46, 0x7F, 0xFF, 0x0C, 0x10, 0x1E] {
            ow_byte(&mut s, b);
        }
        let c = Cfg { proto: Proto::OneWire, ow_ch: 0, ..base() };
        let items = decode(&s, OW_RATE, &c);
        assert!(
            items.iter().any(|x| x.text.contains("+25.0625")),
            "{items:?}"
        );
        assert!(items.iter().any(|x| x.text.contains("CRC")), "{items:?}");
    }

    #[test]
    fn ow_no_presence_reports_error() {
        let mut s = Vec::new();
        ow_reset(&mut s, None);
        ow_byte(&mut s, 0xCC);
        let c = Cfg { proto: Proto::OneWire, ow_ch: 0, ..base() };
        let items = decode(&s, OW_RATE, &c);
        assert!(items.iter().any(|x| x.tag == Tag::Err), "{items:?}");
    }
}
