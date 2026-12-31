# 实现期 RWP/1 契约

下文定义RWP/1 本机业务接口。原生 QUIC 通过 RWN/2 多可靠流承载相同业务语义、二进制视频及控制水位，音频帧可协商使用 QUIC DATAGRAM，见[统一传输指南](native-transport.md)。

私有本机 IPC 与本机桥接的 stdin/stdout 默认承载 UTF-8 JSON Lines（Protobuf 留待兼容升级，当前不称 protobuf 实现）。客户端请求行最大 64 KiB，服务端事件行最大 16 MiB，H.264 视频帧默认用 Base64，双方可协商[本机二进制帧](#本机二进制帧)。视频宽高 1..4096，总像素 <= 8M；协议帧率上限 90 fps，旧控制端未指定时默认 60 fps，静止帧去重。所有请求与响应都必须包含 version:1，其他版本拒绝。每个消息 type 为以下字符串，version:1，服务端事件带 session_id、seq；窗口几何事件带 window_id（u32）与 geometry_revision（u64）。跨机传输只允许已配对的 QUIC 设备，不接受远端 shell 命令。

客户端第一条：{"type":"hello","version":1}；服务端 hello 包含 capabilities 字符串数组。
支持 H.264 时 hello 声明 native.h264；客户端在 launch/resume 之前发送 video.enable {codec:"h264"}，服务端回 video.ready {codec:"h264"}。没有 H.264 能力时客户端拒绝附着；没有 PNG 窗口帧、静止 PNG 补帧或编码失败回退。支持自适应速率时还声明 video.qos，并可在 hello 中报告 video_max_fps:1..90。Mac 控制端按用户选择的 30 或 60 fps 上限（缺省 60）与发布端报告上限的较小值发送 video.enable {max_fps,feedback:true}；运行中从显示菜单选择后发送 video.configure {max_fps:1..90}，编码流随之重建。自动重连保留当前选择，显示器迁移不覆盖它；协议整体仍允许最高 90 fps，Ubuntu 接收端保留其原有显示器协商策略。远端未报告上限时按协议 90 fps 处理，显示器未报告刷新率时按 60 Hz 处理。控制端发送 video.feedback {frame_id} 累计确认该连接已处理的帧。Mac 在提交视频样本或完成 AppKit 位图绘制后确认。被新画面取代的帧仍按序解码并归还发送额度，只有实际完成显示回调的帧才可附带协商过的 timing。GTK 在绘制回调后确认。反馈不代表系统合成、屏幕扫描或光子延迟。发布端按反馈降低或恢复采集目标。静止画面不重复发送，实际帧率还受应用重绘、采集、编码、网络和解码限制；协商值只是上限。旧控制端不发送反馈时保持固定 60 fps 上限。Ubuntu 接收端用解码输出的时间戳匹配帧号，避免丢帧后误确认未显示的画面。这些设置仅影响该控制连接，不能指定客户端编码程序或采集进程。
客户端 app.list，服务端 app.list {apps:[{id,name,description,unavailable_reason?:null|string}]}。unavailable_reason 是现有窗口绑定已失效等稳定错误码，由客户端映射为提示；缺失或 null 表示未发现不可用原因，不保证后续启动必定成功。

声明 `video.activity` 的发布端接受 `video.activity {state:"foreground"|"background"|"suspended"}`。前台使用所选帧率上限，后台将采集/发布目标限制到最多 5 fps；暂停时不提交新的像素准备和视频编码，仍处理输入、存活和窗口元数据。服务端确认 `video.activity.changed {state}`；暂停确认后不再发出排队或正在编码的旧帧。恢复会刷新当前窗口，即使画面静止也从新的独立关键帧开始；暂停时间不作为网络拥塞反馈。该状态仅作用于当前连接，不暂停源应用或断开窗口租约。Mac 通过焦点、可见性、遮挡和最小化事件更新状态，退到后台/隐藏合并 100 ms，回到前台立即恢复。所选 30/60 fps 偏好保留。旧发布端仅在支持 `video.qos` 时使用 5/1 fps 降频兼容，不发送其不支持的暂停请求。两端 QUIC 网络组件均需支持转发 `video.activity`。
新版 app.list 从 GIO 每次发现已安装桌面应用，并追加自定义入口。响应另有 discovery_supported:true、discovery_error:null|code；每项有 source:"desktop"|"custom" 和 icon_png:null|base64。图标仅为受限 PNG，应用图标最多 12KiB / 96px；控制端检查格式头、尺寸和长度。客户端不接收可执行路径或 argv；旧 Agent 没有 discovery_supported 时，新启动器明确提示需要更新。自动应用最多 512 个，自定义配置最多 256 个，控制响应行仍限制 16MiB。
客户端 window.list，服务端 window.list {windows:[{id,app_id:null|string,window_id,name,title,icon_png,minimized,focused?:bool,controlled,session_id:null|string,application_scene?:bool}],unavailable_reason:null|code}。最多 128 个当前用户的 X11/XWayland 窗口及已启用 GNOME 桥接的原生 Wayland 窗口。app_id 是核验后的目录关联，不用标题猜测。application_scene 仅在该原生 Wayland 窗口的运行桥接版本至少为 4 时为 true；X11 为 false，旧发布端缺失时按 false 处理。客户端的场景偏好仅对明确支持的单个来源生效，其他来源继续兼容显示，不把节点级 application.scene 声明当作所有窗口的能力。只读查询不得截屏、改变焦点/尺寸或发送输入；单个窗口图标不超过 16KiB / 128px。自己的独立虚拟桌面和已接收的远程窗口不重复发布。

仅当本次连接的 hello 声明 `window.list.lite.v1` 时，自动接入轮询才可发送 `{"version":1,"type":"window.list","include_icons":false}`。此时每项返回 `"icon_png":null`，其余元数据和接入资格不变。布尔字段 `include_icons` 缺省为 true。未声明能力时客户端必须省略该字段。
可选字段 `focused` 表示窗口当前在发布端桌面获得焦点。窗口最小化、无法读取焦点或旧发布端缺少该字段时，按 `false` 处理。焦点变化不授予接入权限。
窗口还可返回 `application_key`（目录应用 ID，未匹配目录时使用可执行路径的 SHA-256 标识）与 `auto_connectable`。前者仅用于按应用保存偏好，不是窗口身份或授权依据；后者排除菜单、工具提示等不应独立打开的表面。旧发布端缺失时自动接入关闭，手动连接保持可用。已经属于受控会话的跨进程 Wayland 对话框仍返回该会话的 `session_id`，避免另建接收窗口。

接管从 window.list 返回的 id 仍使用 app.launch，不允许客户端传 PID、显示号、认证文件或任意 XID 作为接入目标。服务端注册并复核 XRes 客户 PID、同 UID、进程启动时间、可执行身份和选中窗口，仅该主窗口及关联弹窗进入会话。同 PID 的其他主窗口不属于这个会话。session_id 非空时从远程会话区重连，避免重复接管。
客户端 app.launch {app_id,request_id,backend:"native",attach?:bool,scale_factor?:1|2,scene?:{width,height}}；服务端 session.started {session_id,backend,display,scale_factor}。scale_factor 缺省为 1，是新实例的界面缩放偏好，不是固定分辨率，也不保证工具包实际采用。独立会话在启动前设置工具包参数，已有窗口沿用源应用的界面缩放。attach 默认 true，保留直接 WindowHost 启动并推流的兼容行为；启动器使用 attach:false，仅幂等创建会话，不占控制权，再以 session.resume 附着 WindowHost，避免连接交接竞争。相同 request_id 在已有控制端在线时仍返回同一会话；已退出会话的请求 ID 返回错误，不重新启动。
可选 `scene` 请求源端合成的固定像素画布，必须先协商 `application.scene` 能力；缺省继续分窗口模式。画布宽 640..4096、高 480..4096、总像素不超过 8M，宽高须整除 scale_factor。首版只接受已打开的 GNOME/Wayland 目标和桥接版本 4；其他来源返回 `application_scene_unavailable`，绝不自动改为整桌面采集。scene 与缩放纳入 request_id 幂等校验。已断开的外部 Wayland 会话可重新 app.launch 切换显示方式，只替换窗口租约，保留原应用进程。独立子进程会话不通过该操作销毁。

支持 `app.launch_mode` 的发布端在应用目录项返回 `launch_modes`，首项为默认动作。客户端可在 `app.launch` 中指定 `launch_mode:"desktop"|"isolated"`。Linux 的 `desktop` 接入匹配的真实窗口或让已登录的 GNOME 按桌面入口启动，`isolated` 创建独立 Xvfb 会话，并沿用分窗口显示。两种模式各自复用同类会话，模式纳入 `request_id` 幂等校验。省略字段沿用旧版行为。Linux 的应用会话清单用 `launch_mode` 标明实际来源。

### Mac 双人并发隔离屏

Mac 仅在本机明确开启并且支持虚拟屏时同时声明 `app.launch_mode` 和 `window.concurrent.v1`，此时每个 `app.list` 应用有 `launch_modes:["desktop","isolated"]`。控制端每次连接重新协商。仅有 `app.launch_mode` 不能推断支持下列 Mac 扩展。

- `app.launch` 保留原字段。省略 `launch_mode` 等同 `"desktop"`。`"isolated"` 把获准的应用主窗口移到本机按需建立的隔离屏。发布端关闭该功能时返回 `launch_mode_unavailable`，原生全屏返回 `unsupported_fullscreen`，均不自动切换到前台操作。
- `{"version":1,"type":"window.attach","id":"<window.list 中的 id>","request_id":"…","isolated":true,"attach":false}` 只接入已列出的现有窗口。使用完整的字符串目录 ID，不能用数值窗口号或 PID 代替。可选 `isolated` 默认 false。它等价于用该目录 ID 做 `app.launch`，`attach` 默认 true，false 时先取得会话再 `session.resume`。两条路径共享请求历史，同一请求 ID 改变目标或模式返回 `request_id_conflict`。
- 应用的 `session.started`、`session.snapshot` 和 `session.list.sessions[]` 均带实际 `launch_mode:"desktop"|"isolated"`，与整桌面和副屏的 `mode` 分开。旧端缺失时按普通窗口处理。隔离期间 `window.restore` 仅撤销手机自适应缩放，保留隔离位置。
- 隔离会话的指针、逻辑键、文本及普通 `window.focus` 使用进程内聚焦和定向输入。只有显式操作才发送 `{"version":1,"type":"window.focus","window_id":7,"activate":true}`，请求一次前台激活，不改变后续输入模式。`activate` 是可选布尔值，默认 false。复制或剪切无法确认前台来源时失败，用户可临时激活后重试。
- 主动断开立即归还窗口。预创建未接入和意外断线保留 20 秒，超时归还。本机拖回物理屏时保留本机位置。收回、关闭开关、停止共享、锁屏和退出发布端都会结束隔离会话，在线控制端收到 `session.exited`，应用进程保留。重试已结束会话不得重新移走窗口。

仅本机 `management.sock` 接受 `isolation.set {enabled:bool}` 和无参数的 `isolation.reclaim`，后者保留开关。均返回本机 `node.info`，含 `isolation_available`、`isolation_enabled`（缺省 false）、`isolated_window_count` 和 `isolated_windows:[{window_id,title,app_name}]`。网络接口不转发 `isolation.*`，远端 `node.info` 不包含这些管理字段。

### 会话与画布

应用会话画面只发布一个 `role:"session",surface_type:"session",parent_id:null` 的窗口，`session.list`/snapshot 的 mode 为 `scene`。原生菜单和对话框已在源端画布中合成，不另发子窗口视频。Mac 调整窗口时等比显示，不回发 window.configure；重设画布需断开后重新 app.launch。它与 mode=desktop 的授权范围不同。

客户端 session.resume {session_id}；服务端 session.snapshot {session_id,windows:[完整 window.created 数据]}。
客户端 session.list；服务端 session.list {sessions:[{session_id,app_id,backend,display,controlled,window_count?:number|null,unavailable_reason?:null|string}]}，只返回尚未退出的会话，不抢占控制权。window_count 为当前可见窗口数；0 表示进程虽仍在运行但没有可列出的窗口，null 表示暂时无法确认。unavailable_reason 为扫描失败的稳定错误码，缺失或 null 表示未发现错误；客户端应结束该会话的“启动中”状态并显示本地映射提示，保留原会话供重试。native controlled 为 true 时客户端应先从原宿主断开；原宿主关闭/断线后可从新启动器重新列出并附着。
客户端 session.detach，退出桥接但保留远端会话。

display 为本地 X11 显示号，允许 0；原生 Wayland 使用 0 占位，不表示 X11 采集。白名单配置 existing 时，app.launch 接入经批准的现有进程窗口，不新建应用；协议和 native 后端值保持不变。重复请求复用该进程会话。PID、Xauthority 等接入参数不属于客户端协议，进程退出或身份变化后不得继续输入或捕获。
窗口事件 window.created/window.metadata {window_id,parent_id:null|u32,title,role:"toplevel"|"dialog"|"popup",x,y,width,height,geometry_revision,visible:bool}；visible 缺失时按 true 兼容旧端。隐藏/重新映射同一 XID 只更新 visible，保留身份和几何版本，隐藏时暂停帧，重新显示时重发当前帧；真正销毁才发送 window.destroyed {window_id}。

`parent_id` 表示发布端核验后接纳的会话内关联关系，可跨进程；不能由控制端提交任意 PID 或窗口扩大范围。快照包含该会话全部窗口。接收端按设备 UUID、会话与窗口分发画面和输入；Mac 本机窗口的红色关闭按钮执行 `session.detach` 并退出宿主，保留远端应用与会话。窗口级错误可附带 `window_id`，剪贴板失败只取消对应窗口的等待；旧端没有窗口编号时取消本连接尚未完成的复制，避免无限等待。

窗口元数据另带 scale_factor:1|2，旧端缺失时按 1；所有 width/height 都是实际渲染像素，Mac 逻辑窗口点数与它们分开管理。
视频帧使用 frame 类型，包含 codec:"h264",stream_id:u64,key_frame:bool,encoded_width,encoded_height。JSON 行模式另含 data:base64。启用反馈时还包含 frame_id:u64。视频负载是 Annex B 对齐的单个 access unit，最多 12 MiB，seq 仍按实际发送递增。encoded_width/height 仅允许在原尺寸为奇数时各补 1，解码前检查 SPS 编码尺寸、crop 后尺寸、参考帧内存预算；流首包必须含 SPS/PPS/IDR，后续参数集也要校验，显示前裁掉补边。stream_id 在连接内标识每窗口的新编码流，流首包是含 SPS/PPS 的 IDR；重连、resize、切换帧率上限和隐藏恢复都重新发关键帧。P 帧必须按发送顺序解码；丢包后不能把后续依赖 P 帧当成可解码画面；可在编码前合并原始画面、解码后合并待显示图像。
发布端声明 `video.keyframe` 时接受 `video.keyframe {window_id}`。网络桥接按窗口请求新的独立编码流，静止画面也必须重新采集或提交保留的原始图像。队列/发送流恢复前丢弃依赖 P 帧；只在新的 IDR 成功排入队列后恢复。旧发布端缺少该能力且遇到丢帧时明确结束连接，避免无期限保留无法恢复的画面。窗口销毁取消其发送任务并回收缓冲；显式 created/snapshot 与有序控制水位界定新窗口生命周期，迟到 metadata/frame 不能复活旧身份。

window.configure {window_id,width,height}；window.focus {window_id}；window.close.request {window_id}。

Mac、Linux 和 Windows 发布端可在 hello 中声明 `window.adaptive.v1`。仅分窗口应用会话可用，固定画布、整桌面和副屏不适用。整桌面拒绝窗口调整和还原，返回 `input_unsupported`。未声明能力时，控制端只发送原有的 `window.configure`，省略扩展字段，不发送还原请求。GNOME 原生 Wayland 的自适应操作需要运行中的 v18 或更新桥接，旧桥接返回 `wayland_bridge_outdated`，保留原有普通调整。

- `{"version":1,"type":"window.configure","window_id":7,"width":900,"height":1440,"adaptive":true,"force":false}` 请求按渲染像素就地调整。两个新增字段均为可选布尔值，默认 false，拒绝未知字段。仅用户主动选择“重新适配”时，控制端才能随 `adaptive:true` 发送 `force:true`。普通调整不建立还原记录。
- 首次自适应前，发布端先在本机保存原始位置、尺寸与进程和窗口身份，后续调整保留最初记录。以应用实际接受的几何为基准，本机移动或缩放超出容差时立即暂停，后续自动调整不得覆盖，直到主动重新适配或还原。原生全屏期间不调整窗口，即使带 force 也不退出全屏。
- `{"version":1,"type":"window.restore","window_id":7}` 还原当前会话指定窗口，省略 window_id 还原本会话所有已适配窗口。显式 null 或非 u32 均无效。未适配过的窗口幂等成功。回读确认还原后移除记录，推送 `window.metadata`。Mac、Windows 主动断开和 Linux 控制租约释放时自动还原，Mac、Windows 意外断线保留 20 秒重连宽限。发布端重启只恢复身份仍匹配的窗口。还原不关闭应用。
- 仅在当前控制连接对当前会话发过 `adaptive:true` 后，发布端才可发送 `{"version":1,"type":"window.adaptive.state","session_id":"s","seq":9,"window_id":7,"state":"active"}`。state 仅取 `active`、`restored`、`paused_local`、`unsupported_fullscreen`。事件走有序控制流，seq 递增，几何与帧版本仍以窗口元数据为准。重连不继承上一控制连接的通知订阅。

已下线的 `window.page-scale` 按未知请求处理。

Linux 应用窗口的显式 window.focus 也用于恢复已最小化或隐藏的受控窗口；普通输入不隐式恢复隐藏窗口。Mac 接收端保留隐藏主窗口的本地恢复入口，等待源端 visible:true 后恢复输入。隐藏的菜单与子窗口不创建恢复占位页。

Linux 窗口事件和会话快照可附加 `presentation:{x,y,width,height,kind,order}`。矩形使用同一源桌面的坐标系，原点在左上；GNOME 为逻辑坐标，X11 为该 X server 的坐标。它独立于视频像素尺寸及 `scale_factor`，不能拿逻辑偏移直接当像素偏移。`kind` 为 `window|dialog|menu|popup|tooltip|passive`，来自合成器窗口类型或 X11 EWMH/override-redirect；`order` 为从下到上的堆叠次序。`parent_id` 仍必须来自已授权窗口的 transient 关系，不用应用名、标题、尺寸或同 PID 猜测父子关系。未提供 presentation 的发布端沿用旧的 x/y 和视频宽高。

Mac 和 GTK 按父窗口实际图像区域（Mac 包括等比显示留边）换算子窗口的位置和大小。菜单、提示和临时浮层使用无标题栏的附属窗口，允许伸出父窗口边界；普通对话框保留正常窗口。浮层不抢键盘焦点，tooltip/passive 不拦截鼠标；菜单点击仍发送自身窗口号和自身视频像素坐标。父窗口隐藏、销毁、尚无匹配画面或关系成环时隐藏子窗口。独立合成器窗口可有独立视频流，但无需把像素复制合并到主窗口；源端本来已合成的 subsurface 保留在原视频里，不重复拆分。

GNOME 桥接版本 3 提供上述类型和堆叠信息。PipeWire 节点未就绪时返回 pending，由后续扫描推进，不在同步输入路径中等待三秒；短暂子窗口消失不应终止主窗口会话。桥接版本 2 仍可连接，但不能提供完整的浮层类型。
Mac 宿主红色关闭按钮只执行 session.detach 并退出宿主，不发送 window.close.request；后者保留为显式结束远端窗口的底层接口。用户也可在远端程序画面内选择关闭/退出。
window.configure 是合法像素尺寸的请求，不是成功确认。宿主默认按内容区 points × backingScaleFactor 计算，并按比例限制到 4096×2160 / 800 万像素预算。自动和手动模式均按成功解码图像的宽高比显示，远端回包不改变本机窗口大小。未匹配时留边，标题区分实际接收、目标、预算限制及等待/拒绝状态；旧画面与新几何不一致时不发送新点击。WM 内部窗口和从未显示过的辅助窗口不发布；已显示窗口隐藏后仍保留身份。迟到的隐藏/销毁窗口请求返回 window_unavailable，宿主等待元数据更新，不连续弹阻塞对话框。
input.pointer {window_id,x,y,button:0..7,pressed:bool}。button 0 只移动，4/5 滚轮。Mac 宿主立即传递有效鼠标移动；仅在本机发送队列尚未写出时，以同一窗口的最新连续移动覆盖旧坐标，点击、滚轮和释放保持顺序。
input.key {window_id,keysym:u32,pressed:bool}，用于导航、快捷键与非文字按键。控制端输入法预编辑保留在本地；input.text.commit {window_id,text} 只传已经提交的 Unicode，不把物理字母键或输入法切换修饰键发往被控端。
原生 Wayland 应用优先通过 text-input 交付。GNOME 扩展 v16 可在确定尚未提交且目标没有输入上下文时，允许 Agent 通过已授权的 EIS 键盘发送可表示的文字。焦点或进程变化、超时、提交结果不确定时均不重放，也不使用剪贴板。具体范围见[窗口与输入](window-resolution.md)。
声明 `input.authorization` 的 Agent，在接入原桌面 Xwayland 后额外发送 `input.authorization {state:"pending"|"ready"|"denied"|"paused"|"unavailable"}`，仍有当前 session_id / seq，只在状态变化时发送。授权属于 Agent 的共享输入会话，不随某个控制端断开而关闭。`desktop_authorization_pending` / `desktop_authorization_denied` / `desktop_input_paused` / `desktop_input_unavailable` 是受限输入错误码；控制端显示本地状态提示，不能为每次输入弹阻塞错误窗，也不能在授权恢复后重放等待期间的输入。恢复 token 不属于协议，不发送给客户端。普通 X11 / 独立 Xvfb 不发送此事件。
clipboard.paste {window_id,text} 由控制端主动粘贴触发。clipboard.copy {window_id,request_id} 由主动复制触发，成功返回 clipboard.data {window_id,request_id,text}。控制端只接受仍有效、窗口和请求 ID 相符的复制回包。没有通用 clipboard.read 接口或后台剪贴板同步。

原生 Wayland 应用会话可在 `session.started` 或 `session.snapshot` 中声明 `clipboard_click:true`。仅此时，控制端可在真实左键点击的 `input.pointer` 释放事件（button 1、pressed false）中附加一次性 `copy_request_id`，格式与复制请求 ID 相同。Agent 核验同窗口已交付的按下和释放。响应 `clipboard.click.result {window_id,request_id,text}` 沿用会话序号。非空文本来自本次点击产生的新数据源，`text:null` 表示观察结束且未产生新数据源。失败或无法确认时不发送成功响应。它与快捷键复制的响应不能互相完成请求。旧客户端和未声明能力的会话继续使用原有指针消息。
文字提交与旧版文本剪贴板接口只支持非空 UTF-8 纯文本，单次上限 8192 字节，禁止 NUL，超限报错而非截断。Agent 用 X11 selection 交付文字；XRes 校验请求方/selection owner 属于目标应用或经进程身份核验的桌面合成器桥接进程。原生 X11 等待读取完成；Xwayland 桥接完成数据请求后保留 selection source，以支持异步读取，后续文字/复制操作或断开时替换并清理。桥接读取不代表应用已经完成语义上的粘贴。复制先清除旧 selection 再触发本次 Ctrl+C，未产生新内容则超时失败，不返回之前的剪贴板。所有未完成操作有 3 秒超时；不会恢复或保存操作前的被控端剪贴板。
图片、文件/文件夹及剪切使用 `clipboard.bundle` 能力与独立 QUIC 可靠流，完整消息、限制、INCR 和缓存规则见[剪贴板说明](clipboard.md)。新旧文本接口保持兼容，没有后台同步。

新建自有实例使用不连接桌面 IM daemon 的 GTK/Qt 输入上下文，组合仍在控制端完成；现有进程的输入法环境不被修改。普通 X11 应用保持快速路径；Firefox 对新剪贴板快照增加 16ms 广告时间，并为快捷键转换保留 4ms 节奏，提前读取也会计入交付状态。selection 的读取确认不等同于编辑器的语义提交确认，客户端不得将其解释为网页已经接受输入。
服务端 error {code,message}，无敏感数据。会话退出 session.exited。

X11 原窗口超出每边 4096 / 800 万像素预算时，按 WM_NORMAL_HINTS 的最小、最大、基准、增量和宽高比约束寻找可采集尺寸。独立 Xvfb 画布为 4096×4096，扣除窗口装饰后的范围也参与约束；画布大小不提高单帧预算。无可行尺寸返回 `window_size_unavailable`；窗口管理器在两秒内未接受调整返回 `window_resize_failed`，不会无限重复 resize。两种失败都保留应用进程与会话；显式 launch/resume 可重新尝试，普通扫描不重置超时。

私有 X11 应用会话在已出现过的最后一个非 popup 窗口被确认销毁、连续成功扫描 1 秒未出现替代窗口后结束，即使应用进程仍在运行。最小化、隐藏、临时扫描遗漏但 XID 仍存在，以及扫描失败都不构成退出。只回收该私有会话拥有的资源；已有桌面窗口仍使用原进程和指定根窗口的存活判定，整桌面会话不使用空应用窗口判定。已结束会话从 session.list 隐去；Mac 接收端收到退出或重连终态后退出宿主。

已退出的原进程返回 existing_process_unavailable；已结束/回收的会话返回 session_exited / session_expired。明确拒绝启动后，启动器可清除待确认请求 ID，再由用户触发新启动；网络错误、超时与未知 request_failed 必须保留 ID。客户端只显示本地映射的错误码解释，不显示任意服务端详情。

需要桌面密钥服务兼容策略的应用，在本地总线或受限代理不可用时返回 `desktop_secrets_unavailable`。这是启动前的明确拒绝，不保留新会话。该策略由发布端本地目录决定，客户端不能提交总线地址、代理规则或修改启动策略。

H.264 编码使用两个固定工作线程，窗口按 ID 分配，每个编码器只在所属线程创建和使用；控制事件及 socket 写出由独立输出线程处理，不等待编码完成，也不持有会话输入锁。原始帧队列按窗口合并，已编码帧不任意丢弃；生命周期代号过滤旧编码结果。Mac 解码使用两个并发工作槽，同窗口顺序解码，控制读取不等待解码；隐藏、销毁和快照切换使旧结果失效，视频按窗口检查顺序号。待编码的同一窗口旧原始帧被最新帧替换，新帧仍排在此前的元数据事件之后；seq 在实际发送时生成。编码前像素去重包含 geometry_revision（PipeWire 使用转换后的 I420 有效行，忽略内存对齐字节），隐藏/重现会重发当前帧。反馈模式根据已显示帧的排队延迟在 15 fps 与配置上限之间调节采集节奏；输入请求优先于下一次采集，但连续输入时至少每 100ms 尝试一次扫描。QUIC 控制流优先级高于每窗口视频流，每窗口视频队列满时不阻塞上游控制读取，跳过丢失帧及其依赖，直到下一关键帧；实际帧率受编码、网络及控制端限制。已实现 H.264 over QUIC，尚未实现 WebRTC 视频轨道。

Catalog 来自该 Linux 用户安装的桌面入口，以及可选的 ~/.config/lan-remoteapp/apps.json 自定义入口。Exec 字段由发布器解析、启动前重新确认对应桌面入口；自定义配置只接受固定绝对 executable + argv 数组。客户端不能传 executable 或命令字符串。原生后端是唯一实现，其他 backend 值在协议解析时拒绝。网络组件通过本机私有 socket 访问发布器，不执行远端 shell 命令。完整行为见 [应用与窗口发现](application-discovery.md)。

窗口元数据可附加 `scale_mode`：`source` 表示沿用已有应用缩放，`requested` 表示只设置了启动缩放偏好，缺省表示未报告。`scale_factor` 仍用于兼容的窗口初始尺寸换算，不能单独证明应用实际 DPI；接收端依据成功解码的帧尺寸显示实际像素。

GNOME 50 原生 Wayland 使用合成器窗口身份、同 UID/进程启动时间及独占租约；接入仍使用服务端生成的 app_id。只采集选定主窗口和明确 transient 关联窗口，PipeWire 原图按 crop 元数据去除 padding/阴影后进入同一 H.264 输出。输入仍经共享 RemoteDesktop Portal 授权。原生路径当前只支持主动文本复制/粘贴；二进制剪贴板和剪切分别返回 `wayland_binary_clipboard_unavailable`、`wayland_cut_unavailable`，拒绝发生在删除内容前。

`resolution_limited` 带 window_id 时只拒绝该窗口的尺寸请求，连接和当前画面继续保留；未带窗口号时表示现有原窗口超出采集范围，需要先缩小。`wayland_bridge_unavailable` / `wayland_bridge_failed` / `wayland_capture_unavailable` / `desktop_locked` 中止本次控制连接并明确提示，保留原进程与会话，不自动创建替代浏览器配置。限制与实测记录见[像素、缩放与 Wayland](window-resolution.md)。

## 系统声音

发布端在 `hello` 声明 `audio.system.opus.v1`。配对设备在独立的可靠双向流上完成握手后发送 `{"version":1,"type":"audio.subscribe"}`。已启用视频或附着会话的连接不能订阅音频。音频按设备订阅，使用独立的 `sequence`，不依赖视频的 `session_id` 或 `seq`。

- 发布端同时声明 `audio.low_latency.v1` 时，订阅可带 `"frame_samples":240`（5 ms）或 `480`（10 ms），可与 `mode` 独立组合。只接受这两个 JSON 整数，其他值（含 null、布尔、浮点数和字符串）返回 `invalid_request`。省略时为 480。对未声明能力的发布端省略此字段。
- 首个成功响应为 `{"version":1,"type":"audio.format","codec":"opus","sample_rate":48000,"channels":2,"frame_samples":480,"mode":"listen","takeover_supported":true}`。旧发布端可省略最后两个字段，按 `listen`、不支持接管处理。Mac 未开启共享或缺少录屏权限时分别返回 `sharing_disabled`、`screen_recording_required`，采集或编码失败返回 `audio_unavailable`。
- `audio.frame` 带严格递增的正整数 `sequence`、相对订阅起点的非负毫秒数 `timestamp_ms` 和 `data`。Mac 每条订阅从序号 1 开始，丢帧可产生序号间隙。`data` 使用标准 Base64 表示单个 Opus 包。每包 1..1275 字节，每声道的实际采样数以 `audio.format.frame_samples` 为准（240 或 480）。发布端每秒发送 `audio.heartbeat`，没有音频帧时也维持心跳。
- 订阅成功后客户端发送 `audio.ack`，例如 `{"version":1,"type":"audio.ack","sequence":1}`，可附带 `playback` 统计对象。累计确认序号不得倒退或超过已发送序号。Mac 的 240/480 采样订阅分别允许 10/8 个未确认包，采集后超过 40/50 ms 丢弃。窗口满时跳过新包。最早未确认包等待超过 500 ms 时结束该订阅。关闭共享或停止节点会断开所有订阅。

### QUIC 音频数据报

帧长与传输独立协商。接收端仅在 Quinn 的 `max_datagram_size() >= 1200` 时发送 RWN/2 开流头 `{"op":"rwp","channel":"<UUID>","audio_datagram":true}`，否则省略该字段。发布端仅在收到布尔值 true 且自身也满足同一条件时，用 RFC 9221 QUIC DATAGRAM 传输 `audio.frame`。格式、状态、心跳、错误、请求和累计确认始终走原可靠有序控制流。

每个数据报含 33 字节头和一个 Opus 包。偏移从零起，区间右端不含。

| 字节 | 内容 |
| --- | --- |
| `[0]` | 版本 `0x01` |
| `[1,17)` | 当前连接的 RWP channel UUID 原始 16 字节 |
| `[17,25)` | 大端 u64 `sequence`，从 1 起 |
| `[25,33)` | 大端 u64 `timestamp_ms` |
| `[33,末尾)` | 原始 Opus，1..1275 字节 |

成功发送的数据报不重传、不占控制水位。未协商、超过当前数据报上限或传输层不支持时，该帧沿用可靠流 JSON 和原控制水位规则。接收端按连接和 UUID 分发，每路最多暂存 16 包，丢弃非法、未知、队满和过时数据报。先交付 `audio.format`，按递增序号交付音频，允许缺包。进程内接收数据报得到 `LocalMessage::BinaryAudio { sequence, timestamp_ms, payload }`，桌面本机 IPC 仍收到带标准 Base64 的 RWP/1 `audio.frame`。

### 系统声音接管

Mac 和 Linux 在 `hello.capabilities` 额外声明 `audio.takeover.v1`。缺少此能力时客户端省略 `mode`，禁止发送切换请求。共享开启时任一已配对设备可直接请求接管，无额外开关。同一主机只允许一条订阅接管，其余订阅可同时收听。

- `{"version":1,"type":"audio.subscribe","mode":"takeover"}` 的 `mode` 可省略，默认 `"listen"`。仅接受 `"listen"` 或 `"takeover"`，其他值（含 null）返回 `invalid_request`。`audio.format.mode` 是实际授予的模式。`takeover_supported` 表示输出支持接管，不表示当前空闲。
- 订阅后可在原流发送 `{"version":1,"type":"audio.mode","mode":"listen"}`，模式必填、取值同上。切换保留音频序号、确认窗口和解码器，不重新发送格式。
- 切换结果或主机主动让出通过 `{"version":1,"type":"audio.state","mode":"listen","reason":"local_override"}` 推送。成功切换时 `reason` 为 JSON null。已有持有者为 `busy`，无法静音或路由为 `unsupported`，本机手动恢复声音或切换输出为 `local_override`，本机收回为 `reclaimed`。这四种情况下保持 `listen` 和原流，首次请求未获准时先发 `audio.format` 再发 `audio.state`。接收端以主机状态为准，不自动抢回。
- 本机管理入口（Mac 的 `management.sock`、Linux 的私有 `agent.sock`）接受 `{"version":1,"type":"audio.reclaim"}`，恢复后返回更新的 `node.info` 或 `{"version":1,"type":"audio.reclaimed","active":false}`。QUIC 请求白名单排除此命令。`node.info` 包含布尔值 `audio_takeover_active` 和 `audio_takeover_supported`。
- 退出接管、断开、确认超时、关闭共享或停止主机服务时恢复原输出。切换前原子写入私有 `audio_takeover_restore.json`（0600），异常退出后由下次启动恢复。保留原有静音和用户新选择的输出。

## 本机二进制帧

`local.binary_frame.v1` 只对当前本机连接有效。发布器与源端网络组件、接收端网络组件与接收器各自协商，重连后重新协商。源端网络组件从发布器的 `hello.capabilities` 中移除该能力，接收端网络组件在发给本机接收器的 `hello.capabilities` 中添加一次。能力和以下两条握手消息都不进入 QUIC，不占 RWN/2 控制水位或 RWP/1 的 `seq`。

1. 收帧方收到声明该能力的 `hello` 后，可发送一行 `{"version":1,"type":"local.binary_frame.enable"}`。
2. 发帧方写完当前消息后，在同一输出流写一行 `{"version":1,"type":"local.binary_frame.ready"}`。重复开启时接收端网络组件再次确认。
3. 双方以 `ready` 行末的换行符作为切换边界。此前或未协商时沿用 JSON/Base64，此后仅 `frame` 改用下表的 12 字节固定帧头、元数据和负载。其他消息始终使用 UTF-8 JSON Lines，窗口代次、几何版本、关键帧和实际交付顺序规则不变。

| 字节范围（右端不含） | 内容 |
| --- | --- |
| `0..4` | 固定魔数 `00 50 46 42`（`\0PFB`） |
| `4..8` | 大端 `u32 meta_len`，1 至 65,536 字节 |
| `8..12` | 大端 `u32 payload_len`，1 至 12,582,912 字节（12 MiB） |
| `12..12+meta_len` | UTF-8 JSON 对象，保留 `version:1`、`type:"frame"`、`codec`、`window_id`、`geometry_revision`、`stream_id`、`key_frame`、`width`、`height`、`encoded_width`、`encoded_height` 和适用的 `color`、`frame_id`、`session_id`、`seq` 等字段，禁止 `data` 和 `png` |
| 紧接元数据的 `payload_len` 字节 | 原始视频负载，末尾无换行符 |

首字节为 `0x00` 时必须按二进制帧处理。未激活、魔数错误、长度越界、元数据非法或顶层字段重复均拒绝并结束该连接。先校验两个长度再分配缓冲区，先校验元数据再读负载。空闲连接无读超时，从收到首字节起须在 15 秒内读完整条消息。

## Windows 发布扩展（开发预览）

Windows 发布器沿用 RWP/1 与 RWN/2。窗口和整桌面按 `hello` 的 `native.h264`、`video.qos`、`video_max_fps` 等能力协商。副屏发布和接收能力相互独立。

- `app.list` 返回本机 AppsFolder 中允许启动的应用，`window.list` 列出现有窗口。`app.launch` 只接受已核验的目录 ID。`window.attach {id,request_id,isolated?,attach?}` 只接入已列出的现有窗口。`attach` 默认 true，false 时通过 `session.resume` 接入。两个入口共用请求历史，目标或模式变化返回 `request_id_conflict`。
- 本机开启隔离后声明 `window.concurrent.v1` 和 `app.launch_mode`，应用目录项带 `launch_modes:["desktop","isolated"]`。省略 `launch_mode` 或 `isolated` 时默认普通窗口。隔离开关关闭时请求隔离返回 `launch_mode_unavailable`。应用会话的 `session.started`、`session.snapshot`、`session.list` 报告实际 `launch_mode`。
- 隔离会话的常规输入使用后台窗口消息，只有 `window.focus {window_id:1,activate:true}` 请求一次前台激活。成功后在目标仍处于前台时使用系统输入，失去前台后恢复后台投递。`window.restore` 仅撤销自适应调整。预创建或意外断线的隔离会话保留 20 秒，主动断开立即归还。收回和关闭隔离均向已连接控制端发送 `session.exited`。
- 本机管理管道独占 `isolation.set {enabled}` 和 `isolation.reclaim`。两者返回本机 `node.info`，含 `concurrent_isolation_supported`、`isolation_available`、`isolation_enabled`、`isolated_window_count` 和 `isolated_windows`。收回不修改开关。远端不返回这些管理字段。
- Windows 声明 `display.extension.source.v1`、`display.extension.resume.v1`、`display.extension.feedback.v1`、`display.extension.mode.v1` 和 `display.extension.touch.v1`，沿用[屏幕扩展协议](#屏幕扩展)。本机 `display.extension.offer` 返回 `display.extension.offered`，`display.extension.local`（也接受 `display.extension.status`）、`display.extension.input` 和 `display.extension.stop` 返回 `display.extension.status`。本机状态用 `display_backend:"virtual"` 表示可用虚拟屏。动态屏创建前省略 `display_name`，静态屏在邀请前报告名称。旧版的 `"extended"` 不能用于新邀请。本机 `node.info` 的 `display_extension_source:true` 表示实现该能力。动态驱动不可用且没有空闲虚拟屏时，附带 `display_extension_hint`，申请新屏返回 `display_extension_unavailable`。
- Parsec VDD 可用时，扩展在 `display.extension.attach` 时创建一块独立虚拟屏。首个隔离窗口另建一块，最后一个窗口归还后移除。驱动不可用时，扩展在邀请时预留已有的非主虚拟屏，隔离在首次移窗时预留另一块。两者均禁止选择物理显示器。预留的输出从 `desktop.list` 排除，并拒绝普通桌面启动或重连。
- 首次接入在协议预算内选择可用的相近分辨率。连接替换时复用现有屏幕。断线后 Windows 立即移除动态副屏，保留邀请和首次请求的模式 20 秒，合法重连会重新创建。快照按实际物理像素和有效 DPI 报告，200% 对应 `scale:2`，其他缩放用 `scale:1` 做像素映射，另附 `dpi`。指针坐标限制在该屏物理范围内。释放时仅对身份相符且仍非主屏的设备恢复原模式。
- 会话 `display:0` 为兼容占位，不是 Windows 显示器或桌面编号。每个会话的公开 `window_id:1` 只在该设备/会话内有效，不传递原始 HWND。源应用缩放保持原值，`scale_factor:1` 是当前协议的像素映射基准，不宣称读取到了 Windows 实际 DPI。
- 兼容 Mac 的 `input.key {keysym,pressed}` 和 Ubuntu 的 `input.key.logical {key,pressed}`。后者的 `key` 使用既有 GDK/X11 符号名称，如 `Control_L`、`Return`、`a`；Windows 将其映射为本机虚拟键，Control 不转换成 Mac Command。文字仍通过 `input.text.commit` 提交。
- `clipboard.remote-only` 表示接收端复制/剪切/粘贴快捷键作为普通 Control+C/X/V 发给源窗口，只操作源设备剪贴板。能力出现时不能读取、上传或覆盖接收端系统剪贴板；未出现时保持既有剪贴板协议。
- `input_focus_required`、`input_unavailable`、`input_unsupported` 是可显示的输入错误，不代表应用退出。`session.exited` 表示源窗口身份失效；断网仅结束控制连接，恢复仍附着原会话。
- 控制请求限制为 64 KiB，已提交文本继续受公共 8 KiB 限制。视频仍遵循 Annex B、SPS/PPS/IDR、12 MiB 包上限和 geometry_revision 规则。标题变化不重置几何版本；尺寸/可见性变化不能继续交付旧版本画面。

本轮资源边界：预认证包最大 8 KiB，不得携带媒体体；已开始的包体有 15 秒绝对期限，合法静止连接没有空闲读超时。控制和媒体使用独立全局额度，并叠加每设备额度；本机管理与远端握手名额分离。bulk 每设备最多两个、全局最多八个；传输期间每 250ms 查询共享开关，查询本身限时一秒，禁用、断连或查询失败取消子进程且不写成功结束标记。配对邀请可在原有效期内由同一证书身份恢复丢失响应，不能被第二个身份消费；撤销先清除恢复凭据。

## 可协商的完整色彩布局

`video.color.444-atlas-v1/v2/v3` 分别授权 `video.enable.color` 中的同名布局；接收端只选择发布端声明的版本，按 v3、v2、v1 回退。Linux 发布端支持三版，Mac/Linux 接收端支持三版；Windows GPU 发布端仍只声明和接受 v1/v2。兼容 `420` 模式不会自动升级。它们都使用有损 H.264 High 4:2:0 载体，恢复全分辨率的 Y/U/V 数据，不是无损或 H.264 High 4:4:4。

令 `w=width+width%2`，`h=height+height%2`，`n=w*h`。v1/v2 将原图 Y/U 存在载体 Y 平面偏移 0/n，V 存在载体 UV 平面；v2 在 h≤2048 时保持载体宽 w、高 2h，避免行折叠。v3 在 `3h≤4096 && 3n≤15000000` 时使用宽 w、高 3h 的载体，Y/U/V 全部存在载体 Y 平面偏移 0/n/2n，UV 全为 128。三者具有相同空间尺度，避免把原图 V 数据交给尺度减半的色度运动预测。其他尺寸的 v3 **按窗口尺寸确定性地使用 v2 的尺寸和字节布局**；发送和接收计算相同，不扩展原有单帧尺寸/像素限制。15M 载体预算也为 90 fps 下 GStreamer 有符号 32 位 datarate 保留余量。

`frame.width/height` 和输入坐标始终描述可见原图；`encoded_width/height` 描述上述载体。载体增加平面不改变应用缩放、分辨率、帧率上限或码率预算。原始 NV12 输入可按 GStreamer 行对齐，wire 描述不包含原始行填充。v3 接收器同时保留 v1/v2 的逐行填充处理、Metal/CPU 解包和旧设备回退。

静止去重有一个有限例外：软件输入在运动停止或码率降档后，可利用已有的受限 CPU 缓存做至多 16 张渐进修复 P 帧。至少稳定 300 ms、修复间隔至少 120 ms 且服从用户 FPS 上限；前台且前帧确认后才尝试，没有反馈时延后、5 秒过期。修复使用普通码率预算，不增加周期 IDR；完成后恢复去重。v3 x264 的质量目标仍受原 VBV/码率约束。这个阶段不是源应用重绘、不是新采集流，也不改变输入事件顺序。

## 屏幕扩展

角色按会话协商。RWP hello 的 `display.extension.source.v1` 表示能提供扩展桌面，`display.extension.receive.v1` 表示具备副屏接收组件。普通窗口共享与屏幕扩展分别使用自己的 QUIC 控制连接。未声明相应能力的旧设备只处理已有功能。

Android 仅在自己建立的已认证 QUIC 连接上响应反向 RWP 查询。它的 `hello` 只声明 `platform.android` 和 `display.extension.receive.v1`，`node.info` 报告不支持发布，`display.extension.query` 返回空闲且无邀请。四种目录查询返回 `sharing_disabled`，其他操作返回 `invalid_request`。错误响应沿用同一控制流的递增水位。手机仍主动向源端查询和接受邀请，无需开放监听端口或本地发布接口。

源端用户在本机管理接口对选定配对设备发起 `display.extension.offer`。显示端以 `display.extension.query` 查询发给自己的邀请，用户接受后，先启用 H.264，再发 `display.extension.attach {offer}`。网络组件使用已经认证的设备身份填写本地 IPC 的 `peer_id`。源设备的本机管理接口负责发起和取消邀请，扩展会话独立于应用和整桌面目录。

等待接受期间，`display.extension.status` 可随 `offer` 返回 `pending_ms`，表示源端单调时钟计算的剩余毫秒数，初始值为 120000。只有目标设备及源端对应的本地查询能读到该值。重复查询或重复发起同一有效邀请不会续期。旧版未返回该字段时，接收端仍可按原流程接受邀请。源端在查询、发起和接入时检查期限，过期后重发会生成新邀请。

接入成功返回 `session.snapshot`，其 `mode` 为 `extension`，只包含该会话独占的一个虚拟显示输出。画面沿用可靠 QUIC 媒体流、几何版本及关键帧恢复。副屏默认只显示画面，由源端键鼠操作。显示端用 `display.extension.release {offer}` 结束，源端也可以从本机管理接口停止。过期邀请和恢复超时均释放资源。

### 分辨率与 HiDPI

源端在 RWP `hello` 声明 `display.extension.mode.v1` 后，显示端可在 `display.extension.attach` 中分别附加 `width`、`height`（期望的物理像素，正整数）及 `scale`（整数 1 或 2）。缺省值依次为 1920、1080、1。向未声明该能力的旧源端接入时，显示端省略这三个字段。布尔值、浮点数、字符串、null、非正数、非法缩放值和未知字段均返回 `invalid_request`，重连时也要校验。

源端按比例缩放，物理宽高向下对齐到偶数。宽度上限 3840，高度上限 2160，沿用 RWP 单帧 8,000,000 像素预算。1× 最小 640×360，2× 最小 1280×720（竖屏 720×1280）。极端比例无法同时满足上下限时，将短边限制在对应下限。2× 使用一半宽高的逻辑桌面。系统不支持 HiDPI 或应用设置失败时保留物理尺寸并回退到 1×。同一邀请重连沿用首次请求的模式，变更尺寸需要重新邀请。

以每次快照的 `windows[0]` 为准。其 `window_id` 固定为 1，`width`、`height` 为实际编码像素，`scale` 为生效的 1 或 2，`logical_width`、`logical_height` 分别为物理尺寸除以 `scale`。`input_enabled` 为触控授权布尔值。旧源端缺少新字段时按 1×、逻辑尺寸等于编码尺寸、触控关闭处理。本机 `display.extension.local` 在显示器就绪后也返回这五个尺寸和缩放字段。

### 可选触控

源端在 RWP `hello` 声明 `display.extension.touch.v1`。仅源端本机管理接口接受 `display.extension.offer {peer_id,allow_input?}` 和 `display.extension.input {peer_id,offer,allow_input}`。`allow_input` 必须是布尔值，新邀请默认 false，重复发起同一邀请不改变授权。后者只修改匹配设备与有效邀请的授权，等待接受、运行及等待重连时均可使用。启用需要 Mac 已解锁并已授予辅助功能权限，失败不改变纯显会话。远端不能发送管理命令或在接入时指定权限。

`display.extension.local` 和 `display.extension.query` 返回的 `display.extension.status` 包含 `allow_input`，无对应邀请或旧端缺少该字段时按 false 处理。快照后，授权变化时源端向当前连接推送 `{"version":1,"type":"display.extension.input","session_id":"…","seq":42,"allow_input":false}`，沿用该连接递增的序号。显示端以快照和后续事件更新触控状态。为兼容只接受视频帧的旧接收器，完全省略三个模式字段的旧格式接入不接收新增事件。支持通知的显示端在两项能力均可用时至少发送 `scale:1`（请求 2× 时发送 2），即使使用默认分辨率。

例如，已协商重连的显示端可发送 `{"version":1,"type":"display.extension.attach","offer":"…","receiver_id":"…","attempt":1,"width":2560,"height":1600,"scale":2}`。若生效为 2×，逻辑桌面是 1280×800，画面中心仍发送 `{"version":1,"type":"input.pointer","window_id":1,"x":1280,"y":800,"button":1,"pressed":true}`，松开时发送对应的 `pressed:false`。

只允许当前接收连接在已授权、未锁屏且仍有辅助功能权限时发送 `input.pointer`。`window_id` 必须是整数 1，`x,y` 是左上角为原点的整数编码像素坐标，`pressed` 为布尔值。整数按钮 0 表示移动或拖拽，1/2/3 对应左/中/右键，4/5/6/7 对应上/下/左/右滚动（仅按下生效）。源端映射到当前虚拟屏的 `CGDisplayBounds` 并钳位在 `[minX,maxX-1] × [minY,maxY-1]` 内。断连、替换连接、关闭触控或结束会话时释放按键。拒绝未授权输入、键盘、文字、剪贴板和窗口控制（`input_unsupported` 或 `invalid_request`）。辅助功能权限不足返回 `accessibility_required`，锁屏返回 `desktop_locked`。

### 重连与反馈

源端声明 `display.extension.resume.v1` 时，显示端在接受邀请时生成仅保存在内存中的随机 UUID `receiver_id`，每次 `attach` 都附带该标识和严格递增的正整数 `attempt`。首次接入后，即使旧 QUIC 连接尚未超时，源端也允许同一配对设备、同一邀请、同一接收器以更大的序号重新接入。源端先停止旧采集并关闭旧连接，保留原虚拟显示器，再从新关键帧开始传输。旧连接的延迟断开不会释放新连接。`release` 同样携带该接收器标识。设备身份仍由网络组件验证，接收器标识不授予额外权限。

未协商此能力时沿用原有的接入和释放格式。尚未断开的旧版连接保持独占。新显示端在已收到画面后与旧版源端失联时，预留最长约 35 秒的重试窗口，以覆盖旧 QUIC 连接的 30 秒空闲超时。源端确认过期或会话结束时停止重试。

源端同时声明 `video.qos` 与 `display.extension.feedback.v1` 时，显示端可在 `video.enable` 中请求 `feedback:true`。显示端完成绘制后，在本次接入的连接上发送 `video.feedback {frame_id}`。连续绘制时允许合并为最近一次已绘制的帧号。源端只确认该连接已发送且尚未确认的帧，在编码前合并积压的原始画面。只有 `video.qos` 的旧源端仍按原流程接收扩展请求，副屏不发送反馈。接入和反馈均不改变源端授权。
