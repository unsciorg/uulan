# uulan

局域网里用的远程桌面，Windows 和 macOS 可以互相控制。只做局域网直连，不经过服务器，
目标是把延迟压到感觉不出隔了一层：写代码、看视频、玩游戏都能用。

## 优势

- **延迟低。** Mac 被控、Windows 控制，三天日常使用（6 小时会话、70 万帧）：2K 级画面 144 fps 时，
  从屏幕采集到对面显示完成的中位数是 8.3 ms；4K HEVC 是 16 ms。控制端解码只要 0.3 ms。
  测法和完整数据见[性能测试](#性能测试)。
- **画质不设上限。** 原生分辨率或 4K，界面里最高 144 fps（命令行可以更高），码率最高 400 Mbit/s。
  不出 B 帧，不攒帧，不设抖动缓冲。
- **像素不经过 CPU。** 采集、缩放、转色、编码、解码、显示都在 GPU 上做，两端都用硬件编解码。
- **鼠标指针零延迟。** 被控端只发光标形状，控制端用系统硬件光标在本地画，指针移动不等视频帧。
- **Wi-Fi 下不会越用越糊。** 码控看的是排队延迟，Wi-Fi 网卡偶尔离开信道造成的延迟尖峰不算拥塞；
  Mac 走 Wi-Fi 时还可以在会话期间自动关掉 AWDL。
- **没有服务器，没有账号。** 广播自动发现局域网里的设备，输密码就能连。
- **一个文件。** Windows 版是一个约 18 MB 的 exe，只依赖系统 DLL；Mac 版是一个 .app。
  同一个程序既能控制别人，也能被别人控制。

## 功能

| 功能 | 说明 |
|---|---|
| 方向 | Windows ↔ macOS 互控，同一个程序里既是控制端也是被控端 |
| 发现 | UDP 广播列出局域网里的设备；可以记住密码，一键连接 |
| 分辨率 | 原生、4K、1944p、1800p、2K、1080p、720p。按被控端屏幕比例适配，不放大；窗口模式下流的尺寸跟着窗口走 |
| 帧率 | 30 / 60 / 90 / 120 / 144，命令行可以给任意值 |
| 编码 | 自动（4K 及以上或开启 4:4:4 时用 HEVC，其余 H.264）/ H.264 / HEVC；可选「4:4:4 清晰文字（办公/代码）」模式（需双方硬件支持） |
| 画质 | 流畅 / 高清 / 超清 / 原画，或者自定义码率 2–400 Mbit/s |
| 多显示器 | 会话窗口里每块屏一个标签，点一下原地切过去 |
| 声音 | 被控端的系统声音，48 kHz 立体声，5 ms 一包 |
| 剪贴板 | 文本双向同步，自动转换换行符；图片（截图、复制的图片）双向同步，微信输入法的跨设备剪贴板把它换成文件时会放回图片；文件双向虚拟剪贴板：两端复制后均可直接在对端资源管理器 / 访达里用快捷键、右键或菜单「粘贴」按需拉取（Windows 流式无落盘，Mac 延迟承诺并缓存二次粘贴，Mac 单次直接粘贴上限 1 GB；对旧版本保留快捷键粘贴回退） |
| 文件互传 | 拖进会话窗口或菜单「文件 › 发送文件…」发给对方；「文件 › 从对方下载…」浏览对方的文件夹，选了下载到本机；对方复制的文件也可以用「文件 › 接收对方复制的文件」拿过来。支持文件夹，放进「下载」（可在「设置 › 收到的文件」换成别的文件夹）；画面底部的传输条显示进度、速度和剩余时间，随时可以取消（没传完的不留在对方那里） |
| 隐私屏 | 被控端的显示器变黑（或者显示控制端在「设置」页或会话菜单「隐私屏图片」里选好的图片，开启时自动下发给对方，会话中也可随时热换），本机鼠标指针藏起来，控制端照常看到桌面、照常操作（Windows 10 2004 以上、macOS；Windows 装了系统服务时输入法候选框、触摸键盘和 Alt+Tab 也一起盖住）。被控端电脑前的人按 Ctrl+Alt+P（Mac 上是 ⌃⌥P）可以关掉，控制端会收到提示 |
| 熄屏 | 被控端的显示器干脆不出画面，控制端照常操作：Windows 关掉实体显示器、改推一块虚拟显示器（要装系统服务），Mac 把显示器调成全黑并盖上隐私屏；做不到时自动改用隐私屏 |
| 超级屏 | 对方是 Windows（装了系统服务）时，菜单「超级屏」把对方所有窗口集中到一块自己选大小的虚拟屏幕上（和本机屏幕一样、2K、4K、21:9、32:9），一个窗口就能同时看原来几块屏幕的内容；期间对方的显示器不出画面，再点一次恢复原来的布局 |
| 锁屏和 UAC | Windows 被控端装成系统服务后，锁屏、登录界面和 UAC 管理员授权弹窗也能看到、能操作 |
| 没有显示器 | 被控端一块能用的显示器都没有时（显示器深度待机掉线、拔掉了），按控制端屏幕的分辨率建一块虚拟屏推流（Mac；Windows 要装系统服务） |
| 游戏模式 | 鼠标锁在窗口里，发送原始相对位移（Raw Input） |
| 按键 | Ctrl ↔ ⌘ 默认互换；菜单里一键发 ⌘Tab、Spotlight、⌘⌥Esc、Win+Tab、Ctrl+Shift+Esc 等组合键 |
| 统计 | 会话中实时显示帧率、码率、分阶段延迟和丢包 |

## 工作原理

```
被控端                                                                   控制端
屏幕采集 ─► GPU 缩放、转 NV12 ─► 硬件编码 ─► UDP 分片、按节奏发送 ─► 重组 + NACK ─► 硬件解码 ─► GPU 缩放、转色 ─► 显示
 Mac  ScreenCaptureKit           VideoToolbox                                         Win  Media Foundation / 自带 D3D11VA，D3D11 视频处理器，flip 交换链
 Win  DXGI Desktop Duplication   NVENC / AMF / QSV（Media Foundation）                Mac  VideoToolbox，AVSampleBufferDisplayLayer

系统声音（ScreenCaptureKit / WASAPI loopback）──► UDP ──────────────────────────► WASAPI / AVAudioEngine
注入输入（CGEvent / SendInput） ◄── TCP：键盘、按键、滚轮、剪贴板    UDP：鼠标移动、相对位移 ◄── 键盘钩子、Raw Input
光标形状 ──────────────────────────► TCP ──────────────────────────────────► 本地硬件光标
```

代码分成几块：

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

协议见 [PROTOCOL.md](PROTOCOL.md)，会话窗口的界面约定见 [UI_SPEC.md](UI_SPEC.md)。

## 性能优化

按流水线的顺序说。

### 采集

- **Mac**：ScreenCaptureKit 直接要 4:2:0 的 IOSurface，WindowServer 在 GPU 上转好色，缓冲原样交给
  VideoToolbox，中间不拷贝。流比屏幕小的时候（比如窗口模式），先按全尺寸采集，再用 Metal 做面积平均缩小：
  ScreenCaptureKit 自带的缩放在 HiDPI 文字上发虚、有锯齿，面积平均的效果接近在控制端缩放，编码器仍然只编小图。
- **Windows**：DXGI Desktop Duplication 采集，D3D11 视频处理器一次完成缩放和 BGRA → NV12（BT.709 limited），
  纹理直接喂给硬件编码器。D3D11 设备建在驱动这块屏的显卡上（双显卡笔记本跨卡复制会失败），会话之间复用。
  没装显卡驱动的电脑和虚拟机（Microsoft Basic Render Driver，没有视频处理器）、或硬件编码器都打不开时，
  改成读回 CPU 做面积平均缩小和转 NV12，交给 Windows 自带的 H.264 软件编码器，画面限制在 1080p 左右；
  设环境变量 `UULAN_SOFTWARE_ENCODE=1` 可以在有显卡的电脑上强制走这条路试。

### 编码

- 一切为延迟配置：实时模式、不重排、没有 B 帧、`MaxFrameDelayCount = 0`。Mac 上 2560×1600 以内的 H.264
  用 VideoToolbox 的低延迟码控；HEVC 和更大的画面用普通实时会话，最多两帧同时在编码器里。
- **永远编最新的一帧。** 编码器忙的时候，新采集的帧直接替换还没开始编的旧帧，不排队。
  Mac 上第二帧要等当前帧快编完（还剩约 2 ms）才交出去，这段时间里来了更新的帧就换上。
  4K HEVC 从采集到出码因此从约 23 ms 降到约 14 ms，帧率基本不变。
- Windows 用异步 MFT：编码器要输入时才交一帧，所以每次拿到的都是最新的画面。
- GOP 设成 6 万帧，不周期性插关键帧，只在开始和丢帧补不回来时才要关键帧。码率峰值限制在平均值的
  1.35 倍（0.5 s 窗口），压住关键帧造成的突发。

### 传输

- 视频和音频走 UDP，控制、键盘、剪贴板走 TCP。UDP 包标 DSCP EF，Wi-Fi 的 WMM 会把它放进语音/视频队列。
- 丢包时只重传缺的那几个分片（NACK）。局域网 RTT 只有 1–2 ms，一般 2–5 ms 内就补齐，所以不做 FEC。
- **按节奏发送大帧。** 关键帧、4K 滚动这种 0.5–2 MB 的帧，按 100–900 Mbit/s 平滑发出去，不一下子塞满交换机或
  AP 的缓冲。只有「大帧丢包而小帧不丢」（Wi-Fi、百兆口、缓冲溢出的典型表现）时才把节奏降 30%，连续 3 s
  没丢包再升 15%。随机丢包交给 NACK，不降速，也不降画质。
- UDP 包必须带当前会话的 token，并且来自 TCP 认证过的那个 IP，否则直接丢掉。

### 码率、帧率和分辨率自适应

被控端每秒评估一次，依据是控制端每 500 ms 回传的遥测（分阶段延迟、丢包、RTT）。

- **拥塞看最小 RTT。** 控制端每 50 ms ping 一次，每个窗口取最小的 RTT 和基线比。链路真的排队时，所有 ping
  都会变慢；Wi-Fi 网卡偶尔离开信道（AWDL、省电模式）只会让一部分 ping 变慢，最小值不动，不算拥塞。
  早先用 p95 判断，每次尖峰都砍 20% 码率，越用画面越糊。用三天的遥测回放对比：改之前一次会话里砍了 10 次
  码率（降到 8.6 Mbit/s，分辨率也降了），改之后 0 次。
- **编码跟不上就直接降到它跑得到的帧率。** 编码器丢帧时，按它这一秒实际编出的帧数直接选档位，
  不一档一档往下试，开在硬件做不到的帧率上几秒内就能稳住。控制端解码跟不上时降一档帧率。
- **自动恢复。** 链路连续 10 s 干净，码率每次加 25%，回到起始值为止。持续拥塞时分辨率降到 0.75 倍、0.5 倍，
  30 s 没有拥塞再升回去。

### 解码和显示

- **Windows**：Media Foundation 硬解（DXVA）。电脑上没有 HEVC 解码器（没装「HEVC 视频扩展」，显卡厂商也没带）时，
  用自带的 D3D11VA 解码器直接调显卡的 HEVC 硬件解码，什么都不用装。解码结果是留在显存里的 NV12，
  D3D11 视频处理器一次 Blt 完成缩放和转色，交给 flip 模型的交换链。全屏时允许撕裂，不等垂直同步。
  解码和显示在单独的高优先级线程上。
- **Mac**：VideoToolbox 硬解，AVSampleBufferDisplayLayer 不设时间基，解完立刻显示。
- 两端都不设抖动缓冲，帧到了就显示。

### 输入

- 键盘、鼠标按键、滚轮走 TCP，不能丢；鼠标移动走 UDP，丢一个下一个就补上了。
- 光标在本地画（见上）。游戏模式下发 Raw Input 的相对位移，被控端把光标画进视频。开了「光标画进视频」时，
  Mac 被控端让 ScreenCaptureKit 带上光标，Windows 被控端把当前光标图叠到采集到的画面上（光标单独移动也出新帧）；
  控制端只在被控端确实答应画（granted 里有 bit0）时才隐藏自己的光标，旧版被控端没答应就照常在本地画。

### 切换显示器

切屏就是原地重连到另一块屏。被控端同一时间只跑一条采集 → 编码流水线，新的要等旧的编码器排空、关掉之后才开
（两条交叠时 NVIDIA 的编码器会在它自己的线程里崩溃）。D3D11 设备复用；控制端在握手里带上窗口大小，
流从第一帧起就是窗口尺寸，不用先开一次全尺寸的编码器。Windows 被控端切屏时，新流水线约 85 ms 就绪。

## 极限性能

上限由什么决定：

| 项目 | 上限 | 说明 |
|---|---|---|
| 分辨率 | 被控端的原生分辨率 | 不放大 |
| 帧率 | 界面 144 fps；Mac 被控端最多 144，Windows 被控端最多 240 | 实际一般卡在编码器上 |
| 码率 | 400 Mbit/s | 大帧发送节奏最高 900 Mbit/s |
| 网卡 | 千兆有线最好 | Wi-Fi 看 AP 和信道，见下面的限制第 6 条 |

测试机器上测到的上限：

| 场景 | 结果 |
|---|---|
| Mac mini M4，4K HEVC | 约 100 fps，编码 10–12 ms/帧，这时硬件编码器已经跑满 |
| Mac mini M4，2096×1178 HEVC（2K 级窗口） | 144 fps 满帧，编码 4 ms/帧 |
| RTX 4060 Laptop，2560×1440 | 采集 145–198 fps，编码平均 4.0 ms，采集到发出 6.5 ms |
| 随机丢 5% / 30% 的视频包 | NACK 全部补回，0 丢帧，平均延迟 +1 ms / +7 ms |
| 300 Mbit/s 瓶颈、256 KB 缓冲，4K 大帧 | 0 丢帧，0 次关键帧请求；发送节奏自动降到约 260 Mbit/s 后不再丢包。不按节奏发送时丢 65% 的包，最后 0 fps |
| Mac 走 5 GHz Wi-Fi，AP 在 149 信道、80 MHz | 300 Mbit/s 以内 0 丢包 |

## 性能测试

### 测试环境

- Mac：Mac mini（M4），macOS 27，千兆有线 + Wi-Fi。
- PC：Ryzen 9 7845HX + RTX 4060 Laptop，Windows 11，千兆有线。
- PC 接在另一台路由器后面，和 Mac 之间隔一次 NAT。比两台机器接在同一台交换机上的条件差一些。

### 测什么，怎么测

- **分阶段延迟。** 控制端每 500 ms 回报一次遥测：采集等待、编码、采集到发出、网络、重组、排队、解码、显示，
  各自的平均值和 p95，以及丢包、NACK、丢帧。Mac 被控端把它写进 `~/Library/Logs/uulan/telemetry.jsonl`
  （每份 20 MiB，保留 3 份）。
- **端到端延迟** = 被控端采集到这一帧的时间 → 控制端显示完成的时间。两端的时钟用 ping/pong 对齐
  （和 NTP 一样的算法，取 RTT 最小的那次），不包括显示器自己的扫描和响应时间。
- **玻璃到玻璃。** 在被控端打开 `tools/latency-test.html`，在控制端通过 uulan 看它，用手机把两块屏幕拍进同一张
  照片，两个毫秒数之差就是包括显示器在内的真实延迟。
- **只收流不显示。** `uulan <IP> --password <密码> --headless --seconds 10` 打印帧率、延迟和丢包，
  加 `--dump 文件` 保存码流。Mac 上也能跑，用来单测网络和被控端。
- **注入丢包。** 设环境变量 `UULAN_DROP=5`，控制端随机丢掉 5% 的视频包，用来验证重传。
- **Windows 解码器对比。** `uulan.exe --decode-test 码流.h265 [--drop 30,31]` 用 Media Foundation 和自带解码器
  解同一段码流，逐像素比对，并打印解码耗时。
- **Windows 切屏压测。** `uulan.exe --host-switch-test [轮数] [毫秒]` 不连控制端，反复在各块屏之间开关流水线，
  结果写到 `%APPDATA%\uulan\switch-test.log`（要在交互桌面里运行，SSH 里抓不到屏幕）。

### 结果：Mac 被控，Windows 控制，日常使用

三天里 34 次会话，共 6.2 小时、70 万帧。Mac 走有线，会话中 RTT 最小值的中位数是 1.7 ms。
只统计「忙」的 0.5 秒窗口，即编码帧率达到目标的 80% 以上、屏幕在持续变化（滚动、视频、游戏）的时候。
全部是 HEVC。

| 流分辨率 | 帧率 | 窗口数 | 编码 | 采集 → 发出 | 采集 → 显示（平均） | 采集 → 显示（p95） | 解码 | 显示 |
|---|---|---|---|---|---|---|---|---|
| 约 2K（1800–2400 宽） | 100–144 | 4380 | 4.0 ms | 6.3 ms | 8.3 ms（p90 10.8） | 10.2 ms | 0.30 ms | 0.22 ms |
| 2560–3456 宽 | 72–100 | 172 | 6.3 ms | 9.7 ms | 12.8 ms（p90 20.2） | 16.6 ms | 0.36 ms | 0.22 ms |
| 4K 3840×2160 | 72–90 | 1189 | 11.9 ms | 13.7 ms | 16.0 ms（p90 21.4） | 20.5 ms | 0.31 ms | 0.19 ms |

表里都是各窗口数值的中位数。丢包：第一次发送时 0.31% 的包没到，NACK 补回之后只剩 224 帧（0.03%）
没能按时凑齐，共请求关键帧 156 次。

### 结果：Windows 被控，Mac 控制，短时测试

Mac 走 Wi-Fi。2560×1440：采集 145–198 fps，编码平均 4.0 ms，采集到发出 6.5 ms，Mac 上解码 0.5 ms，端到端 p95 15–30 ms。
切屏时新流水线约 85 ms 就绪（原来要等 260 ms 建采集设备、165 ms 开编码器，复用设备后分别是 1 ms 和 80 ms）。

### 结果：编码耗时（Mac mini M4，回环）

| 分辨率 / 编码 | 每帧 |
|---|---|
| 1080p H.264 | 5.6 ms |
| 1440p H.264 | 约 9 ms |
| 4K HEVC | 约 10.5 ms |
| 4K H.264 | 约 23 ms |

所以「自动」编码在 4K 及以上选 HEVC。码流用 ffmpeg 校验过：4K HEVC Main、H.264 High 都是 0 错误，没有 B 帧。

## 安装和使用

### 下载

在 [Releases](https://github.com/jizizr/uulan/releases) 下载：

- `uulan-macos-arm64.pkg`：Apple 芯片的 Mac，macOS 14 以上，安装和**更新**都用它：先退出正在运行的
  uulan（远程会话会断开），装到「应用程序」，再自动打开（原来在菜单栏里跑着的，装好后照样回到菜单栏）。
  它没有 Apple 开发者签名，第一次打开会被拦，到「系统设置 → 隐私与安全性」里点「仍要打开」。

  macOS 的「屏幕录制」「辅助功能」权限认的是签名。发布版用 uulan 自己的证书签名（不是 Apple 开发者签名，所以第一次
  打开还是会被拦），每个版本签名一致，更新后授权照样有效，不用重新允许。从签名还不固定的旧版本（最早发布的那份 0.4.0
  和更早的版本，都是 ad-hoc 签名）更新过来时要再允许一次：pkg 安装时会自动把失效的旧授权清掉，uulan 打开后直接提示。
- `uulan-windows-x64-setup.exe`：Windows 10 / 11 x64 安装包。默认装到 `C:\Program Files\uulan`，可以换到本机其他 NTFS 硬盘（更新时默认原地更新，换位置就整体搬过去、删掉原来的文件夹）；
  以前用免安装版的直接装就行，免安装版留下的服务副本会清掉，之后再打开免安装的 exe 会直接打开装好的这份。
  默认装上系统服务与虚拟显示器驱动（锁屏、UAC、无显示器连接、熄屏和隐私屏盖输入法，见[系统服务](#windows-系统服务)）、
  开机启动和桌面快捷方式，并加一条防火墙规则「uulan」（专用和域网络）。**更新**：直接运行新版安装包或在应用内点「立即更新」，
  设置和上次的选择都会保留；安装时会关掉正在运行的 uulan（远程会话会断开），原来开着的装好后自动重新启动。**卸载**：
  「设置 → 应用」里的 uulan，系统服务与虚拟显示器驱动一起卸载，`%APPDATA%\uulan` 里的设置保留。

Windows 安装包没有代码签名，SmartScreen 提示时点「更多信息 → 仍要运行」。

手机和平板版（控制端，用来连电脑）单独发布，在 Releases 里找 `uulan Android` / `uulan iOS` 开头的版本：

- `uulan-android-<版本>.apk`：Android 8.0 及以上。第一次安装要允许「安装未知应用」；以后直接装新版 APK 覆盖更新。
- `uulan-ios-<版本>-unsigned.ipa`：iOS / iPadOS 16 及以上，没有签名：用 AltStore、SideStore 或 Sideloadly 加自己的
  Apple ID 安装（免费 Apple ID 签的 7 天后要续签），或者用 TrollStore 安装。

**检查与一键更新**：各端打开后在后台查 GitHub 上这一端的发布（电脑启动半分钟后查一次、之后每 6 小时一次；手机打开和回到
前台时查，最多 12 小时一次），有新版本就在主界面顶上提示：桌面端可以直接点「立即更新」（下载安装包并校验 SHA-256 后自动拉起安装程序覆盖更新，Windows 静默更新并重启，Mac 打开系统安装器），也可以点「发布页」去 GitHub 或「跳过这个版本」。
测试版（nightly）只提示这一端更新的测试版。「关于」里能看结果、手动再查。只读公开的版本信息，不发送本机的任何信息。

### 被控端

1. 打开 uulan，到「本机」页打开「允许被控」，页面上会显示设备名、IP 和密码。
2. **Mac**：在「系统设置 → 隐私与安全性」里给 uulan 打开「屏幕录制」和「辅助功能」（打开屏幕录制后要退出重开一次）。
   没有辅助功能权限就只能看、不能控。声音采集包含在屏幕录制权限里。「允许被控」开着但缺权限时，uulan 一打开
   （包括开机后在菜单栏里启动）就会弹出窗口停在「本机」页，缺的权限排在最上面：点「打开系统设置」打开开关，
   都打开后点「重新打开 uulan」。
3. **Windows**：安装包默认勾着「锁屏和 UAC 支持（系统服务）」；如果安装时没勾选，也可以在「本机」页点
   「安装服务」（会弹一次 UAC）补装。装好后由系统服务负责被控，锁屏、登录界面、UAC 弹窗和管理员窗口都能看到、
   能操作，隐私屏能盖住输入法候选框，且支持无显示器连接和熄屏；见下面的[系统服务](#windows-系统服务)。
4. 防火墙放行 TCP 47800、UDP 47801（媒体）、UDP 47802（设备发现）。系统弹窗询问时选允许即可；Windows 安装包
   和系统服务会自己加好规则。

关掉主窗口后程序留在菜单栏 / 托盘里，仍然可以被连接；点托盘图标（Mac 是菜单栏图标里的「打开 uulan」）回到主窗口，
再次从开始菜单或桌面图标打开 uulan 也会回到这个正在运行的程序，不会再开一个。不想留在托盘就在「设置 → 程序」里关掉
「关闭窗口时留在托盘」，关窗口就退出。被控期间显示器不会因为闲置熄屏（Mac 和 Windows），
会话结束后恢复原来的设置。显示器只是睡着时，连上来会先把它叫醒（Windows 上闲置熄屏的显示器有的会从系统里掉线，
以前要有人碰一下电脑才连得上）。不过有「新型待机」的笔记本熄屏后整台电脑会进入待机、断开网络，这时连不上，
要在电源设置里把闲置熄屏的时间调长或关掉。要是 Mac 一块能用的显示器都没有（显示器深度待机后
从系统里掉线、或者拔掉了，macOS 只剩一块 1080p 60 Hz 的占位屏），被控端会按控制端屏幕的分辨率和缩放建一块
「uulan 虚拟屏幕」来推流（控制端缩放 150% 以上时建成 HiDPI 的，比如 4K 屏「看起来像 1920×1080」，字和控制端本地一样清楚），会话结束 15 秒后自动移除，
期间重连会继续用这一块。

Windows 被控端也一样：装了系统服务的电脑一块显示器都没有时（显示器深度待机后掉线、拔掉了，或者本来就没接），
被控端会打开一块「uulan 虚拟显示器」，分辨率、刷新率（最高 144 Hz）和缩放尽量跟控制端匹配，会话结束
15 秒后关掉。它用的是开源的 [Virtual Display Driver](https://github.com/VirtualDrivers/Virtual-Display-Driver)
（MIT，SignPath Foundation 签名），随安装包一起提供：装系统服务时一起装上，平时是关着的。第一次装时 Windows
可能会问要不要安装「SignPath Foundation」发布的设备软件，选「安装」；不装的话服务照常，只是没有这个功能。
电脑上已经有别的程序装的 Virtual Display Driver 时，uulan 不去动它，也没有这个功能。

#### Windows 系统服务

普通进程碰不到安全桌面（锁屏、登录界面、UAC 确认框），也不能往管理员窗口里注入输入，所以被控端锁屏后对方
只能看到黑屏。没装服务的被控端遇到这种情况会告诉控制端，控制端提示「要在对方电脑上安装 uulan 系统服务」（连接时
对方已经锁屏的，连接失败的原因也会这样说）。装成系统服务就没有这些限制：

- 安装：安装包里勾上「锁屏和 UAC 支持（系统服务）」（默认勾着），或在「本机」页点「安装服务」按钮。
  安装后会注册开机自启的服务 `uulan`，加一条防火墙规则「uulan 被控服务」（专用和域网络），并装上虚拟显示器驱动。
- 更新：直接运行新版安装包（或在应用内点「立即更新」），程序、服务和驱动会跟着一起更新。
- 卸载：重新运行安装包去掉这一项，或者在「设置 → 应用」里整个卸载 uulan（也可以管理员运行 `uulan.exe --uninstall-service`）。
- 服务以 SYSTEM 身份在当前控制台会话里启动被控进程，跟着输入桌面在普通桌面和安全桌面之间切换。端口、密码、
  开关仍然在「本机」页设置，服务读取当前登录用户的 `config.json`，复制一份到 `%ProgramData%\uulan\host.json`
  （只有 SYSTEM 和管理员能读），没人登录时用这份。
- 服务运行时 uulan 自己不再监听端口，「本机」页显示的连接状态来自服务。
- 和 Mac 一样，uulan 开着才能被控：退出 uulan（或者在任务管理器里结束它），服务马上断开当前的连接，
  之后的连接都会被拒绝（对方看到「uulan 没有在运行」），再打开 uulan 就恢复。还没人登录时（开机后的登录界面）
  服务自己就能被连；登录后 2 分钟内也能连，等 uulan 随 Windows 启动。
- 安装包装服务时还会装上没有显示器时用的虚拟显示器驱动（见[被控端](#被控端)），卸载服务时一起卸载。
- 日志在 `%ProgramData%\uulan\service.log` 和 `system-host.log`。

### 控制端

1. 「设备」页会列出局域网里开着 uulan 的电脑，也可以直接输入 IP（非默认端口写成 `IP:端口`）。
2. 输入对方「本机」页上的密码，选分辨率、帧率、画质、编码，点连接。
3. 会话窗口的标题栏上有对方的名字、切屏标签和统计；全屏时屏幕顶部有一个小悬浮按钮，点开是菜单，
   最后几项是「退出全屏」「最小化」「断开连接」。
   在会话里改设置会原地重连（约 0.3 s），窗口不关。

快捷键（Windows 上按住 `Ctrl+Alt+Shift`，Mac 上按住 `⌃⌥⇧`）：

| 键 | 作用 |
|---|---|
| F | 全屏 / 窗口 |
| G | 游戏模式（锁定鼠标，发相对位移） |
| O | 打开菜单 |
| T | 全屏时显示 / 隐藏悬浮按钮。追求最低延迟时建议隐藏，悬浮层会让 Windows 退出独立翻转，多 1–2 帧 |
| S | 显示 / 隐藏统计 |
| M | 最小化，把键盘还给本机 |
| Q | 断开 |

Windows 控制 Mac 时默认 Ctrl 和 Win 互换，按 Windows 的习惯直接用：Ctrl → ⌘，Win → ⌃，Alt → ⌥。
会话窗口在前台时，Win 键、Alt+Tab 也会发给对方；Ctrl+Alt+Del 例外，用菜单里的「强制退出应用」。

### 命令行

带参数运行就不开主窗口，直接连接：

```bash
uulan 192.168.1.20 --password 123456 --res 4k --fps 120 --codec auto
```

常用参数：`--res native|4k|1944p|1800p|2k|1080p|720p`、`--width W --height H`、`--fps N`、`--bitrate KBPS`、
`--codec auto|h264|hevc`、`--display ID`、`--no-audio`、`--no-clipboard`、`--cursor-in-video`、`--fullscreen`、`--vsync`、
`--discover`（列出局域网里的被控端）、`--headless --seconds N --dump FILE`。没给 `--password` 时用主窗口里记住的密码。
完整说明见 `uulan --help`。

其他用法：

- `uulan --host --password PW [--port N]`：不开界面，只当被控端（Windows、Mac 都可以）。
- `uulan --selftest [秒数]`：Mac，本机自测（见「测试和 CI」）。
- `uulan --install-service`、`uulan --uninstall-service`：Windows，安装 / 卸载系统服务，要管理员权限。
- `uulan-windows-x64-setup.exe /S`：静默安装或更新（管理员），沿用上次的选择和位置（第一次装时全选）；
  在最后加 `/D=D:\uulan` 可以指定（或更换）位置。静默卸载用 `"<安装位置>\uninstall.exe" /S`。

### 文件位置

| | macOS | Windows |
|---|---|---|
| 程序 | `/Applications/uulan.app` | `C:\Program Files\uulan\`（或安装时选的位置） |
| 设置 | `~/Library/Application Support/uulan/config.json` | `%APPDATA%\uulan\config.json` |
| 日志 | `~/Library/Logs/uulan/host.log` | `%APPDATA%\uulan\host.log`、`client.log`；服务在 `%ProgramData%\uulan\` |
| 收到的文件 | `~/Downloads`，或设置里选的文件夹 | 「下载」文件夹，或设置里选的文件夹；服务模式下没人登录时是 `C:\Users\Public\Downloads` |
| 遥测 | `~/Library/Logs/uulan/telemetry.jsonl` | 无 |

## 编译

各平台在本平台上编译，需要 Rust stable。

### macOS

需要 Xcode（CI 用 Xcode 27.2，更旧的版本不保证能编译；以及 Metal 编译器：新版 Xcode 要单独装，
`xcodebuild -downloadComponent MetalToolchain`）。

```bash
tools/package-mac.sh
```

产出 `dist/uulan.app` 和裸二进制 `dist/uulan`。macOS 的屏幕录制、辅助功能权限认的是 bundle id 加签名证书，
所以发布版和本机编译的开发版用同一张证书：uulan 自己的自签名证书「uulan Release Signing」。CI 从仓库的 Secrets
`MACOS_SIGN_P12`（p12 的 base64）和 `MACOS_SIGN_P12_PASSWORD` 取它；本机有 `local/signing/uulan-signing.p12`
（同一张证书，不进 git，密码在旁边的 `p12-password`）时脚本自动用它，导入 `target/` 下单独的钥匙串（不碰登录钥匙串）。
这样发布版和开发版共用一份授权，互相替换不用重新允许。都没有时依次退回 `UULAN_SIGN_ID` 指定的、钥匙串里第一个
Apple Development / Developer ID 证书、ad-hoc 签名（每次更新都要重新授权）。打 tag 发布时没有这张证书会直接失败，
免得发出签名变了的版本（那样所有用户更新后都要重新授权）。这张证书要一直用下去，换了证书等于换了签名。

```bash
tools/package-mac-pkg.sh
```

把 `dist/uulan.app` 包成安装包 `dist/uulan.pkg`（[installer/macos](installer/macos)：安装前退出正在运行的 uulan，
安装后签名变了就清掉失效的屏幕录制 / 辅助功能授权，再把 uulan 打开）。有「Developer ID Installer」证书时用
`UULAN_PKG_SIGN_ID` 给安装包签名。

### Windows

需要 Rust 的 MSVC 工具链（rustup 的默认）和 Visual Studio 生成工具里的「使用 C++ 的桌面开发」（带 Windows SDK：
GPUI 编译着色器要用其中的 fxc.exe）。打安装包还要 [NSIS 3](https://nsis.sourceforge.io/)。

```powershell
.\tools\package-windows.ps1
```

产出 `dist\uulan.exe`（程序本体）和 `dist\uulan-setup.exe`（对外发布的安装包，[installer/uulan.nsi](installer/uulan.nsi)）。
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
游戏模式、剪贴板双向（含复制粘贴文件）、文件互传（含从对方下载）、声音、全屏和悬浮按钮、改分辨率 / 帧率 / 画质、切显示器、断开后重连；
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

## 限制和已知问题

1. **不加密。** 密码、画面、输入、剪贴板都是明文。只在可信的局域网里用，不要做端口映射暴露到公网。
   记住的密码明文保存在设置文件里。文件互传同样不加密，而且对方连上后可以直接往你的「下载」里放文件，
   也能浏览并下载你这台电脑上登录用户能读的所有文件（系统服务以登录用户的身份读，登录界面时不能浏览）。
   装了系统服务时，服务按登录用户的 `config.json` 决定是否被控、用什么密码，能改这个文件的人就能远程控制
   这台电脑（包括锁屏界面）。
2. 同一时间只能有一个控制端。新的连上以后，旧的会收到「已被顶替」并断开。
3. 剪贴板同步文本、图片和文件，不同步富文本。Mac 端通过 `NSPasteboardItemDataProvider` 延迟承诺文件并在粘贴时拉取，访达要等整批传完才放下，因此单次超过 1 GB 的复制不直接放到访达剪贴板，请改用拖拽、会话菜单「文件 › 接收对方复制的文件」或「从对方下载…」。
   Mac 被控端第一次被浏览桌面、文稿、下载或外置卷时，macOS 会在 Mac 上弹出授权框，要在那边点「允许」。
4. **Windows 被控端没装系统服务时** 看不到也控制不了锁屏、登录界面和 UAC 确认框（锁屏后对方是黑屏），
   管理员窗口在前台时远程键鼠失效。装上服务就好，见[系统服务](#windows-系统服务)。
   隐私屏盖不住安全桌面：锁屏或 UAC 弹窗出现时，被控端的人能看到这些界面（熄屏没有这个问题：显示器根本不出画面）。
   没装服务时输入法候选框和触摸键盘会浮在隐私屏上面（它们在系统给辅助工具留的最上层，只有服务里的被控端能把隐私屏
   放进这一层）。Windows 10 2004 以前没有隐私屏。熄屏期间对方桌面只剩一块虚拟显示器，窗口会被 Windows 挪到它上面，
   结束后按原来的布局恢复；被控端程序意外退出时，下次启动会把显示器恢复过来。
5. **自带的 HEVC 解码器** 覆盖 uulan 被控端发出的 HEVC Main 8-bit 4:2:0 及 Range Extensions 8-bit 4:4:4（显卡支持时）码流（Annex B、无 B 帧）。
   装了「HEVC 视频扩展」时仍然优先用 Media Foundation；设 `UULAN_FORCE_D3D11VA=1` 可以强制用自带的。
6. **Mac 走 Wi-Fi 时的周期性卡顿。** AWDL（隔空投送、AirPlay、接力用的点对点 Wi-Fi）在 5 GHz 固定用 149 信道
   （中国、美国；其他地区 44）。路由器在别的信道上时，Mac 的网卡每 524 ms 离开约 90 ms，画面成串丢包
   （100 Mbit/s 时 13%）。最好的办法是把路由器 5 GHz 设成 149 信道、80 MHz。改不了路由器时，运行一次
   `tools/awdl-permission.sh`（要输管理员密码，只放行 `ifconfig awdl0 down/up` 两条命令，`--remove` 撤销），
   之后会话走 Wi-Fi 时 uulan 会自动关掉 AWDL，结束后再打开。
7. Mac 版只在 Apple 芯片上测过。Windows ↔ Mac 两个方向都在用；Windows ↔ Windows、Mac ↔ Mac 协议上支持，测得少。
8. Releases 里的 Mac 包没有 Apple 开发者签名和公证，第一次打开要到「隐私与安全性」点「仍要打开」。它用 uulan
   自己的证书签名，更新后屏幕录制和辅助功能的授权照样有效。

## 许可

MIT，见 [LICENSE](LICENSE)。

## 社区

感谢 [LINUX DO](https://linux.do/) 社区。
