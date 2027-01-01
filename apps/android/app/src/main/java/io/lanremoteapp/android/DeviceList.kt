package io.lanremoteapp.android

import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.os.Build
import android.widget.Toast
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyListScope
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.*
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp

internal fun LazyListScope.deviceList(model: HomeModel, scan: () -> Unit) {
    item { PairActions(model, scan) }
    model.devices?.let { deviceRows(model, it) }
    item(key = "updates") { DeviceCard { VersionAndUpdates(model) } }
}

private fun LazyListScope.deviceRows(model: HomeModel, devices: Devices) {
    item { LocalDevice(devices) }
    item { Section("已配对", devices.peers.size) }
    if (devices.peers.isEmpty()) item {
        EmptyState(UiIcons.AddDevice, "还没有配对设备", "配对后即可在工作台连接窗口和应用。")
    }
    items(devices.peers, key = { "paired:${it.id}" }) { peer -> PairedDevice(model, peer) }
    item {
        Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
            Text("局域网附近设备", Modifier.weight(1f), style = MaterialTheme.typography.titleMedium)
            TextButton(model::refresh, enabled = !model.loading && !model.saving) {
                ActionLabel(UiIcons.Nearby, if (model.loading) "扫描中…" else "扫描附近")
            }
        }
        when {
            model.nearbyWarning != null -> Warning(model.nearbyWarning.orEmpty())
            model.nearby.isNotEmpty() -> Muted("发现信息仅供参考。点选未配对设备可填入地址，仍需邀请码确认。")
            !model.loading -> Muted("暂未发现电脑。请确认两端在同一局域网，也可直接粘贴邀请码配对。")
        }
    }
    items(model.nearby, key = { "nearby:${it.id}" }) { device ->
        val select = if (device.paired) Modifier else Modifier.clickable(role = Role.Button, onClickLabel = "填入地址") {
            model.error = null
            model.edit = Edit.Add(initialAddress = device.address)
        }
        DeviceCard(select) {
            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                Icon(UiIcons.Devices, null, Modifier.size(22.dp), tint = MaterialTheme.colorScheme.onSurfaceVariant)
                Column(Modifier.weight(1f)) {
                    Text(device.name, maxLines = 1, overflow = TextOverflow.Ellipsis, style = MaterialTheme.typography.titleSmall)
                    Muted("${device.address} · 指纹 ${device.fingerprint.take(8)}")
                }
                if (device.paired) {
                    Icon(UiIcons.Check, null, Modifier.size(16.dp), tint = MaterialTheme.colorScheme.online)
                    Muted("已配对")
                } else {
                    Text("未配对", color = MaterialTheme.colorScheme.primary, style = MaterialTheme.typography.labelLarge)
                    Icon(UiIcons.AddDevice, "填入地址", tint = MaterialTheme.colorScheme.primary)
                }
            }
        }
    }
}

// Clipboard access is deliberately confined to the user's paste/copy actions.
private fun Context.readInvitation(): PairFields? = try {
    val clip = getSystemService(ClipboardManager::class.java)?.primaryClip
    val text = clip?.takeIf { it.itemCount > 0 }?.getItemAt(0)?.text
    text?.takeIf { it.length in 64..32768 }?.let { pastedFields(it.toString()) }
} catch (_: SecurityException) {
    null
}

@Composable
internal fun PairActions(model: HomeModel, scan: () -> Unit) {
    val context = LocalContext.current
    Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(10.dp)) {
        val modifier = Modifier.weight(1f).heightIn(min = 52.dp)
        val shape = RoundedCornerShape(15.dp)
        val padding = PaddingValues(horizontal = 6.dp)
        Button(scan, modifier, enabled = !model.saving, shape = shape, contentPadding = padding) {
            ActionLabel(UiIcons.Scan, "扫码配对")
        }
        FilledTonalButton({
            val fields = context.readInvitation()
            model.error = if (fields == null) "未识别到有效邀请，请手动输入或扫码。" else null
            model.edit = Edit.Add(fields)
        }, modifier, enabled = !model.saving, shape = shape, contentPadding = padding) {
            ActionLabel(UiIcons.Paste, "粘贴邀请码")
        }
    }
}

@Composable
private fun LocalDevice(devices: Devices) {
    val context = LocalContext.current
    DeviceCard {
        Row(verticalAlignment = Alignment.CenterVertically) {
            Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(3.dp)) {
                Text("本机信息", style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
                Text(devices.name, style = MaterialTheme.typography.titleMedium, maxLines = 1, overflow = TextOverflow.Ellipsis)
            }
            IconButton({
                try {
                    val clipboard = context.getSystemService(ClipboardManager::class.java) ?: return@IconButton
                    clipboard.setPrimaryClip(ClipData.newPlainText("窗渡 PaneFerry · 本机指纹", devices.fingerprint))
                    if (Build.VERSION.SDK_INT < 33) Toast.makeText(context, "已复制本机指纹", Toast.LENGTH_SHORT).show()
                } catch (_: SecurityException) {
                    Toast.makeText(context, "无法访问本机剪贴板", Toast.LENGTH_SHORT).show()
                }
            }) { Icon(UiIcons.Copy, "复制本机指纹", tint = MaterialTheme.colorScheme.primary) }
        }
        Text(devices.fingerprint, fontFamily = FontFamily.Monospace,
            color = MaterialTheme.colorScheme.onSurfaceVariant, style = MaterialTheme.typography.bodySmall)
    }
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun PairedDevice(model: HomeModel, peer: Peer) {
    val colors = MaterialTheme.colorScheme
    DeviceCard {
        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(10.dp)) {
            Icon(UiIcons.Devices, null, tint = colors.primary)
            Column(Modifier.weight(1f)) {
                Text(peer.name, maxLines = 1, overflow = TextOverflow.Ellipsis, style = MaterialTheme.typography.titleMedium)
                Muted(peer.address)
            }
            Surface(shape = CircleShape, color = if (peer.connected) colors.online.copy(alpha = 0.12f) else colors.surfaceContainerHigh) {
                Row(Modifier.padding(9.dp, 4.dp), verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(5.dp)) {
                    StatusDot(peer.connected)
                    Text(if (peer.connected) "在线" else "未连接", style = MaterialTheme.typography.labelMedium)
                }
            }
        }
        HorizontalDivider(color = colors.outlineVariant)
        DisplayAutoAcceptSwitch(model, peer)
        FlowRow(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceBetween) {
            val padding = PaddingValues(horizontal = 5.dp)
            TextButton({ model.showTab(true, peer.id) }, contentPadding = padding) {
                ActionLabel(UiIcons.Workbench, "打开工作台")
            }
            TextButton({ model.error = null; model.edit = Edit.Address(peer) }, contentPadding = padding) {
                ActionLabel(UiIcons.Edit, "改地址")
            }
            TextButton({ model.error = null; model.edit = Edit.Revoke(peer) }, contentPadding = padding,
                colors = ButtonDefaults.textButtonColors(contentColor = colors.error)) {
                ActionLabel(UiIcons.Unpair, "撤销")
            }
        }
    }
}

@Composable
internal fun DisplayAutoAcceptSwitch(model: HomeModel, peer: Peer, showHint: Boolean = true) {
    val checked = peer.id in model.autoAcceptPeers
    Row(
        Modifier.fillMaxWidth().heightIn(min = 48.dp).toggleable(
            value = checked, enabled = !model.saving, role = Role.Switch,
            onValueChange = { model.setDisplayAutoAccept(peer, it) },
        ),
        verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        Column(Modifier.weight(1f)) {
            Text("自动接受扩展屏", style = MaterialTheme.typography.titleSmall)
            if (showHint) Muted("默认关闭。窗渡主界面在前台时，直接全屏显示这台电脑的扩展桌面。")
        }
        Switch(checked, onCheckedChange = null, enabled = !model.saving)
    }
}

@Composable
private fun DeviceCard(modifier: Modifier = Modifier, content: @Composable ColumnScope.() -> Unit) {
    val colors = MaterialTheme.colorScheme
    Surface(Modifier.fillMaxWidth(), color = colors.surfaceContainer,
        border = colors.cardBorder, shape = RoundedCornerShape(16.dp)) {
        Column(modifier.padding(14.dp, 12.dp), verticalArrangement = Arrangement.spacedBy(8.dp), content = content)
    }
}
