# 第三方组件与许可

本仓库的**程序源码**（`src/`、`Cargo.toml` 等）采用 MIT 许可，见 `LICENSE`。
但仓库里还带了几个别人做的东西，它们各自遵守自己的许可，不是 MIT：

| 内容 | 位置 | 来源 | 许可 |
| --- | --- | --- | --- |
| `fx2lafw-16ch-608e.fw`<br>`fx2lafw-hantek-6022bl.fw` | `data/fw/` | [sigrok-firmware-fx2lafw](https://github.com/sigrokproject/sigrok-firmware-fx2lafw) | GPL-2.0-or-later |
| `fx2lafw-16ch.inf` | `drivers/` | 同上 / libusb-win32 惯例 | GPL-2.0-or-later |
| `OpenHantek.inf`、`OpenHantek.cat` | `drivers/WinUSB-OpenHantek/` | [OpenHantek6022](https://github.com/OpenHantek/OpenHantek6022) | GPL-2.0-or-later |

三者的作用：`.fw` 是跑在示波器里那颗 Cypress FX2（51 内核）上的固件，`.inf`/`.cat` 是让它以标准 WinUSB 设备出现的驱动描述。
没有它们这套软件连不上硬件，所以随仓库一起分发；修改或再分发这些文件时请遵守 GPL-2.0。

## 没有放进仓库的东西

- **原厂 Hantek 驱动**（`Hantek6022BLAMD64.SYS` 等）是闭源的，不随本项目分发；而且它在较新的 Windows 上会触发 `0x7E` 蓝屏，
  本项目刻意不用它。需要原厂驱动请去 Hantek 官网下载。
- **编译好的 exe** 不进 Git，请用 `cargo build --release` 自己编译，或从 Releases 下载。

## 商标

Hantek、6022BL 是青岛汉泰（Hantek）的商标。本项目是个人逆向与重写，与汉泰无任何关系，也未获其授权或认可。