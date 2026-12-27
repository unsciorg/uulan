# uulan

[![release](https://img.shields.io/github/v/release/jizizr/uulan)](https://github.com/jizizr/uulan/releases/latest)
[![license](https://img.shields.io/github/license/jizizr/uulan)](LICENSE)

uulan 是局域网内使用的低延迟远程桌面，支持 Windows 和 macOS 互相控制，另有 Android、iOS 和浏览器控制端。设备之间直接连接，不需要服务器和账号。核心用 Rust 编写，画面的采集、编解码和显示由 GPU 完成。

[安装](#安装) · [使用说明](docs/guide.md) · [性能和原理](docs/performance.md) · [编译](#编译)

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/devices-dark.png">
  <img src="docs/images/devices-light.png" alt="uulan 主窗口的「设备」页">
</picture>

## 性能

被控端为 Mac mini M4，画面 3840×2160，显示器 144 Hz：

| 拖动窗口、滚动 | 整幅 HEVC | HEVC 局部更新 |
|---|---|---|
| 帧率（本机回环） | 约 100 fps | **139–143 fps** |
| 采集到显示的延迟（Windows 控制端） | 15.5 ms | **6.5 ms** |
| 100 Mbit/s 链路 | 72 fps，33 ms | 105–132 fps，16 ms |

延迟不含显示器自身的扫描和响应时间。测试方法和其他场景的数据见[性能测试](docs/performance.md#性能测试)。

## 局部更新

桌面画面的变化大多是已有内容的平移。整幅编码每帧都要处理全部像素，在 4K 下受硬件编码器速度限制；局部更新只处理变化的部分。

![整幅编码每帧编码整个画面，局部更新只编码新露出的区域](docs/images/regions.svg)

被控端以 8×8 像素块为单位和上一帧比较，按变化类型分别处理：

- 平移（拖动窗口、滚动）：发送复制指令，控制端在显存中搬移已有内容。
- 新内容：拼成小图集，由硬件编码器编码；画面静止后用更低的 QP 补发一次。
- 小范围变化（光标、打字）：LZ4 无损压缩后直接发送。

播放全屏视频等整幅编码更省带宽的场景会自动切回整幅编码。局部更新可以和 H.264、HEVC、4:2:0、4:4:4 任意组合，目前只在控制 macOS 时启用；Windows 被控端发送整幅画面，手机 App 作为控制端时也接收整幅画面。实现细节见[局部更新](docs/performance.md#局部更新)。

## 功能

| | |
|---|---|
| 画面 | 原生分辨率，最高 144 fps；H.264 / HEVC，可选 4:4:4；码率 2–400 Mbit/s，根据网络状况自动调整 |
| 多显示器 | 会话中切换显示器；超级屏：把对方所有窗口集中到一块自选分辨率的虚拟显示器 |
| 副屏 | 把手机、平板或另一台电脑用作扩展显示器 |
| 隐私 | 隐私屏：被控端显示器显示黑屏或指定图片，本地按 Ctrl+Alt+P（Mac 为 ⌃⌥P）关闭；熄屏：被控端显示器不输出画面 |
| 键盘和鼠标 | 光标在控制端本地绘制；游戏模式发送鼠标相对位移；Windows 和 Mac 互控时 Ctrl 与 ⌘ 默认互换 |
| 剪贴板和文件 | 双向同步文本、图片和文件；拖放发送文件和文件夹，浏览并下载对方的文件 |
| 声音 | 传输被控端系统声音，48 kHz 立体声 |
| 锁屏和 UAC | Windows 安装系统服务后，可以操作锁屏、登录界面和 UAC 弹窗 |
| 无显示器 | 被控端没有可用显示器时，自动创建虚拟显示器 |
| 浏览器控制 | 在浏览器中打开被控端提供的网页进行控制，使用 WebCodecs 解码 |

各项功能的条件和限制见[使用说明](docs/guide.md#功能一览)。

## 安装

| 平台 | 系统要求 | 下载 |
|---|---|---|
| Windows x64 | Windows 10 / 11 | [uulan-windows-x64-setup.exe](https://github.com/jizizr/uulan/releases/latest/download/uulan-windows-x64-setup.exe) |
| macOS（Apple 芯片） | macOS 14 | [uulan-macos-arm64.pkg](https://github.com/jizizr/uulan/releases/latest/download/uulan-macos-arm64.pkg) |
| macOS（Intel） | macOS 14 | [uulan-macos-x64.pkg](https://github.com/jizizr/uulan/releases/latest/download/uulan-macos-x64.pkg) |
| Android（仅控制端） | Android 8.0 | [APK](https://github.com/jizizr/uulan/releases/tag/android-v0.2.0) |
| iOS / iPadOS（仅控制端） | iOS 16 | [未签名 IPA](https://github.com/jizizr/uulan/releases/tag/ios-v0.2.0)，[安装方法](docs/guide.md#下载和更新) |

安装包没有商业代码签名，首次运行会被系统拦截。Windows 在 SmartScreen 提示中选择「更多信息 → 仍要运行」；macOS 在「系统设置 → 隐私与安全性」中点「仍要打开」。

## 使用

1. 在被控端打开「本机」页，启用「允许其他设备控制这台电脑」。macOS 还需要授予「屏幕录制」和「辅助功能」权限。
2. 在控制端打开「设备」页，选择自动发现的设备，或直接输入 IP。
3. 输入被控端「本机」页显示的密码，点「连接」。

也可以从命令行直接连接：

```bash
uulan 192.168.1.20 --password 123456 --fps 120
```

默认使用 TCP 47800、UDP 47801（媒体）和 UDP 47802（设备发现）；浏览器控制另用 TCP 和 UDP 47803。快捷键、命令行参数和文件位置见[使用说明](docs/guide.md)。

> [!WARNING]
> 连接未加密，密码、画面、输入和文件均为明文传输；知道密码的人可以操作被控端，并读取其登录用户的文件。请只在可信的局域网中使用，不要将端口映射到公网。

## 架构

```
屏幕采集 → 缩放、转 NV12 → 硬件编码 → UDP 分片发送 → 重组、NACK 重传 → 硬件解码 → 显示
```

| | macOS | Windows |
|---|---|---|
| 采集 | CGDisplayStream / ScreenCaptureKit | DXGI Desktop Duplication |
| 编码 | VideoToolbox | NVENC / AMF / QSV |
| 解码 | VideoToolbox | Media Foundation / D3D11VA |
| 显示 | AVSampleBufferDisplayLayer | D3D11 flip 交换链 |

视频、音频和鼠标移动走 UDP，键盘、鼠标按键、滚轮和剪贴板走 TCP。协议、会话和设备发现在 `crates/core` 中实现，各平台共用。代码结构见[编译和发版](docs/development.md#代码结构)，线路格式见 [PROTOCOL.md](PROTOCOL.md)。

## 编译

需要 Rust stable 和 `wasm32-unknown-unknown` 目标。macOS 另需 Xcode，Windows 另需 Visual Studio 生成工具和 NSIS。

macOS：

```bash
tools/package-mac.sh
```

Windows：

```powershell
.\tools\package-windows.ps1
```

移动端编译、签名、测试和发布流程见[编译和发版](docs/development.md)。

## 致谢

局部更新由 [@EdwinHu-OvO](https://github.com/EdwinHu-OvO) 发起（[#22](https://github.com/jizizr/uulan/pull/22)、[#26](https://github.com/jizizr/uulan/pull/26)）。感谢 [LINUX DO](https://linux.do/) 社区。

## 许可

[MIT](LICENSE)
