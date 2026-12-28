# 窗渡 PaneFerry · Android 接收端

支持 Android 8.0（API 26）及以上的 arm64-v8a 设备。客户端在应用进程内通过 [mobile-core](../../crates/mobile-core/README.md) 连接已配对设备。默认使用原生 QUIC，设备地址可以是 IPv4 或能解析到 IPv4 的主机名，缺省端口为 UDP 42424。

## 构建与安装

从仓库根目录运行。需要 JDK 17 或 21、Android SDK Platform 35、Build Tools 35、NDK、Rust 的 `aarch64-linux-android` target、`cargo-ndk` 和 `unzip`。首次构建需要下载 Gradle 与 Maven 依赖。脚本优先使用 `$HOME/.cargo/bin`，会在 SDK 的 `ndk/` 目录选择版本最高的 NDK。可用 `ANDROID_NDK_HOME` 指定其他已安装版本。

```sh
export ANDROID_HOME="${ANDROID_HOME:-$HOME/Library/Android/sdk}"
bash scripts/build-android.sh
(cd apps/android && ./gradlew testDebugUnitTest lintDebug)
"$ANDROID_HOME/platform-tools/adb" install -r apps/android/app/build/outputs/apk/debug/app-debug.apk
```

使用 Android Studio 时，先执行构建脚本生成 JNI 库，再打开本目录。改动 Rust 核心后也需重新生成。设备身份与配对记录使用应用独立的 `noBackupFilesDir/paneferry`，卸载或清除应用数据后需要重新配对。

## 操作

- 在源设备生成一次性邀请。在「设备 → 添加设备」粘贴地址和邀请，核对地址后确认。工作台的刷新按钮可重新查询目录和副屏邀请。
- 点选运行中的窗口、可恢复会话或显示器。已安装应用默认在原桌面打开，发布端支持时可在「更多」里选择「独立运行」。
- 触控板模式下单指移动光标，轻点左键，双击后按住拖动，双指轻点右键。直触模式下点击画面定位，长按右键。两种模式都支持双指滚动。
- 悬浮栏可左右滚动。点击修饰键保持按下，再次点击释放。键盘按钮使用系统输入法，只有提交的文字会传给远端。复制、粘贴均需主动点击，仅远端剪贴板设备禁用两项操作。
- 默认保持源尺寸。开启「适配本机屏幕」会请求调整远端应用窗口。断开保留远端程序，可回工作台恢复。
- 确认接受邀请后才进入全屏只读副屏。轻点画面显示退出按钮，返回键也可释放副屏。网络完全中断时源端可能需要等待恢复期限到期。

## 真机验收

在真实设备上分别检查奇数尺寸视频的边缘与点击位置、旋转和前后台切换、中文输入与蓝牙键鼠、多窗口焦点、断线重连后的首个关键帧、只读副屏退出回收。用测试文本核验主动复制及受限设备禁用状态。JVM 单测和宿主 JNI 回环测试都无法覆盖手机的实际 MediaCodec、Surface、输入法和系统剪贴板行为。
