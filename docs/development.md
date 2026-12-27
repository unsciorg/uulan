# 编译和发版

[← 回到 README](../README.md) · [使用说明](guide.md) · [性能和原理](performance.md)

## 代码结构

- `crates/core`：协议、设置、设备发现、控制端的网络会话（Rust，两端共用）。
- `crates/ui`：主窗口（设备、本机、设置）和托盘，用 GPUI 写，两端共用。
- `client`：程序本体 `uulan`。Windows 的控制端在 `client/src/win`，被控端在 `client/src/host`。
- `crates/mobile-ffi`：控制端连接的 C 接口（Android 还有 JNI），Mac 版和手机端共用。
- `host`：Mac 的被控端和控制端窗口（Swift），编成静态库，由 `client/build.rs` 链进同一个程序。
  Mac 控制端的连接也是 `crates/core` 那份，Swift 经 `crates/mobile-ffi`（C 头文件
  `host/Sources/CUulan/include/uulan.h`）调用，自己只管解码、显示、声音输出和键鼠采集；和 iOS 共用的部分
  （协议、解码、声音、重连）在 `host/Sources/UulanAppleCore`。
- `mobile`：手机和平板的控制端，`mobile/android`（Kotlin）和 `mobile/ios`（SwiftUI）。
- `installer`：Windows 安装包（NSIS）。

协议见 [PROTOCOL.md](../PROTOCOL.md)，会话窗口的界面约定见 [UI_SPEC.md](../UI_SPEC.md)。

## 编译

各平台在本平台上编译，需要 Rust stable，以及编网页控制端用的 `rustup target add wasm32-unknown-unknown`
（不要网页控制端就设环境变量 `UULAN_NO_WEB=1`）。

### macOS

需要 Xcode（CI 用 Xcode 27.2，更旧的版本不保证能编译；以及 Metal 编译器：新版 Xcode 要单独装，
`xcodebuild -downloadComponent MetalToolchain`）。

```bash
tools/package-mac.sh
```

产出 `dist/uulan.app` 和裸二进制 `dist/uulan`。加 `--intel` 编 Intel Mac 用的，放在 `dist/intel`（在 Apple 芯片上要先
`rustup target add x86_64-apple-darwin`；打安装包的脚本也要加 `--intel`）。macOS 的屏幕录制、辅助功能权限认的是 bundle id 加签名证书，
所以发布版和本机编译的开发版用同一张证书：uulan 自己的自签名证书「uulan Release Signing」。CI 从仓库的 Secrets
`MACOS_SIGN_P12`（p12 的 base64）和 `MACOS_SIGN_P12_PASSWORD` 取它；本机有 `local/signing/uulan-signing.p12`
（同一张证书，不进 git，密码在旁边的 `p12-password`）时脚本自动用它，导入 `target/` 下单独的钥匙串（不碰登录钥匙串）。
这样发布版和开发版共用一份授权，互相替换不用重新允许。都没有时依次退回 `UULAN_SIGN_ID` 指定的、钥匙串里第一个
Apple Development / Developer ID 证书、ad-hoc 签名（每次更新都要重新授权）。打 tag 发布时没有这张证书会直接失败，
免得发出签名变了的版本（那样所有用户更新后都要重新授权）。这张证书要一直用下去，换了证书等于换了签名。

```bash
tools/package-mac-pkg.sh
```

把 `dist/uulan.app` 包成安装包 `dist/uulan.pkg`（[installer/macos](../installer/macos)：安装前退出正在运行的 uulan，
安装后签名变了就清掉失效的屏幕录制 / 辅助功能授权，再把 uulan 打开）。有「Developer ID Installer」证书时用
`UULAN_PKG_SIGN_ID` 给安装包签名。

### Windows

需要 Rust 的 MSVC 工具链（rustup 的默认）和 Visual Studio 生成工具里的「使用 C++ 的桌面开发」（带 Windows SDK：
GPUI 编译着色器要用其中的 fxc.exe）。打安装包还要 [NSIS 3](https://nsis.sourceforge.io/)。

```powershell
.\tools\package-windows.ps1
```

产出 `dist\uulan.exe`（程序本体）和 `dist\uulan-setup.exe`（对外发布的安装包，[installer/uulan.nsi](../installer/uulan.nsi)）。
只要程序本身的话 `cargo build --release -p uulan`，产出 `target\release\uulan.exe`。
安装包的图标 `installer/uulan.ico` 由 `installer/make-ico.py` 从 Mac 版图标生成。

### Android 和 iOS

手机端是控制端，界面分别用 Kotlin（Jetpack Compose）和 SwiftUI 写，连接、协议和文件传输用和桌面端同一份 Rust 代码
（`crates/core`，C 接口在 `crates/mobile-ffi`，Mac 版也链接它）。

```bash
tools/build-android.sh        # Rust 库（NDK）、单元测试、debug APK；要 Android SDK 和 NDK、JDK 17+
tools/package-android.sh      # 正式签名的 dist/uulan-android-<版本>.apk
tools/build-ios.sh            # Rust 库、模拟器构建；要 Xcode 和 XcodeGen（brew install xcodegen）
tools/package-ios-ipa.sh      # 未签名的 dist/uulan-ios-<版本>-unsigned.ipa
```

Android 每个版本都要用同一把签名密钥，否则装过的人没法覆盖更新：密钥是 `~/uulan-android-release.jks`，
密码在 `~/uulan-android-release.properties`（Gradle 自动读，也可以放 `mobile/android/keystore.properties`），
CI 用仓库 Secrets `ANDROID_KEYSTORE`（jks 的 base64）、`ANDROID_KEYSTORE_PASSWORD`、`ANDROID_KEY_ALIAS`、
`ANDROID_KEY_PASSWORD`。这两个文件要另外备份：丢了就只能换包名重新发布。`tools/package-android.sh` 会核对 APK
的证书是不是这把密钥的。iOS 没有 Apple 开发者账号，只发未签名的 IPA。

### 测试和 CI

```bash
cargo test --workspace
```

**Mac 本机自测**（不需要第二台电脑，先 `tools/package-mac.sh`）：

```bash
tools/selftest-mac.sh
```

在一个进程里起一个临时被控端（端口 47910，随机密码），用 Mac 控制端的连接代码经 127.0.0.1 连上去，
像真会话一样采集、编码主显示器，用 VideoToolbox 解码，逐项检查：错误提示（密码错、端口没人听）、
连接信息、第一帧是关键帧、解码尺寸、光标形状、请求关键帧、统计和 RTT、窗口变小后改尺寸、最小化再恢复、
声音格式、被新连接顶替、被控端断开、控制端断开后被控端结束会话、会话对象释放，最后从被控端遥测算延迟中位数
（采集→交给解码超过 50 ms 算失败）。退出码 0 是全部通过；可选参数是中间推流的秒数（默认 5）。
报告打在终端，被控端日志在 `~/Library/Logs/uulan/selftest.log`，遥测在同目录的 `selftest-telemetry.jsonl`。
它用 `dist/uulan.app` 自己的屏幕录制权限（从终端运行也一样），不影响正在运行的 uulan、它的 47800 端口和 host.log。
显示器睡着时会被叫醒，录屏期间菜单栏会出现录屏图标。

**虚拟显示器**：被控端设环境变量 `UULAN_VIRTUAL_DISPLAY=always` 时，有显示器也用虚拟的那块，用来在接着显示器的
电脑上试这条路（Windows 的系统服务要把它加到服务的环境里）；控制端用 `--screen 3840x2160@150` 假装自己的屏幕是
这个尺寸和缩放。Mac 上可以 `UULAN_VIRTUAL_DISPLAY=always tools/selftest-mac.sh`。

自测不发键盘鼠标、不写入系统全局剪贴板、不开隐私屏（这些都会真的作用在这台 Mac 上），也不开会话窗口、不放声音；文件互传与双向文件剪贴板会使用临时目录与隔离剪贴板，验证 C→H / H→C 双向通告、清单、拉取内容一致、二次粘贴缓存与撤回防回环。
这些和跨机器的网络（有线 / Wi-Fi、丢包重传）要两台电脑实测：连上后试键盘（含组合键、输入法）、鼠标和滚轮、
游戏模式、剪贴板双向（含复制粘贴文件）、文件互传（含从对方下载）、声音、全屏和悬浮按钮、改帧率 / 画质、切显示器、断开后重连；
Mac 控制端每 10 秒在 `~/Library/Logs/uulan/host.log` 写一行 `viewer:`（帧率、码率、延迟、RTT、NACK、丢帧），用来和以前比。
文件传输（包括复制粘贴）开始、完成（用时、平均速度）、取消、失败各写一行 `files:`：Mac 在 `host.log`，
Windows 控制端在 `%APPDATA%\uulan\client.log`，被控端在 `host.log`（系统服务在 `system-host.log`）。

桌面端、Android、iOS 在同一个仓库里，但各自发版，版本号和节奏互不牵连：

| | 版本号在 | 发布标签 | CI |
|---|---|---|---|
| 桌面（Mac、Windows） | `client/Cargo.toml` | `v0.4.1` | `.github/workflows/build.yml` |
| Android | `mobile/android/version.properties` | `android-v0.1.0` | `.github/workflows/android.yml` |
| iOS | `mobile/ios/project.yml` 的 `MARKETING_VERSION` | `ios-v0.1.0` | `.github/workflows/ios.yml` |

每次推送和 PR 只跑改动涉及的那几个：只改手机端不跑桌面的，手机端在自己的代码或共用的 Rust 代码（`crates/core`、
`crates/mobile-ffi`，iOS 还有 `host/Sources/UulanAppleCore`）变了时才跑。推送标签（要和对应的版本号一致）时打包并发布
到 Releases：桌面版只发 Mac 安装包（`.pkg`）和 Windows 安装包（`-setup.exe`），标为 Latest（README 里的下载链接指向它）；手机版是
APK 或未签名 IPA，不标 Latest。改了共用协议的话，手机端新版本要能连旧的桌面端，反过来也一样（新功能靠握手里的能力标记协商）。

发布说明由 `tools/release-notes.sh <标签>` 按同一个 App 上一个标签以来、改到它的提交生成：只改手机端的提交不进桌面版说明，
手机端只收自己目录和共用 Rust 代码的提交；`fix(android): …` 这样写了别的平台的 scope 也会被排除。提交标题写成 `feat: …`
（功能）、`fix: …`（修复）、`docs:` / `ci:` / `refactor:` 等（其他），用使用者看得懂的中文写；改版本号的提交写
`chore(release): …`，不进说明。
