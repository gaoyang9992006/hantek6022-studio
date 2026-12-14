//! 固件打包进 exe。
//!
//! 两套 fx2lafw 固件一共 24 KB，直接 `include_bytes!` 编进二进制，
//! 这样单文件拷贝到任何电脑都能切模式，不依赖 `data/fw` 目录是否跟着走
//! （之前发布版就踩过：exe 拷到别处，点"模式"直接报找不到固件）。
//! `data/fw` 目录仍然可用，作为现场替换/调试用的覆盖入口。

/// 16 通道逻辑分析仪固件（8 KB）
pub const LA: &[u8] = include_bytes!("../data/fw/fx2lafw-16ch-608e.fw");
/// 6022BL 示波器固件（16 KB）
pub const SCOPE: &[u8] = include_bytes!("../data/fw/fx2lafw-hantek-6022bl.fw");

/// 按文件名取内置固件
pub fn by_name(name: &str) -> Option<&'static [u8]> {
    match name {
        "fx2lafw-16ch-608e.fw" => Some(LA),
        "fx2lafw-hantek-6022bl.fw" => Some(SCOPE),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn firmware_looks_like_fx2_code() {
        // FX2 固件头：第一个字节是跳转指令长度（0x02），后面跟 LJMP 地址
        assert_eq!(LA[0], 0x02);
        assert_eq!(SCOPE[0], 0x02);
        assert!(LA.len() > 4000 && SCOPE.len() > 8000);
        assert!(by_name("fx2lafw-hantek-6022bl.fw").is_some());
        assert!(by_name("nope.fw").is_none());
    }
}