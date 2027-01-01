# 窗渡 PaneFerry Android 接收核心

`paneferry-mobile-core` 在应用进程内复用配对 QUIC 和 RWN/2。客户端使用临时 IPv4 UDP 端口，接收已认证连接上的反向媒体流。无需启动网络子进程或绑定本机 IPC。协议限制见[线协议](../../docs/wire-contract.md)与[威胁模型](../../docs/threat-model.md)。

## Kotlin 接口

```kotlin
package io.lanremoteapp.android.nativebridge

import androidx.annotation.Keep

@Keep
object NativeBridge {
    init { System.loadLibrary("paneferry_mobile") }

    @Keep
    interface Callbacks {
        fun onEvent(eventJson: String)
        fun onVideoFrame(metaJson: String, annexB: ByteArray)
    }

    @Keep
    interface AudioCallbacks {
        fun onEvent(eventJson: String)
        fun onAudioFrame(pcm: ByteArray)
    }

    external fun nativeCreate(stateDir: String, deviceName: String): Long
    external fun nativeClient(client: Long, requestJson: String): String
    external fun nativeOpenWindow(client: Long, requestJson: String, callbacks: Callbacks): Long
    external fun nativeOpenDisplay(client: Long, peerId: String, offer: String, callbacks: Callbacks): Long
    external fun nativeOpenAudio(client: Long, peerId: String, callbacks: AudioCallbacks): Long
    external fun nativeCommand(session: Long, requestJson: String): String
    external fun nativeClose(handle: Long)
}
```

保留类名、导出方法和回调实现的方法名。每个客户端使用独立的应用私有目录，例如 `File(context.noBackupFilesDir, "paneferry")`。目录权限为 0700，证书、设备私钥和配对记录由网络层维护。不要向日志、Intent、分析系统或崩溃报告写入请求 JSON、邀请、按键、剪贴板或画面。

所有句柄均为进程内正整数。用 IO 线程创建、查询、打开、复制与关闭。先关闭各会话，再关闭客户端。重复关闭同一句柄安全。窗口关闭发送 `session.detach` 并保留远端程序，副屏关闭发送 `display.extension.release`。释放时若网络完全不可用，源端仍需等恢复期限到期才能回收显示器。每个会话独占自己的控制流，其他会话继续使用已有 QUIC 连接。

失败抛出 `IllegalStateException`，按错误码映射本地提示。`nativeCreate` 用 `service_locked` 表示状态目录已被占用，其他初始化故障返回 `client_init_failed`。设备名和线程检查分别返回 `invalid_name` 和 `io_thread_required`。不要把错误当成可以重放输入的信号。JSON 请求使用 UTF-8，长度不超过 64 KiB，未知操作和额外字段会被拒绝。除特别标注外，成功无返回数据的操作返回 `{}`。

## 设备操作

`nativeClient` 接受带 `op` 字段的对象。

| op | 其余字段 | 结果 |
| --- | --- | --- |
| `status` | 无 | `device_id, name, fingerprint, peers[]` |
| `discover_lan` | 无 | `{"devices":[…]}`，每项含 `device_id, name, address, fingerprint, paired` |
| `pair` | 必填 `invitation`，可选 `address` 和 `addresses` | 单个已配对设备 |
| `update_peer_address` | `peer_id, address` | 保存新地址，保留原证书绑定 |
| `revoke_peer` | `peer_id` | 撤销信任并断开现有连接 |
| `display_extension_status` | `peer_id` | `extension`，仅查询副屏邀请，无需读取应用、窗口、桌面或会话目录 |
| `list_remote_overview`（兼容 `list_remote`） | `peer_id` | `apps[], system_audio, audio_takeover, windows[], concurrent_window, desktops[], sessions[], extension` |

已配对设备条目含 `device_id, name, address, fingerprint, connected`，其中 `fingerprint` 是完整证书的 SHA-256 十六进制指纹。每项只读目录查询分别握手。缺失的目录返回空数组。目录保留 UI 文本、ID 和必要属性，省略图标、可执行路径与参数。副屏不支持时 `extension` 为 null，支持时含可空的 `offer`、`pending_ms` 和布尔值 `allow_input`。无邀请或旧源端省略授权时按 false 处理。用户可手动接受邀请。Android 接收端也可在前台按本机已保存的逐设备偏好自动接受，每次邀请最多自动尝试一次。

`concurrent_window` 取自查询窗口清单时的 `hello`，仅当源端声明 `window.concurrent.v1` 时为 true。每个 `sessions[]` 条目也有该次握手的 `concurrent_window` 和实际 `launch_mode`（`desktop` 或 `isolated`）。用 `session_id` 关联窗口和会话。应用的 `launch_modes` 需协商 `app.launch_mode`，仅凭它不能判断是否可移动已有窗口。

### 免填地址配对与附近设备

以下每行是一次独立的 `nativeClient` 请求。调用方可以只提交可信渠道收到的原始邀请，也可以把离线二维码中的多个地址单独传入。

```jsonl
{"op":"discover_lan"}
{"op":"pair","invitation":"<邀请>"}
{"op":"pair","invitation":"<邀请>","address":"office.local","addresses":["192.168.1.20:42424","10.0.0.8:42424"]}
```

- `address` 可省略、传 `null` 或空字符串。手填地址支持 IPv4 或可解析到 IPv4 的主机名，省略端口时使用 UDP 42424。`addresses` 默认为空数组，最多 8 个 IP 地址字符串，可附端口。不要把数组写入邀请内部。
- 网络层先尝试手填地址，再尝试匹配邀请 UUID 和证书短指纹的发现地址、额外地址以及邀请自带地址。仅在 QUIC 完成 TLS 1.3 握手并精确匹配邀请证书后发送一次性凭据。配对成功返回实际连通的地址。
- `discover_lan` 在约 1.5 秒内用临时 UDP 端口探测最多 3 次，间隔 350 ms，合并最近 20 秒的缓存，按设备 UUID 去重。没有结果时返回 `{"devices":[]}`。客户端不常驻监听发现端口，也不广播自己的身份、邀请、令牌、私钥或应用目录。
- 发现结果中的 `fingerprint` 只有 16 位十六进制字符。`paired` 仅表示 UUID 和短指纹与本地记录相符，不能作为授权依据。重连时旧地址无响应，网络层可再探测约 600 ms。只有原证书通过完整 TLS 校验且对端接受 QUIC 连接上的 `auth` 后，才自动更新持久地址。扫描本身不修改配对记录。

## 电脑系统声音

### Stage 2 界面接入约定

沿用上面 7 个 JNI 导出及其签名。以下 `<device_id>` 均替换为已配对设备的规范 UUID。每台设备只开一个音频句柄，独立于窗口。用户明确打开「电脑声音」后才订阅，并始终提供停止入口。

1. 调用 `nativeClient(client, requestJson)`，请求 `{"op":"list_remote_overview","peer_id":"<device_id>"}` 或 `{"op":"list_remote","peer_id":"<device_id>"}`。返回的 `system_audio` 和 `audio_takeover` 均为布尔值。前者来自 `audio.system.opus.v1`，后者还要求 `audio.takeover.v1`。窗口的 `mobile.state` 在 `connected`、`reconnected` 时也给出这两个字段。旧端缺字段按 false 处理。仅 `system_audio` 为 true 时提供收听，仅两项均为 true 时提供接管。
2. 调用 `nativeOpenAudio(client, peerId, callbacks)`，第二个字符串可为原始 UUID（默认只收听），也可为以下任一 JSON 文本。立即返回可取消的音频句柄。回调可能早于方法返回。

```jsonl
{"peer_id":"<device_id>","mode":"listen"}
{"peer_id":"<device_id>","mode":"takeover"}
{"peer_id":"<device_id>","mode":"listen","output":"aaudio"}
{"peer_id":"<device_id>","mode":"listen","output":"callback"}
```

可选的 `output` 只控制本机播放。Android 默认用 `aaudio`，打开或重建失败时自动切到 `callback`。非 Android 宿主始终使用 `callback`，便于 JVM 回环测试。两种模式都要提供相同的回调接口。

3. 用 `nativeCommand(audioHandle, requestJson)` 切换模式或暂停本机播放。成功返回 `{}` 表示已提交意图。快速连续切换模式可合并为最新选择，实际模式以主机回调为准。切换模式保留解码器和播放队列。

```jsonl
{"op":"set_audio_mode","mode":"takeover"}
{"op":"set_audio_mode","mode":"listen"}
{"op":"set_audio_paused","paused":true}
{"op":"set_audio_paused","paused":false}
```

`paused` 必须是布尔值。暂时失去音频焦点时传 `true`，清空旧 PCM 并静音。此时继续接收和确认，不改变电脑的接管状态。恢复焦点后传 `false`，从新收到的音频开始播放。

4. `onEvent(eventJson)` 交付以下形状的 `mobile.audio` 事件。只在 `connected`、`reconnected`、`mode_changed` 中读取实际 `mode`、`takeover_supported`、`reason`。格式确认后才进入连接状态。

```jsonl
{"type":"mobile.audio","state":"connected","mode":"listen","takeover_supported":true,"reason":null,"frame_samples":240,"backend":"aaudio","buffer_frames":384,"burst_frames":192,"performance_mode":12}
{"type":"mobile.audio","state":"mode_changed","mode":"takeover","takeover_supported":true,"reason":null}
{"type":"mobile.audio","state":"mode_changed","mode":"listen","takeover_supported":true,"reason":"local_override"}
{"type":"mobile.audio","state":"reconnecting"}
{"type":"mobile.audio","state":"reconnected","mode":"listen","takeover_supported":true,"reason":null,"frame_samples":480,"backend":"callback"}
{"type":"mobile.audio","state":"stopped","code":null}
```

`connected` 和 `reconnected` 可附带每声道采样数 `frame_samples` 和实际输出 `backend`。AAudio 还报告设备返回的 `burst_frames`、`buffer_frames` 和 `performance_mode`。示例值仅说明字段含义。界面应容忍字段缺失及增加。

| reason | 界面行为 |
| --- | --- |
| `null` | 显示主机确认的 `listen`（只收听）或 `takeover`（接管） |
| `busy` | 其他设备正在接管，继续收听，可手动重试 |
| `local_override` | 电脑用户调整了输出，继续收听 |
| `reclaimed` | 电脑已收回接管，继续收听 |
| `unsupported` | 当前输出或旧主机不支持接管，继续收听，不显示可用的接管开关 |

首次未获准时可先收到 `connected`（实际模式 `listen`），再收到带原因的 `mode_changed`。未声明接管和低延迟能力的主机只收到无参数订阅。向不支持接管的主机请求接管时由核心报告 `listen`、`takeover_supported:false` 和 `unsupported`。正常只收听旧主机时 `reason` 为 null。未知模式、额外字段返回 `invalid_request`。声音句柄不接受窗口命令，也没有远程收回命令。

- 前台短暂断网或五秒无帧和心跳时，重试间隔从 300 毫秒递增到三秒。核心会在重连时重新协商，仍请求接管时尝试恢复。主机拒绝、让出或收回后，重连时只收听，界面不得自动重发接管。终止事件的 `code` 可为空，也可能是 `invalid_audio`、`unsupported_capability` 或 `unpaired_device` 等。
- 仅 `callback` 输出通过 `onAudioFrame` 交付 PCM（48 kHz、左右交错、16 位有符号小端）。每包 240 或 480 个立体声帧，对应 960 或 1920 字节。立即移交给有界播放队列，禁止记录声音。核心负责确认音频帧。
- 停止、应用转入后台、撤销配对、退出或收到终止事件后，在 IO 线程调用 `nativeClose(audioHandle)`。关闭会中断握手、重试和接收，断开音频流并等待音频线程释放回调。不要在回调中等待关闭。切到 `listen` 仍在播放，只有关闭才停止。

### 低延迟传输与播放

- 发布端声明 `audio.low_latency.v1` 时，订阅请求带 `"frame_samples":240`（5 毫秒）。否则省略该字段，兼容默认 480 个采样（10 毫秒）的旧端。解码器采用 `audio.format` 实际返回的帧长。`mode` 仍单独按接管能力协商。
- [QUIC DATAGRAM](../../docs/wire-contract.md#quic-音频数据报) 与帧长独立协商。`BinaryAudio` 中的 Opus 字节直接解码，只有可靠流的 JSON `audio.frame` 需要 Base64 解码。两条路径共用递增序号，忽略重复和乱序包。仍有待播音频时，用 Opus 丢包补偿填补 1–3 个缺包。累计 `audio.ack` 走可靠控制流，遇到背压时合并到最新序号。
- AAudio 共享低延迟输出直接读取单层无锁环形缓冲。预填充从 10 毫秒开始，欠载时余下部分补零，目标增加 5 毫秒，最高 30 毫秒。每连续平稳播放 5 秒降低 5 毫秒，最低 10 毫秒。积压超过目标加 15 毫秒时，播放回调仅保留最新的目标加 5 毫秒。硬件缓冲另按两个 burst 请求，最低 192 帧且不超过设备容量。
- AAudio 报告设备断开时，由音频工作线程停止并关闭旧流，使用全新缓冲打开默认输出，保留 QUIC 订阅，并通过 `reconnected` 报告实际后端。API 28 起按需解析游戏用途和音乐内容属性，API 26–27 使用系统默认属性，详见 [Android NDK AAudio 接口](https://developer.android.com/ndk/reference/group/audio)。
- 回调输出使用 10 毫秒预填充和最多 4 包的队列。原生 AAudio 输出跳过该队列和 Java PCM 回调。

## 会话和回调

`nativeOpenWindow` 的请求形如

```json
{"peer_id":"<device_id>","max_fps":60,"target":{"type":"launch_app","app_id":"<id>","launch_mode":"desktop"}}
```

| target.type | 其余字段 |
| --- | --- |
| `launch_app` | `app_id` 来自 apps 或 windows 的 id。可选 `launch_mode` 为 `desktop`、`isolated` 或默认的 `auto`。支持模式协商时 auto 选择原桌面，旧端省略该字段。仅显式选择时发送独立运行请求 |
| `attach_window`（也接受 `window`、`attach`、`window.attach`） | `id` 必须是 windows 中列出的完整字符串 ID。布尔值 `isolated` 默认 false。仅支持并发隔离的源端接收 `window.attach`。旧端普通接入沿用 `app.launch`，请求隔离时返回 `unsupported_capability` |
| `launch_desktop` | `monitor_id` 来自 desktops 的 id |
| `resume_session` | `session_id` 为已有会话 ID |

`max_fps` 允许 30 或 60，默认 60，协商时服从源端限制。兼容模式使用 8 位 4:2:0。应用启动先以 `attach:false` 准备会话，整桌面先发 `desktop.start`，再用会话 ID 获取快照。断线后只恢复原会话。副屏的接收器 UUID 和递增的尝试序号保存在内存中，按源端能力协商。

### 独立运行与并发隔离

以下两行分别用于显式启动应用和把已列出的 Mac 窗口移到隔离屏。Ubuntu 的应用使用独立 Xvfb 会话，Mac 使用电脑端已开启的并发隔离屏。普通连接不会主动请求隔离。

```jsonl
{"peer_id":"<device_id>","target":{"type":"launch_app","app_id":"<app.list 的 id>","launch_mode":"isolated"}}
{"peer_id":"<device_id>","target":{"type":"attach_window","id":"<window.list 的 id>","isolated":true}}
```

`mobile.state` 的 `connected` 和 `reconnected` 都包含本次握手的 `concurrent_window` 和会话的 `launch_mode`。应用模式优先取 `session.snapshot`，缺失时沿用该会话的 `session.started` 或上一次快照。只在会话清单中报告模式的 Ubuntu 发布端按会话 ID 补查。未报告时按 `desktop` 处理。整桌面、固定画布和副屏不提供并发操作。

只有并发隔离会话显示「临时激活」。用户点按后发送 `{"op":"focus","window_id":7,"activate":true}`，会改变电脑前台一次，后续输入继续定向投递。仅本机能操作 `isolation.reclaim`。收到 `session.exited` 后核心停止输入，回调 `mobile.state` 的 `stopped` 和 `code:"session_exited"`，不重连或重新移动窗口。调用方仍需释放解码器并关闭本地句柄。

### 无线副屏

`open_display_extension` 和 `nativeOpenDisplay` 的 `offer` 字符串可直接传旧版邀请 ID，也可传以下 JSON。设备 ID 仍由单独的 `peerId` 参数传递。

```json
{"offer":"<邀请 ID>","width":2560,"height":1600,"scale":2}
```

`width` 和 `height` 是期望的物理像素，须为正整数。`scale` 只接受整数 1 或 2。三个字段可独立省略，默认值分别为 1920、1080、1。拒绝 null、浮点、布尔、字符串尺寸及额外字段。每次接入和重连按当前握手协商。源端支持 `display.extension.mode.v1` 时显式发送全部三个值，包括默认的 `scale:1`，否则全部省略。

每次连接以 `session.snapshot.windows[0]` 为准。唯一副屏的 `window_id` 为 1，`width, height` 是实际编码画面的物理尺寸。`scale, logical_width, logical_height` 是生效的缩放和逻辑尺寸。旧端缺省为 1×，逻辑尺寸等于物理尺寸。源端可调整尺寸或回退到 1×。

`input_enabled` 默认 false，仅源端声明 `display.extension.touch.v1` 且快照明确授权时启用。随后 `onEvent` 会交付已校验当前会话和递增序号的 `display.extension.input` 事件，以其布尔字段 `allow_input` 更新授权。撤权和断线时立即丢弃待发输入、取消手势，源端负责释放按键。本地锁定纯显时应先在授权有效期间发送抬起。再次授权或重连后只接受新手势。

### 回调顺序

- 每次打开使用独立回调对象。回调可能早于打开方法返回，运行在 Tokio 工作线程。快速移交给应用队列，避免在回调内等待 UI 或调用阻塞操作。
- `onEvent` 先交付 `session.snapshot`，再交付 `{"type":"mobile.state","state":"connected"}`。重连期间状态为 `reconnecting`，成功后收到新快照和 `reconnected`，结束时收到 `stopped` 和可空的 `code`。重试总窗口为 35 秒。还会收到窗口生命周期、输入授权以及只含错误码和可选窗口号的错误事件。
- `connected` 和 `reconnected` 状态还携带布尔值 `clipboard_remote_only`，来自本次握手协商。仅当窗口会话已连接且该值明确为 false 时，才允许由用户主动触发跨端剪贴板操作。重连前清除旧权限。
- `onVideoFrame` 的第二个参数是直接复制到 Java 数组的一个完整 Annex B 访问单元。第一项是对应 RWP 帧元数据 JSON，含 `session_id, window_id, geometry_revision, stream_id, key_frame, width, height, encoded_width, encoded_height` 和可选的 `frame_id`。按窗口和流分配解码器，丢弃旧代次结果，显示时裁掉奇数尺寸的补边。仅在实际绘制后确认该帧。重连时丢弃旧回调队列和待确认帧。
- 窗口控制端丢失压缩帧时暂停提交依赖帧并调用 `request_keyframe`，等待新独立关键帧。JNI 为回调持有全局引用，每次交付结束释放局部引用，任务退出时释放全局引用。

## 会话命令

`nativeCommand` 同样使用 `op` 字段。副屏只接受 `ack_frame` 和当前授权下的 `send_pointer`。指针必须指向窗口 1，坐标以物理像素为单位，HiDPI 下也不除以缩放倍数。按钮 0 移动，1/2/3 左中右键，4/5/6/7 向上、下、左、右滚动。副屏上的键盘、文字、剪贴板和窗口控制一律返回 `read_only`。输入成功表示已入队，源端可通过控制事件报告失败。

| op | 其余字段及约束 |
| --- | --- |
| `send_pointer` | `window_id, x, y, button, pressed`。窗口内像素坐标，按钮 0..7，连续同窗口的移动可合并 |
| `send_key` | `window_id, keysym, logical_key, pressed`。同时传 X11 数值和 GDK 键名，如 `Return`，按源端能力选择 |
| `commit_text` | `window_id, text`。仅发送输入法已提交文字 |
| `resize`（兼容 `configure_window`） | `window_id, width, height`。每边 1..4096，最多 8,000,000 像素。可选布尔 `adaptive, force` 均默认 false |
| `restore_window` | 可选 `window_id`，省略还原本会话所有已适配窗口。显式 null 无效 |
| `focus`（兼容 `focus_window`） | `window_id` 和可选布尔值 `activate`，默认 false。仅显式为 true 且源端声明 `window.concurrent.v1` 时发送该字段，其他情况保持普通聚焦 |
| `ack_frame` | `frame_id`。只接受本次连接已投递的帧，重复或过期确认会被忽略 |
| `request_keyframe` | `window_id`。需要 `video.keyframe` |
| `copy_clipboard` | `window_id`。最多等 3 秒，返回 `{"text":"…"}`。只接受匹配本次请求的响应 |
| `paste_clipboard` | `window_id, text` |

文本必须非空、无 NUL、UTF-8 最多 8192 字节。剪贴板只允许用户主动复制或粘贴，声明 `clipboard.remote-only` 的设备禁止上述两个跨设备操作。

### 手机窗口自适应

`mobile.state` 的 `connected` 和 `reconnected` 事件都含 `adaptive_window:bool`。每次连接重新读取，仅当源端声明 `window.adaptive.v1` 且当前是分窗口应用会话时为 true。整桌面、固定画布和副屏都为 false。旧发布端的 resize 自动省略两个标志，按普通调整发送，无法自动还原。此时 restore_window 返回 `unsupported_capability`。

```json
{"op":"resize","window_id":7,"width":900,"height":1440,"adaptive":true}
{"op":"resize","window_id":7,"width":900,"height":1440,"adaptive":true,"force":true}
{"op":"restore_window","window_id":7}
{"op":"restore_window"}
```

宽高用物理像素。仅用户主动选择“重新适配”时发送第二条。收到 `onEvent` 的 `{"type":"window.adaptive.state","session_id":"s","seq":9,"window_id":7,"state":"paused_local"}` 后停止自动调整，保留手动重新适配和还原入口。其他状态为 `active`（已适配）、`restored`（已还原）、`unsupported_fullscreen`（原生全屏跳过）。实际几何仍以 `window.metadata` 为准。重连不会重放命令，尤其不要自动重发 force。

## 本地验证

在仓库根目录执行。Opus 源码构建需要 CMake 和 C/C++ 工具链。可选的 `host-jni` 使用本机 JDK 的 `java -Xcheck:jni`，实际载入共享库并通过配对 QUIC 测试全部七个方法。

```sh
cargo test -p paneferry-mobile-core
cargo test -p paneferry-mobile-core --features host-jni
ANDROID_HOME="$HOME/Library/Android/sdk" \
ANDROID_NDK_HOME="$HOME/Library/Android/sdk/ndk/27.3.13750724" \
PATH="$HOME/.cargo/bin:$PATH" \
cargo ndk -t arm64-v8a -P 26 build --release -p paneferry-mobile-core
```

Android 产物位于 `target/aarch64-linux-android/release/libpaneferry_mobile.so`。JVM 测试覆盖无地址配对、附近设备查询、视频、5/10 毫秒 PCM、重复和乱序包、暂停与恢复以及音频重连。不同 Wi-Fi 环境下的发现、MediaCodec 解码、实际绘制与 Android 生命周期仍需实机验收。
