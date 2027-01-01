package io.lanremoteapp.android

import android.Manifest
import android.app.Application
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build
import android.os.Bundle
import android.view.WindowManager
import android.widget.Toast
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.result.contract.ActivityResultContracts
import androidx.activity.viewModels
import androidx.compose.foundation.Image
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.*
import androidx.compose.material3.pulltorefresh.PullToRefreshBox
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.core.content.edit
import androidx.lifecycle.AndroidViewModel
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.lifecycleScope
import androidx.lifecycle.repeatOnLifecycle
import androidx.lifecycle.viewModelScope
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.collectLatest
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import java.io.File
import java.util.UUID
import kotlin.time.Duration.Companion.milliseconds
import kotlin.time.TimeSource

// Intent and saved state must never contain a launch request, peer invitation or display offer.
// Single-use, main thread only. Process recreation cannot replay a handoff.
internal object Handoff {
    private var pending: Pair<String, Launch>? = null
    val displayPolicy = DisplayAutoAcceptPolicy()
    var busy = false
        private set

    fun start(activity: ComponentActivity, launch: Launch, open: (Intent) -> Unit) {
        if (busy) return
        if (launch is Launch.Display) displayPolicy.markHandled(launch.peerId, launch.offer)
        val key = UUID.randomUUID().toString()
        pending = key to launch
        busy = true
        val screen = if (launch is Launch.Display) DisplayExtensionActivity::class.java else RemoteWindowActivity::class.java
        try {
            open(Intent(activity, screen).putExtra("handoff", key))
        } catch (_: RuntimeException) {
            complete()
            Toast.makeText(activity, "无法打开接收窗口，请手动重试。", Toast.LENGTH_SHORT).show()
        }
    }

    // Keep ownership after take(), until the child Activity actually returns.
    fun complete() {
        pending = null
        busy = false
    }

    fun take(intent: Intent): Launch? {
        val item = pending?.takeIf { it.first == intent.getStringExtra("handoff") } ?: return null
        pending = null
        return item.second
    }
}

class MainActivity : ComponentActivity() {
    private val model by viewModels<HomeModel>()
    private val receiver = registerForActivityResult(ActivityResultContracts.StartActivityForResult()) {
        Handoff.complete()
    }
    private val resumed get() = lifecycle.currentState == Lifecycle.State.RESUMED && !isFinishing && !isDestroyed

    private fun launch(request: Launch) {
        if (resumed) Handoff.start(this, request, receiver::launch)
    }

    private val scan = registerForActivityResult(ActivityResultContracts.StartActivityForResult()) { result ->
        when (result.resultCode) {
            RESULT_OK -> {
                val fields = ScanHandoff.take(result.data)
                if (fields == null) manualInput("扫描结果已失效，请重新扫码或手动输入。")
                else {
                    model.error = null
                    model.edit = Edit.Add(fields, fromScan = true)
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
                Home(model, ::requestScan, ::launch)
            }
        }
        lifecycleScope.launch {
            repeatOnLifecycle(Lifecycle.State.RESUMED) {
                model.observeDisplayInvitations({ resumed && !Handoff.busy }) { peer, invite ->
                    val accepted = Handoff.displayPolicy.tryAutoAccept(
                        peer.id, invite.offer, model.autoAcceptPeers,
                        isForeground = resumed && hasWindowFocus(),
                        isLaunchingOrBusy = Handoff.busy || model.saving || model.edit != null || model.loading,
                    )
                    if (accepted) launch(Launch.Display(peer.id, invite.offer, displayExtensionMode()))
                }
            }
        }
    }

    override fun onResume() {
        super.onResume()
        model.refreshGestureMode()
        model.refresh()
    }
}

internal sealed interface Edit {
    class Add(var fields: PairFields? = null, val initialAddress: String = "", val fromScan: Boolean = false) : Edit {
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
    private val displaySettings = DisplayAutoAcceptSettings(prefs)
    private var query: Job? = null
    private val remote = WorkbenchRefresh { peerId -> PaneFerryClient.overview(app, peerId) }
    private var initial = true
    var devices by mutableStateOf<Devices?>(null)
    var nearby by mutableStateOf<List<DiscoveredDevice>>(emptyList())
    var nearbyWarning by mutableStateOf<String?>(null)
    var selected by mutableStateOf<Peer?>(null)
    var overview by mutableStateOf<Overview?>(null)
    var invitation by mutableStateOf<DisplayInvitation?>(null)
        private set
    var autoAcceptPeers by mutableStateOf(emptySet<String>())
        private set
    var workbench by mutableStateOf(false)
    var loading by mutableStateOf(false)
    var saving by mutableStateOf(false)
    var error by mutableStateOf<String?>(null)
    var edit by mutableStateOf<Edit?>(null)
    var fps by mutableIntStateOf(prefs.getInt("fps", 60))
    var gesture by mutableStateOf(prefs.gestureMode)
        private set
    var audioMode by mutableStateOf(prefs.defaultAudioMode)
        private set

    // Shared by both entry points. Neither resume nor LAN refresh initiates an update request.
    val versionName = app.installedVersion()
    var updateState by mutableStateOf<UpdateState>(UpdateState.Idle)
        private set
    private val updater = AppUpdater()
    private var updateJob: Job? = null
    private val updateDir get() = File(getApplication<Application>().cacheDir, "updates")

    private fun runUpdate(initial: UpdateState, action: suspend () -> UpdateState) {
        if (updateJob?.isCompleted == false) return
        updateState = initial
        updateJob = viewModelScope.launch {
            try {
                updateState = action()
            } catch (e: CancellationException) {
                updateState = initial.info?.let { UpdateState.Checked(it) } ?: UpdateState.Idle
                throw e
            } catch (e: Exception) {
                updateState = UpdateState.Failed(initial.info, updateError(e))
            }
        }
    }

    fun checkForUpdates() = runUpdate(UpdateState.Checking) {
        UpdateState.Checked(updater.checkForUpdates(versionName, Build.SUPPORTED_ABIS.toList()))
    }

    fun downloadUpdate() {
        val info = updateState.info?.takeIf { it.canDownload } ?: return
        val total = info.asset?.size ?: return
        runUpdate(UpdateState.Downloading(info, 0)) {
            var percent = -1L
            updater.downloadVerifiedApk(info, updateDir) { bytes ->
                val next = bytes * 100 / total
                if (next != percent) {
                    percent = next
                    withContext(Dispatchers.Main.immediate) {
                        updateState = if (bytes == total) UpdateState.Verifying(info)
                            else UpdateState.Downloading(info, bytes)
                    }
                }
            }
            UpdateState.Ready(info)
        }
    }

    fun cancelUpdateDownload() {
        if (updateState is UpdateState.Downloading) updateJob?.cancel()
    }

    fun installUpdate() {
        val info = (updateState as? UpdateState.Ready)?.info ?: return
        runUpdate(UpdateState.Verifying(info)) {
            val apk = updater.verifyForInstall(info, updateDir)
            UpdateState.Ready(info, getApplication<Application>().openUpdateInstaller(apk))
        }
    }

    fun openReleasePage() {
        getApplication<Application>().openUpdatePage(updateState.info?.releaseUrl ?: LATEST_RELEASE_PAGE)
    }

    override fun onCleared() {
        updateJob?.cancel()
        super.onCleared()
    }

    fun refreshGestureMode() {
        gesture = prefs.gestureMode
        audioMode = prefs.defaultAudioMode
    }

    fun chooseFps(rate: Int) {
        fps = rate
        prefs.edit { putInt("fps", rate) }
    }

    fun chooseGesture(mode: GestureMode) {
        gesture = mode
        prefs.gestureMode = mode
    }

    fun chooseAudioMode(mode: AudioMode) {
        audioMode = mode
        prefs.defaultAudioMode = mode
    }

    private fun applyDevices(status: Devices) {
        getApplication<Application>().systemAudio.keepPaired(status.peers.mapTo(mutableSetOf()) { it.id })
        autoAcceptPeers = displaySettings.keepPaired(status.peers)
        devices = status
    }

    fun setDisplayAutoAccept(peer: Peer, enabled: Boolean) {
        if (!saving) autoAcceptPeers = displaySettings.set(peer, enabled)
    }

    // Owned by the resumed Activity. After a refresh or opt-in, confirm the
    // current offer instead of launching from a cached workbench overview.
    suspend fun observeDisplayInvitations(available: () -> Boolean, accept: (Peer, DisplayInvitation) -> Unit) {
        val app = getApplication<Application>()
        fun ready() = !loading && !saving && edit == null && available()
        snapshotFlow { if (loading || saving || edit != null) emptySet() else autoAcceptPeers }.collectLatest { ids ->
            if (ids.isEmpty()) return@collectLatest
            while (true) {
                val status = if (!ready()) null else try {
                    PaneFerryClient.status(app)
                } catch (e: CancellationException) {
                    throw e
                } catch (_: Exception) {
                    null
                }
                if (status != null && ready()) {
                    applyDevices(status)
                    pollDisplayInvitations(status.peers, autoAcceptPeers, ::ready,
                        read = { PaneFerryClient.displayInvitation(app, it) },
                    ) { peer, invite ->
                        if (workbench && peer.id == selected?.id) invitation = invite
                        if (invite != null) accept(peer, invite)
                    }
                }
                delay(4000)
            }
        }
    }

    fun showTab(work: Boolean, peerId: String? = selected?.id) {
        initial = false
        workbench = work
        reload(peerId)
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
        if (!keepOverview || id != selected?.id) {
            overview = null
            invitation = null
        }
        query = viewModelScope.launch {
            try {
                val status = PaneFerryClient.status(getApplication())
                applyDevices(status)
                val peer = status.peers.firstOrNull { it.id == id } ?: status.peers.firstOrNull()
                if (peer?.id != selected?.id) {
                    overview = null
                    invitation = null
                }
                selected = peer
                if (initial) workbench = peer != null
                initial = false
                if (workbench && peer != null) {
                    overview = remote.read(peer.id)
                    invitation = overview?.invitation
                    applyDevices(PaneFerryClient.status(getApplication()))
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
                invitation = null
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
                    is Edit.Revoke -> {
                        PaneFerryClient.revoke(app, change.peer.id)
                        autoAcceptPeers = displaySettings.revoke(change.peer.id)
                    }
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
private fun EditDialog(model: HomeModel, edit: Edit, scan: () -> Unit) {
    // Never rememberSaveable. The one-time code must not enter a saved-state Bundle.
    var manualAddress by remember(edit) {
        mutableStateOf((edit as? Edit.Address)?.peer?.address ?: (edit as? Edit.Add)?.initialAddress?.ifEmpty { null })
    }
    var code by remember(edit) { mutableStateOf("") }
    var imported by remember(edit) { mutableStateOf<PairFields?>(null) }
    var scanned by remember(edit) { mutableStateOf(false) }
    LaunchedEffect(edit) {
        if (edit is Edit.Add) edit.fields?.let {
            imported = it
            code = it.invitation
            scanned = edit.fromScan
            edit.fields = null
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
                            ActionLabel(UiIcons.Scan, if (scanned) "重新扫码" else "扫码配对")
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

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun Home(model: HomeModel, scan: () -> Unit, launch: (Launch) -> Unit) {
    val peer = model.selected
    val work = model.workbench
    val canRefresh = !model.loading && !model.saving
    val imeVisible = WindowInsets.ime.getBottom(LocalDensity.current) > 0
    val colors = MaterialTheme.colorScheme
    Scaffold(bottomBar = {
        if (!imeVisible) {
            Column {
                HorizontalDivider(color = colors.outlineVariant)
                NavigationBar(containerColor = colors.surface, tonalElevation = 0.dp) {
                    listOf("工作台" to UiIcons.Workbench, "设备" to UiIcons.Devices).forEachIndexed { index, (label, icon) ->
                        val selected = work == (index == 0)
                        NavigationBarItem(
                            selected, onClick = { if (!selected) model.showTab(index == 0) },
                            icon = { Icon(icon, null) }, label = { Text(label) },
                            colors = NavigationBarItemDefaults.colors(
                                indicatorColor = colors.primaryContainer,
                                selectedIconColor = colors.primary, selectedTextColor = colors.primary,
                            ),
                        )
                    }
                }
            }
        }
    }) { padding ->
        BoxWithConstraints(Modifier.fillMaxSize().padding(padding).consumeWindowInsets(padding).imePadding(),
            contentAlignment = Alignment.TopCenter) {
            val compact = maxHeight < 380.dp
            Column(Modifier.widthIn(max = 760.dp).fillMaxSize()) {
                if (!imeVisible) {
                    Row(Modifier.fillMaxWidth().padding(start = 16.dp, end = 6.dp).heightIn(min = 60.dp),
                        verticalAlignment = Alignment.CenterVertically) {
                        if (work && peer != null) {
                            WorkbenchControls(model, peer, compactAudio = this@BoxWithConstraints.maxWidth < 360.dp)
                        } else {
                            Image(painterResource(R.drawable.ic_paneferry), null,
                                Modifier.size(34.dp).clip(RoundedCornerShape(10.dp)))
                            Text(if (work) stringResource(R.string.app_name) else "设备管理",
                                Modifier.padding(start = 10.dp).weight(1f), style = MaterialTheme.typography.titleLarge,
                                maxLines = 1, overflow = TextOverflow.Ellipsis)
                            if (!work) IconButton(scan, enabled = !model.saving) { Icon(UiIcons.Scan, "扫码配对") }
                        }
                        IconButton(model::refresh, enabled = canRefresh) { Icon(UiIcons.Refresh, "刷新") }
                    }
                    val invitation = model.invitation?.takeIf { work }
                    val banners = Modifier.padding(horizontal = 16.dp, vertical = 4.dp)
                        .heightIn(max = if (compact) 56.dp else 112.dp)
                    if (compact && this@BoxWithConstraints.maxWidth >= 640.dp && invitation != null && peer != null) {
                        // Share a row in landscape so both pinned controls leave room for the catalog.
                        Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
                            AudioBanners(Modifier.weight(1f).then(banners))
                            Box(Modifier.weight(1f)) { DisplayInvite(model, invitation, peer, compact, launch) }
                        }
                    } else {
                        AudioBanners(banners)
                        if (invitation != null && peer != null) DisplayInvite(model, invitation, peer, compact, launch)
                    }
                }
                PullToRefreshBox(
                    isRefreshing = model.loading, onRefresh = { if (canRefresh) model.refresh() },
                    modifier = Modifier.fillMaxSize(),
                ) {
                    if (work && peer != null) {
                        key(peer.id) { Workbench(model, peer, imeVisible, compact, launch) }
                    } else {
                        LazyColumn(Modifier.fillMaxSize(), contentPadding = PaddingValues(16.dp, 8.dp),
                            verticalArrangement = Arrangement.spacedBy(10.dp)) {
                            if (model.edit == null) model.error?.let { item { Warning(it) } }
                            if (!work) {
                                deviceList(model, scan)
                            } else if (!model.loading) {
                                item {
                                    EmptyState(UiIcons.AddDevice, "连接第一台设备", "请在电脑端的「设备管理」生成一次性邀请。")
                                    PairActions(model, scan)
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    model.edit?.let { EditDialog(model, it, scan) }
}
