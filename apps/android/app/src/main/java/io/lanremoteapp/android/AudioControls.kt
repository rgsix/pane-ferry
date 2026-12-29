package io.lanremoteapp.android

import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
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

@Composable
internal fun ComputerAudioButton(peer: Peer, supported: Boolean) {
    if (!supported) return
    val audio = LocalContext.current.systemAudio
    val sources by audio.sources.collectAsStateWithLifecycle()
    val active = sources.firstOrNull { it.id == peer.id }
    val label = when (active?.phase) {
        null -> "电脑声音"
        AudioPhase.CONNECTING -> "声音连接中 · 停止"
        AudioPhase.RECONNECTING -> "声音重连中 · 停止"
        AudioPhase.PAUSED -> "声音暂停中 · 停止"
        else -> "电脑声音 · 停止"
    }
    FilterChip(
        selected = active != null,
        onClick = {
            if (active != null) audio.stop(peer.id) else audio.enable(peer.id, peer.name, supported)
        },
        label = { Text(label, maxLines = 1) },
        modifier = Modifier.semantics {
            contentDescription = if (active == null) "接收${peer.name}的系统声音" else "${active.label}，停止"
        },
    )
}

/** Remains visible even when the selected computer, screen or network state changes. */
@Composable
internal fun AudioBanners(modifier: Modifier = Modifier, exceptPeer: String? = null) {
    val audio = LocalContext.current.systemAudio
    val sources by audio.sources.collectAsStateWithLifecycle()
    val visible = sources.filterNot { it.id == exceptPeer }
    if (visible.isEmpty()) return
    Column(modifier.widthIn(max = 760.dp).heightIn(max = 124.dp).verticalScroll(rememberScrollState()),
        verticalArrangement = Arrangement.spacedBy(4.dp)) {
        visible.forEach { source ->
            Surface(shape = RoundedCornerShape(14.dp), color = MaterialTheme.colorScheme.primary) {
                Row(Modifier.fillMaxWidth().padding(start = 14.dp, end = 6.dp),
                    verticalAlignment = Alignment.CenterVertically) {
                    Text(source.label, Modifier.weight(1f), style = MaterialTheme.typography.titleSmall,
                        maxLines = 2, overflow = TextOverflow.Ellipsis)
                    FilledTonalButton({ audio.stop(source.id) },
                        modifier = Modifier.semantics { contentDescription = "停止接收${source.name}的系统声音" },
                        contentPadding = PaddingValues(horizontal = 16.dp)) { Text("停止") }
                }
            }
        }
    }
}
