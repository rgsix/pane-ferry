package io.lanremoteapp.android

import android.app.Application
import android.content.Context
import android.content.Intent
import android.os.Bundle
import android.view.WindowManager
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.viewModels
import androidx.compose.foundation.Image
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyListScope
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.lifecycle.AndroidViewModel
import androidx.lifecycle.viewModelScope
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Job
import kotlinx.coroutines.launch
import org.json.JSONObject
import java.util.UUID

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

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        window.addFlags(WindowManager.LayoutParams.FLAG_SECURE)
        enableEdgeToEdge()
        setContent {
            PaneTheme {
                Home(model) { Handoff.start(this, it) }
            }
        }
    }

    override fun onResume() {
        super.onResume()
        model.reload()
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
    object Add : Edit
    class Address(val peer: Peer) : Edit
    class Revoke(val peer: Peer) : Edit
}

internal class HomeModel(app: Application) : AndroidViewModel(app) {
    private val prefs = app.getSharedPreferences("controls", Context.MODE_PRIVATE)
    private var query: Job? = null
    private var initial = true
    var devices by mutableStateOf<Devices?>(null)
    var selected by mutableStateOf<Peer?>(null)
    var overview by mutableStateOf<Overview?>(null)
    var workbench by mutableStateOf(false)
    var loading by mutableStateOf(false)
    var saving by mutableStateOf(false)
    var error by mutableStateOf<String?>(null)
    var edit by mutableStateOf<Edit?>(null)
    var fps by mutableIntStateOf(prefs.getInt("fps", 60))
    var direct by mutableStateOf(prefs.getBoolean("direct", false))

    fun preferences(rate: Int = fps, touch: Boolean = direct) {
        fps = rate
        direct = touch
        prefs.edit().putInt("fps", fps).putBoolean("direct", direct).apply()
    }

    fun reload(id: String? = selected?.id) {
        if (saving) return
        query?.cancel()
        loading = true
        error = null
        overview = null
        query = viewModelScope.launch {
            try {
                val status = PaneFerryClient.status(getApplication())
                devices = status
                val peer = status.peers.firstOrNull { it.id == id } ?: status.peers.firstOrNull()
                selected = peer
                if (initial || peer == null) workbench = peer != null
                initial = false
                if (workbench && peer != null) {
                    overview = PaneFerryClient.overview(getApplication(), peer.id)
                    devices = PaneFerryClient.status(getApplication())
                }
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                error = messageFor(e.message)
            } finally {
                if (query == coroutineContext[Job]) loading = false
            }
        }
    }

    fun save(change: Edit, address: String, code: String) {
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
                    Edit.Add -> next = PaneFerryClient.pair(app, address, code).id
                    is Edit.Address -> PaneFerryClient.edit(app, change.peer.id, address)
                    is Edit.Revoke -> PaneFerryClient.revoke(app, change.peer.id)
                }
                edit = null
                saving = false
                if (change == Edit.Add) workbench = true
                reload(next)
            } catch (e: Exception) {
                if (e is CancellationException) throw e
                error = messageFor(e.message)
            } finally {
                saving = false
            }
        }
    }
}

@Composable
private fun Home(model: HomeModel, launch: (Launch) -> Unit) {
    val peer = model.selected
    val work = model.workbench
    val overview = model.overview
    var search by remember(peer?.id) { mutableStateOf("") }
    val open: (JSONObject) -> Unit = { target ->
        if (peer != null) launch(Launch.Window(peer.id, model.fps, model.direct, target))
    }
    Scaffold { padding ->
        Column(Modifier.padding(padding).fillMaxSize().imePadding(), horizontalAlignment = Alignment.CenterHorizontally) {
            Row(Modifier.widthIn(max = 760.dp).fillMaxWidth().padding(18.dp, 10.dp),
                verticalAlignment = Alignment.CenterVertically) {
                Image(painterResource(R.drawable.ic_paneferry), null, Modifier.size(36.dp).clip(RoundedCornerShape(10.dp)))
                Text(stringResource(R.string.app_name), Modifier.padding(start = 10.dp).weight(1f),
                    style = MaterialTheme.typography.titleLarge)
                TextButton(onClick = { model.reload() }, enabled = !model.loading) { Text("刷新") }
            }
            TabRow(if (work) 0 else 1, Modifier.widthIn(max = 760.dp), containerColor = Color.Transparent) {
                for ((index, label) in listOf("工作台", "设备").withIndex()) {
                    Tab(selected = work == (index == 0), onClick = {
                        model.workbench = index == 0
                        model.reload()
                    }, text = { Text(label) })
                }
            }
            if (model.loading) LinearProgressIndicator(Modifier.widthIn(max = 760.dp).fillMaxWidth())
            LazyColumn(
                Modifier.widthIn(max = 760.dp).fillMaxSize(),
                contentPadding = PaddingValues(16.dp), verticalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                if (work && peer != null) {
                    item { WorkbenchControls(model, peer) }
                }
                if (model.edit == null) model.error?.let { item { Warning(it) } }
                if (!work) {
                    deviceList(model)
                } else if (peer == null && !model.loading) {
                    item {
                        Panel {
                            Text("连接第一台设备", style = MaterialTheme.typography.titleMedium)
                            Text("在同一局域网内，从对方的「设备」页生成一次性邀请。")
                            AddButton(model)
                        }
                    }
                } else if (peer != null && overview != null) {
                    overview.offer?.let { offer ->
                        item {
                            Panel(highlight = true) {
                                Text("收到屏幕扩展邀请", style = MaterialTheme.typography.titleLarge)
                                Text("将本机作为 ${peer.name} 的只读显示器。")
                                Button({ launch(Launch.Display(peer.id, offer)) }) { Text("接受并全屏作为副屏") }
                            }
                        }
                    }
                    catalog("运行中的窗口", overview.windows, "连接") { open(it.connect()) }
                    catalog("可恢复会话", overview.sessions, "恢复") { open(it.connect()) }
                    if (overview.desktops.isNotEmpty()) {
                        catalog("整桌面", overview.desktops, "查看") { open(it.monitor()) }
                    }
                    item {
                        Section("已安装应用", overview.apps.size)
                        OutlinedTextField(search, { search = it.take(128) }, Modifier.fillMaxWidth(),
                            label = { Text("按名称搜索") }, singleLine = true,
                            trailingIcon = if (search.isEmpty()) null else {{ TextButton({ search = "" }) { Text("清空") } }})
                    }
                    val filtered = overview.apps.filter { it.name.contains(search.trim(), ignoreCase = true) }
                    if (filtered.isEmpty()) item { Muted(if (search.isEmpty()) "暂无可用应用" else "未找到匹配的应用") }
                    items(filtered) { app ->
                        CatalogRow(app, "在原桌面打开", app.desktop, { open(app.launchApp()) },
                            if (app.supports("isolated")) ({ open(app.launchApp(true)) }) else null)
                    }
                }
            }
        }
    }
    model.edit?.let { EditDialog(model, it) }
}

@Composable
private fun WorkbenchControls(model: HomeModel, selected: Peer) {
    var choose by remember { mutableStateOf(false) }
    Panel {
        Box {
            OutlinedButton({ choose = true }, Modifier.fillMaxWidth()) {
                Text(selected.name, Modifier.weight(1f), maxLines = 1, overflow = TextOverflow.Ellipsis)
                Text("切换设备 ▾")
            }
            DropdownMenu(choose, { choose = false }) {
                model.devices?.peers?.forEach { peer ->
                    DropdownMenuItem(text = { Text("${peer.name} · ${peer.address}") }, onClick = {
                        choose = false
                        model.reload(peer.id)
                    })
                }
            }
        }
        Preference("帧率上限", "30 fps", "60 fps", model.fps == 60) { model.preferences(rate = if (it) 60 else 30) }
        Preference("默认操控", "触控板", "直触", model.direct) { model.preferences(touch = it) }
    }
}

@Composable
private fun Preference(label: String, first: String, second: String, enabled: Boolean, set: (Boolean) -> Unit) {
    Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        Text(label, Modifier.weight(1f))
        FilterChip(!enabled, { set(false) }, { Text(first) })
        FilterChip(enabled, { set(true) }, { Text(second) })
    }
}

private fun LazyListScope.catalog(title: String, list: List<Entry>, action: String, onClick: (Entry) -> Unit) {
    item { Section(title, list.size) }
    if (list.isEmpty()) item { Muted("暂无$title") }
    items(list) { entry -> CatalogRow(entry, action, true, { onClick(entry) }) }
}

@Composable
private fun CatalogRow(item: Entry, action: String, enabled: Boolean, open: () -> Unit, isolated: (() -> Unit)? = null) {
    var menu by remember { mutableStateOf(false) }
    Panel {
        Row(verticalAlignment = Alignment.CenterVertically) {
            Column(Modifier.weight(1f)) {
                Text(item.name, maxLines = 2, overflow = TextOverflow.Ellipsis, style = MaterialTheme.typography.titleMedium)
                item.detail?.let { Muted(it) }
            }
            if (enabled) TextButton(open, enabled = item.reason == null) { Text(action) }
            if (isolated != null) Box {
                TextButton({ menu = true }, enabled = item.reason == null) { Text("更多") }
                DropdownMenu(menu, { menu = false }) {
                    DropdownMenuItem(text = { Text("独立运行") }, onClick = { menu = false; isolated() })
                }
            }
        }
        item.reason?.let { Muted(it) }
    }
}

private fun LazyListScope.deviceList(model: HomeModel) {
    val devices = model.devices
    if (devices != null) {
        item {
            Panel(highlight = true) {
                Text("本机 · ${devices.name}", style = MaterialTheme.typography.titleMedium)
                Text("设备指纹", style = MaterialTheme.typography.labelMedium)
                Text(devices.fingerprint, fontFamily = FontFamily.Monospace, style = MaterialTheme.typography.bodySmall)
            }
        }
        item {
            Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
                Section("已配对", devices.peers.size)
                Spacer(Modifier.weight(1f))
                AddButton(model)
            }
        }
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
    }
}

@Composable
private fun AddButton(model: HomeModel) {
    Button({ model.error = null; model.edit = Edit.Add }) { Text("添加设备") }
}

@Composable
private fun EditDialog(model: HomeModel, edit: Edit) {
    // Never rememberSaveable. The one-time code must not enter a saved-state Bundle.
    var address by remember { mutableStateOf((edit as? Edit.Address)?.peer?.address.orEmpty()) }
    var code by remember { mutableStateOf("") }
    val busy = model.saving
    val valid = edit is Edit.Revoke || (validAddress(address.trim()) && (edit != Edit.Add || validInvitation(code.trim())))
    fun change(value: String, fromAddress: Boolean) {
        model.error = null
        val fields = if (edit == Edit.Add) pastedFields(value) else null
        if (fields != null) {
            code = fields.invitation
            if (fields.address.isNotEmpty()) address = fields.address
        } else if (fromAddress) address = value.take(260) else code = value.take(32768)
    }
    fun dismiss() {
        if (!busy) {
            code = ""
            model.edit = null
            model.error = null
        }
    }
    AlertDialog(
        onDismissRequest = ::dismiss,
        title = { Text(when (edit) {
            Edit.Add -> "添加设备"
            is Edit.Address -> "编辑地址"
            is Edit.Revoke -> "撤销配对？"
        }) },
        text = {
            Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                if (edit is Edit.Revoke) {
                    Text("将断开与「${edit.peer.name}」的连接。下次连接需要重新配对。")
                } else {
                    OutlinedTextField(address, { change(it, true) }, enabled = !busy, singleLine = true,
                        label = { Text("局域网地址") }, placeholder = { Text("192.168.1.20:42424") },
                        isError = address.isNotBlank() && !validAddress(address.trim()),
                        keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Ascii))
                    if (edit == Edit.Add) {
                        OutlinedTextField(code, { change(it, false) }, enabled = !busy, singleLine = true,
                            label = { Text("一次性邀请码") }, visualTransformation = PasswordVisualTransformation(),
                            keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Password),
                            isError = code.isNotBlank() && !validInvitation(code.trim()))
                        Muted("可粘贴包含地址和邀请码的整段文字。请核对地址后再配对。")
                    }
                }
                if (busy) LinearProgressIndicator(Modifier.fillMaxWidth())
                model.error?.let { Warning(it) }
            }
        },
        confirmButton = {
            Button({ model.save(edit, address.trim(), code.trim()) }, enabled = valid && !busy) {
                Text(when (edit) { Edit.Add -> "配对"; is Edit.Address -> "保存"; is Edit.Revoke -> "确认撤销" })
            }
        },
        dismissButton = { TextButton(::dismiss, enabled = !busy) { Text("取消") } },
    )
}

@Composable
private fun Panel(highlight: Boolean = false, content: @Composable ColumnScope.() -> Unit) {
    Surface(Modifier.fillMaxWidth(), shape = RoundedCornerShape(18.dp),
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
