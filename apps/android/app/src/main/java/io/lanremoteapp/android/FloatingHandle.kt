package io.lanremoteapp.android

import android.content.Context
import androidx.compose.animation.core.animateOffsetAsState
import androidx.compose.animation.core.snap
import androidx.compose.animation.core.tween
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.detectDragGestures
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.systemGestureExclusion
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.AbsoluteAlignment
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.rotate
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.semantics.CustomAccessibilityAction
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.customActions
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.IntSize
import androidx.compose.ui.unit.dp
import androidx.core.content.edit
import kotlin.math.roundToInt

@Composable
internal fun FloatingHandle(
    state: RemoteState,
    audio: AudioSource?,
    zoomed: Boolean,
    open: () -> Unit,
    resetZoom: () -> Unit,
) {
    val context = LocalContext.current
    val prefs = remember(context) { context.getSharedPreferences("controls", Context.MODE_PRIVATE) }
    var dock by remember {
        mutableStateOf(HandleDock.restore(prefs.getString("dockSide", null), prefs.getFloat("dockY", 0.35f)))
    }
    fun save(next: HandleDock) {
        dock = next
        prefs.edit {
            putString("dockSide", next.side)
            putFloat("dockY", next.fraction)
        }
    }

    // Only the pill handles touches. Empty space still belongs to RemoteInputView.
    BoxWithConstraints(Modifier.fillMaxSize().safeDrawingPadding().padding(8.dp),
        contentAlignment = AbsoluteAlignment.TopLeft) {
        var size by remember { mutableStateOf(IntSize.Zero) }
        val bounds = remember(constraints, size) {
            HandleBounds(constraints.maxWidth, constraints.maxHeight, size.width, size.height)
        }
        var drag by remember(bounds) { mutableStateOf<Offset?>(null) }
        val target = drag ?: Offset(bounds.x(dock), bounds.y(dock))
        // Re-anchor immediately on rotation, cutout, IME or pill size changes.
        val position = key(bounds) {
            animateOffsetAsState(target, if (drag == null) tween(200) else snap(), label = "手柄贴边")
        }
        Surface(
            modifier = Modifier.absoluteOffset {
                val offset = drag ?: position.value
                IntOffset(offset.x.roundToInt(), offset.y.roundToInt())
            }.onSizeChanged { size = it }.systemGestureExclusion().pointerInput(bounds) {
                detectDragGestures(
                    onDragStart = { drag = position.value },
                    onDragCancel = { drag = null },
                    onDragEnd = {
                        drag?.let { save(bounds.snap(it.x, it.y, dock)) }
                        drag = null
                    },
                ) { change, delta ->
                    change.consume()
                    val point = (drag ?: position.value) + delta
                    drag = Offset(point.x.coerceIn(0f, bounds.maxX), point.y.coerceIn(0f, bounds.maxY))
                }
            },
            shape = CircleShape, border = FloatingBorder, contentColor = PaneDark.onSurface,
            color = if (drag == null) FloatingNavy.copy(alpha = 0.78f) else FloatingNavy,
        ) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                Row(Modifier.clickable(role = Role.Button, onClickLabel = "打开操控面板", onClick = open)
                    .semantics {
                        customActions = listOf(CustomAccessibilityAction(if (dock.left) "移到右边" else "移到左边") {
                            save(dock.copy(left = !dock.left))
                            true
                        })
                    }.heightIn(min = 48.dp).padding(start = 10.dp, end = 14.dp),
                    verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                    Icon(UiIcons.DragHandle, "拖动手柄", Modifier.size(15.dp).rotate(90f), tint = PaneDark.onSurfaceVariant)
                    StatusDot(state.connected, pending = !state.canInput)
                    Text("操控", style = MaterialTheme.typography.labelLarge)
                    state.isolationBadge?.let { Icon(UiIcons.Layers, it, Modifier.size(16.dp), tint = PaneDark.primary) }
                    if (audio != null) Icon(UiIcons.VolumeUp, audio.label, Modifier.size(16.dp),
                        tint = if (audio.phase == AudioPhase.PLAYING) PaneDark.primary else PaneDark.warning)
                }
                if (zoomed) ZoomReset(resetZoom)
            }
        }
    }
}

@Composable
internal fun ZoomReset(reset: () -> Unit) {
    FilledTonalButton(reset, Modifier.width(52.dp).padding(end = 4.dp).semantics { contentDescription = "复位缩放" },
        contentPadding = PaddingValues(0.dp)) { Text("1×") }
}
