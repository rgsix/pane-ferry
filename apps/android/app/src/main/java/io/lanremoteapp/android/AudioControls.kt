package io.lanremoteapp.android

import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.*
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle

internal val AudioSource.statusLabel get() = when (phase) {
    AudioPhase.CONNECTING -> "连接中"
    AudioPhase.RECONNECTING -> "重连中"
    AudioPhase.PAUSED -> "已暂停"
    AudioPhase.PLAYING -> if (mode == AudioMode.TAKEOVER) "接管中 · 电脑静音" else "收听中"
    else -> "不可用"
}

@Composable
internal fun ComputerAudioButton(
    peer: Peer,
    supported: Boolean,
    takeoverSupported: Boolean,
    defaultMode: AudioMode = AudioMode.LISTEN,
    compact: Boolean = false,
) {
    val audio = LocalContext.current.systemAudio
    val sources by audio.sources.collectAsStateWithLifecycle()
    val active = sources.firstOrNull { it.id == peer.id }
    if (!supported && active == null) return
    val colors = MaterialTheme.colorScheme
    Surface(
        selected = active != null, shape = CircleShape,
        onClick = {
            if (active == null) audio.enable(peer.id, peer.name, supported, takeoverSupported, defaultMode)
            else audio.stop(peer.id)
        },
        color = if (active == null) colors.surfaceContainerHigh else colors.primary,
        contentColor = if (active == null) colors.onSurface else colors.onPrimary,
        modifier = Modifier.semantics {
            contentDescription = if (active == null) "接收${peer.name}的系统声音" else "${active.label}，停止"
        },
    ) {
        Row(Modifier.heightIn(min = 38.dp).padding(horizontal = 11.dp),
            verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(5.dp)) {
            Icon(if (active == null) UiIcons.VolumeOff else UiIcons.VolumeUp, null, Modifier.size(19.dp))
            if (!compact || active != null) {
                val label = active?.statusLabel ?: "电脑声音"
                Text(if (compact) label.substringBefore(" · ") else label, maxLines = 1,
                    style = MaterialTheme.typography.labelLarge)
            }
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
            Surface(shape = RoundedCornerShape(18.dp), color = PaneDark.surfaceContainer, contentColor = PaneDark.onSurface,
                border = FloatingBorder, shadowElevation = 3.dp) {
                BoxWithConstraints(Modifier.fillMaxWidth()) {
                    val wide = maxWidth >= 420.dp
                    val takeover = source.mode == AudioMode.TAKEOVER
                    Row(Modifier.fillMaxWidth().padding(start = 12.dp, end = 4.dp),
                        verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(5.dp)) {
                        if (wide) Icon(UiIcons.VolumeUp, null, Modifier.size(20.dp), tint = PaneDark.primary)
                        Column(Modifier.weight(1f).padding(vertical = 2.dp)) {
                            Text(source.label, style = MaterialTheme.typography.titleSmall,
                                maxLines = 1, overflow = TextOverflow.Ellipsis)
                            val detail = source.notice ?: when {
                                takeover -> "电脑已静音 · 仅本设备播放"
                                source.phase == AudioPhase.PLAYING -> "双端同步播放"
                                else -> source.statusLabel
                            }
                            Text(detail, Modifier.semantics { liveRegion = LiveRegionMode.Polite },
                                color = if (source.notice != null) PaneDark.warning else PaneDark.onSurfaceVariant,
                                style = MaterialTheme.typography.labelSmall, maxLines = 2, overflow = TextOverflow.Ellipsis)
                        }
                        if (source.canSwitch) {
                            val next = if (takeover) AudioMode.LISTEN else AudioMode.TAKEOVER
                            FilledTonalButton({ audio.setMode(source.id, next) },
                                modifier = Modifier.semantics {
                                    contentDescription = if (takeover) "恢复${source.name}外放" else "接管并静音${source.name}"
                                },
                                colors = ButtonDefaults.filledTonalButtonColors(
                                    containerColor = PaneDark.primaryContainer, contentColor = PaneDark.primary),
                                contentPadding = PaddingValues(horizontal = 10.dp)) {
                                Text(if (takeover) "恢复外放" else if (wide) "接管（静音电脑）" else "接管")
                            }
                        }
                        TextButton({ audio.stop(source.id) },
                            modifier = Modifier.semantics { contentDescription = "停止接收${source.name}的系统声音" },
                            colors = ButtonDefaults.textButtonColors(contentColor = PaneDark.primary),
                            contentPadding = PaddingValues(horizontal = 6.dp)) { Text("停止") }
                    }
                }
            }
        }
    }
}
