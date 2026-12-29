package io.lanremoteapp.android

import android.Manifest
import android.app.Application
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build
import android.os.Bundle
import android.util.DisplayMetrics
import android.view.WindowManager
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.result.contract.ActivityResultContracts
import androidx.activity.viewModels
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyListScope
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.core.content.edit
import androidx.lifecycle.AndroidViewModel
import androidx.lifecycle.viewModelScope
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import org.json.JSONObject
import java.util.UUID
import kotlin.time.Duration.Companion.milliseconds
import kotlin.time.TimeSource

// Intent and saved state must never contain a launch request, peer invitation or display offer.
// Single-use, main thread only. Process recreation intentionally requires another user action.
internal object Handoff {
    private var pending: Pair<String, Launch>? = null

    fun start(activity: ComponentActivity, launch: Launch) {
        val key = UUID.randomUUID().toString()
        pending = key to launch
        val screen = if (launch is Launch.Display) DisplayExtensionActivity::class.java else RemoteWindowActivity::class.java
        activity.startActivity(Intent(activity, screen).putExtra("handoff", key))
    }

    fun take(intent: Intent): Launch? {
        val item = pending?.takeIf { it.first == intent.getStringExtra("handoff") } ?: return null
        pending = null
        return item.second
    }
}

class MainActivity : ComponentActivity() {
    private val model by viewModels<HomeModel>()
    private val scan = registerForActivityResult(ActivityResultContracts.StartActivityForResult()) { result ->
        when (result.resultCode) {
            RESULT_OK -> {
                val fields = ScanHandoff.take(result.data)
                if (fields == null) manualInput("扫描结果已失效，请重新扫码或手动输入。")
                else {
                    model.error = null
                    model.edit = Edit.Add(fields)
                }
            }
            QrScanActivity.NO_CAMERA -> manualInput("未找到可用摄像头，请粘贴一次性邀请码。")
            QrScanActivity.CAMERA_FAILED -> manualInput("无法打开相机，请检查权限及相机占用情况，或手动输入。")
            QrScanActivity.MANUAL -> manualInput(null)
        }
    }
    private val permission = registerForActivityResult(ActivityResultContracts.RequestPermission()) { granted ->
        if (granted) openScanner()
        else manualInput("未获得相机权限。可粘贴一次性邀请码，或在系统设置中允许相机权限后重试。")
    }

    private fun manualInput(message: String?) {
        if (model.edit !is Edit.Add) model.edit = Edit.Add()
        model.error = message
    }

    private fun requestScan() {
        if (model.saving) return
        when {
            !packageManager.hasSystemFeature(PackageManager.FEATURE_CAMERA_ANY) ->
                manualInput("此设备没有摄像头，请粘贴一次性邀请码。")
            checkSelfPermission(Manifest.permission.CAMERA) == PackageManager.PERMISSION_GRANTED -> openScanner()
            else -> permission.launch(Manifest.permission.CAMERA)
        }
    }

    private fun openScanner() {
        scan.launch(Intent(this, QrScanActivity::class.java))
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        window.addFlags(WindowManager.LayoutParams.FLAG_SECURE)
        enableEdgeToEdge()
        setContent {
            PaneTheme {
                Home(model, ::requestScan) { Handoff.start(this, it) }
            }
        }
    }

    override fun onResume() {
        super.onResume()
        model.refreshGestureMode()
        model.refresh()
    }
}

@Composable
internal fun PaneTheme(dark: Boolean = isSystemInDarkTheme(), content: @Composable () -> Unit) {
    val colors = if (dark) darkColorScheme(
        primary = Color(0xFF84DECB), onPrimary = Color(0xFF00382F),
        primaryContainer = Color(0xFF005349), onPrimaryContainer = Color(0xFFA2F5E2),
        background = Color(0xFF101718), surface = Color(0xFF101718),
        surfaceContainer = Color(0xFF1B2628), secondaryContainer = Color(0xFF314A48),
        onSecondaryContainer = Color(0xFFCDEDE7),
    ) else lightColorScheme(
        primary = Color(0xFF00695F), onPrimary = Color.White,
        primaryContainer = Color(0xFFC5F4E9), onPrimaryContainer = Color(0xFF003C35),
        background = Color(0xFFF2F6F5), surface = Color.White,
        surfaceContainer = Color.White, secondaryContainer = Color(0xFFD8EFEA),
        onSecondaryContainer = Color(0xFF123D39),
    )
    MaterialTheme(colorScheme = colors, content = content)
}

internal sealed interface Edit {
    class Add(var scan: PairFields? = null, val initialAddress: String = "") : Edit {
        var addressExpanded by mutableStateOf(initialAddress.isNotEmpty())
    }
    class Address(val peer: Peer) : Edit
    class Revoke(val peer: Peer) : Edit

    fun showsAddress(fields: PairFields) = this is Address || (this is Add && (addressExpanded || fields.invalidAddress))
}

// Main thread only. The first request and peer switches start immediately.
// HomeModel cancels superseded calls, so a burst leaves one trailing read
// instead of dropping the resume that followed a host policy change.
internal class WorkbenchRefresh(
    private val clock: TimeSource = TimeSource.Monotonic,
    private val fetch: suspend (String) -> Overview,
) {
    private var lastPeer: String? = null
    private var started = clock.markNow()

    suspend fun read(peerId: String): Overview {
        if (lastPeer == peerId) delay(300.milliseconds - started.elapsedNow())
        lastPeer = peerId
        started = clock.markNow()
        return fetch(peerId)
    }
}

internal class HomeModel(app: Application) : AndroidViewModel(app) {
    private val prefs = app.getSharedPreferences("controls", Context.MODE_PRIVATE)
    private var query: Job? = null
    private val remote = WorkbenchRefresh { peerId -> PaneFerryClient.overview(app, peerId) }
    private var initial = true
    var devices by mutableStateOf<Devices?>(null)
    var nearby by mutableStateOf<List<DiscoveredDevice>>(emptyList())
    var nearbyWarning by mutableStateOf<String?>(null)
    var selected by mutableStateOf<Peer?>(null)
    var overview by mutableStateOf<Overview?>(null)
    var workbench by mutableStateOf(false)
    var loading by mutableStateOf(false)
    var saving by mutableStateOf(false)
    var error by mutableStateOf<String?>(null)
    var edit by mutableStateOf<Edit?>(null)
    var fps by mutableIntStateOf(prefs.getInt("fps", 60))
    var gesture by mutableStateOf(prefs.gestureMode)
        private set

    fun refreshGestureMode() {
        gesture = prefs.gestureMode
    }

    fun chooseFps(rate: Int) {
        fps = rate
        prefs.edit { putInt("fps", rate) }
    }

    fun chooseGesture(mode: GestureMode) {
        gesture = mode
        prefs.gestureMode = mode
    }

    fun refresh() {
        // A permission or scanner result may just have opened the confirmation dialog.
        if (edit !is Edit.Add) reload(keepOverview = workbench)
    }

    fun reload(id: String? = selected?.id, keepOverview: Boolean = false) {
        if (saving) return
        query?.cancel()
        loading = true
        error = null
        if (!keepOverview || id != selected?.id) overview = null
        query = viewModelScope.launch {
            try {
                val status = PaneFerryClient.status(getApplication())
                getApplication<Application>().systemAudio.keepPaired(status.peers.mapTo(mutableSetOf()) { it.id })
                devices = status
                val peer = status.peers.firstOrNull { it.id == id } ?: status.peers.firstOrNull()
                if (peer?.id != selected?.id) overview = null
                selected = peer
                if (initial) workbench = peer != null
                initial = false
                if (workbench && peer != null) {
                    overview = remote.read(peer.id)
                    devices = PaneFerryClient.status(getApplication())
                } else if (!workbench && edit == null) {
                    nearbyWarning = null
                    try {
                        nearby = PaneFerryClient.discoverLan(getApplication())
                    } catch (e: CancellationException) {
                        throw e
                    } catch (_: Exception) {
                        nearby = emptyList()
                        nearbyWarning = "扫描附近设备失败，仍可粘贴邀请码或扫码配对。"
                    }
                }
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                overview = null
                error = messageFor(e.message)
            } finally {
                if (query == coroutineContext[Job]) loading = false
            }
        }
    }

    fun save(change: Edit, fields: PairFields) {
        if (saving) return
        query?.cancel()
        error = null
        loading = false
        saving = true
        viewModelScope.launch {
            try {
                val app = getApplication<Application>()
                var next = selected?.id
                when (change) {
                    is Edit.Add -> next = PaneFerryClient.pair(
                        app, fields.invitation, fields.address, fields.addresses,
                    ).id
                    is Edit.Address -> PaneFerryClient.edit(app, change.peer.id, fields.address)
                    is Edit.Revoke -> PaneFerryClient.revoke(app, change.peer.id)
                }
                edit = null
                saving = false
                nearby = emptyList()
                if (change is Edit.Add) workbench = true
                reload(next)
            } catch (e: Exception) {
                if (e is CancellationException) throw e
                if (change is Edit.Add) change.addressExpanded = true
                error = messageFor(e.message)
            } finally {
                saving = false
            }
        }
    }
}

@Composable
private fun Home(model: HomeModel, scan: () -> Unit, launch: (Launch) -> Unit) {
    val peer = model.selected
    val work = model.workbench
    Scaffold { padding ->
        Column(Modifier.padding(padding).fillMaxSize().imePadding(), horizontalAlignment = Alignment.CenterHorizontally) {
            Row(Modifier.widthIn(max = 760.dp).fillMaxWidth().padding(18.dp, 10.dp),
                verticalAlignment = Alignment.CenterVertically) {
                Image(painterResource(R.drawable.ic_paneferry), null, Modifier.size(36.dp).clip(RoundedCornerShape(10.dp)))
                Text(stringResource(R.string.app_name), Modifier.padding(start = 10.dp).weight(1f),
                    style = MaterialTheme.typography.titleLarge)
                TextButton(onClick = model::refresh, enabled = !model.loading && !model.saving) { Text("刷新") }
            }
            AudioBanners(Modifier.padding(horizontal = 16.dp))
            TabRow(if (work) 0 else 1, Modifier.widthIn(max = 760.dp), containerColor = Color.Transparent) {
                for ((index, label) in listOf("工作台", "设备").withIndex()) {
                    Tab(selected = work == (index == 0), onClick = {
                        model.workbench = index == 0
                        model.reload()
                    }, text = { Text(label) })
                }
            }
            if (model.loading) LinearProgressIndicator(Modifier.widthIn(max = 760.dp).fillMaxWidth())
            if (work && peer != null) {
                key(peer.id) { Workbench(model, peer, launch) }
            } else {
                LazyColumn(
                    Modifier.widthIn(max = 760.dp).fillMaxSize(),
                    contentPadding = PaddingValues(16.dp), verticalArrangement = Arrangement.spacedBy(10.dp),
                ) {
                    if (model.edit == null) model.error?.let { item { Warning(it) } }
                    if (!work) {
                        deviceList(model, scan)
                    } else if (!model.loading) {
                        item {
                            Panel {
                                Text("连接第一台设备", style = MaterialTheme.typography.titleMedium)
                                Text("在同一局域网内，从对方的「设备」页生成一次性邀请。")
                                AddButton(model)
                            }
                        }
                    }
                }
            }
        }
    }
    model.edit?.let { EditDialog(model, it, scan) }
}

@Suppress("DEPRECATION") // getRealMetrics includes the system bars before API 30.
private fun Context.displayExtensionMode(): DisplayExtensionMode {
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
private fun Workbench(model: HomeModel, peer: Peer, launch: (Launch) -> Unit) {
    val overview = model.overview
    var applications by remember { mutableStateOf(false) }
    var search by remember { mutableStateOf("") }
    val windowsState = rememberLazyListState()
    val appsState = rememberLazyListState()
    val open: (JSONObject) -> Unit = { target ->
        launch(Launch.Window(peer, model.fps, target))
    }
    Column(Modifier.widthIn(max = 760.dp).fillMaxSize().padding(horizontal = 16.dp)) {
        overview?.offer?.let { offer ->
            val context = LocalContext.current
            Surface(Modifier.fillMaxWidth().padding(top = 8.dp), shape = RoundedCornerShape(16.dp),
                color = MaterialTheme.colorScheme.primaryContainer) {
                Row(Modifier.padding(start = 14.dp, end = 8.dp, top = 6.dp, bottom = 6.dp),
                    verticalAlignment = Alignment.CenterVertically) {
                    Column(Modifier.weight(1f)) {
                        Text(if (overview.allowInput) "无线副屏邀请 · 含副屏触控" else "无线副屏邀请 · 纯显副屏",
                            style = MaterialTheme.typography.titleSmall)
                        Text(peer.name, style = MaterialTheme.typography.bodySmall,
                            maxLines = 1, overflow = TextOverflow.Ellipsis)
                    }
                    Button({ launch(Launch.Display(peer.id, offer, context.displayExtensionMode())) }) { Text("接受并全屏") }
                }
            }
        }
        WorkbenchControls(model, peer)
        if (model.edit == null) model.error?.let { Warning(it) }
        if (overview == null) return@Column

        SingleChoiceSegmentedButtonRow(Modifier.fillMaxWidth()) {
            SegmentedButton(selected = !applications, onClick = { applications = false },
                shape = SegmentedButtonDefaults.itemShape(0, 2)) { Text("窗口 · ${overview.windows.size}") }
            SegmentedButton(selected = applications, onClick = { applications = true },
                shape = SegmentedButtonDefaults.itemShape(1, 2)) { Text("应用 · ${overview.apps.size}") }
        }
        LaunchedEffect(search) {
            if (applications) appsState.scrollToItem(0)
        }
        if (applications) {
            OutlinedTextField(search, { search = it.take(128) }, Modifier.fillMaxWidth(),
                label = { Text("按名称搜索") }, singleLine = true, shape = RoundedCornerShape(16.dp),
                trailingIcon = if (search.isEmpty()) null else {{ TextButton({ search = "" }) { Text("清空") } }})
            val filtered = remember(overview, search) {
                val query = search.trim()
                overview.apps.filter { it.name.contains(query, ignoreCase = true) }
            }
            LazyColumn(Modifier.fillMaxWidth().weight(1f), state = appsState,
                contentPadding = PaddingValues(vertical = 8.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
                if (filtered.isEmpty()) item { Muted(if (search.isBlank()) "暂无可用应用" else "未找到匹配的应用") }
                items(filtered) { app ->
                    val separate = app.supports("isolated")
                    CatalogRow(app, "在原桌面打开", enabled = app.desktop,
                        detail = if (separate && app.desktop) "打开（原桌面）" else null,
                        open = { open(app.launchApp()) }, isolationAction = isolationName(overview.concurrentWindow),
                        isolated = if (separate) ({ open(app.launchApp(isolated = true)) }) else null)
                }
            }
        } else {
            LazyColumn(Modifier.fillMaxWidth().weight(1f), state = windowsState,
                contentPadding = PaddingValues(bottom = 16.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
                catalog("运行中的窗口", overview.windows, "连接",
                    onIsolate = { open(it.connect(isolated = true)) }) { open(it.connect()) }
                catalog("可恢复会话", overview.sessions, "恢复") { open(it.connect()) }
                if (overview.desktops.isNotEmpty()) {
                    catalog("整桌面", overview.desktops, "查看") { open(it.monitor()) }
                }
                if (overview.offer == null) item {
                    Text("在电脑端「屏幕扩展」页发起无线副屏邀请", Modifier.padding(vertical = 10.dp),
                        color = MaterialTheme.colorScheme.onSurfaceVariant, style = MaterialTheme.typography.bodySmall,
                        maxLines = 1, overflow = TextOverflow.Ellipsis)
                }
            }
        }
    }
}

@Composable
private fun WorkbenchControls(model: HomeModel, selected: Peer) {
    var choose by remember { mutableStateOf(false) }
    var preferences by remember { mutableStateOf(false) }
    val online = model.devices?.peers?.firstOrNull { it.id == selected.id }?.connected ?: selected.connected
    val supportsAudio = model.overview?.systemAudio == true
    Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        Box(Modifier.weight(1f)) {
            Row(Modifier.fillMaxWidth().heightIn(min = 48.dp).clip(RoundedCornerShape(12.dp))
                .clickable(onClickLabel = "切换设备", role = Role.Button) { choose = true },
                verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(7.dp)) {
                val dot = if (online) MaterialTheme.colorScheme.primary else MaterialTheme.colorScheme.outline
                Box(Modifier.size(9.dp).background(dot, CircleShape)
                    .semantics { contentDescription = if (online) "在线" else "未连接" })
                Text(selected.name, Modifier.weight(1f, fill = false), style = MaterialTheme.typography.titleMedium,
                    maxLines = 1, overflow = TextOverflow.Ellipsis)
                Text("▾", color = MaterialTheme.colorScheme.primary)
            }
            DropdownMenu(choose, { choose = false }) {
                model.devices?.peers?.forEach { peer ->
                    DropdownMenuItem(text = {
                        Text("${peer.name} · ${peer.address}", maxLines = 2, overflow = TextOverflow.Ellipsis)
                    }, onClick = {
                        choose = false
                        if (selected.id != peer.id) model.reload(peer.id)
                    })
                }
            }
        }
        ComputerAudioButton(selected, supportsAudio)
        FilterChip(preferences, { preferences = !preferences }, {
            Text(if (supportsAudio) "偏好" else "偏好 · ${model.fps}fps · ${model.gesture.label}",
                maxLines = 1, overflow = TextOverflow.Ellipsis)
        })
    }
    if (preferences) {
        Row(Modifier.horizontalScroll(rememberScrollState()), verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(6.dp)) {
            for (rate in listOf(30, 60)) {
                FilterChip(model.fps == rate, { model.chooseFps(rate) }, { Text("$rate fps") })
            }
            VerticalDivider(Modifier.height(20.dp))
            GestureMode.entries.forEach { mode ->
                FilterChip(model.gesture == mode, { model.chooseGesture(mode) }, { Text(mode.label) })
            }
        }
    }
}

private fun LazyListScope.catalog(
    title: String,
    list: List<Entry>,
    action: String,
    onIsolate: ((Entry) -> Unit)? = null,
    onClick: (Entry) -> Unit,
) {
    item { Section(title, list.size) }
    if (list.isEmpty()) item { Muted("暂无$title") }
    if (onIsolate != null && list.any { it.canAttachIsolated }) {
        item { Muted("点窗口直接连接，选「并发隔离」可将窗口移到 Mac 隔离屏。") }
    }
    items(list) { entry ->
        CatalogRow(entry, action, open = { onClick(entry) },
            isolated = if (onIsolate != null && entry.canAttachIsolated) ({ onIsolate(entry) }) else null)
    }
}

@Composable
private fun InitialBadge(name: String) {
    val colors = MaterialTheme.colorScheme
    val color = when (name.hashCode().ushr(1) % 3) {
        0 -> colors.primaryContainer
        1 -> colors.secondaryContainer
        else -> colors.tertiaryContainer
    }
    Surface(Modifier.size(36.dp), shape = RoundedCornerShape(11.dp), color = color) {
        Box(contentAlignment = Alignment.Center) {
            val initial = name.take(Character.charCount(name.codePointAt(0))).uppercase()
            Text(initial, style = MaterialTheme.typography.titleMedium, maxLines = 1)
        }
    }
}

@Composable
internal fun IsolationBadge(label: String) {
    Text(label, Modifier.background(MaterialTheme.colorScheme.primaryContainer, CircleShape)
        .padding(horizontal = 9.dp, vertical = 4.dp), color = MaterialTheme.colorScheme.onPrimaryContainer,
        style = MaterialTheme.typography.labelMedium, maxLines = 1)
}

@Composable
private fun CatalogRow(
    item: Entry,
    action: String,
    enabled: Boolean = true,
    detail: String? = item.detail,
    open: () -> Unit,
    isolationAction: String = "并发隔离",
    isolated: (() -> Unit)? = null,
) {
    val clickable = if (enabled && item.reason == null)
        Modifier.clickable(onClickLabel = action, role = Role.Button, onClick = open) else Modifier
    Surface(Modifier.fillMaxWidth(), shape = RoundedCornerShape(14.dp), color = MaterialTheme.colorScheme.surfaceContainer) {
        Row(clickable.heightIn(min = 56.dp).padding(horizontal = 12.dp, vertical = 7.dp),
            verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp)) {
            InitialBadge(item.appName ?: item.name)
            Column(Modifier.weight(1f)) {
                Text(item.name, maxLines = 1, overflow = TextOverflow.Ellipsis, style = MaterialTheme.typography.titleSmall)
                (item.reason ?: detail)?.let {
                    Text(it, style = MaterialTheme.typography.bodySmall, overflow = TextOverflow.Ellipsis,
                        maxLines = if (item.reason == null) 1 else 2,
                        color = if (item.reason == null) MaterialTheme.colorScheme.onSurfaceVariant else MaterialTheme.colorScheme.error)
                }
            }
            if (isolated != null) {
                FilledTonalButton(isolated, enabled = item.reason == null,
                    contentPadding = PaddingValues(horizontal = 14.dp, vertical = 8.dp),
                    shape = CircleShape) {
                    Text(isolationAction, maxLines = 1)
                }
            } else {
                item.isolationBadge?.let { IsolationBadge(it) }
                if (enabled && item.reason == null) {
                    Text("›", color = MaterialTheme.colorScheme.primary, style = MaterialTheme.typography.titleLarge)
                }
            }
        }
    }
}

private fun LazyListScope.deviceList(model: HomeModel, scan: () -> Unit) {
    val devices = model.devices
    item {
        Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(10.dp)) {
            Button(scan, Modifier.weight(1f), enabled = !model.saving) { Text("扫码配对") }
            OutlinedButton({ model.error = null; model.edit = Edit.Add() }, Modifier.weight(1f)) { Text("添加设备") }
        }
    }
    if (devices != null) {
        item {
            Panel(highlight = true) {
                Text("本机 · ${devices.name}", style = MaterialTheme.typography.titleMedium)
                Text("设备指纹", style = MaterialTheme.typography.labelMedium)
                Text(devices.fingerprint, fontFamily = FontFamily.Monospace, style = MaterialTheme.typography.bodySmall)
            }
        }
        item { Section("已配对", devices.peers.size) }
        if (devices.peers.isEmpty()) item { Muted("添加设备后即可在工作台连接窗口。") }
        items(devices.peers, key = { it.id }) { peer ->
            Panel {
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Text(peer.name, Modifier.weight(1f), style = MaterialTheme.typography.titleMedium)
                    if (peer.connected) Text("● 在线", color = MaterialTheme.colorScheme.primary) else Muted("未连接")
                }
                Muted(peer.address)
                Row {
                    TextButton({ model.workbench = true; model.reload(peer.id) }) { Text("工作台") }
                    TextButton({ model.error = null; model.edit = Edit.Address(peer) }) { Text("编辑地址") }
                    TextButton({ model.error = null; model.edit = Edit.Revoke(peer) }) {
                        Text("撤销配对", color = MaterialTheme.colorScheme.error)
                    }
                }
            }
        }
        item {
            Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
                Text("局域网附近设备", Modifier.weight(1f), style = MaterialTheme.typography.titleMedium)
                TextButton({ model.reload() }, enabled = !model.loading && !model.saving) {
                    Text(if (model.loading) "扫描中…" else "扫描附近")
                }
            }
            when {
                model.nearbyWarning != null -> Warning(model.nearbyWarning.orEmpty())
                model.nearby.isNotEmpty() -> Muted("发现信息仅供参考。点选未配对设备可填入地址，仍需邀请码确认。")
                !model.loading -> Muted("暂未发现电脑。请确认两端在同一局域网，也可直接粘贴邀请码配对。")
            }
        }
        items(model.nearby, key = { "nearby:${it.id}" }) { device ->
            val select = if (device.paired) Modifier else Modifier.clickable(onClickLabel = "填入地址") {
                model.error = null
                model.edit = Edit.Add(initialAddress = device.address)
            }
            Panel(modifier = select) {
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Text(device.name, Modifier.weight(1f), maxLines = 1, overflow = TextOverflow.Ellipsis,
                        style = MaterialTheme.typography.titleMedium)
                    if (device.paired) Muted("已配对")
                    else Text("未配对 · 填入地址", color = MaterialTheme.colorScheme.primary)
                }
                Muted("${device.address} · 指纹 ${device.fingerprint.take(8)}")
            }
        }
    }
}

@Composable
private fun AddButton(model: HomeModel) {
    Button({ model.error = null; model.edit = Edit.Add() }) { Text("添加设备") }
}

@Composable
private fun EditDialog(model: HomeModel, edit: Edit, scan: () -> Unit) {
    // Never rememberSaveable. The one-time code must not enter a saved-state Bundle.
    var manualAddress by remember(edit) {
        mutableStateOf((edit as? Edit.Address)?.peer?.address ?: (edit as? Edit.Add)?.initialAddress?.ifEmpty { null })
    }
    var code by remember(edit) { mutableStateOf("") }
    var imported by remember(edit) { mutableStateOf<PairFields?>(null) }
    var scanned by remember(edit) { mutableStateOf(false) }
    LaunchedEffect(edit) {
        if (edit is Edit.Add) edit.scan?.let {
            imported = it
            code = it.invitation
            scanned = true
            edit.scan = null
        }
    }
    val address = manualAddress ?: imported?.address.orEmpty()
    val fields = remember(address, code, imported) {
        PairFields(address.trim(), code.trim(), imported?.addresses.orEmpty())
    }
    val busy = model.saving
    val showAddress = edit.showsAddress(fields)
    val valid = when (edit) {
        is Edit.Add -> fields.canPair
        is Edit.Address -> validAddress(fields.address)
        is Edit.Revoke -> true
    }
    fun change(value: String, fromAddress: Boolean) {
        model.error = null
        val parsed = if (edit is Edit.Add) pastedFields(value) else null
        if (fromAddress && parsed == null) {
            manualAddress = value.take(260)
        } else {
            // Replacing an invitation must also discard the previous QR's candidate routes.
            scanned = false
            imported = parsed
            code = parsed?.invitation ?: value.take(32768)
            if (!parsed?.address.isNullOrEmpty()) manualAddress = null
        }
    }
    fun dismiss() {
        if (!busy) {
            code = ""
            imported = null
            model.edit = null
            model.error = null
        }
    }
    AlertDialog(
        onDismissRequest = ::dismiss,
        title = { Text(when (edit) {
            is Edit.Add -> "添加设备"
            is Edit.Address -> "编辑地址"
            is Edit.Revoke -> "撤销配对？"
        }) },
        text = {
            Column(Modifier.verticalScroll(rememberScrollState()), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                if (edit is Edit.Revoke) {
                    Text("将断开与「${edit.peer.name}」的连接。下次连接需要重新配对。")
                } else {
                    if (edit is Edit.Add) {
                        if (scanned) Text("已扫描配对二维码", color = MaterialTheme.colorScheme.primary,
                            style = MaterialTheme.typography.titleMedium)
                        FilledTonalButton(scan, Modifier.fillMaxWidth(), enabled = !busy) {
                            Text(if (scanned) "重新扫码" else "扫码配对")
                        }
                        OutlinedTextField(code, { change(it, false) }, Modifier.fillMaxWidth(), enabled = !busy, singleLine = true,
                            label = { Text("一次性邀请码") }, visualTransformation = PasswordVisualTransformation(),
                            keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Password),
                            isError = code.isNotBlank() && !fields.validCode)
                        if (!fields.validCode) Muted("请粘贴可信设备生成的一次性邀请码，五分钟内有效。")
                        Muted(fields.routeHint(fromInvite = manualAddress == null))
                        TextButton(
                            onClick = { edit.addressExpanded = !edit.addressExpanded },
                            enabled = !busy && !fields.invalidAddress,
                        ) {
                            Text(if (showAddress) "收起对方地址" else "手动填写对方地址（跨网段时使用）")
                        }
                    }
                    if (showAddress) {
                        OutlinedTextField(address, { change(it, true) }, Modifier.fillMaxWidth(), enabled = !busy, singleLine = true,
                            label = { Text(if (edit is Edit.Add) "对方地址（可选，留空自动发现）" else "局域网地址") },
                            placeholder = { Text("192.168.1.20:42424") },
                            isError = fields.invalidAddress,
                            keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Ascii))
                    }
                }
                if (busy) LinearProgressIndicator(Modifier.fillMaxWidth())
                model.error?.let { Warning(it) }
            }
        },
        confirmButton = {
            Button({ model.save(edit, fields) }, enabled = valid && !busy) {
                Text(when (edit) { is Edit.Add -> "配对设备"; is Edit.Address -> "保存"; is Edit.Revoke -> "确认撤销" })
            }
        },
        dismissButton = { TextButton(::dismiss, enabled = !busy) { Text("取消") } },
    )
}

@Composable
private fun Panel(modifier: Modifier = Modifier, highlight: Boolean = false, content: @Composable ColumnScope.() -> Unit) {
    Surface(modifier.fillMaxWidth(), shape = RoundedCornerShape(18.dp),
        color = with(MaterialTheme.colorScheme) { if (highlight) primaryContainer else surfaceContainer }) {
        Column(Modifier.padding(16.dp, 12.dp), verticalArrangement = Arrangement.spacedBy(6.dp), content = content)
    }
}

@Composable
private fun Section(title: String, count: Int) {
    Text("$title  ·  $count", Modifier.padding(vertical = 6.dp), style = MaterialTheme.typography.titleMedium)
}

@Composable
private fun Muted(value: String) {
    Text(value, color = MaterialTheme.colorScheme.onSurfaceVariant, style = MaterialTheme.typography.bodyMedium,
        overflow = TextOverflow.Ellipsis, maxLines = 2)
}

@Composable
private fun Warning(value: String) {
    Text(value, color = MaterialTheme.colorScheme.error, style = MaterialTheme.typography.bodyMedium)
}
