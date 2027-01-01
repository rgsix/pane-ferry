package io.lanremoteapp.android

import org.json.JSONObject
import java.net.URLDecoder
import java.util.Base64

internal fun messageFor(code: String?): String = when (code) {
    "client_init_failed" -> "本地组件初始化失败，请重启应用后重试"
    "service_locked" -> "本地服务正在占用，请稍后重试"
    "invalid_address" -> "请检查设备地址和端口"
    "invalid_invitation" -> "请粘贴完整的一次性邀请码"
    "pair_failed" -> "配对未成功，请核对五分钟内生成的邀请，或填写对方局域网 IP:42424 后重试。"
    "unpaired_device", "invalid_peer" -> "设备未配对或已撤销"
    "app_not_approved", "existing_process_unavailable" -> "应用或窗口已不可用，请刷新列表"
    "window_unavailable", "desktop_monitor_unavailable" -> "窗口或显示器已不可用"
    "session_expired", "session_exited" -> "远端会话已结束"
    "session_controlled", "already_attached", "session_busy" -> "请先在其他设备断开会话"
    "screen_recording_required" -> "请在源设备授予屏幕录制权限"
    "sharing_disabled" -> "源设备已关闭共享"
    "desktop_locked" -> "请先解锁源设备"
    "display_extension_unavailable", "invalid_offer" -> "副屏邀请已失效，请重新发起"
    "wayland_bridge_failed", "wayland_bridge_unavailable", "wayland_capture_unavailable" -> "请检查源设备的 GNOME 桌面桥接"
    "connection_failed", "session_inactive", "operation_failed" -> "无法连接，请检查设备地址、网络和共享状态"
    "unsupported_capability", "input_unsupported" -> "源设备暂不支持此操作"
    "launch_mode_unavailable" -> "电脑端未开启此运行方式，请刷新列表"
    "unsupported_fullscreen" -> "请先在电脑端退出原生全屏，再试一次"
    "invalid_protocol", "invalid_video" -> "无法识别远端数据，请检查两端版本"
    "decoder_failed" -> "无法解码画面，请断开后重试"
    "input_queue_full" -> "操作过快，请稍后再试"
    "desktop_authorization_pending" -> "等待源设备授权输入"
    "desktop_input_paused" -> "源设备已暂停输入"
    "desktop_authorization_denied" -> "源设备拒绝了输入授权"
    "input_focus_required" -> "请先聚焦源窗口"
    "desktop_input_unavailable", "input_unavailable", "read_only" -> "当前仅可查看画面"
    "clipboard_remote_only" -> "此设备仅支持远端剪贴板"
    "clipboard_timeout", "clipboard_copy_failed" -> "复制失败，请先在远端选中文字"
    "copy_pending" -> "正在等待远端复制"
    "invalid_text" -> "仅支持非空纯文本，最多 8192 字节"
    "close_failed" -> "网络中断，源端将在超时后释放连接"
    else -> "操作未完成，请稍后重试"
}

private val hostLabel = Regex("[A-Za-z0-9](?:[A-Za-z0-9-]{0,61}[A-Za-z0-9])?")
private val portNumber = Regex("[0-9]{1,5}")

internal fun validAddress(address: String, allowHostname: Boolean = true): Boolean {
    val host = address.substringBefore(':')
    val port = address.substringAfter(':', "42424")
    if (host.length !in 1..253 || !portNumber.matches(port) || port.toInt() !in 1..65535) return false
    val labels = host.split('.')
    if (!labels.all(hostLabel::matches)) return false
    if (host.any { it.isLetter() || it == '-' }) return allowHostname
    if (labels.size != 4 || labels.any { it.length > 3 || it.toInt().toString() != it || it.toInt() > 255 }) return false
    return host != "0.0.0.0" && host != "255.255.255.255" && labels.first().toInt() !in 224..239
}

// Only a format check. Rust verifies expiry, the certificate pin and the one-time secret.
internal fun validInvitation(code: String): Boolean {
    if (code.length !in 64..16383 || '=' in code) return false
    return try {
        val data = JSONObject(String(Base64.getUrlDecoder().decode(code), Charsets.UTF_8))
        data.optInt("version") == 2 && data.optJSONObject("peer") != null &&
            data.optString("token").isNotBlank() && data.optLong("expires") > 0
    } catch (_: Exception) {
        false
    }
}

internal class PairFields(
    val address: String,
    val invitation: String,
    val addresses: List<String> = emptyList(),
) {
    val validCode by lazy { validInvitation(invitation) }
    val invalidAddress = address.isNotEmpty() && !validAddress(address)
    val canPair get() = validCode && !invalidAddress

    fun routeHint(fromInvite: Boolean): String {
        val primary = when {
            invalidAddress -> return "请检查对方地址和端口，或留空自动查找。"
            address.isEmpty() -> "将自动查找对方设备。"
            fromInvite -> "已自动识别地址 $address。"
            else -> "优先尝试 $address。"
        }
        return if (addresses.isEmpty()) primary else "${primary}另有 ${addresses.size} 个候选地址。"
    }
}

private const val MAX_EXTRA_ADDRESSES = 8

private fun routeKey(address: String) =
    address.substringBefore(':') to address.substringAfter(':', "42424").toInt()

// Extra routes must be IP literals. Only the editable primary address can trigger DNS.
internal fun pairingCandidates(primary: String, candidates: Sequence<String>): List<String>? {
    val seen = mutableSetOf<Pair<String, Int>>()
    if (primary.isNotEmpty()) {
        if (!validAddress(primary)) return null
        seen.add(routeKey(primary))
    }
    val routes = mutableListOf<String>()
    for (route in candidates) {
        if (!validAddress(route, allowHostname = false)) return null
        if (routes.size < MAX_EXTRA_ADDRESSES && seen.add(routeKey(route))) routes.add(route)
    }
    return routes
}

private const val PAIR_PREFIX = "paneferry://pair?"

// Parse only the exact local payload. Never open the URI or retry malformed links as prose.
private fun uriFields(text: String): PairFields? {
    if (text.any { it !in '!'..'~' } || '#' in text) return null
    val query = text.removePrefix(PAIR_PREFIX).split('&', limit = 4)
    if (query.size > 3) return null
    var address: String? = null
    var extras: String? = null
    var invitation: String? = null
    for (entry in query) {
        val value = try {
            URLDecoder.decode(entry.substringAfter('=', ""), "UTF-8")
        } catch (_: IllegalArgumentException) {
            return null
        }
        when (entry.substringBefore('=')) {
            "addr" -> if (address == null && value.isNotEmpty()) address = value else return null
            "addrs" -> if (extras == null) extras = value else return null
            "invite" -> if (invitation == null && validInvitation(value)) invitation = value else return null
            else -> return null
        }
    }
    val routes = pairingCandidates(address.orEmpty(), extras?.splitToSequence(',') ?: emptySequence()) ?: return null
    return PairFields(address.orEmpty(), invitation ?: return null, routes)
}

private val pairLabel = Regex(
    """^(?:本机配对邀请|配对邀请|一次性邀请码|邀请码|邀请|invite|invitation|局域网地址|本机地址|地址|address)[:：]""",
    RegexOption.IGNORE_CASE,
)
private val pairSeparator = Regex("""[ ,，。；;"'<>]+""")

internal fun pastedFields(text: String): PairFields? {
    if (text.length !in 64..32768) return null
    if (text.startsWith(PAIR_PREFIX)) return uriFields(text)
    // Preserve line breaks between legacy labels, never inside a URI or a bare code.
    val lines = text.replace("\r\n", "\n").split('\n', limit = 3)
    if (lines.size > 2 || lines.any { line -> line.any { it.isISOControl() } }) return null
    if (lines.size == 2 && !lines.all { pairLabel.containsMatchIn(it.trimStart()) }) return null
    val tokens = lines.flatMap { it.split(pairSeparator) }
        .map { it.replaceFirst(pairLabel, "") }.filter { it.isNotEmpty() }
    if (tokens.size !in 1..2) return null
    val code = tokens.singleOrNull(::validInvitation) ?: return null
    val host = tokens.firstOrNull { it != code }.orEmpty()
    return if (host.isEmpty() || validAddress(host)) PairFields(host, code) else null
}

internal fun validText(text: String) = text.isNotEmpty() && text.length <= 8192 &&
    '\u0000' !in text && text.toByteArray().size <= 8192

internal fun JSONObject.text(key: String) = (opt(key) as? String)?.takeIf { it.isNotBlank() }

internal fun <T> JSONObject.objects(key: String, parse: (JSONObject) -> T): List<T> {
    val array = optJSONArray(key) ?: return emptyList()
    return List(array.length()) { parse(array.getJSONObject(it)) }
}

internal class DiscoveredDevice(data: JSONObject) {
    val id = data.getString("device_id")
    val name = data.getString("name")
    val address = data.getString("address")
    val fingerprint = data.getString("fingerprint")
    val paired = data.getBoolean("paired")
}

internal class Peer(data: JSONObject) {
    val id = data.getString("device_id")
    val name = data.getString("name")
    val address = data.getString("address")
    val fingerprint = data.text("fingerprint").orEmpty()
    val connected = data.getBoolean("connected")
}

internal class Devices(data: JSONObject) {
    val name = data.getString("name")
    val fingerprint = data.getString("fingerprint")
    val peers = data.objects("peers", ::Peer)
}

private fun JSONObject.dimension(key: String) =
    (opt(key) as? Number)?.toString()?.toIntOrNull()?.takeIf { it > 0 }

internal fun JSONObject.launchMode() = if (opt("launch_mode") == "isolated") "isolated" else "desktop"

internal fun isolationName(concurrentWindow: Boolean) = if (concurrentWindow) "并发隔离" else "独立运行"

internal const val MAX_ICON_CHARS = 90_000

internal class Entry(
    data: JSONObject,
    appNames: Map<String, String> = emptyMap(),
    linkedSession: Entry? = null,
    concurrentWindow: Boolean = false,
) {
    val session = data.text("session_id")
    val id = data.text("id") ?: requireNotNull(session)
    // Application metadata is for display only. Connections still use the listed window/session ID.
    val iconPng = (data.opt("icon_png") as? String)?.takeIf { it.length <= MAX_ICON_CHARS && it.isNotBlank() }
    val appId = data.text("app_id")
    val appName = data.text("name")?.trim() ?: appId?.let(appNames::get)
    val name = data.text("title")?.trim() ?: appName ?: appId ?: id
    val width = data.dimension("width")
    val height = data.dimension("height")
    val detail = listOfNotNull(
        appName?.takeUnless { it == name } ?: data.text("description"),
        if (width != null && height != null) "$width × $height" else null,
        if (data.optBoolean("minimized")) "已最小化" else null,
    ).joinToString(" · ").takeIf { it.isNotEmpty() }
    val reason: String? = data.text("unavailable_reason")?.let(::messageFor)
        ?: if (data.optBoolean("controlled")) messageFor("session_busy") else linkedSession?.reason
    val launchMode: String = linkedSession?.launchMode ?: data.launchMode()
    val isolationBadge: String? = if (launchMode == "isolated") {
        linkedSession?.isolationBadge ?: isolationName(concurrentWindow)
    } else null
    val canAttachIsolated = concurrentWindow && data.text("id") != null && reason == null &&
        launchMode != "isolated" && (session == null || linkedSession != null)
    private val modes = data.optJSONArray("launch_modes")
    fun supports(mode: String) = modes != null && (0 until modes.length()).any { modes.optString(it) == mode }
    val desktop = modes == null || modes.length() == 0 || supports("desktop")
}

internal class Overview(data: JSONObject) {
    val systemAudio = data.opt("system_audio") == true
    val audioTakeover = systemAudio && data.opt("audio_takeover") == true
    val concurrentWindow = data.opt("concurrent_window") == true
    val apps = data.objects("apps") { Entry(it) }
    private val appNames = apps.associate { it.id to it.name }
    // Join before hiding duplicate sessions. The same session can own multiple windows.
    private val bySession = data.objects("sessions") {
        Entry(it, appNames, concurrentWindow = it.opt("concurrent_window") as? Boolean ?: concurrentWindow)
    }.associateBy { it.session }
    val windows = data.objects("windows") {
        Entry(it, appNames, it.text("session_id")?.let(bySession::get), concurrentWindow)
    }
    private val listedSessions = windows.mapNotNullTo(mutableSetOf()) { it.session }
    val sessions = bySession.values.filterNot { it.session in listedSessions }
    val desktops = data.objects("desktops") { Entry(it) }
    val invitation = DisplayInvitation.from(data)
    val offer get() = invitation?.offer
    val allowInput get() = invitation?.allowInput == true
}

internal sealed class Launch(val peerId: String) {
    class Display(peer: String, val offer: String, private val mode: DisplayExtensionMode) : Launch(peer) {
        fun request() = JSONObject().put("offer", offer).put("width", mode.width)
            .put("height", mode.height).put("scale", mode.scale)
    }

    class Window(val peer: Peer, val fps: Int, val target: JSONObject) : Launch(peer.id) {
        fun request() = JSONObject().put("peer_id", peerId).put("max_fps", fps).put("target", target)
    }
}

internal fun Entry.launchApp(isolated: Boolean = false): JSONObject {
    require(if (isolated) supports("isolated") else desktop)
    // Auto negotiates desktop with modern publishers and omits launch_mode on legacy ones.
    return JSONObject().put("type", "launch_app").put("app_id", id)
        .put("launch_mode", if (isolated) "isolated" else "auto")
}

internal fun Entry.connect(isolated: Boolean = false): JSONObject = when {
    isolated -> {
        require(canAttachIsolated)
        JSONObject().put("type", "attach_window").put("id", id).put("isolated", true)
    }
    session != null -> JSONObject().put("type", "resume_session").put("session_id", session)
    else -> launchApp()
}

internal fun Entry.preferredWindowConnect(): JSONObject = connect(isolated = canAttachIsolated)

internal fun Entry.preferredAppLaunch(concurrentWindow: Boolean): JSONObject =
    launchApp(isolated = concurrentWindow && supports("isolated"))

internal fun Entry.monitor() = JSONObject().put("type", "launch_desktop").put("monitor_id", id)
