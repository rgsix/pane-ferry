# 系统输出声音

在桌面控制端「设备」页，打开某台设备下的「接收这台设备的系统声音」。默认关闭，按配对设备保存；开关即时生效，无需重连画面。接收所有应用播放的声音，不采集麦克风。音频属于设备，而不是某个应用窗口：多个接收窗口只播放一份；关闭画面后仍可收听，关闭声音开关、撤销配对或退出启动器可停止。

发布端支持 macOS 13 及以上版本、Windows 和 Linux，播放端支持 Mac、Windows、Linux 和 Android。Linux GTK 工作台中，先选择设备，再开启「接收所选设备系统声音」。关闭设备全部画面不会关闭声音；撤销配对和退出程序会停止声音。

从源码更新 Mac 整包时，完整运行 `apps/launcher/scripts/build-macos.sh`，并退出旧启动器后启动新包。各平台构建 Rust 播放端的 Opus 依赖需要 CMake 和 C/C++ 编译器，Mac 可使用 `brew install cmake`。Mac 发布组件单独构建时使用系统自带的编码器。Linux 运行时需要 `gstreamer1.0-tools`、Pulse GStreamer 插件（Ubuntu 的 `gstreamer1.0-plugins-good`）及 `pulseaudio-utils`，并有 PulseAudio 或 PipeWire Pulse 服务；`.deb` 会声明这些依赖。无需独立显卡。

## 只收听与接管

默认只收听，电脑仍按原设置播放。Mac 或 Linux 发布端声明 `audio.takeover.v1` 时，开启本机共享即允许已配对设备请求接管，电脑会暂停本地外放，其他已在收听的设备仍能听到。接管只限一条音频订阅。已有接管者或无法控制输出时，请求者继续收听。Windows 发布端和旧客户端沿用只收听。协议见[系统声音接管](wire-contract.md#系统声音接管)。

在电脑上手动取消静音、改变接管使用的音量或切换默认输出，主机会让出控制。也可从本机管理连接发送 `audio.reclaim`。收回后仍可继续收听，需再次明确请求才会接管。断开、超过 500 ms 未确认已发送的帧、切回只收听、关闭共享或节点退出时，会恢复原来的输出设置，原先静音的设备保持静音。节点在修改前先写入私有恢复文件 `audio_takeover_restore.json`（0600），崩溃后在下次启动时尝试恢复。

Mac 通过 CoreAudio 控制原设备的静音属性，必要时使用主音量归零，按稳定设备 UID 恢复。ScreenCaptureKit 继续采集，无需虚拟驱动。不同输出设备支持的控制可能不同。Linux 使用 PulseAudio 或 PipeWire 的 Pulse 兼容服务，创建临时 `paneferry_takeover` 空输出，将默认输出和正在播放的流移入并采集其输出 monitor。释放时移回播放流并卸载模块。本机切换输出时优先保留用户新选择。

## Mac 发布

在源 Mac 开启「本机共享」，在「系统设置 → 隐私与安全性」中为共享组件 **PaneFerryNode.app** 授予屏幕录制权限。单独收听系统声音无需辅助功能权限、麦克风权限或虚拟音频驱动。旧版共享组件未声明 `audio.system.opus.v1` 时需要更新。配对设备可以单独订阅，即使只共享一个窗口，收听范围仍是整台 Mac 的系统输出。

首个订阅启动独立的 ScreenCaptureKit 流，只注册系统音频输出，排除共享组件自身进程的声音。AudioToolbox 将音频编码为 48 kHz 双声道 Opus，目标码率 128 kbit/s。默认每声道每包 480 个采样（10 ms）。发布端声明 `audio.low_latency.v1` 时，接收端可用 `audio.subscribe` 的 `frame_samples: 240` 请求 5 ms 包。所有订阅共用一次采集，每种在用帧长只运行一个编码器。5 ms 和 10 ms 订阅各自确认收包，最多分别保留 10 和 8 个未确认包，采集后超过 40 和 50 ms 的包分别丢弃。最后一个订阅断开时释放采集和编码资源。关闭共享、锁屏或失去录屏权限会中止订阅。

## Android 接收

[Android 接收端](../apps/android/README.md#电脑声音)在工作台和窗口提供「电脑声音」开关。只对明确声明能力的电脑开放。收听状态只在本次前台使用期间有效，每台电脑一份，关窗不停止。工作台顶部一直显示收听设备和「停止」按钮。整个应用转入后台、耳机断开触发扬声器切换、永久失去音频焦点、退出或撤销配对会停止。

每台设备使用独立 QUIC 控制流，复用 Rust Opus 解码和短缺包补偿。按源时间与到达时间的相对变化丢弃积压超过 80 ms 的帧。Rust 端预缓冲 20 ms，最多保留六帧，迟到帧也返回流控确认。JNI 每次交付一帧 10 ms 的 PCM16，Android 侧保留最新四帧，欠载补静音。AudioTrack 请求低延迟模式和至少 20 ms 的缓冲，实际缓冲受输出设备限制。临时失去焦点时清空队列，重新获得焦点后从新帧开始。上述缓冲参数不代表实测端到端延迟。

## Linux 实现与验证

通过 Pulse 服务获取默认输出设备及其明确的 `monitor_source`，只采集这个输出 monitor，不回退到默认输入设备。PipeWire 桌面通过其 Pulse 兼容服务使用相同路径。缺少输出 monitor 时返回不可用；默认输出切换后在同一订阅内改采新 monitor。

采集和播放各使用一个私有 GStreamer 子进程处理 Pulse/PCM，Opus 编解码、丢包补偿及 40–80 ms 自适应预缓冲复用 Rust 音频库。多个订阅共享一份采集/编码；最后一个订阅结束时关闭子进程并回收。PCM 管道缩小到 4096 字节，采集使用最多两个缓冲的丢旧队列；接收端保留最新 16 包和最多 120 ms PCM。这里没有添加 PCM 文件或写入声音内容的日志。

`tests/e2e/linux_audio_smoke.py` 在单独 D-Bus、PipeWire、禁用硬件枚举的 WirePlumber 和两个 null sink 中验证，不录制登录会话声音、不播放到真实扬声器。测试默认输入故意指向另一个无声 monitor，440 Hz 测试输出仍能采集到约 0.072 的峰值 RMS；确认共享采集、Opus 发送与播放、最后订阅关闭及无残留流。

同一测试还会运行 Linux Agent、两个配对 QUIC 节点和 GTK 声音管理器，检查默认关闭、重复启用只建一份播放器、无视频会话收听、未确认包上限 16、关闭共享以及撤销配对的资源清理。接管测试检查临时输出、手动切换输出后的同流收听、本机收回和超时恢复。跨物理设备时延、长时间弱网和实际声音连续性仍需实机验证。

## 设计和边界

- Windows 通过 CPAL 0.16 在默认 **输出** 设备上创建 WASAPI loopback 输入流。没有默认输入设备/麦克风回退。多个订阅共享一个采集器及编码器，最后一个订阅结束即停止；默认输出设备变化或失效后重新建立订阅。
- Windows 和 Linux 将采样转换为 48 kHz、双声道，10 ms 一包，Opus 目标 128 kbit/s。Rust 编码器使用受限低延迟模式，复杂度为 5。处理常见浮点/整数格式、单声道/立体声和常见多声道下混。重采样保留分数相位，不逐包舍入。
- Windows 采集回调只访问预分配的无锁 PCM 队列，编码和解码分别在专用线程完成。Mac 在独立串行采样队列上编码。桌面播放由启动器按设备统一管理，不在各个 WindowHost 中创建。
- 复用已配对的原生 QUIC 连接。双方数据报上限均至少为 1200 字节且开流头带 `audio_datagram: true` 时，只有 `audio.frame` 使用[不可靠数据报](wire-contract.md#quic-音频数据报)。每个数据报包含 33 字节头和原始 Opus，丢包无需等待重传。旧端或超过当前上限的包沿用可靠流。格式、状态、心跳、错误和确认始终可靠有序，桌面本机套接字仍使用 JSON。
- Windows 和 Linux 每条订阅最多 16 个未确认包。各平台最早未确认包超过 500 ms 时终止订阅。采集、编码包和播放队列均有上限；接收端用源时间戳与本地到达时间的差值丢弃相对积压超过 80 ms 的包，不要求两端系统时钟同步。桌面端播放预缓冲初始 40 ms，欠载时逐步增加，最多 80 ms，稳定播放后回落；同时至少容纳一次设备回调。Rust 库另提供低延迟预缓冲，初始 15 ms，欠载增加 5 ms，最高 50 ms，每稳定播放 5 秒降低 5 ms，最低 15 ms。桌面 PCM 队列上限 120 ms。播放设备变化或断线会自动重试，不影响视频订阅。
- 每条 QUIC 路由的 16 包数据报队列满时丢弃新到的包，避免阻塞其他路由。桌面播放队列满时丢弃最旧数据，不触发重连。少量缺包使用 Opus 丢包补偿，不清空已解码的有效 PCM；已经欠载时只推进解码器状态，不补播已经过去的时间。长缺口不无限补偿。
- 桌面播放端每五秒回传不包含声音内容的计数：欠载次数、丢弃包、缺包补偿、排队长度、输出回调大小和采样率。Windows 日志中的 `PF_AUDIO_CAPTURE`、`PF_AUDIO_SEND`、`PF_AUDIO_RECEIVE` 分别用于区分采集/编码、发送信用不足和接收播放欠载。
- 关闭共享后停止音频，未配对设备不能请求。旧发布端未声明能力时显示升级提示。默认关闭的设备不会创建采集订阅。
- 不包含麦克风、语音通话、按应用隔离音频或严格的音画同步时钟。可靠流在持续丢包下的体验、Mac 实机延迟及音画偏差仍需实测，不承诺不占带宽或 CPU。

## 调研依据

RustDesk 的 [audio_service.rs](https://github.com/rustdesk/rustdesk/blob/master/src/server/audio_service.rs) 使用系统播放采集和 Opus，按 10 ms 分包；[播放实现](https://github.com/rustdesk/rustdesk/blob/master/src/client/audio_playback.rs) 使用独立播放缓冲。[协议](https://github.com/rustdesk/rustdesk/blob/master/libs/base/protos/message.proto) 区分音频格式、音频帧和禁用音频选项。本实现独立编写，没有复制其 AGPL 实现。

微软的 [Loopback Recording](https://learn.microsoft.com/windows/win32/coreaudio/loopback-recording) 说明 WASAPI 系统回环不依赖硬件 Stereo Mix。CPAL 的 [WASAPI 后端](https://github.com/RustAudio/cpal/blob/v0.16.0/src/host/wasapi/device.rs) 在 render 设备上设置 loopback 标记。

UU 为闭源软件，没有验证到足够的官方音频实现说明。[非官方 Linux 互通项目](https://github.com/VallierDev/uu-remote-linux/blob/main/README.md) 描述了 WebRTC + Opus；这只能作为互通项目的依据，不能据此确认 UU 官方 Windows 客户端的采集 API、码率或缓存参数。

## 验证

- Mac 先运行 `cargo test -p paneferry-audio` 构建 libopus，再运行 `python3 tests/e2e/mac_publisher_boundaries.py`。探针也可使用本机 Homebrew 的 libopus。用合成 PCM 经 AudioToolbox 编码，独立用 libopus 检查每声道 240/480 个采样和左右声道信号，使用替代采集源和真实本机套接字验证授权、混合订阅、流控与停止。测试不录制桌面声音，尚需在已授权的 Mac 上验证实际系统输出和跨设备收听。
- `cargo test -p paneferry-audio`：Opus 5/10 ms 立体声往返、44.1/48/96 kHz 转换和跨包采样相位。
- `cargo test -p paneferry-audio real_loopback -- --ignored --nocapture`：真实播放约一秒低音量测试音，回环采集并解码，检查非静音 PCM、共享采集和最后订阅关闭的资源释放。需 Windows 实机默认输出设备。
- Windows 发布端测试：未确认包上限、恢复确认后继续发送、关闭共享终止订阅。
- QUIC 测试：数据报与可靠控制流往返、桌面 JSON 兼容、旧端回退及无效数据报隔离；原有视频阻塞时输入控制恢复测试仍执行。
- 启动器测试：每设备默认关闭/保存/关闭隔离、延迟包丢弃。另运行前端类型检查、构建及既有测试。
- 抖动回归：模拟可靠流发生 30 ms 延迟后集中交付，旧 20 ms 预缓冲会欠载、新策略保持连续；验证集中到达 24 个包不会断开播放器、短缺包补偿和长缺口不积压。
