package io.lanremoteapp.android

import android.content.Context
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.snap
import androidx.compose.animation.core.tween
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.detectDragGestures
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.systemGestureExclusion
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.Layout
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.semantics.CustomAccessibilityAction
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.customActions
import androidx.compose.ui.semantics.semantics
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

    // Store animated position in normalized [0..1] dock coordinates and measure+clamp inside
    // a single Layout pass so the button can never clip off-screen on rotation, IME or resize.
    var drag by remember { mutableStateOf<Offset?>(null) }
    val boundsRef = remember { arrayOf(HandleBounds(0, 0, 0, 0)) }
    val targetX = drag?.let { d ->
        val maxX = boundsRef[0].maxX
        if (maxX > 0f) (d.x / maxX).coerceIn(0f, 1f) else if (dock.left) 0f else 1f
    } ?: if (dock.left) 0f else 1f
    val targetY = drag?.let { d ->
        val maxY = boundsRef[0].maxY
        if (maxY > 0f) (d.y / maxY).coerceIn(0f, 1f) else dock.fraction
    } ?: dock.fraction
    val edgeX by animateFloatAsState(targetX, if (drag == null) tween(200) else snap(), label = "手柄贴边X")
    val edgeY by animateFloatAsState(targetY, if (drag == null) tween(200) else snap(), label = "手柄贴边Y")
    val compactIconOnly = !zoomed && audio == null && state.isolationBadge == null

    Layout(
        modifier = Modifier.fillMaxSize().safeDrawingPadding().padding(10.dp),
        content = {
            Surface(
                modifier = Modifier.systemGestureExclusion().pointerInput(Unit) {
                    detectDragGestures(
                        onDragStart = {
                            val b = boundsRef[0]
                            drag = Offset(b.x(dock), b.y(dock))
                        },
                        onDragCancel = { drag = null },
                        onDragEnd = {
                            val b = boundsRef[0]
                            drag?.let { save(b.snap(it.x, it.y, dock)) }
                            drag = null
                        },
                    ) { change, delta ->
                        change.consume()
                        val b = boundsRef[0]
                        val point = (drag ?: Offset(b.x(dock), b.y(dock))) + delta
                        drag = Offset(point.x.coerceIn(0f, b.maxX), point.y.coerceIn(0f, b.maxY))
                    }
                },
                shape = CircleShape, border = FloatingBorder, contentColor = PaneDark.onSurface,
                color = if (drag == null) FloatingNavy.copy(alpha = 0.82f) else FloatingNavy,
                shadowElevation = 4.dp,
            ) {
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Box(
                        Modifier.clickable(role = Role.Button, onClickLabel = "打开操控面板", onClick = open)
                            .semantics {
                                contentDescription = "打开操控面板"
                                customActions = listOf(CustomAccessibilityAction(if (dock.left) "移到右边" else "移到左边") {
                                    save(dock.copy(left = !dock.left))
                                    true
                                })
                            }
                            .then(
                                if (compactIconOnly) Modifier.size(48.dp)
                                else Modifier.heightIn(min = 48.dp).padding(horizontal = 12.dp)
                            ),
                        contentAlignment = Alignment.Center,
                    ) {
                        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                            Box(Modifier.size(26.dp), contentAlignment = Alignment.Center) {
                                Icon(UiIcons.Tune, null, Modifier.size(21.dp), tint = PaneDark.onSurface)
                                Box(Modifier.align(Alignment.TopEnd)) {
                                    StatusDot(state.connected, pending = !state.canInput)
                                }
                            }
                            state.isolationBadge?.let { Icon(UiIcons.Layers, it, Modifier.size(16.dp), tint = PaneDark.primary) }
                            if (audio != null) Icon(UiIcons.VolumeUp, audio.label, Modifier.size(16.dp),
                                tint = if (audio.phase == AudioPhase.PLAYING) PaneDark.primary else PaneDark.warning)
                        }
                    }
                    if (zoomed) ZoomReset(resetZoom)
                }
            }
        },
    ) { measurables, constraints ->
        val child = measurables.single().measure(constraints.copy(minWidth = 0, minHeight = 0))
        val bounds = HandleBounds(constraints.maxWidth, constraints.maxHeight, child.width, child.height)
        boundsRef[0] = bounds
        val currentDrag = drag
        val x = if (currentDrag != null) currentDrag.x.roundToInt().coerceIn(0, bounds.maxX.roundToInt())
            else (edgeX * bounds.maxX).roundToInt().coerceIn(0, bounds.maxX.roundToInt())
        val y = if (currentDrag != null) currentDrag.y.roundToInt().coerceIn(0, bounds.maxY.roundToInt())
            else (edgeY * bounds.maxY).roundToInt().coerceIn(0, bounds.maxY.roundToInt())
        layout(constraints.maxWidth, constraints.maxHeight) {
            child.placeRelative(x, y)
        }
    }
}

@Composable
internal fun ZoomReset(reset: () -> Unit) {
    FilledTonalButton(reset, Modifier.width(52.dp).padding(end = 4.dp).semantics { contentDescription = "复位缩放" },
        contentPadding = PaddingValues(0.dp)) { Text("1×") }
}
