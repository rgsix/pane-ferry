# 窗渡 PaneFerry

窗渡让你在局域网内的 Mac、Windows 和 Ubuntu 之间共享应用窗口。例如，在 Mac 上接入 Ubuntu 已经打开的 Firefox，就能继续使用原来的标签页和登录状态。窗口显示在 Mac 上，应用仍在 Ubuntu 上运行，下载的文件也保存在 Ubuntu。

**[官网](https://rgsix.github.io/pane-ferry/) · [下载各平台安装包](https://github.com/rgsix/pane-ferry/releases) · [快速开始](#快速开始) · [产品功能](#产品功能) · [完整使用教程](docs/usage.md) · [版本记录](CHANGELOG.md)**

许可证：[PolyForm Noncommercial 1.0.0](LICENSE)。商业用途须符合许可证的明确授权范围或另行取得授权，详见下方[许可证与商业授权](#许可证与商业授权)。

## 快速开始

### 在两台设备上安装

Mac、Windows 和 Ubuntu 可以同时共享本机应用和接收远端窗口。Android 手机和平板可作为接收端。在 [v0.3.0 正式版（新年版）](https://github.com/rgsix/pane-ferry/releases/tag/v0.3.0) 发布页展开 **Assets**，下载两端对应的安装包，用同一版本的 `SHA256SUMS` 核对文件。

| 设备 | 安装方式 |
| --- | --- |
| Apple Silicon Mac（macOS 13 及以上） | 解压以 `-macos-arm64.zip` 结尾的安装包，将“窗渡 PaneFerry.app”拖入“应用程序”。 |
| Windows x86_64 | 运行以 `-windows-x86_64-setup.exe` 结尾的安装程序，按当前用户安装。共享窗口时保持 Windows 桌面已登录并解锁。 |
| Ubuntu x86_64 | 双击以 `_amd64.deb` 结尾的安装包，用“应用中心”或“软件安装”安装，然后从应用菜单打开窗渡。用户目录安装可选 `-linux-x86_64.tar.gz`。[脚本安装步骤](docs/usage.md#ubuntu脚本安装包保留兼容) |
| Android 8.0 及以上（arm64-v8a） | 下载开发签名的 `paneferry-v0.3.0-android-arm64-v8a.apk`，核对来源后按系统提示允许安装未知来源应用。 |

Ubuntu 安装包 `paneferry_0.3.0-1_amd64.deb` 随附 GNOME 扩展 v18。在 GNOME 50 上接管本机已有的 Wayland 窗口时，请在“扩展”中启用“窗渡 PaneFerry”。首次安装后若找不到扩展，先保存工作，再注销并重新登录 Ubuntu 桌面。

### 在 Mac 上打开 Ubuntu 的应用窗口

1. 两台电脑接入可互访的局域网，分别打开窗渡。在 Ubuntu 的“本机共享”确认共享已开启。设备使用原生 QUIC 连接，默认端口为 UDP 42424。
2. 在 Ubuntu 的“设备管理”点击“生成本机邀请”，通过可信方式把邀请传到 Mac。邀请五分钟内有效，只能使用一次。
3. 在 Mac 的“设备管理 → 添加设备”粘贴邀请，点击“配对设备”。同一局域网内通常会自动找到 Ubuntu，无需手填地址。两端都会保存配对关系。
4. 在 Mac 的“应用工作台 → 当前设备”选择 Ubuntu。在“运行中的窗口”找到 Firefox，点“连接窗口”。如果 Firefox 已安装但尚未打开，在应用列表找到它，点“在原桌面打开”。
5. 首次接管时，在 **Ubuntu 本机** 的系统控制授权弹窗点“允许”。现在可以在 Mac 的 Firefox 接收窗口里点击、滚动和输入。
6. 用完后关闭 **Mac 接收窗口**，Firefox 会继续在 Ubuntu 上运行。下次从“运行中的窗口”重新连接即可。若要结束 Firefox，请在远端应用画面内退出。

一次配对可双向使用。要在 Ubuntu 上打开 Mac 应用，在 Mac 的“本机共享”开启共享，点击“允许共享所需权限”，为 `PaneFerryNode.app` 授予屏幕录制和辅助功能权限。然后在 Ubuntu 工作台选择这台 Mac，打开应用或连接已有窗口。[Mac 发布指南](docs/mac-publishing.md)

要使用 Windows 上的应用，在 Windows 的“本机共享”开启共享，与控制端配对，再从控制端的“运行中的窗口”选择目标窗口。属于该窗口的菜单和对话框可随主窗口一起显示。[Windows 发布指南](docs/windows-publishing.md)

配对失败时，先核对邀请是否过期，以及两端能否通过 UDP 42424 通信。若局域网发现（UDP 42425）受限，可展开“手动填写对方地址”，输入对方的局域网地址。已经配对却看不到应用时，检查对方是否开启共享，再点“刷新应用”。已有窗口的变化用“刷新运行状态”查看。[常见问题](docs/usage.md#7-常见问题)

### 在 Android 上连接电脑

在电脑的“设备管理”点击“生成本机邀请”。在 Android 底部点“设备 → 扫码配对”，扫描电脑上的二维码，核对来源后点“配对设备”。扫码在本机完成，也可直接粘贴邀请码。到工作台的“窗口”栏连接已有窗口，或在“应用”栏搜索并打开应用。点画面边缘的“操控”手柄，可切换手势或开启“手机自适应”。[Android 操作说明](apps/android/README.md#操作)

## 产品功能

| 功能 | 使用方式与支持范围 |
| --- | --- |
| 应用工作台 | 按名称搜索所选设备的应用或窗口。点星号收藏常用应用，也可从“最近使用”再次打开。切换设备后，已打开的窗口仍连接原设备。 |
| Ubuntu 独立运行 | 两人需要分别操作时，可在支持的应用条目上点“独立运行”，在独立虚拟桌面启动或恢复该应用。本机使用者可继续操作原桌面。 |
| 双人并发隔离 | 在 Mac 或 Windows 的“本机共享”开启隔离，将远端应用窗口放到单独的虚拟屏。本机可随时收回。两人仍共用登录账户和系统剪贴板。 |
| 多窗口接管 | 桌面启动器默认接入已连接应用的新窗口，可在“新窗口自动接入”中统一关闭或按应用配置。“接管全部窗口”默认关闭，开启后会连接这台设备已有和新出现的可接管窗口。 |
| 整桌面（实验功能） | 在“整桌面”选中显示器，可操作 Mac、Ubuntu GNOME/Wayland 或 Windows 当前已登录的桌面。Mac 只列出物理显示器，操作会影响本机前台。[整桌面说明](docs/usage.md#6-整桌面模式实验功能) |
| 输入与剪贴板 | 中文由本机输入法组合后提交。跨设备剪贴板仅在主动复制或粘贴时传输。Mac 控制 Ubuntu 的 X11/XWayland 窗口时可双向传递文本、截图、文件和文件夹。控制 Windows 窗口时使用远端剪贴板。[剪贴板格式与上限](docs/clipboard.md) |
| 窗口尺寸 | 在“显示设置”选择“适配本机窗口”或“保持源窗口尺寸”。Mac 接收窗口的“显示”菜单还可切换全屏或指定固定分辨率。[窗口显示设置](docs/usage.md#4-窗口显示和帧率) |
| 帧率与画质 | 帧率上限可选 30 或 60 帧/秒，默认 60，实际帧率随画面和连接状态变化。Mac 已打开的窗口可从“显示 → 帧率”即时切换。发布端支持时，Mac 和 Ubuntu 接收端还可试用 4:4:4 清晰色彩，改善彩色文字和细线的显示。 |
| 系统声音 | 桌面端和 Android 可收听 Mac、Windows 或 Ubuntu 的系统输出。声音默认关闭，关掉画面仍可收听。Mac 和 Linux 可让接收端接管声音并暂时静音本机。[系统声音说明](docs/system-audio.md) |
| 手动更新 | 在桌面侧栏或 Android 的“版本与更新”点“检查更新”。仅在手动操作时访问 GitHub Releases，下载后校验 SHA-256。[升级说明](docs/usage.md#手动检查更新) |

**屏幕扩展**可以把 Mac 或 Windows 桌面扩展到已配对的 Ubuntu、Windows 或 Android 设备。默认只显示画面。源端授权后，支持触控的接收端可点击、拖动和滚动，也可锁定纯显。Windows 发起扩展需要 Parsec VDD 或空闲的虚拟屏，不会占用物理副屏。[屏幕扩展说明](docs/screen-extension.md)

## 运行链路

Ubuntu Agent 以当前用户身份读取应用名称、图标和可接管的窗口。客户端只能请求发布端列出的应用 ID。GNOME 优先接入已有窗口，应用尚未运行时在原桌面启动。显式选择“独立运行”会使用 Xvfb 和 Openbox。固定启动参数或指定 X11/XWayland 进程可在发布端的 `apps.json` 配置。[应用与窗口发现](docs/application-discovery.md)

配对设备通过原生 QUIC 可靠流传输 H.264 画面、键鼠输入和会话控制。Mac 使用 AppKit 窗口和 VideoToolbox 解码，Ubuntu 使用 GTK/GStreamer 接收。短暂断网后，接收窗口会尝试重连原会话，前提是远端应用和会话仍在运行。[统一传输指南](docs/native-transport.md) · [QUIC 链路验收](docs/quic-only-validation.md)

命令与软件包使用 `paneferry` 前缀。升级沿用原有设备身份、配对和配置。[命名与升级兼容](docs/naming.md)

## 仓库

- `apps/linux-agent`：用户级发布器、私有本机接口、持久图形会话。
- `apps/launcher`：Mac、Windows、Linux 共用的 Tauri 2 + Vue/TypeScript 管理界面和平台适配。
- `apps/android` 和 `crates/mobile-core` 提供 Android 接收端和原生 QUIC 连接核心。
- `apps/mac-windowhost`：Swift/AppKit 原生窗口宿主。
- `apps/mac-node`：Mac 本机窗口发布、H.264 编码和输入执行辅助组件。
- `apps/windows-node`：Windows 当前桌面单窗口发布入口。
- `crates/backend-windows`：Windows 窗口身份、WGC 采集、Media Foundation 编码与输入。
- `crates/platform`：Unix / Windows 本机 IPC 与私有文件存储。
- `apps/linux-client`：Linux GTK/GStreamer 原生接收、输入法与剪贴板组件；当前源码安装包使用公共管理界面。
- `crates/network`：两端共用的 QUIC、配对、设备路由和二进制流组件。
- `crates/`：协议、传输和 Linux 后端等 Rust 组件。
- `deploy/`：人工审核并安装的 Linux 用户服务、白名单示例。
- `website/` 存放[项目官网](https://rgsix.github.io/pane-ferry/)的静态文件，详见[维护与发布说明](docs/website.md)。
- `docs/design-v1.md`：产品设计与阶段规划。
- `docs/wire-contract.md`：当前 RWP/1 本机业务契约。
- `docs/architecture.md`：实现与设计差异。
- `docs/threat-model.md`：安全边界。
- `docs/acceptance.md`：实机验收覆盖范围与剩余步骤。

## 从源码运行

在对应系统准备好工具链，从仓库根目录运行构建脚本。生成的应用或安装包可按上方[快速开始](#快速开始)使用。

| 平台 | 构建命令 | 依赖与组件说明 |
| --- | --- | --- |
| macOS | `bash apps/launcher/scripts/build-macos.sh` | [启动器](apps/launcher/README.md) · [Mac 窗口宿主](apps/mac-windowhost/README.md) |
| Windows | 在 PowerShell 中运行 `.\scripts\build-windows.ps1` | [Windows 控制端构建](docs/windows-receiving.md#构建和启动) |
| Ubuntu | `bash scripts/build-deb.sh` | [Debian 包构建](docs/debian-package.md) · [Linux Agent](apps/linux-agent/README.md) |
| Android arm64-v8a | `bash scripts/build-android.sh` | [Android 构建与安装](apps/android/README.md#构建与安装) |

## 当前边界

已在 Apple Silicon Mac 与 Ubuntu 26.04 上验证 xterm 的真实画面、键鼠输入、窗口缩放、隐藏恢复和断开重连。控制端输入法与主动双向文本、截图及文件剪贴板已实现，并在原桌面 Firefox 上实测点击、中文输入、多行粘贴和复制回传。以 `docs/validation.md` 的实际记录为准。

Ubuntu 接收 Mac 应用时，双机测试已覆盖 H.264 画面、点击、中文和 emoji 输入、双向文本剪贴板、缩放及同会话重连。[双向测试记录](docs/quic-only-validation.md)

Windows 安装包支持应用窗口、源端弹窗与菜单合成、按显示器整桌面接管，以及默认关闭的设备系统声音。Mac → Windows 的窗口、整桌面及音频已获实机反馈；其他跨平台组合仍需验证。见 [Windows 发布指南](docs/windows-publishing.md)、[Windows 控制端](docs/windows-receiving.md)和[系统声音](docs/system-audio.md)。

多台物理设备并发、复杂菜单、跨屏与长期运行仍待完整验收。远端应用拥有发布端当前用户的权限。配对和本机授权的边界见[威胁模型](docs/threat-model.md)。

## 构建与验证

在已装好项目工具链的开发机上运行 `bash scripts/check.sh`。Swift/AppKit 构建需要 macOS SDK。各平台的本地测试和双机实测分别列在[验证记录](docs/validation.md)和[验收清单](docs/acceptance.md)中。

## 许可证与商业授权

除另有说明外，本项目采用 **PolyForm Noncommercial License 1.0.0**，SPDX 标识为 `PolyForm-Noncommercial-1.0.0`。完整且未经修改的官方条款见 [LICENSE](LICENSE)（[官方来源](https://polyformproject.org/licenses/noncommercial/1.0.0)）。

该许可证允许在其规定的用途范围内使用、修改和分发。除一般非商业用途外，`Personal Uses` 和 `Noncommercial Organizations` 条款还明确列出允许的个人用途及特定机构用途；这些条款仍完整适用，不能将本说明理解为无例外的全面禁商用。

不在许可证明确许可范围内的商业用途，须事先取得相关著作权人的单独书面授权。可通过[项目仓库](https://github.com/rgsix/pane-ferry)联系维护者申请；申请本身不构成授权。分发副本时须遵守原文的 `Notices` 条款，提供许可证副本或其官方链接，并保留适用的 `Required Notice:` 通知。

这是限制商业用途的**源码可用许可证**，不符合 [OSI 开源定义](https://opensource.org/osd)中不得限制商业领域使用的要求。第三方依赖及单独标注的文件继续遵循各自的许可证，本项目许可证不替代其条款。以上中文内容仅作说明，具体权利和义务以 [LICENSE](LICENSE) 原文为准。

## 友情链接

[LINUX DO](https://linux.do/) — 新的理想型社区，真诚、友善、团结、专业，欢迎一起交流 Linux、开源项目与开发技术。
