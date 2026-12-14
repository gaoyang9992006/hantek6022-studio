@echo off
chcp 936 >nul
setlocal
cd /d "%~dp0"

echo ==========================================
echo   Hantek 6022BL 通用 WinUSB 驱动安装
echo ==========================================
echo.
echo 说明：
echo   本软件不使用原厂驱动（原厂 Hantek6022BLAMD64.SYS 在新系统会蓝屏）。
echo   设备只需绑定一个通用 WinUSB 驱动，两种工作模式（示波器/逻辑分析仪）
echo   都是靠换固件实现，驱动不需要跟着换。
echo.
echo 用法：
echo   1. 先把示波器插上电脑
echo   2. 设备管理器里会出现未识别设备或 "Cypress FX2"
echo   3. 以管理员身份运行本脚本
echo.

net session >nul 2>&1
if errorlevel 1 (
  echo [错误] 请右键本文件，选择"以管理员身份运行"。
  pause
  exit /b 1
)

echo [1/2] 导入 OpenHantek 的 WinUSB 驱动包 ...
pnputil /add-driver "WinUSB-OpenHantek\OpenHantek.inf" /install
if errorlevel 1 echo     （这一步报错一般不影响，继续看下一步）

echo.
echo [2/2] 导入 fx2lafw 备用 INF ...
pnputil /add-driver "fx2lafw-16ch.inf" /install

echo.
echo 完成。插拔一次示波器，设备管理器里应显示为
echo   "Hantek 6022BL" 或 "sigrok FX2 16ch"，且没有黄色感叹号。
echo.
pause