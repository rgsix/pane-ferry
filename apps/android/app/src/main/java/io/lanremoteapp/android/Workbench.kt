package io.lanremoteapp.android

import android.content.Context
import android.os.Build
import android.util.DisplayMetrics
import android.view.WindowManager
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyListScope
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import org.json.JSONObject

@Suppress("DEPRECATION") // getRealMetrics includes the system bars before API 30.
internal fun Context.displayExtensionMode(): DisplayExtensionMode {
    val manager = getSystemService(WindowManager::class.java)
    val metrics = resources.displayMetrics
    if (manager != null && Build.VERSION.SDK_INT >= 30) {
        val bounds = manager.currentWindowMetrics.bounds
        return DisplayExtensionMode.forScreen(bounds.width(), bounds.height(), metrics.density)
    }
    val real = if (manager == null) metrics else DisplayMetrics().also { manager.defaultDisplay.getRealMetrics(it) }
    return DisplayExtensionMode.forScreen(real.widthPixels, real.heightPixels, real.density)
}

@Composable
internal fun RowScope.WorkbenchControls(model: HomeModel, selected: Peer, compactAudio: Boolean) {
    var choose by remember { mutableStateOf(false) }
    var preferences by remember { mutableStateOf(false) }
    val peers = model.devices?.peers.orEmpty()
    val online = peers.firstOrNull { it.id == selected.id }?.connected ?: selected.connected
    val colors = MaterialTheme.colorScheme
    Box(Modifier.weight(1f).padding(end = 6.dp)) {
        Surface({ choose = true }, shape = CircleShape, color = colors.surfaceContainer, border = colors.cardBorder) {
            Row(Modifier.heightIn(min = 40.dp).padding(start = 13.dp, end = 8.dp),
                verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(7.dp)) {
                StatusDot(online)
                Text(selected.name, Modifier.weight(1f, fill = false), style = MaterialTheme.typography.titleMedium,
                    maxLines = 1, overflow = TextOverflow.Ellipsis)
                Icon(UiIcons.ExpandMore, "切换设备", Modifier.size(18.dp), tint = colors.onSurfaceVariant)
            }
        }
        DropdownMenu(choose, { choose = false }, Modifier.widthIn(min = 240.dp, max = 320.dp),
            shape = RoundedCornerShape(18.dp), containerColor = colors.surfaceContainer) {
            peers.forEach { peer ->
                DropdownMenuItem(
                    leadingIcon = { StatusDot(peer.connected) },
                    text = {
                        Column(Modifier.padding(vertical = 6.dp)) {
                            Text(peer.name, maxLines = 1, overflow = TextOverflow.Ellipsis, style = MaterialTheme.typography.titleSmall)
                            Muted(peer.address)
                        }
                    },
                    trailingIcon = {
                        if (peer.id == selected.id) Icon(UiIcons.Check, "当前设备", tint = colors.primary)
                    },
                    onClick = {
                        choose = false
                        if (selected.id != peer.id) model.reload(peer.id)
                    },
                )
            }
        }
    }
    ComputerAudioButton(selected, model.overview?.systemAudio == true,
        takeoverSupported = model.overview?.audioTakeover == true, defaultMode = model.audioMode, compact = compactAudio)
    IconButton({ preferences = true }) { Icon(UiIcons.Tune, "偏好设置") }
    if (preferences) Preferences(model, selected) { preferences = false }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun Preferences(model: HomeModel, peer: Peer, dismiss: () -> Unit) {
    ModalBottomSheet(onDismissRequest = dismiss, sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true),
        containerColor = MaterialTheme.colorScheme.surfaceContainer) {
        Column(Modifier.fillMaxWidth().verticalScroll(rememberScrollState()).padding(start = 20.dp, end = 20.dp, bottom = 24.dp),
            verticalArrangement = Arrangement.spacedBy(10.dp)) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                Text("偏好设置", Modifier.weight(1f), style = MaterialTheme.typography.titleLarge)
                IconButton(dismiss) { Icon(UiIcons.Close, "关闭偏好设置") }
            }
            Text("帧率上限", style = MaterialTheme.typography.titleSmall)
            ChoiceStrip(listOf(30, 60), model.fps, { "$it fps" }, model::chooseFps)
            Muted("新连接生效。较低帧率可减少流量和耗电。")
            Text("默认手势", style = MaterialTheme.typography.titleSmall)
            ChoiceStrip(GestureMode.entries, model.gesture, { it.title }, model::chooseGesture)
            Muted("双指捏合缩放，三指轻点打开或收起操控面板。")
            Text("默认声音模式", style = MaterialTheme.typography.titleSmall)
            ChoiceStrip(AudioMode.entries, model.audioMode, {
                if (it == AudioMode.LISTEN) "双端收听" else "接管（静音电脑）"
            }, model::chooseAudioMode)
            Muted("开启电脑声音时的默认方式；接管后电脑自动静音，不支持时回退双端收听，断开或切后台自动恢复。")
            HorizontalDivider()
            Text(peer.name, style = MaterialTheme.typography.titleMedium, maxLines = 1, overflow = TextOverflow.Ellipsis)
            Muted("${peer.address}  ·  原生 QUIC")
            if (model.overview?.systemAudio == true) Muted("开启电脑声音后，可收听这台电脑上所有应用的声音。")
            HorizontalDivider()
            VersionAndUpdates(model)
        }
    }
}

@Composable
internal fun DisplayInvite(model: HomeModel, invite: DisplayInvitation, peer: Peer, compact: Boolean, launch: (Launch) -> Unit) {
    val context = LocalContext.current
    val colors = MaterialTheme.colorScheme
    Surface(Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 5.dp),
        shape = RoundedCornerShape(18.dp), color = colors.primaryContainer, border = colors.cardBorder) {
        Column(Modifier.padding(horizontal = 12.dp, vertical = if (compact) 3.dp else 10.dp)) {
            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(9.dp)) {
                Icon(UiIcons.Cast, null, tint = colors.primary)
                Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                    Text("无线副屏邀请", style = MaterialTheme.typography.titleSmall)
                    Surface(color = colors.surface, shape = CircleShape) {
                        Text(if (invite.allowInput) "含触控" else "纯显", Modifier.padding(8.dp, 2.dp),
                            color = colors.primary, style = MaterialTheme.typography.labelMedium)
                    }
                }
                Button({ launch(Launch.Display(peer.id, invite.offer, context.displayExtensionMode())) },
                    contentPadding = PaddingValues(horizontal = 14.dp)) { Text("接受并全屏") }
            }
            if (!compact) DisplayAutoAcceptSwitch(model, peer, showHint = false)
        }
    }
}

@Composable
internal fun Workbench(model: HomeModel, peer: Peer, imeVisible: Boolean, compact: Boolean, launch: (Launch) -> Unit) {
    val overview = model.overview
    var apps by remember { mutableStateOf(false) }
    var search by remember { mutableStateOf("") }
    val windowsState = rememberLazyListState()
    val appsState = rememberLazyListState()
    fun open(target: JSONObject) = launch(Launch.Window(peer, model.fps, target))
    if (overview == null) {
        LazyColumn(Modifier.fillMaxSize(), contentPadding = PaddingValues(16.dp)) {
            if (model.edit == null) model.error?.let { item { Warning(it) } }
            if (!model.loading) item { EmptyState(UiIcons.Devices, "暂时无法连接", "下拉刷新，或在设备页检查地址。") }
        }
        return
    }
    val tabs: @Composable () -> Unit = {
        ChoiceStrip(listOf(false, true), apps, {
            if (it) "应用 · ${overview.apps.size}" else "窗口 · ${overview.windows.size}"
        }, { apps = it })
    }
    val filtered = remember(overview, search) {
        val query = search.trim()
        if (query.isEmpty()) overview.apps else overview.apps.filter { it.name.contains(query, ignoreCase = true) }
    }
    LaunchedEffect(search) { if (apps) appsState.scrollToItem(0) }
    Column(Modifier.fillMaxSize().padding(horizontal = 16.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
        if (!compact && !imeVisible) tabs()
        LazyColumn(Modifier.fillMaxSize(), state = if (apps) appsState else windowsState,
            contentPadding = PaddingValues(bottom = 16.dp), verticalArrangement = Arrangement.spacedBy(7.dp)) {
            // On short displays keep room for the pinned audio controls and catalog.
            if (compact && !imeVisible) item(key = "controls") {
                tabs()
            }
            if (apps) {
                item(key = "search") {
                    OutlinedTextField(search, { search = it.take(128) }, Modifier.fillMaxWidth(),
                        placeholder = { Text("搜索应用") }, singleLine = true, shape = RoundedCornerShape(14.dp),
                        leadingIcon = { Icon(UiIcons.Search, null) },
                        trailingIcon = if (search.isEmpty()) null else {{
                            IconButton({ search = "" }) { Icon(UiIcons.Clear, "清空搜索") }
                        }},
                        colors = OutlinedTextFieldDefaults.colors(
                            unfocusedBorderColor = MaterialTheme.colorScheme.outlineVariant,
                            unfocusedContainerColor = MaterialTheme.colorScheme.surfaceContainer,
                            focusedContainerColor = MaterialTheme.colorScheme.surfaceContainer,
                        ))
                }
                if (filtered.isEmpty()) item {
                    if (search.isBlank()) EmptyState(UiIcons.Apps, "暂无可用应用", "检查电脑端共享设置后下拉刷新。")
                    else EmptyState(UiIcons.Search, "未找到匹配的应用", "试试其他名称或清空搜索。")
                }
                if (overview.concurrentWindow && filtered.any { it.supports("isolated") }) item {
                    Muted("已开启双人并发隔离：点击应用默认在独立虚拟屏打开，不抢电脑主屏焦点；如需直接在原桌面操作可点「原桌面」。")
                }
                items(filtered) { app ->
                    val separate = app.supports("isolated")
                    val isolation = isolationName(overview.concurrentWindow)
                    val defaultIsolated = overview.concurrentWindow && separate
                    CatalogRow(
                        item = app,
                        action = if (defaultIsolated) "在并发隔离屏打开" else if (app.desktop) "在原桌面打开" else "仅支持$isolation",
                        enabled = defaultIsolated || app.desktop,
                        open = { open(if (defaultIsolated) app.preferredAppLaunch(true) else app.launchApp()) },
                        secondaryLabel = when {
                            defaultIsolated && app.desktop -> "原桌面"
                            !defaultIsolated && separate -> isolation
                            else -> null
                        },
                        secondaryIcon = when {
                            defaultIsolated && app.desktop -> UiIcons.Monitor
                            !defaultIsolated && separate -> if (overview.concurrentWindow) UiIcons.Layers else UiIcons.OpenInNew
                            else -> null
                        },
                        onSecondary = when {
                            defaultIsolated && app.desktop -> ({ open(app.launchApp(isolated = false)) })
                            !defaultIsolated && separate -> ({ open(app.launchApp(isolated = true)) })
                            else -> null
                        },
                    )
                }
            } else {
                catalog("运行中的窗口", overview.windows, "连接窗口", UiIcons.Windows,
                    preferIsolated = overview.concurrentWindow,
                    onDesktopFallback = { open(it.connect(isolated = false)) }) { open(it.preferredWindowConnect()) }
                if (overview.sessions.isNotEmpty()) {
                    catalog("可恢复会话", overview.sessions, "恢复会话", UiIcons.Workbench) { open(it.connect()) }
                }
                if (overview.desktops.isNotEmpty()) {
                    catalog("整桌面", overview.desktops, "查看桌面", UiIcons.Monitor) { open(it.monitor()) }
                }
                if (model.invitation == null) item {
                    Row(Modifier.padding(vertical = 10.dp), horizontalArrangement = Arrangement.spacedBy(7.dp),
                        verticalAlignment = Alignment.CenterVertically) {
                        Icon(UiIcons.Cast, null, Modifier.size(17.dp), tint = MaterialTheme.colorScheme.onSurfaceVariant)
                        Muted("在电脑端「应用工作台」选择本机即可发起无线副屏邀请")
                    }
                }
            }
        }
    }
}

private fun LazyListScope.catalog(
    title: String,
    list: List<Entry>,
    action: String,
    icon: ImageVector,
    preferIsolated: Boolean = false,
    onDesktopFallback: ((Entry) -> Unit)? = null,
    onClick: (Entry) -> Unit,
) {
    item { Section(title, list.size) }
    if (list.isEmpty()) item { EmptyState(icon, "暂无$title", "可在「应用」中打开应用，或下拉刷新。") }
    if (preferIsolated && list.any { it.canAttachIsolated }) {
        item { Muted("已开启双人并发隔离：点击窗口默认在独立虚拟屏打开，不抢电脑主屏焦点；如需直接在原桌面操作可点「原桌面」。") }
    }
    items(list) { entry ->
        val defaultIsolated = preferIsolated && entry.canAttachIsolated
        CatalogRow(
            item = entry,
            action = if (defaultIsolated) "在并发隔离屏打开" else action,
            open = { onClick(entry) },
            secondaryLabel = if (defaultIsolated && onDesktopFallback != null) "原桌面" else null,
            secondaryIcon = if (defaultIsolated && onDesktopFallback != null) UiIcons.Monitor else null,
            onSecondary = if (defaultIsolated && onDesktopFallback != null) ({ onDesktopFallback(entry) }) else null,
        )
    }
}

@Composable
private fun CatalogRow(
    item: Entry,
    action: String,
    enabled: Boolean = true,
    open: () -> Unit,
    secondaryLabel: String? = null,
    secondaryIcon: ImageVector? = null,
    onSecondary: (() -> Unit)? = null,
) {
    val colors = MaterialTheme.colorScheme
    val clickable = if (enabled && item.reason == null)
        Modifier.clickable(onClickLabel = action, role = Role.Button, onClick = open) else Modifier
    Surface(Modifier.fillMaxWidth(), shape = RoundedCornerShape(15.dp), border = colors.cardBorder,
        color = colors.surfaceContainer) {
        Row(clickable.heightIn(min = 66.dp).padding(horizontal = 12.dp, vertical = 8.dp),
            verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(10.dp)) {
            CatalogIcon(item)
            Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
                Text(item.name, maxLines = 1, overflow = TextOverflow.Ellipsis, style = MaterialTheme.typography.titleSmall)
                Text(item.reason ?: item.detail ?: action, style = MaterialTheme.typography.bodySmall,
                    overflow = TextOverflow.Ellipsis, maxLines = if (item.reason == null) 1 else 2,
                    color = if (item.reason == null) colors.onSurfaceVariant else colors.error)
            }
            if (onSecondary != null && secondaryLabel != null && secondaryIcon != null) {
                FilledTonalButton(onSecondary, enabled = item.reason == null,
                    contentPadding = PaddingValues(horizontal = 11.dp, vertical = 7.dp)) {
                    ActionLabel(secondaryIcon, secondaryLabel)
                }
            } else {
                item.isolationBadge?.let { IsolationBadge(it) }
                if (enabled && item.reason == null) {
                    Icon(UiIcons.ChevronRight, null, Modifier.size(20.dp), tint = colors.outline)
                }
            }
        }
    }
}
