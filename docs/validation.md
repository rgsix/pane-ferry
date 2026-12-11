# 交付验证记录

日期：2026-10-20 至 2026-10-22。执行环境：Apple Silicon Mac（macOS 27.0.1）与局域网 Ubuntu 26.04.1 x86_64。当前只保留自有原生窗口链路。

## 本地构建与检查

| 检查 | 结果 | 范围 |
| --- | --- | --- |
| `cargo test --workspace --locked` | Mac / Ubuntu 各 32 项通过、0 失败，4 项 Linux 专用测试默认忽略 | 协议 13、transport 6、Agent 8、capture 3、core 2；4 项另在 Ubuntu 显式执行通过，不是 36 个端到端场景 |
| `cargo fmt --all -- --check` | 通过 | 根 workspace Rust 格式 |
| `cargo clippy --workspace --all-targets -- -D warnings` | 通过 | 根 workspace 静态检查 |
| `npm test` | 4 项通过 | 待确认启动请求的幂等 ID、持久保存与容量限制；明确失败与未知结果的重试区分 |
| `npm run build` | 通过 | Vue TypeScript 类型检查及 Vite 生产构建 |
| `tests/e2e/ssh_helper_validation.py` | 11 个非法参数案例通过 | SSH 登录辅助脚本参数校验 |
| `swift build` 与短消息 pipe smoke | 通过 | AppKit 编译；短 SSH 消息无需等待完整缓冲区、EOF 与分段读取 |
| `tests/e2e/controller_input_smoke.py` | 通过 | 真实 NSTextInputClient 预编辑不出控制端、Unicode 提交、按需复制/粘贴、大小边界与回包关联；像素/点数换算、自动铺满与固定等比模式的点击；AppKit event-tracking 模式中的尺寸同步、迟到几何回包隔离及手动/自动切换；测试不触碰系统剪贴板 |
| `tests/e2e/hidpi_smoke.py`（Ubuntu） | 通过 | GTK 1×/2× 实际缩放、逻辑尺寸保持、PNG 像素翻倍、EWMH resize 与输入；WM/未显示辅助窗口不发布 |
| `tests/e2e/video_stream_smoke.py`（Ubuntu） | 通过 | 真正 H.264 协商、IDR/P 帧、视频期间输入、641×483 奇数尺寸与编码流重建、重连关键帧、静止窗口重连首次快照 |
| `tests/e2e/video_decoder_smoke.py`（Mac） | 通过 | 解码 Linux 导出的 17 个真实视频包，全部使用系统硬件解码；连续 P 帧、输入后像素变化、奇数尺寸裁边、动静态重连及非法 NAL 拒绝 |
| Linux 专用采集/编码测试 | 4 项显式执行通过 | 新旧编码器 9 帧解码 RGB 完全相同，输入像素不变及释放租约；MIT-SHM 与 socket 快照一致、缩放和失败回退；DAMAGE 重置、授权窗口过滤、静态快照及缺扩展回退 |
| `tests/e2e/text_latency_smoke.py`（Ubuntu） | 通过 | 真实 GTK 编辑器对比物理按键/文字提交、30 次连续提交、退格顺序屏障、中文与 emoji；隔离 HOME 与 Xvfb |
| `tests/performance/end_to_end.py`（Mac ↔ Ubuntu） | 5 组、450 个有效样本通过对应画面与阶段校验 | 产品输入处理函数 → 实际 SSH/X11/H.264/硬件解码 → AppKit 绘制完成；3 种输入、分辨率/持续更新/静止与物理路径对照；不含物理面板呈现 |
| `apps/launcher/scripts/build-macos.sh` | 通过 | Tauri release 应用及内嵌 WindowHost.app 打包；本机开发包未签名/公证 |
| shell/Python 语法检查 | 通过 | 构建、检查和 smoke 脚本 |

协议测试包含版本与字段校验、消息长度和尺寸上限、输入契约、仅接受原生后端、主机与应用参数校验。根 workspace 测试不包含 Tauri 原生 crate；上表单独记录其真实 release 构建。

## Ubuntu 与 Mac 实机联调

Ubuntu 上已编译并安装用户级 Agent。xterm 白名单由 Agent 读取，运行依赖包括 Xvfb、Openbox、xauth 和 dbus-run-session。状态目录与 socket 权限检查通过。仅原生后端版本重新部署后，20 次重连 smoke 再次通过。

自动化原生会话 smoke 已通过以下场景：

- 从真实 X11 窗口获取 PNG，并核验图像尺寸；幂等启动和独占控制端校验。
- 通过协议输入命令，在远端创建测试文件并核验；指针按钮和 Shift 到达 X11，中断连接后释放输入。
- 调整窗口大小与几何版本；隐藏、重显保留同一窗口 ID。
- 20 次重复重连，以及一次断开 30 秒后的恢复；重附着收到窗口快照和新图像。
- 经窗口管理器关闭测试 xterm，收到 session.exited，运行中会话列表不再包含它。

Mac 原生界面已实际显示远端 xterm。新版启动器点击应用卡片创建窗口后，输入 `echo native-only-ok` 看到远端输出；退出宿主、刷新会话并重新连接后，同一终端内容保留。启动器本身退出重开后的会话发现也已验证。SSH 用户名输入框失焦后保持小写；密码通过系统 SSH 处理，不写入应用配置。

现有窗口接入另经 `tests/e2e/existing_window_smoke.py` 验证：只捕获目标进程，拒绝其他窗口的输入与错误可执行文件，重复请求复用会话，原有进程在 Agent 停止、重启后仍然存活。测试使用临时 HOME 与自建 X11 桌面，不加载用户桌面配置。

现有窗口接入版本曾接入 Ubuntu 原桌面正在运行的 ChatGPT，验证数字输入、清空草稿与重连，未发送聊天消息。新版在该旧窗口上遇到无输入响应，原因尚未确定；期间另确认桌面锁屏及系统远程输入授权会阻止输入。按用户要求断开并停止测试服务，随后改用 Firefox，未继续操作 ChatGPT。不能将其他应用的通过当作 ChatGPT 已完整验收。

`tests/e2e/existing_window_smoke.py --controller-text` 已在临时 HOME、自建 Xvfb/Openbox 与 GTK TextView 上验证按顺序提交中文/emoji、控制端粘贴、多行 UTF-8、主动复制回传、无选中文字时拒绝返回旧剪贴板，以及超时后继续输入。已修正移动鼠标反复激活窗口、每个按键重复设置焦点的问题；新增“移动鼠标不得抢占另一窗口焦点”的回归检查通过，完整测试再次通过。`native_session_smoke.py` 的真实键鼠、缩放、隐藏及 3 次重连也通过。

原桌面 Firefox 154 使用独立测试配置及 `tests/fixtures/controller-input.html`，未使用默认 Firefox 资料。用户在 Mac 转发窗口上确认点击、中文输入、双向复制粘贴均可用；另观察到多行中文/emoji 粘贴完整回显，页面点击计数、复制/粘贴事件计数与时钟持续更新。剪贴板仍只由主动操作触发。Firefox Snap 的测试实例使用启动器支持的 `DISABLE_WAYLAND=1`，以及私有 Xauthority；未关闭认证或更改默认浏览器配置。

独立 Firefox 高清会话已在 Mac 窗口实测自动适应可用屏幕及手动 2560×1664：标题栏确认实际远端像素宽高，画面保持比例，点击计数增加，中文/emoji 主动粘贴完整回显。分辨率不再以原窗口宽高机械翻倍表示；100%/200% 只控制界面缩放。macOS backing 像素可能不同于面板标称像素，手动设置可指定精确宽高。

自动适应现为默认模式，重新连接后不继承上一宿主的固定分辨率。Mac 实机确认 Firefox 在普通窗口 2940×1612 与全屏 2940×1846 间切换时同步重绘，退出全屏恢复原尺寸，画面铺满无黑边；点击计数和中文/emoji 粘贴再次通过。连续缩放调度另由真实 NSWindow 的 event-tracking 回归测试验证；旧尺寸回包不再反向调整本机窗口。超出 4096×2160 或 8M 像素预算时按本机窗口比例降低渲染像素数。

本轮定位并修正了 WM 内部窗口和从未显示的辅助窗口触发隐藏窗口聚焦、重复 `request_failed` 弹窗的问题；迟到的隐藏/销毁窗口请求使用 `window_unavailable`，不再阻塞界面。另修复 Firefox 恢复到超限最大化尺寸时不发布主窗口的问题，通过 EWMH 解除最大化并调整至预算内。新版重新完成原生会话键鼠、resize、隐藏恢复及 3 次重连测试。其他实际失败仍保留错误提示，不能将此记录解释为所有应用错误均已解决。

2026-10-21 追加回归：`stale_launch_smoke.py` 在隔离 HOME 上验证失效 PID 目录标记、明确错误码、已结束/回收请求 ID 及使用新 ID 启动。`input_latency_smoke.py` 在 Ubuntu 隔离的 2560×1664 GTK 动态窗口上，连续 32 次指针移动后发送按键，5 次样本的旧版/新版输入中位数为 2.3/2.0ms，收到对应 PNG 的中位数为 85.7/48.8ms；每帧约 1.50MB。新版暂停读端制造背压时，远端仍在 11.1ms 响应按键。测量使用缓冲 socket 读取；早先逐字节读端产生的秒级数字已作废。该测量不含 LAN、Mac 解码与显示耗时，不代表视频性能、真实操作到屏幕延迟或 CI/生产验收。高清 resize/输入回归再次通过。

H.264 追加验证：Ubuntu 的动态 GTK 测试中，前 10 帧（含首个关键帧）合计约 304KB，首个关键帧约 248KB，普通视频帧约 1.3KB；同类 PNG 完整帧约 1.5MB。独立输入/画面响应测试中，5 次样本的输入中位数 1.9ms，收到对应视频画面中位数 79.8ms，每个响应包平均 547 字节，读端暂停时输入响应 0.3ms。后者只测 Ubuntu 本机路径，不包含 LAN 和 Mac 显示耗时；不能以带宽下降推断所有环境延迟必定低于 PNG。Mac 实机的 Firefox 已协商并显示 H.264 窗口视频；组件与实际模式可在窗口副标题识别。界面注入工具在点击/粘贴时超时，未将该次尝试记作中文粘贴实机通过；控制端输入与自动适应的独立回归均再次通过。

文字输入追加验证：相同 GTK 编辑器中，修复前物理按键中位数 0.5ms、文字提交中位数 69.1ms，30 次连续文字提交 2131ms。仅 Wayland 桥接保留修饰键间隔；原生 X11 去掉每次粘贴固定的 48/72ms 等待，以 X11 fd 就绪唤醒 selection 处理，并合并排队中同一窗口的相邻文字提交。修复后按键中位数 0.8ms、文字提交 1.6ms，30 次提交 10.3ms；UTF-8 字节上限和按键/粘贴/窗口切换屏障保持有效。数字是 Ubuntu 本机输入交付，不含网络、编码、解码和屏幕呈现。现有窗口/Unicode/剪贴板回归重新通过；期间定位到旧夹具将随机临时路径里的下划线当作无 Shift 物理键输入，已在旧二进制上强制下划线路径复现，再修正夹具并通过，不能当作本轮产品回归。

2026-10-21 全链路追加测量：2940×1612 持续更新窗口中位数 149.05ms、P95 220.57ms；2560×1664 为 123.58/176.50ms，1280×832 为 83.69/126.85ms。当前高清组的远端采集与等待/执行编码合计平均约 107ms，占总平均耗时约 68%。静止组发生一次 644.72ms 样本，其中 553.45ms 在 SSH/网络/读端缓冲剩余段，对应 980 字节普通视频包。另确认当前 10.0.1.66 路由经过 utun4；物理 LAN 对照减少传输段尾延迟，但总耗时因其他阶段波动未改善。详细方法、5 组结果和限制见 [全链路延迟记录](performance/2026-10-21-latency.md)，并保存 450 个逐样本数据。测试使用独立 Agent/自有 GTK 窗口，不部署产品修改或重启现有服务；不能将结果视为现有 Firefox/ChatGPT 应用特定性能或高速摄像机 input-to-photon 测量。

2026-10-21 远端采集/编码优化：使用 MIT-SHM 私有 fd、只读像素租约直接交给系统 GStreamer、XDamage 重绘唤醒，保持原像素宽高及全部画质配置。新旧两版本八组共 720 个有效样本；2940×1612 持续更新中位数 163.04→115.37ms，2560×1664 持续更新两轮合并 141.46→100.21ms，静止后输入 125.56→79.72ms。2560 动态首轮中位数无明显改善、两轮合并 P95 226.44→244.75ms，全部数据均保留，不能宣称尾延迟已解决。完整阶段、画质和回退检查见 [优化后延迟记录](performance/2026-10-21-optimized-latency.md)。正式非计时 Agent 已部署，安装后真实 SSH 键鼠/缩放/隐藏及三次重连通过；独立 Firefox 恢复到 2940×1612、界面 200%、自动适应及 H.264，中文/emoji 粘贴和点击计数实机通过。ChatGPT 原窗口未操作。

## 2026-10-21 Ubuntu 应用发现与窗口列表

本轮位于 `feat/ubuntu-app-discovery`，从原有 SSH / H.264 稳定链路实现，未合并 WebRTC 实验。Ubuntu 用户级 Agent 与 Mac 启动器均已更新。应用发现与接管范围见 [应用与窗口发现](application-discovery.md)。

本地 `cargo test --workspace --locked` 为 **34 项通过、0 失败、4 项 Linux 专用测试忽略**（Agent 8、backend 1、capture 3、core 2、protocol 13、transport 7）。根 workspace 格式与 Clippy 检查通过；前端 4 项测试、Vue 类型检查和 Vite 生产构建通过；Swift release 及 Tauri 完整 macOS 应用包构建通过。此处替代上方历史记录中的 Mac 32 项计数，不表示 CI 或所有应用兼容性验收。

Ubuntu 上的 `tests/e2e/app_discovery_smoke.py` 使用独立 HOME、XDG 应用目录和 Xvfb，已通过：

- 没有 `apps.json` 仍读取真实 `.desktop` 入口；中文名称、SVG 转 PNG、用户目录覆盖、Hidden / NoDisplay / TryExec / OnlyShowIn 过滤，以及增删入口后的即时刷新。
- 真实发现的 XTerm 入口启动，以及控制端提交中文与 emoji 后，远端终端程序实际读取到完全一致的 UTF-8 内容。新终端的剪贴板快捷键仅在该实例生效。
- 只读窗口列表、稳定窗口 ID、名称和图标；同一 PID 的三个窗口中，仅选中主窗口及其对话框进入控制范围，另一主窗口拒绝输入。
- 选中窗口中文输入、显式双向文本剪贴板；关闭目标后会话结束，同进程另一个窗口及原进程继续存活，Agent 停止也不结束原有应用。

原有 `existing_window_smoke.py --controller-text`、`video_stream_smoke.py` 和 `stale_launch_smoke.py` 在 Ubuntu 隔离环境重新通过；视频测试收到 17 个 H.264 包，并覆盖输入、奇数尺寸和重连。

真实 Ubuntu 桌面只读取元数据：发现 **48 个已安装应用、48 个 PNG 图标、3 个桌面窗口**，另保留 4 个自定义入口。实际 Mac 启动器已显示应用图标、中文名称、搜索及独立的“运行中的桌面窗口”区。未接管、聚焦或输入原桌面的 ChatGPT、uTools 和飞书。

从真实已安装列表的 XTerm 卡片新建独立会话后，Mac 原生窗口显示 **2938×1603、界面 200%、H.264**；控制端输入和主动粘贴命令后，画面实际回显 `discovery-ui-final-ok`。终端正常退出后宿主曾显示 `session_exited` 提示，该退出提示仍待单独改善。测试会话和测试进程均已清理，最终会话数为 0。Agent 服务为 active，状态目录 0700、socket 0600；安装二进制 SHA-256 为 `58fab7a2e8dfac4afa95096bcf9555b41eb3215b6282885ec0b7043551905aae`，更新前版本已备份。

窗口发现和接管当前支持 X11 / XWayland；原生 Wayland 窗口暂不支持。48 个入口成功发现不等于全部应用的独立启动及完整交互均已验收。

## 2026-10-21 Firefox 连续输入与关闭行为

用户报告 Firefox 百度搜索框在跳转、关闭页面等操作后，控制端候选框正常，但中文提交不上屏。排查使用独立 Firefox 资料、自有 Xvfb 和仅监听 loopback 的测试页，未操作原桌面 ChatGPT 或其他已登录内容。校准后的旧版测试在地址栏提交新 URL 后仍导航至旧地址；单独保留原焦点没有解决。仅增加剪贴板广告间隔仍在第 5 轮失败，配合 Firefox 专用快捷键节奏后通过完整循环。由此定位到本实现对 Firefox 异步剪贴板与快速快捷键的交付时序处理不足；这不等于已经重现百度页面上当时的全部具体操作。

当前修复保留已聚焦的子窗口，对 Firefox 新 selection 留出 16ms，再以每个转换 4ms 的节奏发送复制/粘贴快捷键；提前读取的 selection 数据也计入完成判断，避免等待不存在的第二次读取。普通 X11 GTK 应用保留原快速路径。新建自有应用显式使用 GTK simple / Qt compose 和 `@im=none`，不会继承桌面 IM daemon；现有应用环境不被改写。Mozilla 也记录了 GTK/X11 快速键序列的合并问题，见 [Bug 1098981](https://bugzilla.mozilla.org/show_bug.cgi?id=1098981)；本次交付结论以本项目的实际对照和回归为准。

`tests/e2e/browser_text_smoke.py` 的最终版本在 Ubuntu 通过：

- 物理字母输入校准；8 轮中文/emoji 提交、主动复制/粘贴和地址栏导航。
- 新建标签输入中文、关闭标签后回到原页面继续输入中文；40 次连续 Unicode 提交完整保留。
- `session.detach` 后同一会话恢复，内容保留，继续提交中文成功；实际收到 H.264 帧，重连后仍收到 H.264 帧。
- 即使服务进程继承 Fcitx 环境，新建测试 Firefox 进程仍使用本项目指定的输入上下文。

最终改动另通过根 workspace Rust 34 项测试（4 项 Linux 专用忽略）、Clippy、格式与 Python 语法检查；Ubuntu 的现有窗口/显式双向剪贴板及应用发现/新建 XTerm 中文回归通过。普通 GTK 本机输入测量 5 个样本的文字中位数 0.6ms、按键中位数 0.2ms，30 次连续文字提交 1.6ms，仅作为快速路径回归，不含 LAN、Mac 解码或显示，也不是 Firefox 的全链路延迟。Firefox 专用兼容等待会增加提交端开销，本次未重测完整 input-to-photon 延迟。

Mac 红色关闭按钮现调用宿主的断开退出流程，不发送 `window.close.request`。真实 `NSWindow.performClose` 回归确认只触发一次断开回调、没有远端关闭请求，远端销毁窗口时也不会反向触发断开。另用真实 Ubuntu 会话验证断开后控制权释放、同一 session/window ID 可重连，最后只清理本轮自建测试终端。完整 Mac GUI 点击自动化曾因界面工具长时间超时而中断，未将那次尝试记作完整 UI 验收。

Swift release 与 Tauri macOS 包构建通过，新的 WindowHost 已安装。Ubuntu 正式非诊断 Agent 已备份更新，服务 active；升级前确认没有控制端和自有应用会话，2 个外部原进程升级后身份不变。新服务读取 48 个应用、48 个图标和 1 个可见原桌面窗口，测试会话已清理。安装 Agent SHA-256：`d8f78615d00e474f7bf2f83988fa5e2f0cb6f8393b988bece9f2bb0f1a2ec798`。服务重启会刷新内存中的会话目录，需要在启动器重新读取应用与窗口；原桌面应用继续保留。需要结束远端程序时，应使用其画面内的关闭按钮或退出菜单。

## 2026-10-21 剪切后连续输入 a

用户报告剪切后连续出现 `a`。控制端旧代码转发 Command+A 的按下事件，依赖后续 A 抬键事件释放；若该事件缺失，松开 Command 只释放远端 Ctrl，A 仍处于按下状态，X11 自动重复便会输入字母。新增真实 `SurfaceView` / `NSEvent` 回归省略 A 抬键事件，旧版在“Command+A 应完整结束”断言失败。修复将每次 Command 快捷键在同一次回调内完成按下/释放，先释放字母再释放修饰键；长按重复使用本机事件。

AppKit 回归通过：缺失/迟到抬键、重复 Command+A、全选后触发未支持的 Command+X、多修饰键导航、Control 导航原有按下/释放和失焦清理。原有中文预编辑/提交、主动双向剪贴板、自动分辨率与关闭断开回归也通过。Swift release、Vue 类型检查与生产构建、Tauri macOS 应用包构建通过。

Ubuntu 另使用临时 HOME、自建 Xvfb 与 GTK 编辑器，对照发送旧版漏掉 A 释放的序列，实际重现连续 `a`；完整全选快捷键后等待 1.2 秒，内容保持不变，原生 Ctrl+X 剪切后再等待 1.2 秒也未出现额外字符。随后 Unicode 粘贴、主动复制、多行内容、无选中复制超时恢复及原有进程保留回归通过。该测试未操作用户桌面应用。Command+X 的控制端剪切回传仍未实现，Linux 夹具使用的是 GTK 自身的 Ctrl+X。

已安装新的 Mac 应用包，WindowHost SHA-256 为 `dc58b42f7c5fb72d03c920871b7bb5fd0eadb0ef4d90d654751166d7d12a991f`，旧包已备份。本次没有重启 Ubuntu 正式服务；正在运行的旧 WindowHost 需要断开并重新连接才能加载修复。尚未复现用户当时的完整页面操作序列。

## 2026-10-21 图片、文件与剪切通道

按用户要求，剪贴板已扩展为主动双向文本、PNG 截图、普通文件及文件夹，并补齐 Command+X 文本/图片原生剪切。格式、协议、大小和缓存规则见[剪贴板说明](clipboard.md)。二进制内容使用自有 SSH channel 的长度受限 manifest + 原始字节流；X11 两个方向支持 INCR，没有引入 Xpra 或后台同步。

最终根 workspace 测试 **36 项通过、0 失败、4 项 Linux 专用忽略**，格式、Clippy 与新增 Python 脚本语法检查通过。Mac 原生 release、Vue 类型检查/生产构建、Tauri 完整应用包构建通过。

- `controller_input_smoke.py` 使用独立命名 AppKit 粘贴板验证 PNG/TIFF 转换后的完整尺寸、文件/文件夹 URL、二进制接收、路径校验、Command+X 和重复键防护；原有中文预编辑、分辨率及关闭断开回归通过。访问粘贴板服务需要允许相应 macOS IPC；未读写用户系统剪贴板。
- `clipboard_ordering_smoke.py` 使用实际 AppDelegate 与独立粘贴板验证：剪切后立即粘贴使用新内容，无关回包被拒绝；复制失败时取消对应排队粘贴；等待期间较新的本机复制不会被旧回包覆盖。
- `mac_clipboard_bulk_smoke.py` 使用真实 Mac ↔ Ubuntu SSH，生成的超过 1 MiB PNG、中文文件名、文件夹及空文件往返字节一致，本轮远端快照已清理。
- Ubuntu `rich_clipboard_smoke.py` 在自有 Xvfb/GTK、私有 HOME 中通过超过 1 MiB PNG 的双向 INCR、文件/文件夹/空文件内容哈希、文件剪切提前拒绝、路径穿越及中断流拒绝。
- `existing_window_smoke.py --controller-text` 通过文本原生剪切、空/超限内容在删除前失败、超时后继续输入、终端剪切拒绝，以及原有进程存活检查。夹具新增滚动容器，以免超长文本把测试窗口撑到渲染预算之外而导致 `window_unavailable`。
- `browser_text_smoke.py` 的独立 Firefox 网页收到真正的 PNG 和文件对象，SHA-256 与源内容一致；8 轮中文复制/剪切/粘贴/跳转、新建和关闭标签、40 次 Unicode 提交、断开重连与实际 H.264 帧均通过。

Mac 新包已安装，WindowHost SHA-256 为 `4e0a8b85f2440703661484ddde4b03707b70b96d5f847e46ea67a5c286990955`。Ubuntu 二进制已备份并原子更新，最终 SHA-256 为 `58a29faf12d1402e440627b079e5d355c11924555ccca58597ef5b674a7ddf39`。经用户确认后已重启正式 Agent 并重开独立“设置”；服务 active，运行中二进制哈希与安装版本一致，握手已启用 `clipboard.bundle` / `clipboard.cut`，状态目录与 socket 保持 0700 / 0600。“设置”会话和一个 X11 窗口仍可用；原桌面 ChatGPT 的 PID、启动时间与可执行文件身份在重启前后保持一致。需在启动器重新读取应用与窗口并重新连接，以加载新宿主和会话目录。

安装后的默认 Agent 另通过真实 SSH 通道上传、下载 65,537 字节生成文件，内容完全一致，随后清理该测试快照。最终补齐桥接粘贴必须等待进行中的 INCR 结束才释放后续输入的检查，格式、Clippy 与隔离 GTK 大图片双向 INCR 回归通过；没有据此宣称真实 Wayland 桥接已完成端到端验收。

原桌面 ChatGPT 未进行输入、截图或附件操作。上述验证覆盖自有 GTK、独立 Firefox 页面及真实 SSH 字节流，不能代替所有编辑器、文件管理器、默认 ChatGPT 附件界面或长期性能验收。未重新测量输入到屏幕的整体延迟。跨端文件移动、符号链接和特殊文件不在本次支持范围。

## 2026-10-21 应用缓存与统一连接入口

启动器按 SSH 主机、账号和端口缓存应用名称、图标及自定义入口，重开直接恢复，自动读取窗口与会话状态；仅“刷新应用”重新扫描目录。刷新失败或发现组件不可用时保留已成功读取的应用列表，缓存损坏或存储不可用时可退回内存使用并提示。运行列表合并原桌面窗口和远程会话，统一“连接”按已有 session ID 恢复或接管新窗口；同一窗口去重，同应用独立实例保留。返回启动器时在后台刷新运行状态，重叠的聚焦读取合并，较旧的回包不覆盖新状态。

`npm test` **14 项通过、0 失败**，包含缓存跨启动保存、账号/端口隔离、失败保留、窗口与会话去重及独立实例。`launcher-flow.test.mjs` 编译并执行实际 `App.vue` setup 与 Vue mount/unmount 生命周期，使用非 DOM renderer，只替换 Tauri IPC、存储和聚焦来源；验证重开及聚焦不调用 `list_apps`、主动刷新才调用、统一入口正确调用恢复/接管、已连接时不重复操作、恢复失败不另开应用、发现失败不阻塞已有会话，以及旧主机迟到回包隔离。Vue 类型检查与 Vite 生产构建通过；这些测试不等同于真实 WebView / SSH 界面的端到端验收。本轮只修改启动器，Ubuntu Agent 与视频/输入通道未变。

Swift release 与 Tauri 完整 macOS 应用包构建通过，新包已备份替换到原工作区安装路径。启动器 SHA-256 为 `87b0059ceae2a76af3ea86cba41a88a4f6e0f7bd5c4a28d84d7e439c46bc22f8`；内嵌 WindowHost 仍为上轮 `4e0a8b85f2440703661484ddde4b03707b70b96d5f847e46ea67a5c286990955`。正在运行的启动器需退出并重开以加载新版；本轮没有重启 Ubuntu Agent 或接管用户桌面窗口。

随后按用户要求重开实际 macOS 启动器并联通真实 Ubuntu Agent：首次自动读取 48 个应用，第二次退出重开显示“已使用缓存 48 个已安装应用”，更新时间仍为 22:21:21；点击“刷新运行状态”不改变该时间，点击“刷新应用”后变为 22:22:03，图标正常显示。统一列表仅显示一个已接管的 ChatGPT 条目（只读元数据），未操作其宿主或内容。点击“设置”的“连接”恢复原 session ID，实际呈现 2940×1604 / 200% / H.264；关闭本机宿主后同一远端会话继续存在。自建临时 GTK 桌面窗口经同一入口完成首次接管，实际呈现 H.264，连接后列表保持单行并显示“已连接”。原桌面临时窗口的键鼠未生效，独立“设置”的搜索点击、按键和文字有响应；未据此宣称真实 Wayland 原桌面输入已通过，也未直接改变其系统权限。

GUI 中另发现返回启动器时后台刷新与“连接”共用 busy，导致第一次点击可能被吞掉、第二次才启动宿主。新增实际 App.vue 生命周期回归在旧代码上明确失败；修复使聚焦读取不占用连接 busy，并按读取版本丢弃旧状态。更新后前端 **15 项通过、0 失败**，类型检查与生产构建通过。

修复版再次完成 Swift release 与 Tauri macOS 打包、备份安装和实际重开，启动器 SHA-256 为 `f86126d90923c7cc24376568bd9e1ee8d593fe36511b50e59232d8f971710934`。GUI 复测中，“设置”一次点击恢复原 session；关闭后返回启动器，再一次点击临时窗口即恢复其原 session，并实际呈现 H.264。刷新时临时窗口始终只有一行，状态为禁用的“已连接”；较早的状态读取不会另开会话。最后关闭两个本机测试宿主，终止并清理本轮自建 GTK 进程和会话；原有“设置”与 ChatGPT 的两个 session ID 均保留且无控制端，ChatGPT 进程身份不变，Agent PID 不变。启动器最终再次重开并保持打开，自动显示缓存的 48 个应用、原更新时间 22:22:03，以及 3 个运行条目（“设置”和原桌面两个窗口），没有临时窗口或本次测试连接记录。原桌面临时窗口的输入异常仍未定位最终原因，未将该部分记为通过。

## 2026-10-21 断网后的 SSH 登录恢复

本次实机排查时，10.0.1.66 的 SSH 服务可达，但项目 ControlMaster socket 已不存在，严格校验下的 BatchMode 连接返回 `Permission denied (publickey,password)`。使用原有账号重新认证后，Agent 服务正常，原“设置”、ChatGPT 与用户当前受控应用的 session ID 均保留；当前应用仍有控制端。说明本次列表失败来自临时 SSH 认证丢失，不能据此判断 Agent 已停止。没有重启 Agent 或操作原桌面 ChatGPT 内容。

SSH 传输现区分认证失效、网络失败、主机指纹校验失败和 Agent 未运行，使用固定错误文案并限制 stderr 读取。新连接启用 10 秒间隔、连续 2 次无响应检测；登录辅助脚本验证真实认证通道，健康主连接直接复用，只有用户显式重新登录才替换无响应的项目主连接，`--check` 保持只读。不会自动接受未知指纹、配置密钥或延长原有 10 分钟空闲认证时间。

启动器增加“重新登录 SSH”，通过经过校验的主机、用户和端口生成私有 0700 `.command` 文档，打开系统终端中的固定脚本；密码由系统 SSH 接收，不写入配置或登录文档。返回启动器和网络恢复事件触发只读元数据刷新，成功后清除旧连接错误；旧 TCP 请求不会阻塞恢复或覆盖新状态。应用缓存保留，不自动重放应用启动、接管、恢复连接或输入操作。

根 workspace 测试 **37 项通过、0 失败、4 项 Linux 专用忽略**，格式与 Clippy 通过。前端 **17 项通过**、Vue 类型检查与生产构建通过；新增实际 App.vue 生命周期测试覆盖断线、认证失效、显式登录、聚焦/在线恢复、卡住的旧请求与不重放应用操作。Tauri 原生 **2 项测试通过**，格式与 Clippy 通过，验证端点拒绝注入、固定脚本与私有权限。SSH 辅助脚本 11 项非法参数检查、7 项恢复夹具场景通过，包含健康复用、认证丢失、无响应主连接、只读检查及探测超时；当前真实认证通道的 `--check` 也通过。夹具模拟断线，不等于实际切换 Wi-Fi 或拔网线验收；保持用户现有应用连接，未对其主连接进行破坏性断线测试。

Swift release 与 Tauri 完整 Mac 应用包构建通过，已备份安装并仅重开启动器。安装后的 launcher SHA-256 为 `4a18de4897f4b24c76bb2a2ce3a39fdccb598c2619473d95a85f3f4682162aee`，WindowHost 保持 `4e0a8b85f2440703661484ddde4b03707b70b96d5f847e46ea67a5c286990955`。实际 GUI 恢复缓存 48 个应用、原更新时间 22:22:03 与 4 个统一运行条目；点击“重新登录 SSH”后原生命令成功返回，生成的登录文档及目录均为 0700、端点与界面一致。点击“刷新运行状态”后显示“SSH 登录已恢复，窗口与会话列表已更新。”，无连接错误，缓存时间不变。界面工具禁止读取 Terminal，未将终端内输入密码和返回聚焦记作本轮 GUI 全流程通过；真实重新认证与辅助脚本复用另由 SSH 检查确认。

安装后再次只读核验：Agent 仍为 active、PID 1095794；三个原 session ID 与原受控状态均不变；原桌面 ChatGPT 的 PID、启动时间和可执行文件身份不变。未重启 Ubuntu Agent 或关闭用户正在使用的宿主。

## 2026-10-21 账号密码自动认证与原窗口恢复

本节记录中间版本。用户随后明确要求保存在 Mac 服务中、不使用钥匙串，当前实现与验收以之后的“Mac 服务连接配置”和“Ubuntu 应用图标”两节为准。

启动器直接接受 SSH 主机、账号、密码和端口；密码通过原生帮助进程的匿名 stdin 保存到 Mac 系统钥匙串，按端点隔离，普通连接配置及应用缓存不保存密码。网络中断后由系统 SSH 的 askpass 机制读取该端点密码，视频、输入、元数据和剪贴板统一使用这个认证路径。没有生成 SSH 密钥或新增 Ubuntu 公钥授权；实机 `authorized_keys` 仍为空文件，Agent PID 1095794 和三个原 session ID 均保留。

原窗口按 1、2、4、8、15 秒退避重连，网络恢复事件可提前触发。恢复使用同一个 session ID，保留本机 NSWindow、大小及固定/自动分辨率模式；视频解码器与序号按新连接重建。断线时取消排队输入、预编辑及剪贴板任务，不自动重放这些操作；退出取消重连。尚未收到首次启动回包时复用原 request ID，已知会话结束不另开应用。启动器只读后台重试元数据，保留应用缓存；正常界面只保留“连接”，不要求反复手动登录 SSH。

根 workspace **38 项通过、0 失败、4 项 Linux 专用忽略**，格式和 Clippy 通过；前端 **19 项通过**、类型检查及生产构建通过；Tauri 原生 Clippy、Swift release 与完整 Mac 应用打包通过。`automatic_reconnect_smoke.py` 用真实 AppDelegate/SSHTransport 与私有子进程故意断开第一次传输，验证自动恢复相同 NSWindow/session、低序号新快照、尺寸模式保留、断线输入丢弃、退出取消与幂等启动。`ssh_password_smoke.py` 使用临时独立钥匙串验证保存/更新、端点隔离、密码提示限制与拒绝直接 CLI 导出；系统已有密码项未用于该夹具。控制端输入、PNG/文件剪贴板、剪切顺序、自动分辨率及关闭断开回归通过。夹具不是实际 Wi-Fi 切换验收。

实机密码保存操作已通过启动器安全输入框完成，输入随后清空，钥匙串项存在。首次真实自动连接暴露 OpenSSH 创建复用 socket 时的临时随机后缀将路径扩至 macOS `sockaddr_un` 上限：已缩短为 `~/.ssh/lra-pw-%C`，并增加按实际参数展开的长度回归。最终安装 launcher SHA-256 为 `bad7a378b308256651044762d1141bfd82b5b619b9c6991f92a85d876a575b09`，WindowHost 为 `ae75bf27cb5a5e6bc5efb383badc6eefae161e22de77033c0b947cba014df66f`，旧包均已备份。

更新帮助进程后，macOS 系统钥匙串请求应用访问授权；界面工具明确禁止操作 `com.apple.SecurityAgent`，已请用户在 Mac 处理该系统弹窗。当前未将新版真实自动重新认证及真实 SSH 断开后画面恢复记为通过；仍待该授权后的实机验证。开发包未签名公证，二进制更新可能重新触发钥匙串访问确认；不能把本机密码项存在、隔离夹具通过或后台持续重试当作真实自动认证通过。

## 2026-10-21～22 Mac 服务连接配置

按用户“Mac 服务，就是我填什么就用什么”的要求，连接账号密码改为由 Tauri 后端写入自己的 `Application Support/io.lanremoteapp.launcher/ssh-connections.json`。这是本机私有 JSON 配置，目录 0700、文件 0600，按主机、用户和端口隔离，使用文件锁及原子替换保存；不保存到浏览器偏好、命令行或日志。Swift askpass 与启动器传输读取同一配置，不使用系统钥匙串、不生成 SSH 密钥。本软件此前创建的单个钥匙串密码项已删除，没有读取其内容或操作其他项目。

Tauri 原生 **5 项测试通过**，包含端点隔离、更新、私有权限、损坏与符号链接拒绝及 8 个并发写入保留所有端点；格式与 Clippy 通过。`ssh_password_smoke.py` 在私有服务配置中验证更新、文件权限、版本/重复端点/长度/链接校验、仅密码提示响应和拒绝直接 CLI 导出，未访问系统钥匙串。原生自动重连与剪贴板顺序夹具通过。图标改动后的最终前端 **20 项通过**，Vue 类型检查、生产构建及完整 Mac 应用打包通过。

实机在旧临时登录主连接已不存在时，由启动器安全输入框提交原有账号密码，成功建立新的 SSH 密码认证主连接 PID 49145，自动读取运行列表并恢复原“设置”会话；没有钥匙串弹窗。多次退出并重开启动器均直接恢复缓存的 48 个应用，更新时间仍为 2026/10/21 22:22:03，密码框留空也可连接。私有配置实际权限符合 0700/0600，匹配端点仅一条。

最终联调只向本次“设置”宿主的 SSH 子进程 PID 51517 发送 SIGTERM；同一宿主 PID 51511 自动建立新子进程 PID 51640，恢复同一 session ID，保持 2940×1610 / 200% / H.264。恢复后点击搜索并输入 `display`，实际视频呈现搜索文字和结果，再清空搜索；证明收到新画面和输入生效。测试没有终止公共主连接，PID 49145 保持不变；这轮断线注入验证的是 SSH 子通道恢复，首次密码重新认证另由上述真实登录证明，不能合称拔网线、切换 Wi-Fi 或共享主连接丢失后的完整实机验收。

结束时只退出本次“设置”宿主，同一远端会话继续存在且无控制端。Agent 始终 active、PID 1095794；原 ChatGPT 的 PID 437845、启动时间 13451824 与可执行文件身份保持一致，没有读取画面或发送输入。用户原有受控会话 `ed03455af109cee8c9fbf8e3867d061d` 保持受控；联调期间另出现的会话没有被本轮操作或清理。Ubuntu `authorized_keys` 仍为空文件，没有重启或升级 Agent。

## 2026-10-22 Ubuntu 应用图标

启动器把所选应用缓存或运行窗口中的 PNG 图标，通过本机匿名 stdin 管道一次性交给 WindowHost。新建、接管和恢复会话共用此路径，不额外扫描 Ubuntu 应用，不写临时图标文件或把图像放入命令行。宿主在激活后设置自己的 `NSApplication.applicationIconImage`，Dock 和本机弹窗使用对应 Ubuntu 图标；传输重连不会清除该图标。缺失、非 PNG、超出 16 KiB 解码数据或 512×512 像素的图标退回随包 RemoteApp 标识。

实际 App.vue 测试确认已安装应用启动、首次窗口接管及已有会话恢复均传递正确图标，缓存重开不调用 `list_apps`。真实 AppKit 自动重连夹具确认分段 stdin PNG、透明度保留、非法/过大图标拒绝、应用图标实际内容以及重连后保留；检查考虑系统的 Retina 栅格化及显示色彩转换，不以对象身份或 TIFF 元数据相等替代内容验证。原有相同 NSWindow/session、分辨率模式、序号重置、断线输入丢弃、退出取消及启动幂等性回归通过。

真实启动器恢复原“设置”会话，宿主的本机弹窗实际呈现 Ubuntu 的齿轮图标。系统 Dock 的直接 UI 读取超时，未将整条 Dock 的截图检查记为通过；Dock 图标赋值及其内容由实际 AppKit 夹具验证。完成上述 SSH 子通道恢复后，原宿主未重建且搜索画面正常。本轮没有启动额外的远端测试应用或改变任何系统设置。

新包已备份安装到原工作区路径，启动器 SHA-256 为 `ceb17357ae8f78fda6ca4cd94df340fb18509b136bafe58ad03b5205272ef5e2`，内嵌 WindowHost 为 `d3501c1a6ba12780c869c4d8857fb3d1993abc9d69b09acfd3ff7f867fe739ea`。正在运行的旧宿主需断开后重新连接以加载图标功能，远端应用可继续保留。

## 2026-10-22 Dock 与应用切换器名称

启动器在新建、接管和恢复会话时交付所选 Ubuntu 应用名称。后端在私有 `Application Support/io.lanremoteapp.launcher/WindowHosts` 下缓存对应的本机 `.app` 入口，使用应用名称作为包名、`CFBundleName` 和 `CFBundleDisplayName`；各主机、账号、端口、应用 ID、名称及宿主二进制版本分别形成稳定身份。完整生成后才原子发布，不修改已安装的主包或运行中的旧宿主。该方案使用公开的[应用 Bundle 结构](https://developer.apple.com/library/archive/documentation/CoreFoundation/Conceptual/CFBundles/BundleTypes/BundleTypes.html)，未调用私有进程改名接口。窗口中的网页、文档标题继续独立更新。

前端 **20 项通过**，实际 App.vue 验证缓存应用启动、窗口接管和会话恢复均传递应用名称与图标，不增加远端扫描。Tauri 后端 **8 项通过**，覆盖 Unicode/XML 转义、路径安全、缺失名称回退、缓存复用、同名应用/端点隔离、宿主更新不覆盖旧版本及链接重定向拒绝；格式、Clippy、Vue 类型检查/生产构建和完整 macOS 打包通过。实际 AppKit 自动重连夹具验证应用菜单名称、Ubuntu 图标、相同 NSWindow/session、分辨率保留和断线输入丢弃。

安装后重开启动器，缓存的 48 个应用及用户已刷新的 2026/10/22 00:06:48 时间保持不变。通过统一入口恢复原“设置”会话，macOS UI 将宿主识别为 `App: 设置`，应用菜单显示“设置”，实际呈现 2940×1620 / 200% / H.264。退出本机测试宿主后再次连接同一会话，macOS 名称保持“设置”，复用同一入口且 Info.plist 修改时间未变。另用 `lsappinfo info` 只读核验该 bundle：LaunchServices 实际登记名称为“设置”、类型为 Foreground，宿主可执行文件仍是 RemoteAppWindowHost。未把窗口标题相同视作应用身份验证；本轮未直接读取 Dock 悬停标签或应用切换器截图。

测试最后只关闭本机“设置”宿主，远端原 session ID 保留且无控制端。Agent 仍 active、PID 1095794，用户原受控会话和其他原 session 保留；原桌面 ChatGPT 的 PID 437845、启动时间 13451824、可执行文件身份不变。未重启 Agent、终止公共 SSH 主连接、输入用户应用或读取其画面。

新版已备份安装：launcher SHA-256 `ae4b287866be8508c5a8d7dd0bfde2f2d7d5b0e7b2f93938e6f7365e97144214`，WindowHost `92e8c47c7898aaa2e8784daa53ef606e58ef9e273d2fd6ffe49531318c7359b8`；生成入口中的二进制与该宿主哈希相同。已运行的旧宿主需断开并重新连接后使用新名称，远端应用继续保留。验证使用当前未签名开发包，不能据此宣称签名公证、系统网络切换或生产环境验收通过。

## 2026-10-22：Agent 统一原桌面授权

本轮新增 Agent 共享的 input-only RemoteDesktop Portal v2 / libei 连接；Xwayland Backend 仍独立核验主窗口/进程并采集，不再逐应用创建 XTEST 门户。首次选择记住后，恢复凭据仅保存在 Ubuntu 私有状态目录，按系统单次令牌语义原子轮换。列表读取、独立 Xvfb 会话和断开释放不申请授权。

- `scripts/check.sh` 完整通过：40 个 Rust 测试通过、4 个依赖 Linux 环境的测试按原规则忽略；3 个新增授权存储/输入所有权测试通过；20 个前端测试、类型检查与构建，以及 Swift 输入、富剪贴板、复制剪切顺序、SSH 密码与自动重连 smoke 均通过。更新后的 AppKit smoke 检查授权提示的 session 隔离、画面元数据不会盖掉提示、授权恢复清除提示和等待时不弹阻塞错误框。本地 Clippy `--workspace --all-targets -- -D warnings` 通过。
- Ubuntu 工作区测试 40 项通过、4 项同样按规则忽略，release 构建通过。Ubuntu 没有安装 Clippy，本轮未安装新工具，Clippy 结果来自 Mac。
- `desktop_authorization_smoke.py` 在 Ubuntu 的专用 D-Bus（禁用服务自动激活）、独立 HOME 和真实系统 libei/libeis 上通过：多个输入租约仅申请一次、真实键盘/绝对指针/按钮/滚轮事件、按租约释放、设备移除/重新加入期间不补发输入、重启恢复和令牌轮换、撤销后重新确认、取消后打字不重复申请、portal 重启后重新注册和恢复。fixture 只实现 input-only 门户，不能把它当作 GNOME 系统弹窗实测。
- Ubuntu 的 `existing_window_smoke.py --controller-text` 与 `app_discovery_smoke.py` 再次通过，包含进程和主窗口隔离、拒绝其他窗口、中文输入、剪切/粘贴、重连复用与原进程在 Agent 重启后存活。均使用自建 Xvfb / GTK 测试程序，没有操作用户原桌面程序。
- Mac release 开发应用打包通过。首轮实机接入发现 SSHTransport 的消息白名单漏掉新增授权事件，读取器主动断开；已在 `857890e` 修复，并让自动重连 fixture 从真实 SSH 子进程发送授权事件，覆盖读取器、序列号和 AppDelegate。修复后的针对性 smoke 与 release 打包均通过，重新安装后连接正常。

用户明确批准重启 Agent，并知悉这会结束旧的“设置”和 EasyTier GUI 自有会话。Ubuntu Agent 已备份升级为 SHA-256 `37df361d710e3ddb745a58934e56d3fd8946d532c4038b264b4430e64c217ae9`；Mac 内嵌宿主已升级为 `dcf74f48ea7ca51526a710d47e71db5d88242901c4e083b2473df729b244ad88`。启动器仍使用原来的 48 个缓存应用，未重读目录或改变 SSH 认证配置。

真实 GNOME / Xwayland 测试使用两个专用 GTK 进程（A / B），不接入用户原桌面应用内容：

- 首次请求在等待期间曾超过三分钟时限，系统弹窗已关闭；重新连接后，系统返回了可恢复授权，状态文件 0600。控制端从等待状态进入 H.264 就绪，A 的鼠标点击到达远端，计数从 0 到 1。自动化工具直接提交中文/粘贴未能可靠交付，本轮没有据此宣称中文自动化通过；用户使用 Mac 的真实输入法确认中文正常上屏。
- 成功授权后再启动全新的 B 进程并连接，Agent 1173799 仍共用原授权进程 1174363，恢复凭据未重写。电脑操作工具拒绝控制新 Mac 宿主 LanRemoteAppAuthB，未绕过限制；用户手动验证 B 点击计数变为 1 并关闭本机 B 窗口，远端测试进程保留。
- 从本机退出 A，再从统一入口连接，仍是 session `e7866ebf53e7ddad15f4281cbb89164c`，中文内容保留、授权直接就绪；点击计数从 1 到 2，凭据与授权进程均未变化。之后再用红色关闭按钮断开，两个远端进程仍存活。
- 两个测试控制端都退出后，真正重启 Agent。旧授权进程已结束，新的 Agent 为 1179418，新的授权进程为 1179519（核对所有线程的 children，不只主线程）。重新接入 A 生成新 session `72705f27bd7499b9ac9bef9d6f18fd9f`，无需再次确认，自动进入就绪；点击计数从 2 到 3。凭据文件在此次恢复后原子重写，权限保持 0600。此版本真实 portal 返回了相同的 opaque token 字符串，恢复判断依据是新进程的就绪状态和真实输入到达，不以 token 字符串变化作为成功条件。

测试结束已关闭本机 A 连接，并按测试脚本身份核验后清理两个专用 GTK 进程；Agent 保持 active（1179418）、活动会话归零、恢复授权保留。原桌面 ChatGPT PID 437845 与飞书 PID 44108 仍存活，可执行文件身份保持；本轮没有输入、缩放或读取这两个应用画面。未重启 Ubuntu 系统，未宣称系统重启、其他桌面后端、真实 portal 服务重启、长期稳定性或生产环境验收已通过。

## 2026-10-22：统一产品与 Mac → Ubuntu 组件

新增 Mac 窗口发布组件、Ubuntu GTK 管理与接收窗口、同产品安装入口、设备 ID 与会话归属模型，以及按 SSH 端点独立管理的 StreamLocal 返回通道。既有 Ubuntu → Mac 的宿主与认证配置保留。使用步骤和首版限制见 [Mac 发布指南](mac-publishing.md)。

已完成的本地与隔离验证：

- 最终固定代码后，`scripts/check.sh` 完整通过：Rust 42 项通过、4 项按既有 Linux 条件忽略；3 项 Python 授权单测、SSH 辅助脚本与恢复验证、20 项前端测试、类型/构建，以及 Mac 两个 Swift 组件编译、发布边界、原宿主读取/输入/富剪贴板/顺序/自动重连/密码配置 smoke 均通过。Ubuntu Rust 同样 42 项通过、4 项忽略。首次完整检查因同时修改 Swift 输入文件而中断，已固定代码重跑，未把中断结果当作通过。
- Mac Swift 发布组件 release 编译与开发包构建通过；独立边界 smoke 验证接收应用包/缓存入口及系统安全界面排除、标识符限制、视频与图片像素上限。它不申请录屏或辅助功能，也不操作用户窗口。
- Mac 启动器 20 项前端测试、类型检查、Vite 构建，以及 8 项 Rust 后端测试通过；启动器和 Rust 工作区的 Clippy `-D warnings` 通过。新增专用返回连接参数测试，验证不更改共享 SSH master、不清除所需返回转发、不接受注入地址。
- Ubuntu `node_routes_smoke.py` 在独立 HOME 的真实 Agent 上通过：设备身份和停止共享状态跨服务重启保留，两个设备的记录互相隔离，同设备旧代连接结束不清理新代，非法设备 ID 被拒绝，停止共享拒绝目录访问。
- Ubuntu `linux_receiver_smoke.py` 在独立 Xvfb/HOME、真实 GTK/GStreamer 和协议 fixture 上通过：实际 H.264 解码与 GTK 像素显示、SPS 尺寸拒绝、GTK 输入上下文中文提交、按键/鼠标消息、原生文本/PNG/文件剪贴板读取写入、目录与文件大小检查、恢复原会话且不重放输入/启动。发现并修复 PyGObject 文件选择区注册 API 差异。这里的服务端是测试 fixture，不能当作真实 ScreenCaptureKit 或 Ubuntu 中文候选框验收。
- 原链路 `native_session_smoke.py` 经真实 SSH 完成 3 次重连，启动幂等、单控制端、键鼠与按住释放、缩放、隐藏恢复、会话发现和程序退出均通过。Ubuntu 的 `existing_window_smoke.py --controller-text` 与 `app_discovery_smoke.py` 通过，覆盖主窗口/进程归属、中文、原生剪切、复制粘贴和原进程在 Agent 重启后存活。

部署与服务验证：

- Mac 新版管理应用已打包并实际打开，显示统一“本机共享”和已保存设备选择。真实 Mac 服务的私有管理/发布 socket 均为 0600；连续连接后直接关闭的健康探测不再终止服务。发布 socket 拒绝远端修改共享开关和触发系统权限。初版服务曾因断开的健康探测触发 SIGPIPE 退出，已修复并实测其保持运行。
- Ubuntu 已备份并升级原 Agent、安装同产品 GTK 入口。在无活动应用会话时，将原 `systemd-run` 临时服务替换为 `~/.config/systemd/user/remoteapp-agent.service`，已 enable 且 active；原桌面 ChatGPT PID 437845 与飞书 PID 44108 仍存活。GTK 管理应用通过图形用户环境实际启动并保持 active。系统重启后的自动启动仍未实测。

最终开发产物 SHA-256：Mac launcher `05bc17642a16d26b40917a1f60b82a52444e3c054e40e2078583a7e74966a798`，Mac 发布辅助组件 `f1d3f72d1c29916deeb7469970d754ce486eb1c0ca15e607d44ebe5fac51b7fd`（开发资源与打包应用内副本一致），原 Mac 接收宿主仍为 `dcf74f48ea7ca51526a710d47e71db5d88242901c4e083b2473df729b244ad88`；Ubuntu Agent 的已安装文件与最终 release 产物均为 `44016c817913a94b3749d6e9a9df5629a7ccc75f88b33df6bd00de5b06957a48`。

用户已明确允许向 `chenrg@10.0.1.66` 共享本机应用目录、所选窗口画面、输入及主动剪贴板，并在系统设置开启两项权限。组件改由 LaunchServices 启动，使权限归属到实际共享组件。开发包临时签名更新曾导致系统保留旧授权，用户移除旧条目、重新添加当前组件后，真实服务的录屏与辅助功能检测均为 true，共享开启。没有修改系统权限数据库或借用其他程序的权限；开发包升级的授权限制见 [Mac 发布指南](mac-publishing.md)。

真实 Mac → Ubuntu 的画面部分已通过：`mac_to_linux_live.py --capture-only` 只匹配专用 `MacPublishingFixture` 窗口，在 Ubuntu 原图形用户环境运行实际 GTK 接收端，收到 SCK → VideoToolbox H.264 → SSH 返回通道的 1600 × 1184 解码图像，本次从接收端启动到首帧约 0.255 秒（不代表输入到显示延迟）。主动中断接收 socket 后，确认同会话恢复且收到新的解码图像；关闭接收窗口后原 Mac 测试窗口仍在。此模式不发送输入，也不会开启共享或授予权限。测试应用须通过 LaunchServices 启动，直接执行其二进制没有 NSRunningApplication 启动时间，无法通过窗口身份校验。

随后完整 `mac_to_linux_live.py` 在原桌面 GTK 接收窗口通过，使用上述固定发布组件，无需再次更新其签名或授权：

- 接收并显示真实 1600 × 1184 H.264 像素，启动到首帧 0.287 秒；这不是输入到显示延迟。
- Ubuntu 指针点击 Mac 原生按钮，计数恰好从 0 到 1；点击原生文本框后，GTK 输入上下文提交 `反向链路中文🙂 Mac → Ubuntu`，经 Mac 原生复制完整回传。
- Ubuntu 文本主动粘贴到 Mac，Mac 原生复制和剪切回传到 Ubuntu；剪切后再次输入 `剪切后输入正常🙂`，确认内容已删除且按键正确释放。
- 改为 1200 × 840 后收到相同尺寸的新解码像素；中断接收 socket 后同一 session 恢复，并收到新的解码图像。关闭 Ubuntu 接收窗口只释放控制权，Mac 原应用仍在。

鼠标排查中曾出现用户真实点击也无效的现象。最终日志定位为测试 fixture 的事件监控错误地读取鼠标事件的 `keyCode`，引发 AppKit 异常，中断事件分发；修复为只对键盘事件读取该字段后，坐标点击和真实双机点击均通过。该错误造成的早先“没有鼠标事件”记录不能用于判断发布组件的投递兼容性。修复只更新专用测试程序，未再次改动已授权的发布二进制。

本轮中文通过的是 GTK 输入上下文的程序化 commit 及原生文本回读，尚未验证 Ubuntu 物理输入法候选选择。反向 PNG、文件剪贴板已通过 GTK 接收组件的隔离测试，本轮双机验收覆盖文本，不能扩展为截图和文件已完成双机原生应用验收。原 Ubuntu ChatGPT、飞书的进程身份再次核对仍在，Agent 和 GTK 管理服务均 active。

并行链路验证通过：Ubuntu 原桌面 GTK 连续接收上述 Mac H.264 窗口 40 秒，期间在 Mac 运行 `native_session_smoke.py --reconnects 3 --detached-seconds 1`。正向真实 SSH/X11 的专用 xterm 完成键鼠、缩放、隐藏恢复、按住输入释放及 3 次断开恢复，反向接收保持同一连接代次且始终 ready。它验证了两个方向的传输并存，不能代替两个原生宿主同时交互或两个方向同时使用剪贴板的验收。

双向原生宿主同时交互、Ubuntu 物理输入法候选选择、物理断网、多台远端并发、复杂弹窗与长期稳定性仍未完成真实验收。

## 2026-10-22：统一传输、配对与 QUIC

两端加入公共 `remoteapp-network`，管理入口和原生接收器显式选择 QUIC 或 SSH；没有按客户端/服务端拆成两份产品。控制、每窗口可靠视频和文件传输分别使用 QUIC 流，设备证书、配对、撤销、地址和路由按 UUID 隔离。实现与使用边界见[统一传输指南](native-transport.md)。

构建和隔离检查：

- Mac 与 Ubuntu 根工作区各 **49 项通过、4 项 Linux 环境测试按原规则忽略**。Tauri 后端 8 项、前端 21 项通过，类型检查和生产构建通过；Rust 格式检查及网络组件 Clippy `-D warnings` 通过。Mac 的 `scripts/check.sh`、Swift 发布/接收编译、输入、剪贴板、SSH 认证和自动恢复回归通过；新增 Linux QUIC 接收测试另在 Ubuntu 执行通过。
- 三个真实本机 QUIC 节点验证双向调用、一次性邀请复用拒绝、证书不匹配拒绝、撤销一台设备不影响另一台，以及远端不得改变共享开关、权限或创建 SSH 返回路由。媒体测试验证元数据先于帧、H.264 顺序、失效几何/销毁窗口帧过滤。这里只模拟三台设备，不能称为三台物理设备验收。
- Python 生产 `Wire` 的 SSH/QUIC 路由隔离通过：同 UUID 可有两个显式入口，撤销 QUIC 不会自动退回 SSH。关闭连接时，即使父进程保持 stdin 打开，桥接子进程也会退出并向接收宿主交付 EOF。
- AppKit 的实际接收器经两个本机 QUIC 节点解码合成的真实 H.264 关键帧与 7 个依赖 P 帧；重连后核验红色像素、同窗口/同会话、丢弃离线输入且不重发启动。Swift 原生剪贴板适配器经独立二进制流往返大于 1 MiB 的 PNG、Unicode 文件名、目录与空文件。使用独立测试粘贴板和发布夹具。
- Ubuntu GTK/GStreamer 接收器分别经兼容 socket 和真实 QUIC 节点通过实际像素显示、H.264/SPS 边界、中文 commit、键鼠、文本/PNG/文件剪贴板与断线恢复。独立真实 Agent 的 H.264 测试经 QUIC 通过关键帧/P 帧、视频期间输入、641×483 奇数缩放、动态/静止重连关键帧；导出的 17 个 AU 在 Mac 全部硬件解码，核验响应像素、尺寸和非法 NAL 拒绝。

真实两台机器的传输验收：

- 使用任务私有目录、临时配对和两个新网络进程连接 `10.0.1.66`；现有 Agent 与已授权的 Mac 发布组件继续运行。临时邀请仅经已验证的 SSH 管理管道交给测试程序，业务 RWP/画面/输入走 QUIC，没有 SSH 回退。
- Ubuntu → Mac：SSH 与 QUIC 各运行一遍真实 X11/xterm 测试，均通过启动幂等、单控制端、实际键鼠、按住输入断开释放、PNG 尺寸、缩放、隐藏/重显、会话发现、3 次重连及关闭测试程序。SSH 在 QUIC 测试中仅用于检查测试标记和 X11 状态，不承载被测业务通道。
- Mac → Ubuntu：用户恢复本机共享后，QUIC 和 SSH 返回通道分别通过专用 Mac 测试窗口的真实 SCK → VideoToolbox H.264 → Ubuntu GTK 解码、点击恰好一次、中文/emoji 提交、双向文本复制/粘贴、剪切后删除和按键释放、1200×840 缩放、原会话重连及断开保留 Mac 应用。Ubuntu 接收端运行于独立 Xvfb；中文为 GTK 输入上下文的程序化 commit，不是物理输入法候选选择。
- 双向并行：Ubuntu 通过 QUIC 连续接收 Mac H.264 窗口 30 秒，同时 Mac 经同一对 QUIC 节点完成正向真实 xterm 键鼠、缩放、隐藏及 3 次重连。反向接收保持相同连接代次和 ready，随后自身重连也收到新解码帧。没有把它扩大为两边同时操作系统剪贴板或两边物理键盘同时交互。

Mac release 开发包及 Ubuntu 包构建通过。为保留正在运行的应用包和权限归属，Mac 使用独立 Cargo 输出目录，并核验新包确实包含发布器、接收器和网络组件。开发产物在 `dist/lan-remoteapp-quic-macos/LAN RemoteApp.app` 与 `dist/lan-remoteapp-linux-quic.tar.gz`；本轮未运行升级安装脚本。Mac 发布器二进制 SHA-256 仍为 `f1d3f72d1c29916deeb7469970d754ce486eb1c0ca15e607d44ebe5fac51b7fd`。新 launcher 为 `d1fe404d2a7f891f277d91e3426d402fcc74f7eaa43f399e9079aa573ce20314`、WindowHost 为 `5b7cb9eb6c23fda538b3f4dab890d479591ced0d0424ef5d8964b387971e4673`、网络组件为 `5166ac545d6acb42749e0b9193e55c76f847b0eb4671b33fa83ff0c496a89ff5`；Linux 压缩包 SHA-256 为 `35de78f1b0dea7fd5308f07819fcfb4651a4657ed50c6e95e9b7c9701af92520`。这些是本机开发构建，不能称为签名公证、CI 或生产验收。

性能对照追加：六轮共 540 个有效样本，动态窗口 SSH / QUIC 中位数为 93.01 / 113.83ms、P95 为 147.19 / 213.38ms；静止后输入中位数为 83.46 / 67.86ms。当前路径为 utun4，不能泛化为全部局域网。两种通道各 20 次逻辑会话恢复通过，物理断网/休眠与长期稳定性未测。完整方法、全部轮次和原始数据见 [SSH 与 QUIC 实机对照](performance/2026-10-22-ssh-quic.md)。

## 2026-10-22：QUIC 独立双向链路与产品 SSH 移除

删除前先完成 QUIC 的双向基线验证，随后移除公共传输层、Mac 启动器/WindowHost、Linux 返回路由中的 SSH，以及账号密码、协议选择和对应配置入口。新版仍为每个平台一个产品，同时发布和接收；设备配对、缓存、窗口和重连按 UUID 隔离。实现提交 `de1afb0`，真实 AppKit 夹具 `0cf7df3`，Linux 历史参数拒绝修复 `00d0248`。

删除后的双机业务测试关闭了任务专用 SSH master：Ubuntu GTK 编辑器经 QUIC 在真实 AppKit 中显示 H.264，中文、文本剪贴板、缩放、关闭及每轮 3 次原窗口/原会话恢复通过；Mac 原生窗口经 QUIC 在 Ubuntu GTK 中完成画面、点击、中文、文本剪贴板、缩放和恢复。双向并行保持 60 秒，正向交互及重连期间反向画面连接保持就绪。三个本机节点验证双向请求、多个设备独立路由、撤销隔离及拒绝旧返回路径。

Mac 完整 `scripts/check.sh` 通过：Rust 44 项通过、4 项忽略，前端 22 项及 Swift/AppKit 回归通过；Tauri 后端 5 项、工作区及 Tauri Clippy 通过。Ubuntu 44 项 Rust 测试、Python、三节点路由、GTK/QUIC 和 release 构建通过；因没有 rustfmt/Node，未将 Ubuntu 的完整脚本记为通过。两端新开发包已构建，未覆盖仍有用户会话的旧安装。测试条件、失败后复测、复现命令、产物哈希与未覆盖项见[独立验收记录](quic-only-validation.md)。本轮不构成性能提升、CI 或生产验收。

## 2026-10-22：两端正式安装升级至 QUIC-only

用户明确允许升级两端、重启服务和结束当前会话。本轮将上一轮已验收的 QUIC-only 开发包实际安装到 Mac 原应用路径和 Ubuntu 用户安装目录，先备份旧二进制/安装文件，再停止旧产品进程并启动新版。Mac launcher、WindowHost、发布器和网络组件，以及 Ubuntu Agent、网络组件、GTK 脚本均与构建产物哈希一致。Mac 发布器代码未变化，原共享开关、录屏和辅助功能授权继续有效；新版启动器已清理本应用的旧 SSH 密码文件，原 SSH 返回进程退出。

两端正式网络状态目录首次完成持久 QUIC 配对，使用已有设备 UUID；Mac 连接 Ubuntu `10.0.1.66:42424`，Ubuntu 保存观察到的 Mac 地址 `10.0.1.253:42424`。设备邀请仅经已验证的部署管道传递，未写入验收记录。一个产品继续同时发布和接收，无需另装另一个角色。

| 检查 | 实际结果 |
| --- | --- |
| Ubuntu → Mac | 正式 Ubuntu Agent、两端正式 QUIC 组件和真实 AppKit：H.264、中文/emoji、文本复制/粘贴/剪切、960×640 缩放、3 次同窗口/同会话自动恢复和关闭测试应用通过 |
| Mac → Ubuntu | 正式 Mac 发布器、两端正式 QUIC 和已安装 GTK/GStreamer：真实 SCK/H.264、点击、中文、文本剪贴板、剪切后删除、按键释放、1200×840 缩放、同会话恢复及断开保留应用通过 |
| 实际 Mac 安装包 | 新管理器显示“QUIC 设备连接”和 Ubuntu 已连接；读取 49 个已安装应用（含本次测试入口）。从管理器打开专用编辑器，实际打包宿主显示 2940×1610、200%、H.264，中文和 emoji 在画面及远端测试缓冲中均确认 |
| 网络组件重启 | 两端 QUIC 网络进程分别重启，设备 UUID、证书指纹和配对记录不变；Mac 管理器自动重新启动本机网络组件，原打包宿主继续显示原内容，新增输入到达远端并更新画面 |
| 重启后的反向链路 | 已安装 Ubuntu GTK 接收器重新收到真实 1200×840 H.264，之后同会话重连收到新解码帧 |
| 收尾 | 本次测试应用、临时桌面入口和部署文件清理，清理检查时 Ubuntu 远程会话为 0；正式 Agent 和 GTK 管理服务保持 active，Mac 新版管理器/发布器/网络组件保持运行，永久配对保留。用户随后新开的窗口未被清理 |

部署 SSH 只用于安装、启动 Ubuntu 测试及收取结果，业务协议和画面走 QUIC。任务专用 SSH master 最后已关闭，关闭后 Mac 仍能通过 QUIC 读取 Ubuntu 节点并刷新应用列表，最终实际界面显示已连接及 48 个已安装应用，测试入口已移除。没有重新引入产品 SSH 登录或返回通道，没有修改 EasyTier 设置。

旧安装备份分别位于工作区 `dist/upgrade-backups/macos-20261022/LAN RemoteApp.app` 和 Ubuntu `~/.local/state/lan-remoteapp/upgrade-backups/20261022-quic-only/`；备份不包含旧密码配置。当前 UI 版本号仍为开发预览 0.1.0，具体代码与文件身份以[部署记录和 SHA-256](validation-artifacts/2026-10-22-quic-upgrade.json)为准，[真实双向回归日志](validation-artifacts/2026-10-22-quic-upgrade-logs.json.gz)另存。本轮未重新测性能、三台以上实机、物理断网、休眠、签名公证、CI 或生产验收。

## 尚未覆盖

- 当前覆盖 xterm、独立 GTK 编辑器及原桌面 Firefox 的基础操作；现有 ChatGPT 的新版联调尚未完成。未完整验证复杂 GTK/Qt 应用、菜单树、透明窗口、GPU 程序及 Wayland 原生程序。
- 输入法基础预编辑/提交和主动双向文本、图片、文件剪贴板已实现并有独立测试；复杂中文输入法、精确候选位置、现有 ChatGPT 往返和附件界面、其他图像编辑器与文件管理器仍未完整验收。后台剪贴板同步不在当前范围。GTK 2× 重绘已验证；跨屏幕 DPI 热切换、Qt/传统 X11 应用、双屏、休眠与网络切换、生产性能和长时间稳定性尚未覆盖。
- 未做发布签名、公证、外部安全审计、CI 或生产验收。Ubuntu 已安装持久用户服务，尚未验证重启系统后的自动启动。Mac 发布辅助组件使用本机临时签名，不能据此宣称已完成发布签名。
- 会话与幂等表在内存；停止 Agent 会结束其子进程，不能将断线恢复通过解释为 Agent/系统重启后仍能恢复。

当前技术为配对 QUIC 可靠流、兼容 JSON Lines、H.264（PNG 回退）、XDamage / MIT-SHM 窗口采集（可回退 GetImage 轮询）、原生 GStreamer C API / OpenH264 软件编码与 Swift VideoToolbox/AppKit/CoreGraphics。QUIC 网络视频使用二进制负载，控制水位协调跨流顺序。Protobuf schema 为后续草案；WebRTC、QUIC DATAGRAM、Metal、精确远端文本上下文与文件拖放未实现。视频编码为有损 4:2:0；长时间稳定性、弱网丢包/拥塞和其他设备的性能尚未验收。


## 关联窗口与跨进程预览（2026-10-22）

本轮由飞书图片预览问题触发。Mac 的主窗口属于 PID 709，图片窗口属于其子进程 `Lark Helper` PID 65990；辅助进程是 accessory 应用，`NSRunningApplication.launchDate` 为空。Ubuntu 的主窗口属于 PID 44108，图片窗口属于其子进程 PID 1854186，且没有 `WM_TRANSIENT_FOR`、`WM_CLIENT_LEADER` 或 `WM_CLASS`。这说明只检查同一 PID、主应用启动时间或显式 transient 关系都会漏掉该场景。新版 Mac 扫描实际读到这两个窗口的有效内核身份。

上述飞书检查只读取窗口与进程元数据。用户手动打开图片，自动点击未作为成功证据；没有向聊天输入框写入或发送消息。后续交互和双机回归使用专用测试应用，不能将夹具通过写成全部飞书图片操作已验收。

实现分步提交：`fa21c65` 为 X11 跨进程跟随和 Mac 子窗口关闭，`06922fa` 为 GTK 多窗口接收，`0adc4f5` 为父窗口消失后的关联后代清理，`b9a3297` 为窗口级剪贴板失败处理，`2ba50db` 为多会话歧义拒绝，`dd4349a` 为 Mac 辅助窗口采集、输入和双机夹具。产品仍是一个程序双向使用，业务传输仍是 QUIC；SSH 只用于本次开发部署、执行测试与清理。

| 验证 | 实际结果 |
| --- | --- |
| Ubuntu → Mac，真实双机 QUIC | 实际 GTK 主窗口、显式对话框和无 transient 的独立子进程预览，经 H.264 显示为 AppKit 窗口；预览中文/emoji、复制、两次重连保留原生窗口、关闭预览后继续操作主窗口均通过 |
| Mac → Ubuntu，真实双机 QUIC | 真实 accessory 子进程经 SCK/VideoToolbox → QUIC → GTK/GStreamer；预览中文/emoji、原生复制、两次重连、独立关闭和断开保留源应用均通过 |
| Mac 本机生产发布代码 | 两个同 PID 独立主窗口隔离；辅助子进程单独采集、输入、复制；其他会话输入被拒绝；目录归属、重连与预览关闭均通过 |
| 三个真实 QUIC 节点 / GTK | 两个配对设备使用相同会话号和窗口号时，原生窗口、输入、解码器与关闭互不混用；迟到帧不复活窗口；窗口级复制失败只取消对应窗口；无窗口号的旧端失败也不会无限等待 |
| X11 隔离桌面 | 实际子进程创建窗口；伪造 PID/transient 不能越权；相同 PID 的其他主窗口不被接入；重连、中文、复制粘贴、独立关闭与原进程存活通过 |
| 内核身份和歧义规则 | PID/启动时间变化拒绝、窗口标识不重绑定、父窗口消失后的后代退役、同一应用多个会话近期输入时不推测弹窗归属，均通过 |
| 自动门禁 | Mac `scripts/check.sh` 完整通过（Rust 44 项通过、4 项按条件忽略；前端 22 项及构建；Python、Swift/AppKit 回归）；最终归属规则加固后另重跑对应 Rust/Swift 边界、Clippy、真实双机测试和 release 构建。Ubuntu Rust 47 项通过、4 项按条件忽略；最终根 workspace Clippy `-D warnings` 与格式检查通过 |
| 打包与包内检查 | Mac Tauri release 和 Linux 安装包构建通过；包内 Node/WindowHost 二进制与构建产物一致，Linux 接收源码与最终版本一致；交付包内 release WindowHost 和网络组件实际连接 Ubuntu 夹具通过 |

首次反向双机复制失败，原因是辅助窗口输入时只激活了主应用，未激活辅助进程的 Edit 菜单/响应对象。修复后本机和双机复制均通过；错误回包补充 `window_id`，接收端也兼容旧端没有窗口编号的失败。测试夹具同时修复了子进程退出清理、路径别名、事件监听保留以及隔离显示服务就绪检查，未把夹具故障归因于 QUIC。

可复现入口：`app_discovery_smoke.py`、`linux_receiver_smoke.py`、`mac_publisher_boundaries.py`；真实 Mac 发布代码使用 `mac_related_windows_smoke.py --directory /tmp/lra-related-mac --hold`。独立 Ubuntu 主机夹具为 `tests/fixtures/linux_related_host.py --directory /tmp/lra-related-linux`。在各自隔离状态目录启动网络组件并配对后，运行 `mac_related_receiver_live.py` 与 `mac_related_to_linux_live.py`；命令参数由各脚本的 `--help` 给出。这两个双机接收测试自身不调用 SSH。

开发产物为 `dist/lan-remoteapp-related-macos/LAN RemoteApp.app` 与 `dist/lan-remoteapp-linux-related.tar.gz`，**尚未覆盖当前运行的安装**。Node 的 ad-hoc bundle 校验通过；WindowHost 按既有流程提供未签名的应用模板，完整 bundle 签名检查不通过，Mach-O 校验和包内实际启动通过。不是正式签名、公证或生产发行产物。

边界：无法证明亲缘关系的外部应用/系统服务窗口、已经显示但无法归属的独立窗口，以及同一应用多个会话同时输入造成的歧义，不会自动接纳。没有完成三个物理设备并发、两个方向同时争用键盘/剪贴板、长时间压力、休眠唤醒、原生 Wayland 或所有应用兼容性验收；本轮未做性能对比，也未执行 CI。结构化条件、产物 SHA-256 与检查输出见 [JSON 记录](validation-artifacts/2026-10-22-related-windows.json)和[压缩日志](validation-artifacts/2026-10-22-related-windows-logs.json.gz)。

验收结束后已停止专用测试应用、发布器、接收器与网络组件，移除两端临时配对证书/状态及编译缓存，并关闭本次开发 SSH master。原 Ubuntu Agent 仍为 active；原 Mac 发布器可访问，共享、录屏与辅助功能状态正常。

## HexHub 启动停在 Logo（2026-10-22）

实机复现为 Ubuntu 已创建进程和独立会话，但前 15 秒没有窗口事件；随后只有 600×330 的启动 Logo，1400×815 主窗口保持 `IsUnMapped`。不是 QUIC 断链：同一连接可以接收 Logo 的 PNG。捕获启动日志后发现独立 D-Bus 的 `org.freedesktop.secrets` 激活超时，约 25 秒后出现 `OSCrypt tried Libsecret but couldn't initialise`。GPU 初始化也有警告，但在成功组仍然出现，不能据此认定 GPU 是阻塞原因。

同一 Ubuntu、HexHub 安装、用户资料、Xvfb 显示、工作目录、缩放和 `NoNewPrivileges=1` 下，仅改变应用的会话总线连接，依次观察：

| 会话总线条件 | 实际观察 |
| --- | --- |
| 原有独立 `dbus-run-session` | 约一分钟仍未显示主窗口；测试结束时停止自有进程 |
| 直接连接当前用户桌面总线（仅诊断） | 主窗口正常映射，10 秒检查时已显示 |
| 每会话过滤代理，仅允许 Secret Service | 首次约 1 秒采样时主窗口已显示；连续观察 31 秒保持正常 |

以上为定位故障的单次对照，非启动性能基准。最终实现采用第三组，默认应用继续使用独立总线。没有修改 HexHub 程序、用户资料、密码存储策略或系统密钥配置，没有添加禁用沙箱的参数。

验证通过：根 Rust workspace 测试与 Clippy `-D warnings`；Mac WindowHost 编译和自动重连回归；三节点 QUIC 路由隔离回归；Ubuntu `session_bus_smoke.py`（仅伪密钥服务）、`app_discovery_smoke.py`、`stale_launch_smoke.py`。初版总线测试夹具未带入 Openbox 主题目录，导致无窗口；补齐测试资源后通过，产品代码未因此调整。

已备份并更新 Ubuntu 的实际 `remoteapp-agent.service`，安装二进制 SHA-256 为 `9aa7e1e7ed602f669a8036d2261ebe7018d4fe15ed8d4f8a4047ecbb6cdb5e80`。从当前运行的 Mac 启动器点击 HexHub 后，实际 AppKit 窗口显示完整主界面及应用自己的更新提示，副标题为 **2940×1604、界面 200%、H.264**。本轮未操作 HexHub 中的账号、数据库连接或更新按钮；窗口保留供用户使用。Mac 接收端使用当前已有版本，本次新增的错误提示源码已编译但未重新打包安装。没有进行完整双向 E2E 或长期压力测试。

## 原窗口优先、像素与 GNOME Wayland（2026-10-22）

根因和逐层尺寸证据见[窗口像素与缩放](window-resolution.md)。原飞书是原桌面接管：1200×700 请求能到达真实窗口与 PNG，2940×1660 请求在窗口管理阶段就停在 1920×968；旧 Mac 自动模式继续铺满，放大并改变比例。原“100%”来自固定元数据，不是应用 DPI 测量。Firefox 是原生 Wayland，旧 X11 发现路径看不到原窗口，而新启动转交给已有实例后退出又被误报为成功。

本轮提交：`39cdb9a` 已有应用优先与失败提示；`3017564` 等比绘制、实际像素和缩放状态；`29f5946` 重连标题回归；`8badaf0` 仅新飞书实例的渲染器缩放参数；`0cdeff7` 隔离夹具退出顺序；`44c459c` GNOME 原窗口、PipeWire 及合成器尺寸控制；`6196eec` 保留活动服务的延期升级。

验证结果：

- Mac `scripts/check.sh` 完整通过：Rust 49 通过、4 忽略，前端 24 通过，Vue 类型/生产构建，Swift 发布器/宿主、Retina 与实时 resize、旧几何输入隔离、剪贴板顺序、自动重连、两个实际 QUIC 节点的 H.264 解码和独立二进制流回归通过。Clippy 全 workspace / all-targets `-D warnings` 通过。
- Ubuntu workspace 52 通过、4 忽略；Agent 显式包含 Linux 编码测试 15/15 通过。应用发现、原窗口输入/Unicode/复制/剪切/重连回归通过。Wayland 夹具验证原 PID/内容、PNG 1200×700/800×500、H.264 960×540、尺寸限制、租约/范围拒绝、未授权输入拒绝、原生剪切在删除前拒绝、重连复用。Xwayland 采集实际 2940×1660、2800×1500，并核对离屏客户点映射。上述 GNOME 测试在私有合成器中运行，没有接管真实 Firefox。
- 真实 Mac GUI 使用原飞书会话测试窗口模式、全屏、放大及断开：远端旧服务仍返回 1920×968，新宿主均等比显示且报告实际/目标。新独立 XTerm 目标 2940×1604，收到 2938×1603，符合字符网格取整；最后正常退出自建 XTerm。原 ChatGPT、ToDesk、HexHub、飞书和计算器五个会话仍保留，无测试控制端。
- Linux 安装生命周期测试通过：活动服务时普通安装在写入前拒绝；延期安装不 stop/start/restart，运行中旧二进制 inode 保留。Mac 和 Linux 开发包均构建成功，未做签名、公证或 CI。

过程中的失败也保留：一次临时目录清理与子进程写入竞争已修复后复跑通过；首次临时源码包漏复制图标导致打包失败，补齐图标后成功；直接从 SSH tty 启动私有 GNOME 出现窗口/握手超时，从用户 manager 启动复跑 4.657 秒通过，并为脚本补充运行上下文提示。这些不能当成产品 QUIC 性能或真实 Firefox 验收结果。

部署时保留原工作：Ubuntu 文件已通过 `--defer-restart` 安装，备份为 `/home/chenrg/.local/state/lan-remoteapp/upgrades/wayland-20261022-203949`。Agent PID 2102443、飞书 PID 44108、Firefox PID 2264753 及各自启动时间均未变；新 Agent 的 SHA-256 为 `21df5f150e94e5715234e3c0f01c02808adb60f80a2a618995907823d492db74`。扩展已安装并加入 enabled-extensions，当前 GNOME `GetExtensionInfo` 仍为空，需要下次图形登录才识别。没有自动注销、重启旧服务、退出飞书或修改全局缩放。

剩余实机验收：激活新扩展与 Agent 后的真实 Firefox 原窗口/账号/标签页、原飞书大像素重绘与鼠标坐标、新飞书 2× UI、多显示器和分数缩放；原生 Wayland 图片/文件剪贴板与安全剪切尚未实现。Mac 本机共享保持原来的关闭状态，没有将构建通过写成双向实机验收。所有条件、产物校验和及日志见 [JSON](validation-artifacts/2026-10-22-window-resolution.json)和[压缩日志](validation-artifacts/2026-10-22-window-resolution-logs.json.gz)。


## 2026-10-22 清晰度与 Snap 启动回归

- Mac `bash scripts/check.sh` 全部通过，包含 24 项前端测试、AppKit 原始像素尺寸/Retina 输入映射、重连与双节点 QUIC；`cargo clippy --workspace --all-targets -- -D warnings` 通过。受限进程不能使用系统剪贴板/VideoToolbox 时的首次执行失败，已在正常系统服务访问条件下重新通过；不算作应用自身通过。
- Ubuntu 真实 GStreamer/OpenH264 输出测试验证：静止刷新 PNG 与编码前原像素生成的 PNG 字节完全一致；下一帧继续原 H.264 流；几何变化取消待发旧刷新；未协商的 H.264-only 接收端不接收 PNG。
- 两个隔离 QUIC 节点的 `video_stream_smoke.py` 通过，导出 19 帧。Mac `video_decoder_smoke.py` 成功解码 18 张 H.264 硬件帧与 1 张 PNG，验证无损刷新后的 P 帧连续性、奇数尺寸和重连。该测试不等于真实 Firefox/飞书的视觉验收。
- `snap_service_launch_smoke.py` 在 Ubuntu 真实 Snap 下通过：旧 `NoNewPrivileges=yes` 策略稳定触发 snap-confine capability 拒绝；相同 `--version` 命令在修正后的用户服务策略下成功。全程不创建浏览器配置。安装生命周期隔离回归仍通过。

上述新版本现已部署。经用户保存工作、授权重新登录并恢复已选 GNOME 扩展，PaneFerry 扩展处于启用状态；系统仍为 GNOME 50.1 / Wayland。新独立飞书真实客户区为 2940×1604，带 2× 渲染参数，用户确认“清晰很多了，可以接受”。由于电脑工具未获准读取飞书画面，该项视觉结果以用户反馈为依据。

真实原生 Firefox 的同一 PID/窗口接管、1200×700 接收、PNG 无损刷新、指针、整段粘贴和回车导航已验证。自动化逐字输入仍有冒号缺失的未定位现象，不能将上述检查写成完整输入验收。当前原生 Wayland 窗口流仍受完整采集范围限制，未达到大 Mac 窗口的 Retina 像素目标；没有改用独立 Firefox 配置、切换桌面或全局缩放。完整边界、进程身份与二进制校验和见[激活后实机记录](window-resolution.md#激活后的实机结果2026-10-22)和[结构化记录](validation-artifacts/2026-10-22-window-activation.json)。此前“尚待激活”的段落是历史检查点，不是当前部署状态。

## 2026-10-22 后续：大窗口 Retina 与连续输入

提交 `afcaa7e` 使用每个租约独立的临时高 DPI 输出，让原生 Wayland 应用重新渲染，再创建窗口采集流；提交 `7bd8439` 把文字提交与主动粘贴分离，并同步 EIS、Clutter stage 和 text-input。两者按平台能力处理，不新增应用名称判断或 Firefox 配置。

| 检查 | 结果与范围 |
| --- | --- |
| 原生 Wayland 实际像素 | 私有 GNOME 50.1 中 PNG 为 1200×700、2940×1604、2940×1846、800×500；应用报告 2× 密度，另一个应用仍为 1×；重连后 H.264 960×540 正常 |
| 连续文字和顺序 | 三次完整独立回归，每次三轮快速全选、连续英文/标点/中文/emoji、随后立即回车；文本逐字一致，输入不修改剪贴板。无 text-input 焦点时明确拒绝且不修改内容，主动整段粘贴仍正常 |
| 旧问题对照 | 模拟应用延后 150ms 读取剪贴板，旧路径三次均把 `about:newtab-0123456789` 变成 `ut:newtab-0123456789999`。中间版本只等 GLib idle 仍出现“全选晚于文字”，补齐 EIS 与 stage 完成确认后通过三次复测 |
| 多设备与窗口隔离 | 两个并发租约占用不同输出，错误 owner/PID/窗口拒绝；释放恢复原几何/密度，空闲撤回输出，重连保留原进程及内容；物理显示器原布局不变 |
| X11 回归 | 原窗口中文、复制/粘贴/剪切、顺序、重连及进程保留通过；Xwayland 的 2940×1660、2800×1500 原始 PNG 与坐标换算通过 |
| 门禁 | Mac `scripts/check.sh` 通过：Rust 49 通过/5 忽略、前端 24 通过、Swift/AppKit、重连和两个隔离 QUIC 节点回归；Mac Clippy `-D warnings` 通过。Ubuntu workspace 52 通过/5 忽略；最终授权检查补丁后 Agent 14 通过/2 忽略、Python 授权 4 通过。Ubuntu 未安装 cargo-clippy，该项未执行 |
| 构建 | Ubuntu 发布/接收统一安装包、Mac WindowHost 和启动器 release 成功；新 Mac 完整包另存并通过 ad-hoc `codesign --verify --deep --strict`，未公证。Linux 包内新增 JS 和二进制与构建源/产物一致 |

三次完整隔离 GNOME 回归耗时 21.333、17.014、18.358 秒；整个测试进程组峰值内存约 2.7–2.8 GiB，含独立 Shell、应用与多个高 DPI 输出。这不是单个 Firefox 的资源或输入延迟基准。测试输入通过自有 Mutter 会话和生产 EIS 类驱动，未冒充真实用户 Portal 授权；Agent 未获授权的键、文本和粘贴均被拒绝。

**此次新改进尚未激活到真实桌面。** GNOME 50 会缓存已导入的扩展模块，禁用/启用不能加载新代码；当前 Agent 又拥有正在使用的独立飞书进程。为遵守保留会话的要求，未注销 GNOME、未重启 Agent、未关闭 Firefox/飞书，也未覆盖正在运行的 Mac 应用包。Firefox PID 2973421/启动时间 29932989、飞书 PID 3056368/30061642、Agent PID 3032522/30026538、Shell PID 2904453/29789695 均保持。没有读取或更换 Firefox 账号资料、标签页配置。

待切换的 Mac 包为 `dist/retina-input-20261022/窗渡 PaneFerry.app`；Ubuntu 包在 `/home/chenrg/.local/state/lan-remoteapp/upgrades/retina-input-20261022/paneferry-linux`。需要用户安排保存工作后的激活，再核验真实 Firefox 的大窗口、连续输入、原账号及标签页；不能把 GTK 夹具通过写成 Firefox 已验收。Mac 本机反向发布、多物理设备并发、混合/分数缩放、长期压力和 CI 本轮未验收。结构化证据、日志摘要与包校验和见[记录](validation-artifacts/2026-10-22-retina-input.json)；完整本地日志保存在上述 Mac 包同级的 `validation/`。

用户随后明确选择“保留当前会话，稍后再切换”。激活状态记为用户暂缓，新版安装包保留；没有安排自动切换，待用户再次要求后继续激活与实机验收。

### 2026-10-22：保留会话时补齐 VPN 开机启动

用户反馈重启后 VPN 难以恢复。检查发现 EasyTier 当前连接由 `easytier-recovery.service` 临时单元提供，单元位于 `/run/systemd/transient/`，网络配置位于 `/run/easytier-recovery/network.toml`，均不会跨重启保留。RustDesk 系统服务已启用开机启动；有线连接 `netplan-enp1s0` 已自动连接且不限制登录用户。

已在 Ubuntu 写入同名持久单元 `/etc/systemd/system/easytier-recovery.service` 和开机依赖链接；配置原样复制到 `/etc/easytier/recovery/network.toml`，仅 root 可读写（0600），目录 0700，网络密钥未输出或写入仓库。持久单元等待 `network-online.target`，使用原二进制和网络配置，退出后每 5 秒重试。没有启动第二份相同网络、没有重启现有服务或注销桌面。`systemd-analyze verify` 通过，排除临时目录的开机单元检查返回 `enabled`，当前 EasyTier PID 2900526 保持且为 active。运行中的临时单元仍承载当前连接，持久单元供下次开机使用。

此次仅验证持久配置、开机依赖和当前连接保留；尚未重启验收，也未验证 RustDesk 在登录界面的实际控制能力。此项不改变 PaneFerry 新版暂缓激活的决定。


## 2026-10-23：按用户要求回滚，Ubuntu 运行会话暂缓切换

用户要求恢复到“那就按统一方案改，覆盖 Wayland 和 Xwayland…”这条指令时的状态，随后明确选择“还有任务运行，先保留 Ubuntu 会话”。因此本轮仅完成代码与 Mac 运行程序回滚，**整套回滚尚未完成**。

代码通过提交 2fd332f 撤销 9b79da8..ca3ded1，提交后的树与统一 DPI 改造前 9b79da8 完全相同；这条记录另行提交，不属于原代码。原改动和证据仍在 Git 历史与 codex/pre-unified-rollback-20261023 备份分支，没有强制重置或覆盖用户未提交工作。VPN 持久化记录位于目标之前，保留。

Mac 已从 dist/activation-backup-20261023-100931/窗渡 PaneFerry.app 恢复到原活动路径并启动，使用当时实际运行的包，没有激活当时另行暂存的 Retina/input 包。旧备份缺少完整外层资源封印，恢复后续签外层 ad-hoc 签名；签名会改变 Mach-O 签名/链接元数据，不能直接把原始文件 SHA 当作签后相等。已核对签名前四个组件与旧包一致、签后启动器 15 个有文件数据的 Mach-O 代码/数据 section 全部相同、网络与 WindowHost/Node 全文件 SHA 不变，外层深度/严格验签通过。没有为了通过验证编写新产品修复。回滚前的新运行包也已备份。

Ubuntu 没有替换已安装文件、重启服务或注销；Agent 仍是新版 da9c08…，窗口桥仍报告版本4。Agent1007878、网络995120、GNOME998690、飞书1034686、ChatGPT1002994、EasyTier2900526、RustDesk52713 的 PID 与内核启动时间未变，账号目录未修改。Mac Node15189 保留。整机未重启。用户保存任务并安排一次桌面重新登录后，仍需恢复 Ubuntu 旧服务/窗口桥，不能把当前混合运行状态称为整套回滚完成。

回滚源码的 scripts/check.sh 通过，170.96 秒：Rust49通过/5忽略、前端24通过，以及 Swift/AppKit 和隔离真实 QUIC/视频/二进制传输。恢复的 Mac 网络组件与未切换的 Ubuntu 真实 QUIC 握手、52项应用、窗口、会话列表可读，配对身份保留。本轮未操作真实应用做画面或长期稳定性验收，未据此宣布闪退已解决。校验、日志、备份与未完成范围见[回滚记录](validation-artifacts/2026-10-23-rollback.json)。

## 2026-10-23：按 Mac 逻辑尺寸适配，保留正在运行的 Ubuntu 会话

用户改为采用逻辑窗口大小匹配、等比显示与对应鼠标坐标的方案，并要求保留账号、会话和当前任务，不重启电脑。提交 `249a02e` 仅修改 Mac 接收端和启动器的显示策略；没有恢复此前撤回的 DPI 切换请求，也没有新增应用名称判断。

原自动模式使用 Mac 内容区 points × Mac backingScaleFactor 请求远端像素；例如 1470×802 点的内容区在 Retina 上会请求 2940×1604，即使源应用仍为 1×。本轮改为 points × 源窗口已报告的 scale_factor：源 1× 请求 1470×802，源已为 2× 时请求 2940×1604，两者都对应约 1470×802 的逻辑布局。只发送原有 window.configure；不发送 window.viewport 或改变远端缩放。新启动默认请求 100%，已有会话仍沿用原缩放。保留实际画面等比显示和鼠标按图像矩形换算的实现，并扩大回归。标题区分本机逻辑点、实际接收像素和未匹配的目标，修正了源 1× 在 Retina 上被误报为达到像素预算的问题。

| 验证 | 结果与边界 |
| --- | --- |
| Mac AppKit | 源 1×/2× 下同为 1470×802 逻辑大小；拖动、旧尺寸回包、固定/自动切换、留边、中心/边缘坐标、越界拖动释放、旧画面与新几何不一致时拒绝新点击通过 |
| 当前 Ubuntu 版本兼容 | 在私有 GNOME 中使用已安装 Agent 和复制的 v4 窗口桥，Wayland/Xwayland 都收到 1470×802、900×600、1470×900、700×500 的真实 PNG；源缩放保持 1×，重连复用同一进程、内容和会话 |
| 旧 Agent 兼容 | 使用激活前 Agent 备份及当前源码 v2 桥的隔离组合；Wayland 源 2× 接收到上述逻辑尺寸的两倍像素，Xwayland 源 1× 收到同尺寸像素；逻辑布局与会话内容保持。该组合不等于旧生产环境完整复现 |
| 项目门禁 | scripts/check.sh 通过：Rust 49 通过/5 忽略、前端 24 通过、Swift/AppKit、重连、H.264、两个隔离 QUIC 节点及二进制剪贴板；独立启动器 5 个 Rust 测试、格式检查和 Clippy all-targets -D warnings 通过 |
| 打包程序 | Release 窗口程序和按启动器方式复制出的命名入口均通过隔离 QUIC/H.264 启动检查，保持运行并请求 1470×802。此为测试窗口，不是 Firefox/飞书闪退的实机验收 |
| 部署 | Mac 启动器和 WindowHost 已替换并启动；完整包 ad-hoc 深度/严格验签通过。原网络进程 37982、Node15189 保持，文件 SHA 不变。Ubuntu 没有替换文件、重启服务或注销 |

Ubuntu Agent1007878、网络995120、GNOME998690、飞书1034686、ChatGPT1002994、EasyTier2900526、RustDesk52713 的 PID 和内核启动时间在更新前后相同。真实 QUIC 连接、52 项应用、运行窗口和 4 个原会话列表读取正常。原账号和配置目录未修改，未输入真实应用或关闭其窗口。旧 Mac 包备份在 dist/logical-size-20261023/previous/，新包与校验在同级目录。

此次没有操作真实任务窗口验证视觉效果、用户桌面的实际鼠标注入、系统全屏切换、多物理屏幕或长期稳定性；这些不能由夹具通过替代。1× 源画面显示在 Retina 上仍会放大，不能宣称获得原生 Retina 细节。协议仍沿用已有 1×/2× 源倍率，没有新增分数缩放协商。之前的 Ubuntu 整套回滚继续按用户要求暂缓，本轮 Mac 显示更新不依赖它。完整校验和日志见[结构化记录](validation-artifacts/2026-10-23-logical-window-size.json)和[压缩日志](validation-artifacts/2026-10-23-logical-window-size-logs.json.gz)。

## 2026-10-23：GNOME 桌面崩溃，停止窗口桥并修复失效窗口清理

用户随后报告 Ubuntu 桌面重启。11:37:43 的 GNOME 日志明确记录 SIGSEGV，JS 堆栈指向已部署 `virtualOutput.js:126` 的 `root.move_to_monitor()` 和第 107 行的异步清理。原生 core 的 GJS/FFI 调用进入 libmutter-18，故障指令在读取 monitor 字段后访问空指针偏移 0x18。窗口已经 unmanaged，JS 包装对象仍存在，原来的 try/catch 无法拦截原生段错误。[Mutter 50 源码](https://github.com/GNOME/mutter/blob/50.0/src/core/window.c)也明确区分了可返回 -1 的 get_monitor 与直接解引用 monitor 的 move_to_monitor_internal。

这属于 PaneFerry 窗口桥引起的桌面崩溃，不能将责任归于网络或用户操作。整机启动时间仍为 10 月 19 日 10:26，Agent、网络、EasyTier 和 RustDesk 保持原进程；旧 GNOME998690、飞书1034686、ChatGPT1002994 已退出，新 GNOME 为1309605。上一节所述会话保留仅是 11:27 更新核验当时的状态，**不代表之后持续稳定，更不代表此次任务已恢复**。本轮没有修改应用账号、配置或标签页文件；未确认中断任务能否恢复。

先确认新桌面只有物理 DP-2、没有遗留虚拟显示器，再单独禁用 paneferry@local，已核验 INACTIVE。其余扩展、桌面、Agent、网络和用户应用均未由本轮重启。依赖此窗口桥的远程接管暂时不可用。

提交 `51d43d9` 在窗口开始 unmanaging 时立即撤销可操作的 root 引用，并在原生操作前检查 monitor。这个观察器独立于 lease，覆盖空闲释放已移除 lease.output、异步清理仍未完成的情况。创建过程跨异步边界再次检查窗口有效性，关闭操作保持幂等，串行清理并等待 connector 消失；窗口已关闭时仅回收虚拟显示器，不再移动失效窗口。没有修改应用缩放、账号、输入协议或做应用名称适配。

| 验证 | 实际结果 |
| --- | --- |
| 旧版隔离复现 | 测试专属 GNOME1351980 在第一次关闭夹具窗口后崩溃，内核记录与生产相同的 libmutter 偏移 0x120aea / 地址 0x18；测试收到 DisplayConfig 超时，退出1。系统产生 Apport 通知，正式桌面1309605保持运行 |
| 修复版生命周期 | 已部署 v4 的复制件只替换 virtualOutput.js：3次正常关闭、3次创建期间进程退出，以及活窗口的断开、空闲回收、禁用扩展均通过；旁边的夹具进程和内容保持。当前源码 v2 桥搭配旧 Agent 的隔离组合也通过 |
| 逻辑尺寸回归 | 修复后的 v4 复制件，Wayland/Xwayland 均收到1470×802、900×600、1470×900、700×500实际像素，源倍率保持1×，重连复用同一进程、内容与会话 |
| 本地门禁 | 新增11项生命周期竞态检查；完整 scripts/check.sh 退出0，Rust49通过/5忽略、前端24通过，Swift/AppKit、重连和隔离QUIC/H.264通过 |

远端测试使用私有 D-Bus、HOME、配置和无头 GNOME，限制内存4G、CPU200%、运行时间120秒；没有操作真实飞书或 ChatGPT。Linux 复制件测试的内存峰值2.2G。旧版只复现一次，不在正式桌面重现。

修复 **尚未激活到正式桌面**。已保存到 `/home/chenrg/.local/state/lan-remoteapp/upgrades/window-lifecycle-20261023-1154/`，同时保留原扩展副本；manifest确认只有virtualOutput.js变化。正式安装文件仍未覆盖，扩展保持停用。GNOME缓存已导入模块，同一桌面里禁用再启用不能证明新源码生效；遵守保留当前任务的要求，本轮没有注销或重启电脑。原先的Ubuntu整套回滚仍未完成，不能借本补丁悄悄切换Agent。

清晰度改进暂缓；此次没有声称解决1×源在Retina上的细节不足，也没有把隔离回归当成真实应用或长期稳定性验收。事故证据、校验和、边界见[结构化记录](validation-artifacts/2026-10-23-window-lifecycle-crash.json)，测试输出见[压缩日志](validation-artifacts/2026-10-23-window-lifecycle-logs.json.gz)。原始core和应用私密内容没有复制进仓库。


## 2026-10-23：Mac 可选 PNG 清晰对照，H.264 保持默认

用户要求只改 Mac、增加统一 PNG 模式并对比清晰度和流畅度，保持窗口大小、比例、鼠标映射，禁止操作 Ubuntu 桌面或启用窗口桥。`d100138` 增加显示菜单和原会话重连切换；`8b7a418` 增加完全离线的接收端对比工具。用户随后质疑 PNG 的必要性，`c0dd248` 恢复 H.264 默认，PNG 仅作可选对照。产品改动仅限 Mac 的 main.swift 和 DisplayQuality.swift，没有应用名称分支，也没有修改 HostedWindow、SurfaceView、RenderGeometry 或 Linux 组件。

完整 scripts/check.sh 通过（Rust 49通过/5忽略、前端24通过、Swift/AppKit、两个隔离 QUIC 节点、视频和二进制剪贴板）；最终默认值修正后重新运行画质回归和 release 构建通过。PNG→H.264→PNG 保留同一 session、NSWindow、关联窗口、固定/自动模式及鼠标中心坐标；模拟断线后保持选择，无 H.264 能力时回退 PNG，剪贴板忙时禁用切换。真实本机 QUIC 测试也核对 H.264→PNG 的原会话接续和 PNG 原始像素，没有 app.launch。打包 PNG/H.264 入口保持运行并请求 1470×802。

Mac 已安装最终 H.264 默认版本。原 Node15189、网络37982、启动器49414 的 PID和启动时间保持；网络与 Node文件SHA不变。只用目录交换更新包，旧映射文件保留在 dist/png-quality-20261023/running-before/，没有原地重写正在执行的文件。签名深度/严格检查通过；启动器代码未重新编译，重新封印使签名元数据改变。原包、新包、校验和、安装记录在 dist/png-quality-20261023/。

本轮没有访问 Ubuntu、重启/注销任何桌面、启用窗口桥、修改账号配置或操作真实应用。此前窗口桥停用和 Ubuntu 回滚暂缓的状态保持，不能以本地回归替代真实飞书、GPT 或 Firefox验收。PNG只是避免视频压缩损失，不能增加源图细节。[对比表、复现方法与限制](png-quality-comparison.md)，[结构化记录](validation-artifacts/2026-10-23-png-quality.json)。


## 2026-10-23：900×700 逻辑窗口隔离试验

按用户给出的六步流程，提交 `87d72fd` 增加 900×700 定点回归；没有修改产品代码或启用用户 GNOME 窗口桥。Mac AppKit 测试在源 1×/2× 时分别发送 900×700/1800×1400 `window.configure`，新画面到达后中心鼠标坐标分别为 450×350/900×700；没有改变窗口比例或发送全局 DPI 请求。

Ubuntu 使用正在安装的 Agent 二进制和先前暂存、已修复失效窗口清理的 v4 桥**复制件**，在私有 D-Bus、GNOME、Xvfb 和 GTK 小窗口中运行，限制 4 GiB 内存、200% CPU、130 秒。明确请求 Wayland 1× 时，900×700 逻辑窗口收到真实 900×700 PNG；请求 Wayland 2× 时，GTK 报告 2×，相同逻辑窗口收到真实 1800×1400 PNG，GTK 子控件重新分配为 900 逻辑宽。Xwayland 两次均为 1×、900×700 PNG，子控件也按 900 逻辑宽重排。两端夹具的进程、内容和会话在重连后保留，私有虚拟输出清理完成。

GNOME 正式桌面 PID1309605、Agent1007878、ChatGPT1314034 的启动时间保持；`paneferry@local` 前后均为 INACTIVE，只剩正式一个 GNOME Shell。没有注销、重启、切换真实应用或账号。本结果表明逻辑尺寸重排已经成立，Wayland 明确请求 2× 时能产生真实 2× 源像素；它不能证明当前默认 1× 连接或 Xwayland 已有 Retina 清晰度。H.264 实机清晰度、用户飞书/GPT/Firefox 和 Portal 输入仍未验收。[结构化试验记录](validation-artifacts/2026-10-23-900x700-probe.json)。

## 2026-10-23：真实应用的独立 GNOME 重绘试验

在私有 D-Bus、HOME、配置和无头 GNOME 中，以 `gnome-text-editor --standalone` 打开临时文本；没有启动或读取用户现有应用。首次请求 900×700 逻辑尺寸时，未修补的桥虽然报告 1800×1400 PNG，画面右下仍为黑色，20 秒内未自行更新；重复同尺寸及等待 1 秒均无效。仅将逻辑尺寸暂调 1 像素再回到目标尺寸，真实应用即完整重绘。`8f66679` 将这一步限定在 Wayland 窗口首次使用某个私有输出时执行，按窗口跟踪，不改变 Xwayland 路径，也不触碰全局桌面缩放。

当前源码构建的 Agent 与桥在隔离会话中通过：900×700 点收到完整 1800×1400 像素，随后 850×650 点收到完整 1700×1300；同一编辑器 PID 保持，右下像素均为白色，输出释放后虚拟显示器清理完成。当前 Ubuntu 已安装的 v4 Agent 搭配同样修复的 v4 桥复制件也分别通过 1×/2×：900×700 点收到 900×700/1800×1400，后续缩放亦完整。[未修补首帧](validation-artifacts/2026-10-23-editor-2x-partial-before.png)、修补后 [1×](validation-artifacts/2026-10-23-editor-1x.png) 和 [2×](validation-artifacts/2026-10-23-editor-2x.png) 画面均保存在仓库；[结构化记录](validation-artifacts/2026-10-23-real-app-redraw.json) 包含运行条件与校验和。原有 Wayland/Xwayland 逻辑尺寸回归和完整 `scripts/check.sh` 通过。

Firefox 的 Snap 启动器要求会话 systemd，不能在该私有 D-Bus 中启动；Chrome 155 在该无头会话里于窗口创建前 SIGSEGV。这两项未进入 PaneFerry 采集，不能据此判断真实 Firefox、飞书或 ChatGPT 的画质。1×/2× 图片是原始 PNG 源像素，不是 Mac 端 H.264 显示验收；现有 Mac 启动仍默认请求 1×，现有 Xwayland 窗口仍是 1×。修复仅提交源码，未部署到正式 Ubuntu；正式 GNOME1309605、Agent1007878、ChatGPT1314034 保持，窗口桥仍为 INACTIVE，没有注销或重启。

## 2026-10-24：新独立 X11 会话的 DPI 同步

新增私有 Xvfb 的 96/192 物理 DPI 与 `Xft.dpi`，并调整 GTK/Qt 的通用启动环境；没有修改正式 Ubuntu 桌面的资源数据库或已有应用进程。Mac 现有 Retina 新启动请求会选择 2×，但优先接管的已有窗口仍使用其原密度。具体实现边界见[窗口分辨率说明](window-resolution.md#2026-10-24新独立-x11-会话的通用-dpi)。

| 验证 | 实际结果 |
| --- | --- |
| Ubuntu 隔离构建 | 仓库副本在 `/tmp` 下执行 `cargo build --locked -p paneferry-agent -j 2` 通过；没有替换正在运行的 Agent |
| Ubuntu 隔离 DPI | `hidpi_smoke.py` 通过：`xdpyinfo` 96/192 DPI，`xrdb` 的 `Xft.dpi` 为 96/192；同一 GTK 窗口逻辑尺寸 600×400，实际 X11 客户区 600×400/1200×800，Pango 逻辑字体高度均为 19；Xft 终端窗口 604×232/1144×460 像素 |
| Mac 全项目门禁 | `bash scripts/check.sh` 退出 0，Rust/启动器/Swift/AppKit/隔离 QUIC 与 H.264 回归通过；`git diff --check` 通过 |
| Clippy | `paneferry-backend-x11 --all-targets -D warnings` 通过。全工作区严格检查未通过：Agent 有 5 处此次改动前已存在的告警（dead_code 2、needless_lifetimes、if_same_then_else、assertions_on_constants）；仅对这四种既有 lint 放宽后，Agent `--all-targets -D warnings` 通过 |
| 正式服务保护 | 测试结束后 ChatGPT PID 14785 仍在；`remoteapp-agent.service` 与 `paneferry-network.service` 仍为 active。没有注销、重启、切换正式 Agent 或读取账号内容 |

上述验证证明新私有 X11 应用能收到真实 2× 源像素及稳定逻辑字号；未验证真实 Qt/Electron 应用、Mac 端 H.264 画质、当前桌面的 Wayland/Xwayland 窗口或长期交互。当前正式版本没有部署本改动，不能宣称用户正在看的 ChatGPT 已变清晰。

## 2026-10-24：仅已有窗口接管的画质定位

本轮初始 HEAD `3284dad`、工作区干净。只增加独立诊断和测试，没有修改正常启动、Xvfb、DPI、编码参数、协议、Mac 渲染或输入行为。结论为当前 ChatGPT 的 XWayland 1× 源被 Mac 2× backing 放大，另有可测编码损失；**未实现或部署同尺寸高清修复**。

| 验证 | 实际结果与边界 |
| --- | --- |
| 修改前/后全项目门禁 | 两次 `bash scripts/check.sh` 均退出 0；Rust 59 passed / 6 ignored，前端 32 passed；Swift/AppKit、连续 resize、旧帧、键盘/拖拽释放、关闭重连和隔离 QUIC/H.264 均通过 |
| Ubuntu 实际编码 | 私有仓库 workspace 测试、Agent/example 构建通过；Agent `--include-ignored` 为 25 passed / 0 ignored，包含实际 OpenH264 和源像素不变检查 |
| 同帧 A/B/C | 当前 ChatGPT 原图 1470×809 → 编码 1470×810 → Mac 解码裁回 1470×809；imageRect 对应 2940×1618 backing pixels，放大 2 倍；独立编码/离屏绘制，不是生产流同步截获 |
| 已有/新启动对照 | 相同 GTK 文本、逻辑 900×700、字体高度均 19；已有 PID 保留且源 900×700，新 PID 私有显示器源 1800×1400；帧 revision 与窗口元数据一致；错误 PID 和覆盖已有目录均被拒绝 |
| 新诊断工具自检 | `quality_sample_mac.py --self-test` 覆盖离屏绘制方向、两种 backing density 及留边位置，纠正新增工具的坐标翻转后通过；生产 SurfaceView 未改 |
| 正常启动回归 | 既有 `hidpi_smoke.py` 通过：私有 96/192 DPI、GTK 逻辑字体 19/19、Xft 终端 604×232/1144×460；与本轮 900×700 对照一起证明正常启动参数和逻辑字号保持 |
| 静态检查 | example 严格 Clippy、Python 语法、Cargo 格式和 `git diff --check` 通过 |
| 用户桌面保护 | ChatGPT 14785、GNOME 6098、Agent 1619731、网络 535589 的启动计数保持，服务 active，Agent 二进制 SHA 未变；未部署、注销、重启或改变 VPN |

未操作真实 ChatGPT 的中心/四角输入、拖拽/滚动、连续 resize、弹窗/transient、关闭或重连；没有对应生产交互验收。未重新验证隔离 GNOME 虚拟输出生命周期，本轮没有改动该路径。生产流 geometry_revision、实时编码 cap 和运行二进制精确源码 commit 未知。未测生产带宽/CPU/帧率/延迟，不以编译或离屏结果替代这些项目。

[完整证据和复现步骤](takeover-quality-diagnosis.md)、[结构化尺寸和误差记录](validation-artifacts/2026-10-24-takeover-quality.json)。真实用户画面只保留在本地忽略的私有目录，不提交 Git。

## 2026-10-24：同版本 ChatGPT 无重启密度试验

从干净的 `0e90121` 开始，仅新增隔离实验、像素测量和证据文档。正式 PID 14785 的可执行文件 SHA 与试验程序一致，打开的 app.asar 与安装包同 inode；版本为 26.1013.40934、运行时 42.3.0。未读取原 profile，未部署或重启桌面。

| 验证 | 结果 |
| --- | --- |
| 三组 Ubuntu 隔离试验 | 整理后的 `x11`、`gnome`、`gnome-fixed` 均完成，每组 PID/start_ticks/XID 保持；实际捕获尺寸严格校验。独立 PID/网络/IPC、隐藏宿主 home/run/tmp、私有总线及显示环境 |
| 无重启重绘 | 私有显示级通知和 GNOME 高 DPI 输出均使标题 239×26→478×52、按钮 340×48→680×96；逻辑尺寸、按钮位置保持 |
| 作用范围反例 | 同时改变旁观窗口倍率/布局及 XWayland 原输出坐标；固定共享密度时目标字形与 1× 原图完全相同，在相同逻辑区域内按钮变成 170×24。两种方式均不满足本任务范围 |
| Mac 同源解码/绘制 | 1×、真实重绘 2×、固定密度反例各 6 包 H.264 解码，尺寸全部保持；1200×800 points、2× backing 下放大比分别 2/1/1，后两者字形逻辑大小仍不同 |
| 修改前/后门禁 | 两次 `scripts/check.sh` 退出 0；Rust 59 passed / 6 ignored，前端 32 passed，Swift/AppKit/QUIC/H.264 回归通过；Python 语法及 diff 检查通过 |
| 正常启动对照 | `hidpi_smoke.py` 通过，私有 96/192 DPI，GTK 逻辑字体 19/19，Xft 终端 604×232/1144×460；产品启动和默认参数未改 |
| 诊断边界 | 错误程序哈希、覆盖结果目录、绕过外层命名空间直接调用内部模式、覆盖像素测量结果均拒绝 |
| 正式桌面保护 | ChatGPT 14785、GNOME 6098、Agent 1619731、network 535589 启动计数保持；服务 active，Agent 和已安装扩展 SHA 未变；没有剩余试验单元 |

初版夹具因嵌套 sandbox、缺失私有系统总线和输出移动尚未完成而失败；仅调整隔离夹具，1090×760 未达到 1200×800 的尝试明确拒绝。最终三组使用完成移动后再发配置的脚本。实验性 X11 输出释放后仍观察到几何/像素过渡错配，已记录，未当作恢复成功。

未验证原已登录 ChatGPT 的输入、菜单、transient、GPU、多屏、持续性能或生命周期竞态。实验截图只含新建离线登录页，不能替代生产验收。没有找到满足全部约束的逐窗口修复，故未修改产品。[详细报告](chatgpt-isolated-density.md)、[结构化记录](validation-artifacts/2026-10-24-chatgpt-isolated.json)。


## 2026-10-24：源端关闭与隐藏窗口的会话联动

`ea1cde4` 在收到 `session.exited` 或重连返回已结束/过期后关闭全部本地镜像、停止重连、断开桥接并退出 Mac 宿主；单个 `window.destroyed` 只关闭对应镜像，保留其他窗口。修正 `RWPTransport.alive`，读取真实子进程状态，避免退出后仍报告存活。

`3b51cd4` 为隐藏的源端主窗口保留本地窗口和“恢复源端窗口”按钮，停止旧画面输入、自动聚焦和尺寸请求；恢复需要显式操作，收到源端可见状态后继续输入。隐藏菜单和子窗口仍收起，本机最小化不被远端元数据取消。本机红色关闭仍仅断开并保留源端应用。X11 的显式 `window.focus` 会请求重新映射受控隐藏窗口；普通隐藏窗口输入仍被拒绝。

`27de848` 为私有 X11 会话记录实际出现过的非 popup 窗口，扫描遗漏时进一步核对 XID 是否存在。只有最后一个窗口确认销毁且 1 秒内没有替代窗口，才结束会话并清理其自有资源，解决应用进程在窗口关闭后继续存活造成的空会话。隐藏、最小化、扫描失败不作为退出依据；接管已有窗口和整桌面模式保持原有存活判断。

| 验证 | 结果与边界 |
| --- | --- |
| AppKit 输入与窗口测试 | 通过：隐藏占位、显式恢复、恢复前不发送输入、隐藏快照可恢复、本机最小化保持、源端关闭子窗口不结束其他窗口、本机关闭只断开 |
| 自动重连测试 | 通过：真实本地桥接子进程断线后同会话恢复；源端退出后窗口、连接、定时器清理并调用宿主退出；其他会话退出不影响当前会话；终态重连与重复清理 |
| Rust 生命周期测试 | 新增 3 项通过：最小化/隐藏与存活 XID 保留、多个主窗口与缓存 popup、窗口替换与扫描失败取消退出计时 |
| Mac release | `swift build -c release` 通过；release 二进制在两个隔离真实 QUIC 节点间收到 `session.exited` 后退出码为 0，没有从本机主动关闭；未安装到正在使用的应用包 |
| 项目检查 | `scripts/check.sh` 完成 Rust 62 passed / 6 ignored、前端 32 passed、Swift/AppKit、H.264 等检查；首次在最后的 QUIC 测试失败，因为复用夹具未更新新增事件的固定序号。改为当前流序号后，单独重跑自动重连、真实 QUIC 接收与二进制剪贴板回归均通过；未再次整套运行脚本 |
| Clippy | X11 后端 `--all-targets -D warnings` 通过；Agent 严格检查仍受已有 5 处告警阻挡（dead_code 两处、needless_lifetimes、if_same_then_else、assertions_on_constants），仅放宽这些既有 lint 后通过 |

本轮没有连接或修改正式 Ubuntu、替换正式安装包、重启服务或关闭用户应用。6 项依赖 Linux Xvfb/GStreamer 的 Rust 测试仍按项目配置忽略。真实 Ubuntu 最小化→远程恢复、关闭窗口但后台进程仍存活、已有桌面窗口与真实应用长期使用尚未实机验收；已将可选的 `native_session_smoke.py` 恢复步骤改成 `window.focus`，但本轮未运行该远程脚本。以上源码修复不会自动改变当前已运行的旧版宿主或清理旧进程。

## 2026-10-24：两端安装与真实跨机生命周期验证

经用户授权部署并实测，同时保留其他应用和会话。Mac 已将新版 WindowHost 安装到启动器应用包，通过目录交换保留旧文件映射，深度严格签名验证通过；原 Node、网络、启动器的 PID、启动时间和命令行保持，Node 与网络文件哈希未变。Ubuntu release 构建通过，新 Agent 文件已备份后原子安装，但正式 Agent 仍运行旧版：它持有 5 个会话，其中 4 个依赖其自有 Xvfb，当前没有跨进程交接机制，重启会违反保留会话的约束。因此这是 **Mac 已生效、Ubuntu 文件已安装但正式服务待安全切换**，不能报告两端正式服务均已升级。

实测使用已安装的两个新二进制：Ubuntu 新 Agent 在独立 HOME、私有 Xvfb/Openbox 和受限 systemd 单元中运行；两端另建临时网络身份与随机 UDP 端口，以真实 QUIC 传输至已部署 Mac release WindowHost。SSH 仅用于部署和读取测试状态。夹具 `tests/fixtures/window_lifecycle_fixture.py` 是无用户数据的 GTK 3 标题栏窗口；关闭窗口后故意继续 GTK 主循环，检验最后窗口关闭时的会话清理，而非依赖应用自行退出。另保留一个独立夹具会话作旁观检查。

| 实际操作 | 验证结果 |
| --- | --- |
| 点击画面右上方源端最小化 | GTK 报告 `iconified=true`；Mac 窗口仍在并显示“源端窗口已最小化或隐藏”和恢复按钮 |
| 点击本地“恢复源端窗口” | 同一源端 PID/XID 恢复可见，Mac 收到新 H.264 画面；无新应用启动 |
| 点击画面右上方源端关闭 | GTK 记录 `destroyed-process-still-running`；随后 Agent 清理该进程与会话，Mac WindowHost 退出，不留下空连接；第二轮实际进程退出码为 0 |
| 最小化后点击本地红色关闭 | Mac WindowHost 退出；源端进程、XID、会话仍保留且处于最小化状态 |
| 重连上述隐藏会话再恢复 | 首次快照即提供恢复入口；恢复后仍为原 PID/start_ticks/XID 和会话，可再次从源端关闭 |
| 旁观会话 | 两轮关闭、断开、重连后，独立夹具的 PID/start_ticks、窗口及会话保持 |
| 正式环境保护 | 5 个原有会话的完整列表前后相同；Ubuntu GNOME、ChatGPT、飞书、HexHub、文件管理器、安全中心、4 个私有显示器、正式 Agent 与网络进程身份保持；Mac 原 3 个服务进程保持 |
| 清理 | 只停止本轮两个 Ubuntu 测试单元与 Mac 测试网络；验证其自有进程全部退出，删除临时配对和 HOME，并关闭临时 SSH 主连接 |

基线扫描的 105 个 Ubuntu 进程中，98 个身份保持，7 个原有 Codex 下的临时工具子进程已结束；不声称所有 105 个进程都保持。未操作用户实际应用窗口，未重启正式服务、桌面或网络，也没有启用/更新 GNOME 扩展。本次覆盖私有 X11 窗口，不替代已有 Wayland 窗口、真实应用或长期使用验收。夹具语法、diff 检查和真实 GUI 两轮通过，本次未重跑全项目门禁。

[结构化证据](validation-artifacts/2026-10-24-window-lifecycle-deployment.json)、[最小化恢复入口](validation-artifacts/2026-10-24-source-minimized.png)、[恢复后的画面](validation-artifacts/2026-10-24-source-restored.png)。完整安装备份及本机记录保留在忽略目录 `dist/window-lifecycle-20261024/`，Ubuntu 旧 Agent 备份保留在用户状态目录的 `upgrades/window-lifecycle-20261024/`。

## 应用会话列表与临时显示器回归（2026-10-25）

`cbca671` 修复启动器 transport 的会话列表校验遗漏 `scene`：有效的应用会话此前会触发“远端返回无效或过大的消息”。新增真实 Unix socket 握手测试，混合旧会话、app、desktop、scene 列表；旧代码稳定返回 Protocol，修复后通过，未知模式及非 desktop 模式携带 monitor_id 仍被拒绝。transport 9 项、启动器 Rust 6 项测试通过。

`abf3c06` 在 GNOME 显示器枚举中排除 Mutter RecordVirtual 创建的临时采集输出。依据 compositor 提供的 connector/vendor/product 组合识别，未依据显示名称、应用或画布分辨率判断；普通无头显示器及名称为 MetaVendor 的实体显示器保留。desktop.start 共用同一枚举，旧缓存中的临时 connector 也不能绕过。显示器 Python 4 项、远端 release 桌面坐标测试 1 项通过。

Mac 正式应用重新构建、签名校验并启动；Ubuntu Agent release 构建并部署。运行中 Agent SHA-256 为 `985aef4239fde0214dfce4ac0720d3da9799d3c8b6d38dd5c8dd4a2464f374dc`，服务 active、NRestarts=0。备份位于 `~/.local/state/lan-remoteapp/upgrades/catalog-fix-20261025/`；原 IDEA 和 ChatGPT 进程保留，未变更 GNOME 扩展或注销桌面。

实际启用启动器“应用会话画面 · 试用”，从运行窗口列表点击 IDEA“连接”，界面返回“已连接应用窗口”，正式缓存 WindowHost 显示 2940×1594 的单场景 H.264 图像。真实配对路径调用启动器同一 Rust sessions API 成功；连接期间刷新显示器无报错，只显示 HKD 实体屏。Mutter 仍报告 DP-2 和 Meta-0 两个 connector，而正式 desktop.list 只返回 DP-2；真实 desktop.start 请求 Meta-0 返回 desktop_monitor_unavailable。此轮验证针对目录读取、连接和显示器过滤，未重测端到端延迟，不以此宣称性能变化或所有平台 CI 通过。

## 2026-10-28：按应用配置的新窗口自动接入（本地验证）

设置按配对设备与应用保存，支持关闭、全部新窗口和指定应用名单。已连接应用的规则取并集；每个设备共用一个窗口去重器和启动协调器，不推断新窗口由哪个应用产生。手动请求在异步准备前登记；自动接入与手动接入竞争时复用同一接收进程。关闭接收窗口保留远端应用，按窗口及会话冷却 5 秒，并记住仍存在的窗口，避免反复弹回。

| 验证 | 结果与边界 |
| --- | --- |
| 完整项目门禁 | `scripts/check.sh` 退出 0：工作区 Rust 122 passed / 27 ignored，前端 42 passed，启动器 Rust 17 passed；Swift 构建、AppKit、H.264、真实本地 QUIC 与剪贴板既有回归通过 |
| 新增后端回归 | 覆盖多应用规则并集、单窗口去重、手动请求占位、启动竞争、独立接收窗口关闭、冷却与重新启用、稳定重试 ID、旧发布端兼容、配置持久化及损坏配置降级 |
| 前端与界面 | Vue 流程测试覆盖两个应用同时开启、手动连接携带应用标识、切换设备时丢弃过期保存结果；浏览器使用模拟 Tauri 数据验证 GPT 与 IDEA 同时开启、独立修改名单，检查实际渲染布局。不是远端真实应用验收 |
| 最后调整 | 未开启规则的应用省略启动前的基线扫描；调整后重新运行启动器全部 17 项测试通过，未重复运行未受影响的整套门禁 |

27 项忽略测试依赖 Linux Xvfb/GStreamer 等环境；已有 Rust 未使用字段与 macOS API 弃用告警仍在。本轮未部署、未重启两端程序、未测跨机器自动接入和端到端延迟。功能需要新版启动器和 Ubuntu Agent，尚未包含在现有 v0.1.2 安装包。

## 2026-10-28：合并远程代码并部署自动接入版本

经用户授权，将远程 `bbc10c4` 与本地 `224234a` 无冲突合并为 `e5d90c2`，使用该提交构建并启动 Mac 应用包、Ubuntu Agent 及两端网络组件。远程新增内容为 GPU/DMA-buf 诊断夹具和报告，没有将实验编码路径接入正式产品。产品版本号仍为 0.1.2，此次没有发布或覆盖 GitHub Release。

新增诊断单元测试 4 项及 Python 语法检查通过；Ubuntu Agent/transport 测试分别 46/11 项通过，10 项环境测试按原配置忽略；两端 release 构建和 Mac 应用包深度严格签名检查通过。此前完整项目门禁的验证范围见上一节，本次没有重复未受合并影响的整套检查。

部署后通过 Mac 现有配对 QUIC 路由成功读取 10 个 Ubuntu 窗口，均提供 `application_key` 与 `auto_connectable`；在真实运行的 Mac 启动器确认“新窗口自动接入”设置可见，默认关闭。Ubuntu Agent 处于 active/running、NRestarts=0，运行文件哈希与新构建一致。原来已断开的接管会话随 Agent 重启清除，需要重新连接；ChatGPT、IDEA、GNOME 的 PID 和启动计数均保持，两端身份及配对文件哈希保持。GNOME 扩展文件与源码一致，无需注销。

保留两端上一版备份，清理本轮远端临时源码和构建目录。此轮核对部署、元数据和设置入口，没有重测跨机新窗口自动接入、手动接入竞争、关闭冷却或端到端延迟。[部署校验记录](validation-artifacts/2026-10-28-automatic-window-deployment.json)。

## 2026-10-28：跨 X11/Wayland 选择器自动接入修复

真实复现了两个问题：已启用规则绑定到进程已退出的旧自定义入口，当前 ChatGPT 使用不同的稳定应用标识；纠正规则后，X11 ChatGPT 的原生 Wayland 文件选择器虽被正确发现为可自动接入、未受控的新窗口，接入仍返回 `session_controlled`。GNOME 元数据确认选择器的 transient 父窗口就是该 X11 主窗口。X11 几何桥接租约此前占用了整个跨协议 transient 树，但 XComposite 后端只显示其中 X11 窗口。

`68d265b` 将 X11 租约范围限制到可采集的连续 X11 子树，在原生 Wayland 窗口处停止；原生子窗口及其后代可以由独立 PipeWire 租约显示，原生根窗口仍能包含跨协议后代。重复占用、D-Bus 所有者及输入作用域校验保留，桥接能力版本升至 6。没有根据应用名、标题或文件选择器类型添加例外。

`6a52f6a` 明确标记不可用的规则来源，优先显示已连接、可用应用；失效入口不能再启用，但旧规则仍可关闭。同名入口不自动合并或迁移。自动连接失败与清单读取状态分开保存，成功扫描不再立即抹掉失败提示；接入成功、窗口消失或规则停止后清除。

- JS 回归执行真实扩展类，覆盖混合协议树、两种租约取得顺序、嵌套跨协议后代、重复接管、输入边界及循环父链；既有输出生命周期、场景和菜单测试通过。
- Ubuntu 隔离 GNOME/PipeWire 桌面运行 `wayland_smoke.py --with-xwayland --window-tree-only` 通过，覆盖真实原生弹窗视频、嵌套菜单、短生命周期与重连。此夹具未生成真实跨协议 transient 关系，不能替代用户选择器复测。
- 前端 45 项、启动器 Rust 18 项通过；Mac release 构建、深度严格签名检查通过。实际新版 UI 验证失效入口提示、禁止启用、允许停用；实际 ChatGPT 规则为全部新窗口，旧入口已关闭。
- Ubuntu 扩展文件安装并核对 SHA-256，Mac 新启动器已运行。Ubuntu Agent 与网络二进制未改动。当前 GNOME 实测仍加载桥接版本 5；已请求用户保存工作、注销并重新登录，未自动注销。真实选择器自动接入与关闭冷却的修复后跨机验收仍待版本 6 生效，不宣称已通过，也未重测性能。

RustDesk 读取连续超时，复现依据为窗渡实际界面操作、配对 QUIC 清单和 GNOME 元数据。未选择或上传文件、未创建项目。两端备份与部署校验见[结构化记录](validation-artifacts/2026-10-28-mixed-window-followup.json)。

### 重新登录后的实际选择器验收

用户完成桌面重新登录后，GNOME 实测已运行桥接版本 6。通过已安装的 Mac 窗渡连接 Ubuntu 桌面已有的 X11 ChatGPT（display 0），在实际界面打开两类选择器，均无需手动接入：

| 操作 | 实际结果 |
| --- | --- |
| 文件 → 新建项目 → 添加文件夹 | 原生 Wayland `Select Project Root` 自动出现；GNOME 窗口 9 的 `parent_id=8` 指向 X11 主窗口。两者同时拥有独立受控会话，未再出现 `session_controlled` |
| 输入框 + → 文件和文件夹 | 原生 Wayland“选择文件”自动出现；本轮窗口 13 无 transient 父关系，同样由“全部新窗口”规则接入 |
| 在两个选择器点击“音乐”目录 | 都显示空目录画面，确认输入和视频更新可用；未选择或上传文件 |
| 关闭“选择文件”的 Mac 接收窗口 | Ubuntu 原选择器仍存在且变为未受控；关闭后约 71.6 秒核对仍无自动接收窗口 |
| 从运行窗口列表手动重连 | 恢复同一源窗口、同一会话和目录位置，仅有一个选择器接收进程 |
| 在远端选择器内点击关闭 | 选择器及其 Mac 接收进程退出；原 ChatGPT 主窗口与受控会话保留 |

主窗口接收 1470×794 像素、选择器接收 1470×798 像素，与本地逻辑内容区一致。另验证了从窗渡新启动的私有 X11 ChatGPT 可以显示其选择器，但该路径不作为跨协议修复的证据。测试结束取消所有选择器和未创建的项目对话框，退出自建的私有测试应用、断开临时桌面接收窗口，保留桌面 ChatGPT 连接。本轮只补实际验收和记录，没有新增产品代码；未测试真实上传、多应用全覆盖、并发手动/自动竞争或端到端延迟。

## 2026-10-28：设备级全窗口接管与后台视频调度

`b9d89ec` 在 Mac 工作台加入设备级“全窗口接管”。首次清单包含已有可接管窗口，后续继续跟随新窗口，无需应用连接作为规则来源；手动接入、自动接入共用协调器。批量导入不抢焦点，关闭抑制跨模式切换保留。停止模式保留接收窗口、恢复应用级规则；“断开此设备全部应用窗口”仅向当前启动器管理的该设备接收进程请求正常退出，保留源应用和整桌面连接。旧数组设置迁移为保留应用规则、另存设备配置的格式；已启用的设备在启动器重开后恢复。

`2f9b2a0` 增加按连接协商的 `video.activity`：前台保留用户所选 30/60 帧上限，后台可见最多 5 帧，完全遮挡或最小化后停止新的像素准备和编码，继续输入与元数据。切回前台立即恢复；后台/隐藏事件合并 100 ms。暂停会废弃正在编码的旧代结果，恢复从新关键帧开始。原生 Wayland 定向测试发现“暂停中 resize 后首帧仍用旧缓存”，随后静止恢复探针又发现清空唯一有效画面会等待源端再次绘制；`38692d7` 改为优先处理暂停期间的新原始样本、保留等待几何匹配的样本，没有新样本时复用有效静止画面。保留原捕获流和控制租约。旧发布端使用 5/1 帧兼容，不发送未协商请求。

`8face76` 保留 GNOME 资源上限的稳定错误码，临时资源或捕获作用域冲突继续用同一请求重试，不抢占已有控制端。原有并发资源上限未提高：Agent 会话/桥接租约最多 16，GNOME 虚拟采集输出最多 4；一个会话可以包含关联窗口。Agent 的同时连接槽增至 24，为满额视频之外的清单与控制请求留出空间。

| 验证 | 实际结果与边界 |
| --- | --- |
| 项目门禁 | `scripts/check.sh` 退出 0：工作区 Rust 125 passed / 27 ignored、前端 47 passed、启动器 Rust 22 passed；Swift/AppKit、剪贴板、重连及真实本地 QUIC 回归通过。此轮门禁在最后的缓存刷新与错误映射调整之前执行 |
| 后续验证 | 最终静止恢复修复后 Agent 48 passed / 10 ignored；最终启动器 23 passed、Mac/Ubuntu 的 Wayland 错误映射各 3 passed；Ubuntu 显式运行静止/延迟几何样本回归 1 passed。只重测受后续改动影响的范围，未重复整套门禁 |
| 界面 | 实际打包后的 Vue 界面使用模拟 Tauri 数据，通过开启、停止、应用规则恢复、断开全部和布局检查；不是正式设备批量接管验收 |
| X11 真 QUIC | Ubuntu 私有 GTK/Xvfb、两个独立回环 QUIC 节点，30 帧上限；最终安装包前台 1 秒 29 帧、后台 1.2 秒 6 帧。暂停后 0 视频帧，真实夹具按键回调仍收到输入；恢复约 10.1 ms 收到新编码流关键帧。不是 Mac→Ubuntu 端到端延迟 |
| 原生 Wayland | 私有 GNOME/PipeWire 定向测试通过：1×、30 帧上限，静止窗口无需重绘即可暂停/恢复；暂停时元数据/resize 可推进，无旧帧穿过确认，恢复发送当前几何的新关键帧；夹具进程和内容保留 |
| 安装包 | Mac/Ubuntu release 打包成功，Mac 深度严格签名通过；实际打包 WindowHost 经两个独立 QUIC 节点完成 H.264、逻辑 viewport resize 和远端 session.exited 退出 |

额外完整 `wayland_smoke --with-xwayland` 在后续 Xwayland 坐标断言失败：坐标 3340,1860 超出夹具假定的 1600×900 范围；用已安装旧 Agent 和改动前脚本复测同样失败。另一次不带 Xwayland 的完整回归在文字恢复断言失败，尚未进入本次视频探针。这些失败保留记录，不能宣称整套远程 GNOME 回归通过；本轮未扩展修复无关路径。

Mac 与 Ubuntu 两份安装包保存在忽略目录 `dist/device-takeover-20261028/`；未发布 GitHub Release，正式运行进程未切换到新包。核对原 Agent/network 仍分别为 PID 9268/9270、active、NRestarts=0，Mac 启动器仍为 PID 74309。未注销正式桌面、未重启用户应用、未启用正式设备全接管，未做跨机批量接入压力测试或端到端延迟复测。结构化证据、包摘要和测试边界见[验证记录](validation-artifacts/2026-10-28-device-window-takeover.json)。

## 2026-10-29：本地 Mac 独立全窗口接管按钮更新

按用户要求，以 `c96d2c8` 在临时源码目录完整构建 Mac 应用包，深度严格签名检查通过；通过目录交换替换原工作区安装位置，重开启动器、Node 与网络组件。实际运行 PID 分别为 36753、36767、36769。配对身份及证书保持，原 1 台 Ubuntu 设备恢复连接，应用规则和配对配置字节保持；更新前本地无接收窗口，Node 共享关闭且无发布会话。

在实际运行的新客户端通过 macOS 辅助功能和窗口截图确认，“整桌面”下方的独立“全窗口接管”区域及“接管全部窗口”按钮存在、可用，当前仍为“未接管”，保留给用户点击测试。真实配对 QUIC 的只读窗口清单返回 6 个可自动接入窗口。此轮未更新 Ubuntu、未开启全接管、未重测端到端延迟；当前 Ubuntu 未宣告 `video.activity`，新版 Mac 对其使用既有降帧兼容。

保留上一版应用包和新版安装 ZIP，已清除约 1.92 GiB 的临时构建目录及多余交换目录。此前同一源码提交的前端 47 项测试和生产构建通过，此次只执行部署所需的完整构建、签名、运行进程和界面验证，未重跑无关门禁。[部署记录](validation-artifacts/2026-10-29-mac-takeover-button-update.json)。

## 2026-10-29：列表查询与采集维护分离

`18e54eb` 修复“刷新应用”引起 Ubuntu 窗口位置/尺寸变化：显式应用刷新仅请求应用目录；初始工作台仍读取运行状态。Agent 的会话列表改用只读元数据观察，退出检查与窗口数量查询不再调用采集扫描、恢复私有输出或清理进程。原生 Wayland 使用旧扩展已经提供的纯 `list` 操作；X11 单独查询窗口属性，不调用超尺寸适配、Damage、输入范围或读回准备。`ef7e830` 补充对从 WM 清单撤下、尚未获得缓存画面的隐藏根窗口的存活判断。

- 隔离 GNOME/PipeWire 使用已安装旧 Agent 明确复现：输出空闲回收后，查询会话重新创建虚拟显示器，回归失败。修复版连续 8 轮应用、窗口、会话、显示器查询保持源窗口位置、大小、缩放及布局，并成功显式重连取得帧。
- Ubuntu Agent 最终 49 passed / 10 ignored，X11 常规 12 passed / 17 ignored；显式 Xvfb 回归通过，覆盖超大窗口不被只读查询改尺寸、未捕获的隐藏根窗口不被误判为销毁。Mac Agent/X11 对应常规测试 48/8 passed；前端 47 项与生产构建通过。原生视频静止暂停/恢复及暂停 resize 定向回归通过。未重跑无关完整门禁、未重测端到端延迟。
- Mac 安装并重开新版启动器（PID 57003），未改源代码的本机 Node/network 进程保留。Ubuntu Agent/network 已备份原子安装并重启，最终 PID 3095636/3060626、active、NRestarts=0；新网络组件支持当前 Agent 宣告的活动状态请求。GNOME 扩展未改动，无需注销。
- 正式 Mac 辅助功能操作实际“刷新应用”“刷新运行状态”，列表更新时间显示为本轮时间；Ubuntu 6 个窗口的位置、尺寸、缩放、可见状态及显示器布局保持，5 个源应用进程身份和配对配置保持。部署前确认 Agent 无自有 GUI 应用、Mac 无接收宿主；没有结束用户源应用，也未开启全接管。

保留两端安装包、上一版备份、脱敏测试日志及本机验证原始记录，清除本轮隔离源码/编译目录和本地重建的 debug 缓存。Mac 上原始旧包文件保留供未重开的后台组件使用。[结构化验证与部署记录](validation-artifacts/2026-10-29-read-only-discovery.json)。

## 2026-10-29：Mac 同一应用多会话共用入口

代码 `daba34d` 已更新本地 Mac 客户端。以配对设备身份和稳定应用键共用一个接收宿主，独立会话保留独立传输和窗口编号空间；关闭单个主窗口只断开对应会话，⌘Q 断开该应用入口的全部会话。不同设备、不同应用仍分开。

- Rust 启动器 25 项通过；另一个默认忽略的实际应用包测试已在打包前、安装后各显式运行通过。覆盖按会话断开、启动器重新识别现有会话，以及同一 PID 内新旧注册退出通知的隔离。
- AppKit 夹具同时打开三个会话，故意复用 `window_id=42` 和同一个剪贴板请求 ID：输入、焦点菜单、帧率、剪贴板、单会话重连均保持隔离；关闭一个原生窗口或退出一个源会话不退出其余会话，最后一个会话关闭后才退出入口。
- 安装包测试通过实际 Rust 启动逻辑和 Unix IPC 接入两个会话。LaunchServices 观测到一个 regular 应用、两个同进程窗口，辅助功能直接读到 **1 个 Dock 入口**；随后断开第一个、接入第三个及应用级退出均通过，每个会话只 resume 一次。未通过打开 ⌘Tab 浮层截图计数；共享的是同一个 regular 应用进程及 bundle 身份。
- 原有窗口树、控制端输入、剪贴板排序、重连、30/60 FPS 和 AppKit 退出回归通过。前端 47 项、类型检查和生产构建通过；Swift release 及完整 Mac bundle 严格签名检查通过。
- 已原子替换本地 bundle 并重开启动器，校验运行路径、安装文件哈希和实际工作台界面。配对文件、自动接入设置及原后台服务保持不变，保留上一版本供回退；本轮未更新 Ubuntu，也未操作用户源应用。测试使用本地自有 RWP/H.264 发布器，不代表 Ubuntu 实际应用、多机 E2E 或延迟验收。

结构化证据见 [应用入口分组验证](validation-artifacts/2026-10-29-application-grouping.json)。本轮临时源码、编译缓存和测试 bundle 在完成安装验证后清理。

## 2026-10-29：Mac 标题栏显示网络往返延迟

`0a38a3b` 增加本机 QUIC 连接 RTT 的只读统计和 Mac 标题栏展示，`bd6b5e0` 将延迟放在几何信息之前，避免窄窗口优先截掉数值。已更新并重开本地客户端，重新加载本机网络组件；配对与自动接入设置保留，Mac Node、Ubuntu Agent 和 GNOME 扩展均未改动。

网络组件 20 项单元测试、4 项集成测试通过。新增 AppKit/Unix socket 回归覆盖异步读取、分片响应、设备隔离、同设备会话共享限频、超时不阻塞 UI、旧组件缺字段、断线/过期数据不冒充零、恢复及标题文字。多会话分组、H.264/30–60 FPS 和自动重连回归通过，Swift release 与应用包严格签名检查通过。

用自有 H.264 发布器和正式本机连接统计验证已安装宿主，实际 640 点宽窗口可直接看到标题开头的“网络往返 19 ms”，辅助功能文字与截图均核对。夹具未接入用户源应用或注入输入。19 ms 是该时刻的网络 RTT 示例，本轮没有测输入到画面的端到端延迟。保留上一版安装包，清理本轮临时构建目录与缓存。[结构化验证记录](validation-artifacts/2026-10-29-latency-display.json)。

## 2026-10-30：错误提示不再阻挡会话关闭

先将本地 `main` 从 `54ce059` 快进到远端 `f0cb589`，再修复 Mac 宿主的通用错误提示生命周期。此前现场主线程采样确认，重复 `capture_failed` 导致两层 `pump → receive → NSAlert.runModal` 嵌套；窗口关闭及应用退出被模态循环阻挡。

每个会话现在最多保留一个非模态提示，不同错误替换当前提示；同一连接保留最近 32 个错误键，确认后重复错误不再反复弹出，重新连接清除抑制记录。关闭会话、源会话结束及应用退出会同步清理提示，关闭后的迟到错误不再创建新窗口。启动失败尚无画面窗口时，可以直接关闭提示或点击“断开会话”结束本地接收；有画面窗口时确认提示保留该会话。单会话断开及应用级退出继续发送 detach，保留远端应用。

- AppKit 退出回归 11 种模式通过：正常关闭、退出、SIGTERM，以及错误洪流下结束会话、退出、SIGTERM、确认/关闭/断开错误提示、双会话共享入口退出和 SIGTERM。初次新增共享入口 SIGTERM 夹具漏装组信号监听，修正夹具初始化后通过。
- 三会话真实 RWP 子进程回归通过。两个独立发布器共发送 500 条错误，使用后续有序元数据确认消息全部经过读取线程及 UI pump；验证提示去重、确认后不再弹回、关闭一个窗口同时清理其提示、另一会话及其提示保持、迟到错误不重开、最后一个会话才退出应用。源端请求日志确认没有 `app.stop` 或 `window.close`。
- 根 Rust 工作区 131 passed / 31 ignored；启动器 Rust 26 passed / 1 ignored；前端 53 项、类型检查和生产构建通过。Swift 两组件构建、发布边界、异步解码、输入、窗口树、延迟显示、剪贴板、重连、30/60 FPS 和两个隔离 QUIC 节点回归通过。
- 门禁分段完成：首次启动器依赖下载遇到 HTTP 连接错误，取消后用本次命令环境 `CARGO_HTTP_MULTIPLEXING=false` 重试；随后输入夹具暴露此前手工编译清单遗漏 `NetworkLatencyState`/`HostError`，改为编译真实宿主类型全集，并从该失败点续跑全部剩余 macOS 项通过。没有将中断的 `scripts/check.sh` 记录成单次完整退出 0。

日志位于本地忽略目录 `dist/session-notice-20261030/`。测试使用自有发布器，不接入用户源应用；本轮未验证 Windows 实际采集错误是否消失，也未复测跨机端到端延迟或宣称 CI 通过。

`1280a2f` 的 Mac 接收宿主已构建 release、嵌入当前客户端并通过原子目录交换安装，整包及两个嵌入 app 的严格深度签名检查通过。保留上一版 bundle；本次仅替换接收宿主，Node/network 二进制字节与 PID 保持，启动器重开后为 PID 16554。配对身份、设备列表及自动接入规则文件的 SHA-256 均保持。

复制已安装宿主的相同二进制到私有验收 bundle，通过自有 RWP/H.264 发布器发送错误洪流；辅助功能直接确认新提示含“断开会话”和关闭按钮，关闭提示后可继续关闭画面窗口。第二次启动在错误提示仍显示时按 ⌘Q，随后以进程和请求日志确认两次 resume 对应两次 detach、无 `window.close`/`app.stop`、无残留验收进程。检查工具在首次关闭后重新获取测试应用时观察到新进程，最终退出判据使用独立进程/协议日志，未将 UI 工具重新启动误报为产品自动重连。

安装后校验组件哈希及正式工作台界面，清除本轮编译缓存与临时验收应用，保留日志、上一版备份和[结构化验证记录](validation-artifacts/2026-10-30-session-notice-update.json)。

## 屏幕扩展双机实测

2026-12-11，使用开发版 `f9cab7c` 在 macOS 27.2.1 和 Ubuntu 26.04.1 LTS（GNOME Shell 50.1、Wayland、窗渡扩展 v15）间建立临时配对。Mac 通过局域网原生 QUIC 向 Ubuntu 发送扩展桌面，同时接收 Ubuntu 的应用窗口。

- Mac 两次创建独立的 1920 × 1080 显示器，测试卡只放在这块屏幕上。现场确认 Ubuntu 实体屏幕能看到卡片。两次退出后，Mac 均移除了新增显示器。
- Mac 的 AppKit 接收窗口解码了 Ubuntu 原桌面 GTK 应用的 H.264 画面。第二轮副屏开启期间，该应用的 F9 和按钮点击计数各从 4 增至 5，输入框收到完整的 `PaneFerry-Live`。
- 第二轮退出后，原窗口从 GNOME 临时显示区域回到物理显示器，位置和尺寸与本轮开始时一致。应用进程、窗口和会话标识一致，再次按 F9 后计数增至 6。

这一轮通过共享组件的本地接口发起邀请，按工作台使用的参数启动 GTK 接收器，定时关闭接收器的控制管道。

### 0.1.5 工作台与实体屏幕

2026-12-11，两端从 `5669523` 构建并安装 0.1.5，保留升级前备份。这个本地构建包含屏幕扩展，早先的 `v0.1.5` 标签 `3ad4baf` 尚未包含该功能。

1. Mac 工作台选中已配对的 Ubuntu，在「屏幕扩展」点击「将本机桌面扩展到此设备」。通过窗渡打开 Ubuntu 正在运行的工作台窗口，在该窗口点击「接受并用本机显示」。
2. Mac 工作台显示「已扩展」，Ubuntu 工作台显示「本机正在接收扩展画面」。独立的 1920 × 1080 扩展桌面上放置了测试卡。通过整桌面回看确认 Ubuntu 实体屏幕显示了卡片和「退出副屏」按钮。
3. 从 Ubuntu 端退出后，Mac 移除了新增显示器，扩展状态回到空闲。Ubuntu 没有待接受的邀请或正在运行的副屏接收器。两端仍在线，设备身份和已信任证书保持不变。

**功能流程跑通，流畅度未通过。** 用户在两端都观察到明显卡顿。此次额外从 Ubuntu 回传了工作台窗口和整个桌面，界面控制中断导致测试持续约 10 分钟。测试卡进度条每秒更新一次，计时文本未正确显示。整桌面回看窗口显示的约 4 帧/秒属于反向传输。Mac 端 VideoToolbox 在 602.158 秒内编码了 12,740 帧，编码器报告丢弃 0 帧。此数值无法推算 Ubuntu 实体屏幕的实际刷新帧率。

### 后台传输与绘制对照

同日停止回看并退出副屏后，使用隔离的临时配对、两端已安装的网络组件和 Ubuntu 已安装的 GTK 接收代码。Mac 按每秒 60 帧发送预先编码的 1920 × 1080 H.264 动态测试图（4:2:0，目标 6 Mbit/s），每轮 180 帧。Ubuntu 在 Xvfb 中记录接收、解码及 GTK 绘制新画面的时间。两条路径各跑两轮后切换，再重复一次，没有修改日常配对地址。

| 原生 QUIC 路径 | 各轮实际绘制帧数（每轮 180 帧） | 最长相邻绘制间隔 |
| --- | --- | --- |
| 物理局域网直连 | 179、179、169、178 | 79.6 ms |
| 当前配对所用的虚拟网络 | 103、171、177、168 | 501.4 ms |

各轮都收到并解码了 180 帧。虚拟网络最慢一轮中，接收端连续 504.3 ms 没有读到下一帧，发送端最大提交间隔为 148.2 ms。同一连接采到的 QUIC 往返时间最高为 340.1 ms。单机直接向 Ubuntu 解码器送入同一段视频时绘制了 178 帧。另一次虚拟网络预试按每秒 30 帧发送，最长绘制间隔为 893.7 ms。

这组短测复现了跨机画面停顿。它没有覆盖实时屏幕采集、Mac 实时编码、GNOME 合成或实体屏幕刷新，也无法单独解释 Mac 本机的卡顿。后续实体屏幕验收应单独运行扩展，使用连续运动的画面，在接收端记录实际绘制间隔，并设置独立于界面控制的自动退出计时。
