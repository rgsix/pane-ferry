package io.lanremoteapp.android

import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.*
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle

internal val AudioSource.statusLabel get() = when (phase) {
    AudioPhase.CONNECTING -> "连接中"
    AudioPhase.RECONNECTING -> "重连中"
    AudioPhase.PAUSED -> "已暂停"
    AudioPhase.PLAYING -> "收听中"
    else -> "不可用"
}

@Composable
internal fun ComputerAudioButton(peer: Peer, supported: Boolean, compact: Boolean = false) {
    if (!supported) return
    val audio = LocalContext.current.systemAudio
    val sources by audio.sources.collectAsStateWithLifecycle()
    val active = sources.firstOrNull { it.id == peer.id }
    val colors = MaterialTheme.colorScheme
    Surface(
        selected = active != null, shape = CircleShape,
        onClick = { if (active == null) audio.enable(peer.id, peer.name, supported) else audio.stop(peer.id) },
        color = if (active == null) colors.surfaceContainerHigh else colors.primary,
        contentColor = if (active == null) colors.onSurface else colors.onPrimary,
        modifier = Modifier.semantics {
            contentDescription = if (active == null) "接收${peer.name}的系统声音" else "${active.label}，停止"
        },
    ) {
        Row(Modifier.heightIn(min = 38.dp).padding(horizontal = 11.dp),
            verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(5.dp)) {
            Icon(if (active == null) UiIcons.VolumeOff else UiIcons.VolumeUp, null, Modifier.size(19.dp))
            if (!compact) Text(active?.statusLabel ?: "电脑声音", maxLines = 1, style = MaterialTheme.typography.labelLarge)
        }
    }
}

/** Remains visible even when the selected computer, screen or network state changes. */
@Composable
internal fun AudioBanners(modifier: Modifier = Modifier, exceptPeer: String? = null) {
    val audio = LocalContext.current.systemAudio
    val sources by audio.sources.collectAsStateWithLifecycle()
    val visible = sources.filterNot { it.id == exceptPeer }
    if (visible.isEmpty()) return
    Column(modifier.widthIn(max = 760.dp).heightIn(max = 112.dp).verticalScroll(rememberScrollState()),
        verticalArrangement = Arrangement.spacedBy(4.dp)) {
        visible.forEach { source ->
            Surface(shape = CircleShape, color = PaneDark.surfaceContainer, contentColor = PaneDark.onSurface,
                border = FloatingBorder, shadowElevation = 3.dp) {
                Row(Modifier.fillMaxWidth().padding(start = 14.dp, end = 6.dp),
                    verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(9.dp)) {
                    Icon(UiIcons.VolumeUp, null, Modifier.size(20.dp), tint = PaneDark.primary)
                    Text(source.name, Modifier.weight(1f), style = MaterialTheme.typography.titleSmall,
                        maxLines = 1, overflow = TextOverflow.Ellipsis)
                    Text(source.statusLabel, color = if (source.phase == AudioPhase.PLAYING) PaneDark.online else PaneDark.warning,
                        style = MaterialTheme.typography.labelMedium)
                    TextButton({ audio.stop(source.id) },
                        modifier = Modifier.semantics { contentDescription = "停止接收${source.name}的系统声音" },
                        colors = ButtonDefaults.textButtonColors(contentColor = PaneDark.primary),
                        contentPadding = PaddingValues(horizontal = 10.dp)) { Text("停止") }
                }
            }
        }
    }
}
