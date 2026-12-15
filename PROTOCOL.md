# uulan 协议 v2

局域网专用，不做打洞。所有整数都是**小端**。字符串 `str8` = `u8 长度 + UTF-8 字节`。

- 被控端（macOS / Windows）监听 TCP `PORT`（默认 47800）、UDP `PORT+1`（媒体）和 UDP `PORT+2`（设备发现）。
- TCP 走控制和"必须可靠"的数据（按键、鼠标按键、滚轮、光标形状、剪贴板），也可在同端口建立文件连接（`FILE_HELLO`）或独立的视频连接（`VIDEO_HELLO`，用于规避跨网 UDP QoS）。
- UDP 走视频（默认）、音频、鼠标移动、NACK、时钟同步、遥测。视频切到 TCP 时，仅视频帧走独立 TCP 连接，音频、鼠标移动、时钟同步和遥测继续走 UDP。
- v2 和 v1 不兼容：版本不一致时 HelloAck 返回 status=2。

## TCP 帧

```
u32 len   // 后面 type + payload 的字节数（≤ 1 MiB）
u8  type
...payload
```

| type | 方向 | 内容 |
|---|---|---|
| 0x01 Hello | C→H | u16 version(=2), u16 width, u16 height（0×0 = 原生分辨率）, u16 fps, u32 bitrate_kbps, u8 codec(0=H264,1=HEVC), u8 flags, u32 display_id（0 = 主显示器）, u16 pw_len, pw(utf8)，可选尾部：u16 viewport_w, u16 viewport_h（原地重连时窗口画面区的物理像素，被控端直接按这个大小开流；0×0 = 没有；旧端忽略），再可选 u16 screen_w, u16 screen_h, u16 screen_scale（控制端显示会话那块屏的物理像素和缩放百分比，100 = 1 倍；被控端自己没有可用显示器时按它建一块虚拟屏（Mac；Windows 要装系统服务）；旧端忽略），再可选 u32 stream（视频流能力：bit3 (`CAP_REGIONS`) HEVC 局部更新，bit4 (`CAP_TIERS`) 七档图集；带它时前面两段可选尾部也要写上，没有就填 0；旧被控端忽略） |
| 0x02 HelloAck | H→C | u8 status(0 ok,1 密码错,2 版本不符,3 无法开始采集（或「允许被控」关着、Hello 格式不对）,4 Windows 被控端正在锁屏 / 登录界面 / UAC 授权窗口，且没装系统服务所以采集不到)；status≠0 时后面可跟 UTF-8 原因（写给控制端用户看的整句话，控制端原样显示；旧被控端不带，旧控制端忽略）。成功时接着：u32 token, u16 udp_port, u16 width, u16 height, u16 fps, u32 bitrate_kbps, u8 codec, u8 granted_flags, u32 display_id, 显示器列表, str8 host_name, u8 os, u32 caps（被控端能力位，见 proto.rs `CAP_*`；bit10 `CAP_HEVC_REGIONS` 能发 HEVC 局部更新），再可选 u32 stream（Hello 带了 stream 才有：被控端同意的视频流能力。只在 HEVC、没开 4:4:4、被控端有 `CAP_HEVC_REGIONS` 时同意区域更新） |
| 0x03 Key | C→H | u16 scancode（PC Set-1，扩展键高字节 0xE0，如 0xE04B=←）, u8 flags(bit0=按下, bit1=自动重复) |
| 0x04 MouseButton | C→H | u8 button(0左 1右 2中 3X1 4X2), u8 flags(bit0=按下, bit1=在当前位置按，忽略 x/y——游戏模式), u16 x, u16 y（0..65535 归一化） |
| 0x05 Scroll | C→H | i16 dx, i16 dy（单位 1/120 格，dy>0 向上） |
| 0x06 RequestKeyframe | C→H | 空 |
| 0x07 CursorShape | H→C | u32 id, u16 hot_x, u16 hot_y, u16 w, u16 h, w*h*4 字节 BGRA（非预乘） |
| 0x08 CursorSet | H→C | u32 id（之前发过的形状） |
| 0x09 ReleaseAll | C→H | 空（失焦时释放所有按键） |
| 0x0A Clipboard | 双向 | u8 format(0=UTF-8 文本，1=本端复制了文件；H→C 需协商 `F_FILE_CLIP`，C→H 需协商 `F_FILE_CLIP_BIDIR`), 内容字节（文本换行用 `\n`；format 1 见「复制粘贴文件」） |
| 0x0B Bye | H→C | u8 reason（1=被另一台控制端顶替，2=在 Mac 上断开）；随后关闭连接。客户端据此决定是否自动重连 |
| 0x0C StreamTargets | H→C | 12 字节小端（协商 `F_TELEMETRY` 时发送）：`u8 schema(=1), u8 reason(0=init,1=encode,2=decode,3=network,4=probe,5=rollback), u16 fps, u32 kbps, u32 revision` |
| 0x20 Privacy | 双向 | C→H：u8 模式：0=关闭，1=隐私屏（黑屏遮盖），2=熄屏；模式 2 可带尾部 u16 宽, u16 高, u16 缩放百分比（「超级屏」：Windows 被控端的虚拟显示器用这个大小，不带就用控制端屏幕的大小；已经熄屏时换一个大小会先恢复再重开。旧被控端和 Mac 忽略尾部；本来就没接显示器、已经在推虚拟显示器的电脑保持原来的大小）。H→C：每次变化后回 u8 状态：0 关，1 隐私屏开着，2 被控端不支持，3 熄屏开着，4 被控端本地的人按快捷键关掉了（Windows Ctrl+Alt+P，Mac ⌃⌥P）。隐私屏 = 被控端每块屏幕盖上黑色窗口（或控制端通过 `0x25 PrivacyImage` 发来的图片；本地的人看不到操作），这些窗口不进采集画面（Windows：`WDA_EXCLUDEFROMCAPTURE`，需 Windows 10 2004+；Mac：ScreenCaptureKit 的 `excludingWindows`），本地鼠标指针也藏起来。熄屏 = 在隐私屏之上再让显示器不出画面：Windows 开一块控制端屏幕大小的虚拟显示器、关掉实体显示器的输出（`SetDisplayConfig`），会话改推虚拟显示器（中途发 StreamSize），关闭时恢复原来的显示布局；Mac 把显示器的 gamma 调成全黑。做不到熄屏的被控端（没装系统服务 / 虚拟显示器驱动）退回隐私屏，回 1。会话结束时被控端自动关闭；控制端原地重连后按原来的模式重新打开。旧被控端只认 1，把 2 当成关闭、回 0，控制端据此改发 1；更旧的被控端不认识这条消息，不会回复 |
| 0x21 FilePull | C→H | 空：请被控端把它剪贴板里复制的文件（Windows 资源管理器 Ctrl+C / 访达 ⌘C）通过文件连接发过来；没有文件时被控端在文件连接上回 FILE_NOTICE |
| 0x22 SecureDesktop | H→C | u8 1=被控端进入了锁屏 / 登录界面 / UAC 授权窗口（安全桌面），而它不是系统服务、采集不到，控制端提示「在对方电脑上安装 uulan 系统服务」；0=回到了普通桌面。系统服务模式的被控端会跟着切到安全桌面，不发这条。旧控制端忽略 |
| 0x23 InputBlocked | H→C | u8 1 + UTF-8 程序名：被控端前台窗口以管理员身份运行，而被控端没有（不是系统服务、也没以管理员身份运行），Windows 把注入的鼠标键盘全部丢掉；控制端提示「在对方电脑上安装 uulan 系统服务（或以管理员身份运行 uulan）」。控制端还在操作时每 15 秒重发一次；u8 0=又能操作了。旧控制端忽略 |
| 0x24 HostError | H→C | u8 flags（bit0=重连可能有用）+ UTF-8 原因：被控端因为自己这边出了问题（抓屏 / 编码中途失败、Mac 上停止了屏幕共享、很久收不到控制端数据）要结束会话，关闭连接前先发这条；控制端显示原因，bit0 为 1 时先自动重连一次。旧控制端忽略，只看到连接关闭 |
| 0x25 PrivacyImage | C→H | 控制端下发给被控端的隐私屏图片（分片发送，每片最多 256 KiB）：`u32 total_len, u32 offset, bytes chunk`。`total_len=0` 表示清除图片、恢复黑屏；支持 PNG / JPEG / BMP / GIF / TIFF（最大 64 MiB）。被控端仅保存在当前会话内存中，隐私屏已开启时立即热更新画面；旧版被控端忽略 |
| 0x26 Chroma | H→C | `u8 mode`（0=4:2:0，1=4:4:4）：被控端在会话中途因转换或编码器回退改变色彩采样时通知控制端同步刷新状态并提示用户；旧控制端忽略 |
| 0x27 SmallPackets | C→H | u8 1=从下一帧起视频改用小包（每片 1176 字节，UDP 载荷不超过 1200 字节，能过 MTU 1280 的线路，帧头 flags bit1 标明），0=恢复 1376 字节。已经发出的帧保持原来的分片，补发照旧。旧被控端忽略 |

Hello flags / granted_flags：bit0 光标画进视频（被控端授予时把鼠标指针画进画面、不再发 CursorShape，控制端隐藏自己的指针；没授予的旧版被控端照常发 CursorShape，控制端照常画），bit1 声音，bit2 剪贴板，bit3 (`0x08`, `F_TELEMETRY`) 分阶段延迟遥测与自适应流控，bit4 (`0x10`, `F_FILE_CLIP`) 复制粘贴文件（要同时开了 bit2，且被控端能接文件连接），bit5 (`0x20`, `F_FILE_BROWSE`) 浏览被控端的文件并下载（被控端能接文件连接时给），bit6 (`0x40`, `F_FILE_CLIP_BIDIR`) 双向按需虚拟文件剪贴板（要同时开了 bit2 和 bit4，控制端不再拦截粘贴键，双方对称通告与按需拉取），bit7 (`0x80`, `F_CHROMA_444`) 可选 4:4:4 清晰文字模式（需要双方硬件编解码支持；被控端不支持时不在 granted_flags 授予，自动回退 4:2:0）。granted_flags 是被控端实际开启的功能（向后兼容旧端：旧端忽略未知 bit）。

显示器列表：`u8 count`，每项 `u32 id, u16 width, u16 height（像素）, u8 is_main, str8 name`。

被控端同一时间只服务一个控制端：新连接通过密码校验后，旧会话收到 Bye(1) 并被关闭；密码错误的连接不影响当前会话。

## 文件连接（TCP PORT，第二条连接）

文件互传不走控制连接（大文件会堵住按键和鼠标），控制端按需再连一次同一个 TCP 端口，第一条消息是 `FILE_HELLO` 而不是 Hello。帧格式同上。

| type | 方向 | 内容 |
|---|---|---|
| 0x40 FILE_HELLO | C→H | u32 token（HelloAck 里的会话 token；连接必须来自当前会话的控制端 IP） |
| 0x40 FILE_HELLO | H→C | u8 status（0 ok，1 没有这个会话，2 这个被控端不支持文件传输） |
| 0x41 FILE_BATCH | 双向 | u32 batch_id, u32 文件数, u64 总字节数, str8 标签（给人看的，如「照片」（37 个文件）），可选尾部：u8 用途（0 存进下载文件夹，FILE_FETCH 要的批次后跟 u32 req，1 粘贴：C→H 兼容旧端，2 取回：双向，后跟 u32 req，3 单个文件的流：双向，后跟 u32 req；没有尾部 = 0） |
| 0x42 FILE_BEGIN | 双向 | u8 kind（0 文件，1 文件夹）, u64 大小, u16 长度 + UTF-8 相对路径（`/` 分隔，第一段是顶层项目名） |
| 0x43 FILE_DATA | 双向 | 当前文件的原始字节，每条 ≤ 256 KiB |
| 0x44 FILE_END | 双向 | 空：当前文件结束 |
| 0x45 FILE_BATCH_END | 双向 | u32 batch_id, u8 status（0 完整，1 出错或被接收方叫停，2 发送方的人取消了），可选尾部：u16 长度 + UTF-8 原因（status 1 时发送方出了什么错，如「读取「a.txt」出错：没有权限」） |
| 0x46 FILE_CANCEL | 收→发 | u32 batch_id：请发送方停止这一批；可选尾部：u8 reason（0 接收方出错，如磁盘满、无法写入；1 接收方的人取消了）, u16 长度 + UTF-8 原因（reason 0 时出了什么错） |
| 0x47 FILE_NOTICE | 双向 | UTF-8 文本，给对方的人看（如「剪贴板里没有文件」） |
| 0x48 FILE_PASTE | C→H | u32 req, u32 batch_id：同一次复制再粘贴一次——把之前那批（用途 1）已经收好的文件再粘贴一次；被控端没有了就回 FILE_REQ_FAILED，控制端重新发 |
| 0x49 FILE_LIST | 双向 | u32 req, u32 clip：请求对端复制的 clip 的完整清单 |
| 0x4A FILE_LISTING | 双向 | u32 req, u8 flags（bit0 最后一段）, u32 n, n × (u8 kind（0 文件 1 文件夹）, u64 大小, u64 修改时间（ms since 1970，0 不知道）, str16 相对路径)；清单太长时分几段发 |
| 0x4B FILE_GET | 双向 | u32 req, u32 clip, u32 index, u64 offset, 可选尾部 u64 max_len：index = `0xFFFFFFFF` 时把复制的全部项目作为一批（用途 2）发来；否则发清单里第 index 个文件从 offset 起（至多 max_len 字节；0 或省略表示读到末尾）的内容（用途 3，一个文件的批次） |
| 0x4C FILE_REQ_FAILED | 双向 | u32 req, str16 原因（如「对方电脑上复制的内容已经变了，请在那里重新复制」） |
| 0x4D FILE_DIR | C→H | u32 req, u8 flags（bit0 也列隐藏文件）, str16 路径（被控端的完整路径；空 = 最上层：常用位置和磁盘/卷）：列出一个文件夹 |
| 0x4E FILE_DIR_LIST | H→C | u32 req, u8 flags（bit0 最后一段，bit1 有上一级）, str16 这个文件夹的路径（最上层为空）, str16 上一级的路径（上一级是最上层时为空）, u32 n, n × (u8 kind（0 文件 1 文件夹 2 磁盘/卷 3 常用位置）, u64 大小（只有文件有）, u64 修改时间（ms since 1970，0 不知道）, str16 显示的名字, str16 完整路径)；太长时分几段发，每段的头都一样 |
| 0x4F FILE_FETCH | C→H | u32 req, u16 n, n × str16 完整路径（FILE_DIR_LIST 里的）：把这些文件/文件夹作为一批（用途 0 + req）发到控制端的下载文件夹；做不到回 FILE_REQ_FAILED |

- 两个方向各自独立，可以同时传；同一方向一次一批，后来的批次在发送方排队。
- 接收方把每个顶层项目放进「下载」文件夹（设置里选了「收到的文件 › 保存位置」就放那里；用不了时退回「下载」。Windows 系统服务先以登录用户的身份试写，那个用户写不了的文件夹不用），重名时改成 `名字 (1).扩展名`；文件先写成 `名字.uulanpart`，FILE_END 后改名。
- 接收方核对大小：一个文件收到的字节数必须等于 FILE_BEGIN 里的大小，否则这一批出错（FILE_CANCEL reason 0）。发送方只发 FILE_BEGIN 里说的那么多字节：发送途中变大的文件截到那里，变小的让这一批出错。
- 接收方在 FILE_BATCH 时检查剩余空间，放不下就立刻 FILE_CANCEL（reason 0，原因如「磁盘空间不足：需要 3.2 GB，只剩 1.1 GB」）。
- 取消：发送方的人取消时，发送方停在下一个数据块之前，发 FILE_BATCH_END status 2，排在后面的批次也不再发；接收方的人取消时发 FILE_CANCEL reason 1，此后收到的这一批数据都丢掉，直到 FILE_BATCH_END。
- 没有完整收完的批次（任一方取消、出错、连接断开）在接收方什么都不留：删掉这一批已经建的文件和文件夹。
- 原因文字是给人看的中文，从出错那一方的角度写；另一方显示成「对方电脑上……」。
- 兼容：旧端忽略可选尾部；旧接收方把 status 2 当作出错；旧发送方收到 FILE_CANCEL 只读 batch_id，照样停下。
- 接收方净化路径：拒绝 `..`，去掉盘符和开头的 `/`，替换 Windows 不允许的字符，避开 CON/NUL 等保留名——永远写不到下载文件夹之外。
- 发送方跳过文件夹里的符号链接。
- 会话结束（控制连接断开、被顶替）时被控端关闭文件连接；原地重连后 token 变了，控制端下次用时重新连。
- 实现：`crates/core/src/files.rs`（两端共用，Mac 被控端由 Swift 校验 token 后把 socket 交给 Rust）。

### 复制粘贴文件（`F_FILE_CLIP` / `F_FILE_CLIP_BIDIR`）

在一边复制（资源管理器 Ctrl+C / 访达 ⌘C），到另一边粘贴（快捷键、右键菜单或编辑菜单）。两个方向均在同一条文件连接上完成，没有时由控制端按需发起连接。

**双向虚拟剪贴板（协商了 `F_FILE_CLIP_BIDIR` 时）**：
- 任一端本机剪贴板变为文件时，将路径登记到本端 `Shelf`（保留最近 4 次复制，数文件最多 1.5 秒，超限则文件数/总大小记为未知，但顶层项目列表始终完整），并通过控制连接发 Clipboard format 1：`u32 clip, u32 文件总数（0xFFFFFFFF 不知道）, u64 总字节数（全 F 不知道）, u16 n, n × (u8 是文件夹, str16 名字)`（`n == 0` 表示撤回对端当前的虚拟文件通告；控制端在发送 format 1 前应确保文件连接已建立并挂载 `Shelf`）。
- 接收端收到 Clipboard format 1 后，将虚拟文件挂载到本机剪贴板（同时记录自身剪贴板序号/changeCount，绝不回环通告回对端；收到 Clipboard format 0 文本或连接断开时撤回旧虚拟文件）：
  - **Windows 端**：以 OLE `FileGroupDescriptorW + FileContents (IStream)` 挂到剪贴板，实际粘贴时按需调用 `FILE_LIST` 取清单、`FILE_GET` 分段窗口（每次 8 MiB）流式读取内容（用途 3）。资源管理器原生显示复制进度，支持 >4GB 大文件、空文件夹、0 字节文件、重复粘贴与中途取消，不落临时盘。
  - **Mac 端**：在剪贴板上放顶层项目个数的文件 URL「承诺」（`NSPasteboardItemDataProvider`，标记 `org.nspasteboard.TransientType`，防剪贴板工具提前触发）。实际粘贴时调用 `FILE_GET` 全部（用途 2）收到临时目录后再交付路径（同一次 clip 可缓存复用）。
- 控制端不再拦截 Ctrl+V / Cmd+V，快捷键、右键粘贴、编辑菜单粘贴均走远端原生剪贴板流程。
- 双向并发与防阻塞：文件连接上双方各自独立分配 `req`（请求 ID）与 `batch_id`，互不冲突；流式读取采用 8 MiB 请求窗口（接收缓冲上限 16 MiB），慢速读取或等待用户确认弹窗时不会堵死接收循环与反向传输；中途取消或断线立即中止发送并清理接收端未完成文件及临时目录。

**向后兼容（未协商 `F_FILE_CLIP_BIDIR` 时）**：
- H→C 仍按 `F_FILE_CLIP` 走虚拟剪贴板。
- C→H 保留旧方式：控制端在会话窗口拦截粘贴键（Ctrl+V / ⌘V），把本地文件作为用途 1 发到被控端临时子目录后由被控端模拟粘贴，再次粘贴同一复制通过 `FILE_PASTE` 复用（被控端丢失则重发）。

清理：用途 1 / 2 的临时子目录在文件连接断开（会话结束）时自动删除；程序启动时再清一遍 `uulan-files`。双方在会话结束、被顶替或原地重连时把剪贴板上的对端虚拟文件撤下。

### 浏览对方的文件（`F_FILE_BROWSE`）

控制端「文件 › 从对方下载…」：在控制端打开一个文件浏览窗口，看被控端的文件夹，选好后下载到本机。走文件连接，没有时按需连上。

- 最上层（FILE_DIR 路径为空）：Windows 被控端是用户文件夹（以文件夹名显示）、桌面、文档、下载，再加各个盘（「本地磁盘 (C:)」，有卷标用卷标）；Mac 被控端是个人文件夹、桌面、文稿、下载，再加 `/Volumes` 里的卷（启动盘指向 `/`）。最上层保持被控端给的顺序；文件夹里是文件夹在前，名字按自然顺序（`2` 在 `10` 前）排。
- 控制端用 FILE_DIR_LIST 里的完整路径继续 FILE_DIR / FILE_FETCH，自己不拼路径（两边的路径写法可以不同）。默认不列隐藏文件（以 `.` 开头的；Windows 上还有隐藏、系统属性的）。
- 下载：FILE_FETCH 时被控端先检查每个路径还在、不是整个盘，再排进发送队列；发的批次用途 0、尾部带 req，控制端收到批次头时就知道这个请求已经开始。之后和发送文件一样：进下载文件夹、重名改名、传输条、可取消、收完打开文件夹。批次开始前出错（路径没了、没有权限）回 FILE_REQ_FAILED，控制端提示「无法下载……：原因」。
- 权限：Windows 被控端以系统服务运行时，列目录和读文件都模拟当前登录的用户（`ImpersonateLoggedOnUser`），看不到那个用户看不到的东西；没有人登录（登录界面）时回 FILE_REQ_FAILED「对方电脑还没有用户登录，不能浏览文件」。Mac 被控端以登录用户身份运行，碰到受隐私保护的文件夹（桌面、文稿、下载、外置卷）时 macOS 可能在被控端弹出授权框；没授权就回 FILE_REQ_FAILED，原因里提示在被控端点「允许」或到「系统设置 › 隐私与安全性」里给 uulan 权限。
- 兼容：被控端没给 bit5（旧版本）时控制端不发 FILE_DIR，直接提示「对方的 uulan 版本较旧，不能浏览它的文件；请先更新对方，或在对方电脑上复制文件后用「接收对方复制的文件」」。给了 bit5 但这条文件连接上没有浏览能力时回 FILE_REQ_FAILED「对方电脑不支持浏览文件」。控制端等 FILE_DIR_LIST 最多 20 秒。

## 视频连接（TCP PORT，可选，规避 UDP QoS）

在「视频传输」设为 `TCP` 或 `自动`（检测到持续 UDP 丢包/无视频包时会话内热切）时，控制端向同一个 TCP 端口再建立一条独立连接专用于视频帧传输；音频、鼠标移动、Ping/Pong 与遥测仍走 UDP。

| type | 方向 | 内容 |
|---|---|---|
| 0x50 VIDEO_HELLO | C→H | u32 token（HelloAck 里的会话 token；连接必须来自当前会话的控制端 IP） |
| 0x50 VIDEO_HELLO | H→C | u8 status（0 ok，1 没有这个会话） |
| 0x51 VIDEO_READY | C→H | 空：控制端解码器/渲染器就绪，通知被控端切换到 TCP 视频通道并立刻发关键帧 |
| 0x52 VIDEO_FRAME | H→C | u8 flags（bit0=关键帧，bit2=局部更新区域包）, u32 frame_id, u64 capture_us（被控端时钟）, 完整 Annex-B 帧字节；帧长度上限 16 MiB |

- 兼容：旧被控端不认识 `VIDEO_HELLO` 会直接关闭该连接，控制端捕获后自动回退 UDP 视频。
- 防延迟堆积：被控端限制 `SO_SNDBUF`（1 MiB）并使用有界应用队列；链路慢导致积压（≥ 3 帧或等待 > 100 ms）时，优先跳到队列中的新关键帧，否则丢弃积压旧 P 帧并请求新关键帧，同时向码控报告拥塞。
- 起步码率：切换到 TCP 视频时，码控起始目标不超过 30 Mbit/s，链路顺畅后逐步爬升至用户上限。

## UDP 媒体包（PORT+1）

公共头 8 字节：`u16 magic(0x4C53) | u8 type | u8 flags | u32 token`。token 来自 HelloAck，被控端只接受 TCP 已认证那台机器的 IP。

| type | 方向 | 头之后的内容 |
|---|---|---|
| 0x10 Video | H→C | u32 frame_id, u16 idx, u16 count, u64 capture_us（被控端时钟）, payload ≤ 1376 字节；flags bit0=关键帧，bit1=小包（这一帧除最后一片外每片 1176 字节，控制端发过 `0x27 SmallPackets` 才会出现），bit2=HEVC 局部更新包（载荷见下文「HEVC 局部更新」，HelloAck 同意了才会出现，和 bit0 不同时出现） |
| 0x11 Hello | C→H | u32 last_frame_id（也作保活，告诉被控端 UDP 回包地址） |
| 0x12 MouseMove | C→H | u32 seq, u16 x, u16 y（绝对位置，0..65535） |
| 0x13 Nack | C→H | u32 frame_id, u16 n, n×u16 idx（n=0 表示整帧重发） |
| 0x14 Ping | C→H | u64 client_us |
| 0x15 Pong | H→C | 协商 `F_TELEMETRY` 时为 24 字节：`u64 client_us, u64 host_recv_us, u64 host_send_us`（收包后立即记 `host_recv_us`，非阻塞 `sendto` 前记 `host_send_us`）；否则向后兼容 16 字节：`u64 client_us, u64 host_us` |
| 0x16 Heartbeat | H→C | u32 last_frame_id：每帧最后一个分片发出后立刻发一次（表示这一帧已全部发出），静止时约每 20ms 再发一次 |
| 0x17 MouseRelative | C→H | u32 seq, i16 dx, i16 dy（游戏模式的原始鼠标位移，不按 seq 丢弃） |
| 0x18 Audio | H→C | u32 seq, u64 capture_us, u32 sample_rate, u8 channels, u16 frames, 之后是 s16le 交错 PCM；目前固定 48 kHz 立体声，每包 240 帧（5 ms） |
| 0x19 Telemetry | C→H | 协商 `F_TELEMETRY` 时每 500ms 发送：schema 2 为 112 字节小端（schema 1 为 104 字节，被控端两种都接受）：见下表 |

### UDP `0x19` Telemetry 载荷（schema 2：112 字节小端）

所有时长单位为微秒（`0` 表示本周期无样本），所有计数均为 `u32` 累计值（被控端用无符号回绕减法 `new &- old` 计算增量，忽略乱序 `seq`）：

| 偏移 | 类型 | 字段 | 说明 |
|---|---|---|---|
| `0..1` | `u8` | `schema` | `2`（`1` = 没有最后两个字段） |
| `1..2` | `u8` | `flags` | `bit0=clock_valid`, `bit1=vsync`, `bit2=tearing` |
| `2..4` | `u16` | `interval_ms` | 统计周期长度（ms） |
| `4..8` | `u32` | `seq` | 单调递增序号 |
| `8..12` | `u32` | `last_frame_id` | 最近收到的帧号 |
| `12..20` | `u32×2` | `rtt_min_us`, `rtt_p95_us` | RTT 最小值与 p95 |
| `20..28` | `u32×2` | `cap_to_rx_avg_us`, `cap_to_rx_p95_us` | 采集（同步后）→ 首包到达（仅无 NACK 帧） |
| `28..36` | `u32×2` | `reasm_avg_us`, `reasm_p95_us` | 首包到达 → 整帧重组完成 |
| `36..44` | `u32×2` | `queue_avg_us`, `queue_p95_us` | 入解码队列 → 开始解码 |
| `44..52` | `u32×2` | `decode_avg_us`, `decode_p95_us` | MFT 解码耗时（按 `GetSampleTime` 精确配对） |
| `52..60` | `u32×2` | `present_avg_us`, `present_p95_us` | Blt + Present 耗时 |
| `60..68` | `u32×2` | `e2e_avg_us`, `e2e_p95_us` | 采集（同步后）→ Present 完成 |
| `68..76` | `u32×2` | `frames_rx`, `frames_rendered` | 累计收齐帧数、已呈现帧数 |
| `76..84` | `u32×2` | `drops_net`, `drops_decode` | 累计网络丢帧、解码/队列丢帧 |
| `84..92` | `u32×2` | `nacks_sent`, `keyframe_reqs` | 累计 NACK 发送数、关键帧请求数 |
| `92..100` | `u32×2` | `pkts_expected`, `pkts_missing_orig` | 累计期望分片数、首次检测缺失分片数 |
| `100..104` | `u16×2` | `mft_queued_max`, `decode_queue_max` | 周期内 MFT 内部滞留峰值、通道队列峰值 |
| `104..112` | `u32×2` | `pkts_expected_big`, `pkts_missing_big` | 同上两个计数，只统计 >48 分片的大帧（schema 2） |

"丢失"只在分片确实丢了时才计：同一帧后面的分片已经到了至少一个 tick（空洞）、心跳说这一帧已经全部发出、更新的帧已经开始到达、或这一帧停止进展 `max(2×RTT, 3ms)`。
帧尾心跳让一帧最后几个分片（或只有一个分片的整帧）丢了时，一个 RTT 就能发现并 NACK，而不用等下一帧开始到达（60 fps 下约 17 ms）。
还在路上的分片不算丢失，也不会被 NACK（大帧按节奏发送要好几毫秒，之前 3 ms 就 NACK 整帧剩余部分，会把流量翻倍并把丢包率夸大到 50–80%）。
这两种情况下，没 NACK 过的缺失分片立即 NACK，已经 NACK 过的按各自的重试间隔；整帧重发的帧除外（重发的分片排在新帧后面陆续到，又都没标记为已 NACK）。

**Wi-Fi 断流**：Mac 的 Wi-Fi 网卡约每 512 TU（524 ms）离开 AP 信道约 90 ms（AWDL；AP 在 DFS 信道时尤其明显），
这期间什么都收不到，控制端自己的 NACK 也卡在网卡队列里；AP 只给它缓存约 200 KB，超过 ~15 Mbit/s 就每次丢一段。
所以两个控制端的 NACK 重试和放弃超时都按"链路存活时间"计：收包间隔里最多只算 2 ms，断流期间计时器几乎不走，
不会因为断流重复 NACK、放弃帧、再请求关键帧。重试间隔取 `max(2×RTT, 4ms, 1.5×补发耗时峰值)`（≤60 ms），
放弃超时至少留两次补发的时间。被控端对 5 ms 内重复请求的同一分片不再重发（Windows 被控端）。

**码率自适应（Windows 被控端）**：协商 `F_TELEMETRY` 时控制端每 50 ms ping 一次，被控端看每份遥测的 `rtt_min_us`
与最近 20 s 最小值之差（排队时延）：>10 ms（或 rtt_min >25 ms，或连续两份丢包 >30%）降 20%，之后 1 s 内不再降；
排队 <4 ms 连续两份、且实际用了目标的 60% 以上才升 15%（接近上次降速前的水平时升 4%）。断流只抬高部分 RTT、
不抬高最小值，所以不会被当成拥塞；起始码率不超过 100 Mbit/s，`StreamTargets`（reason 3）通知新目标。

一帧视频 = 一个 H.264/HEVC Annex-B 访问单元。关键帧前面带 SPS/PPS(/VPS)。frame_id 连续递增。
音频不重传：丢一包就是 5 ms 的静音，客户端只保留约 20–40 ms 的缓冲。

## 设备发现（UDP PORT+2）

客户端向各网卡的广播地址（以及 127.0.0.1）发：

| type | 方向 | 头之后的内容 |
|---|---|---|
| 0x30 DiscoverRequest | C→H | u16 version（token 填 0） |
| 0x31 DiscoverReply | H→C（单播回发送方） | u16 version, u16 tcp_port, str8 name, 显示器列表 |

客户端也会对已知 IP 单播发 DiscoverRequest，在连接前拿到显示器原生尺寸（用于选编码和估算码率）。

## 丢包恢复

1. 客户端发现分片确实丢了（见上：空洞、帧尾心跳、被更新的帧超越、或停止进展），就 NACK 这些分片；同一分片 `max(2×RTT, 4ms)` 内不重复 NACK。被控端从最近 32 帧的历史里重发（只重发已经发出过的分片）。
2. 队头帧**停止进展**（最后一个分片到达后，普通 P 帧 `clamp(3×RTT + 15ms, 20ms, 35ms)`；关键帧或 `>80` 分片大帧 `clamp(4×RTT + 30ms, 40ms, 60ms)`）或从第一个分片起超过 400 ms 仍未补齐：丢掉它，丢掉后续非关键帧，通过 TCP 请求关键帧（若有更新的完整关键帧已到达则立即跳转）。还在按节奏到达的大帧不会被丢。
3. 被控端发送节奏（默认 750 Mbit/s，100–900 自适应）：每秒根据 schema 2 的大帧/小帧丢包率调整，大帧丢包 >2% 且明显高于小帧时降 30%，3 秒无丢包且距上次降速 15 秒后升 15%。节奏降到 100 Mbit/s 仍丢包、或丢包是随机的，才允许码率控制器以网络原因降码率。
4. 局域网 RTT 约 1ms，NACK 一般 2~5ms 内就补齐，所以不做 FEC。
5. 线路 MTU 偏小（VPN、隧道）时，满载的 1400 字节包可能全被悄悄丢掉，小包却都能到：连接正常、画面一直黑。控制端发现满载分片持续缺失 0.8 秒、期间一个都没到、心跳却收到了 15 个以上，就发 `0x27 SmallPackets` 请被控端改用小包，并在本次运行期间记住这台电脑，重连时一开始就要小包。3 秒后仍收不到小包说明被控端版本较旧，提示用户更新对方。调试：控制端环境变量 `UULAN_MTU=1280` 模拟这样的线路，`UULAN_SMALL_PACKETS=1` 一开始就要小包。

## 编码模式（被控端）

- ≤ 2560×1600 的 H.264：VideoToolbox 低延迟码控（`EnableLowLatencyRateControl`）。
- HEVC 或更大的分辨率：普通实时会话，每编一帧立刻 `CompleteFrames` 冲出（否则会缓冲约 46 ms）。
  4K 下硬件 H.264 编码比 HEVC 慢得多，所以客户端"自动"编码在 4K 时选 HEVC。
- 4:4:4 模式（协商 `F_CHROMA_444`）：在双方硬件支持的前提下使用 8-bit 4:4:4 编码（Mac 为 `HEVC_Main444_AutoLevel`，Windows NVENC 为 `AYUV` HEVC/H.264 4:4:4）；客户端「自动」编码在开启 4:4:4 时也会优先选 HEVC，任一方不支持时自动回退 4:2:0。

## HEVC 局部更新（UHR2）

双方在 Hello / HelloAck 的 stream 里协商好以后，被控端每次采集只发变化的部分。控制端维护一块画布：不带 bit2 的视频帧是整幅画面，解码后替换画布；带 bit2 的帧是区域包，按下面的格式改画布。

区域包：18 字节头 `"UHR2" | u32 base（基于哪一帧：控制端画布必须正停在这一帧，否则丢弃并请求关键帧；帧号 = base + 1）| u16 w | u16 h（画面大小，必须和当前流一致）| u16 n_moves | u16 n_copies | u8 route | u8 flags`，然后 (n_moves + n_copies) × 12 字节的矩形 `u16 src_x, u16 src_y, u16 x, u16 y, u16 w, u16 h`，最后是载荷。

- 先做移动（前 n_moves 个）：从应用这个包之前的画布复制，用于窗口拖动、滚动，不编码。
- 再做复制（后 n_copies 个），来源看 route：2 只有移动，没有载荷；3 图集，载荷是一个 HEVC Annex B 访问单元，来源是解出来的图集画面；4 整幅遮罩，载荷是整幅大小的 HEVC 访问单元（和整幅画面同一路流），只贴列出的块（来源坐标等于目标坐标）；5 内联，载荷是 LZ4 块压缩的一行原始 NV12 像素（整包不超过 4 KB），用于光标闪烁、打字这类很小的变化。
- flags：bit0 图集这一帧是 IDR（不影响画布），bit1..3 图集档位 1..7，对应 256×192、512×384、768×512、1024×768、1536×1024、2048×1536、2560×2048。每个档位是一路独立的 HEVC 流，控制端最多留 3 路解码器（最近最少用的先关），被控端同样最多开 3 路，新开的一路从 IDR 开始；一个整幅 IDR 之后各路图集都从 IDR 重新开始。
- 矩形坐标按 8 像素对齐（贴边的除外），目标区域互不重叠；格式不对、帧号接不上、解码失败时控制端丢弃并请求关键帧。
- 被控端（Mac）：图集按固定 QP 编码（这些块只发一次，以后不再补画质），从 24 起，输出超过流码率时调高；图集只参考上一帧（DPB 2）。
- 被控端（Mac）不保证一直发区域包：它按实测码率比较区域包和整幅画面，哪个省用哪个（开头先发整幅画面），所以局部更新的带宽不会超过普通 HEVC。控制端不用管，整幅画面本来就是替换画布。

