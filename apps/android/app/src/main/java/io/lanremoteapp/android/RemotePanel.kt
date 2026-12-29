package io.lanremoteapp.android

import android.view.KeyEvent
import androidx.activity.compose.BackHandler
import androidx.compose.animation.core.Animatable
import androidx.compose.animation.core.tween
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.relocation.BringIntoViewRequester
import androidx.compose.foundation.relocation.bringIntoViewRequester
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.rotate
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.input.pointer.PointerEventPass
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.semantics.paneTitle
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp

internal enum class ControlGroup { Gestures, Layout, Windows, Keys }

// The modal scrim owns input while expanded. Recognize the same three-finger
// shortcut over the sheet without forwarding touches to the remote window.
private fun Modifier.dismissWithThreeFingers(dismiss: () -> Unit) = pointerInput(Unit) {
    awaitEachGesture {
        val down = awaitFirstDown(requireUnconsumed = false, pass = PointerEventPass.Initial)
        var peak = 1
        var tap = true
        do {
            val event = awaitPointerEvent(PointerEventPass.Initial)
            peak = maxOf(peak, event.changes.count { it.pressed })
            if (event.changes.any { it.uptimeMillis - down.uptimeMillis > viewConfiguration.longPressTimeoutMillis ||
                    (it.id == down.id && (it.position - down.position).getDistance() > viewConfiguration.touchSlop) }) {
                tap = false
            }
            if (peak >= 3) event.changes.forEach { it.consume() }
        } while (event.changes.any { it.pressed })
        if (tap && peak == 3) dismiss()
    }
}

@Composable
internal fun ControlSheet(
    state: RemoteState,
    zoomed: Boolean,
    resetZoom: () -> Unit,
    dismiss: () -> Unit,
    activate: () -> Unit,
    disconnect: () -> Unit,
    content: @Composable ColumnScope.() -> Unit,
) {
    BackHandler(onBack = dismiss)
    val reveal = remember { Animatable(0f) }
    LaunchedEffect(Unit) { reveal.animateTo(1f, tween(180)) }
    Box(Modifier.fillMaxSize().dismissWithThreeFingers(dismiss)) {
        Box(Modifier.matchParentSize().background(Color.Black.copy(alpha = 0.42f)).clickable(
            interactionSource = remember { MutableInteractionSource() }, indication = null,
            onClickLabel = "收起操控面板", onClick = dismiss,
        ))
        BoxWithConstraints(Modifier.fillMaxSize().navigationBarsPadding().imePadding().safeDrawingPadding()
            .padding(horizontal = 10.dp, vertical = 8.dp), contentAlignment = Alignment.BottomCenter) {
            Surface(
                modifier = Modifier.widthIn(max = 560.dp).fillMaxWidth().heightIn(max = maxHeight * 0.93f)
                    .semantics { paneTitle = "操控面板" }
                    .graphicsLayer { translationY = (1f - reveal.value) * size.height; alpha = reveal.value },
                color = FloatingNavy, contentColor = PaneDark.onSurface, border = FloatingBorder,
                shape = RoundedCornerShape(24.dp),
            ) {
                Column(Modifier.verticalScroll(rememberScrollState()).padding(14.dp, 12.dp),
                    verticalArrangement = Arrangement.spacedBy(10.dp)) {
                    Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(7.dp)) {
                        StatusDot(state.connected, pending = !state.connected)
                        Text(state.current?.title ?: "远程窗口", Modifier.weight(1f), maxLines = 1,
                            overflow = TextOverflow.Ellipsis, style = MaterialTheme.typography.titleMedium)
                        state.isolationBadge?.let { IsolationBadge(it) }
                        if (zoomed) ZoomReset(resetZoom)
                        IconButton(dismiss) { Icon(UiIcons.Close, "收起操控面板") }
                    }
                    if (state.showActivation) {
                        Surface(shape = RoundedCornerShape(14.dp), color = PaneDark.surfaceContainerHigh) {
                            Row(Modifier.fillMaxWidth().padding(start = 12.dp, end = 6.dp, top = 5.dp, bottom = 5.dp),
                                verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                                Text("菜单、输入法或复制无响应时，可临时切到电脑前台。",
                                    Modifier.weight(1f), style = MaterialTheme.typography.bodySmall)
                                FilledTonalButton(activate, enabled = state.canInput,
                                    colors = ButtonDefaults.filledTonalButtonColors(
                                        containerColor = PaneDark.primaryContainer, contentColor = PaneDark.primary),
                                    contentPadding = PaddingValues(horizontal = 12.dp)) {
                                    ActionLabel(UiIcons.Bolt, "临时激活")
                                }
                            }
                        }
                    }
                    content()
                    HorizontalDivider(color = PaneDark.outlineVariant)
                    Button(disconnect, Modifier.fillMaxWidth().heightIn(min = 48.dp),
                        colors = ButtonDefaults.buttonColors(
                            containerColor = PaneDark.danger.copy(alpha = 0.11f), contentColor = PaneDark.danger),
                        shape = RoundedCornerShape(14.dp), contentPadding = PaddingValues(8.dp)) {
                        ActionLabel(UiIcons.Power, "断开连接（保留电脑端应用）")
                    }
                }
            }
        }
    }
}

@Composable
internal fun RowScope.ControlTile(
    icon: ImageVector,
    label: String,
    subtitle: String? = null,
    active: Boolean = false,
    enabled: Boolean = true,
    action: () -> Unit,
) {
    Surface(
        onClick = action, enabled = enabled, modifier = Modifier.weight(1f), shape = RoundedCornerShape(14.dp),
        color = if (active) PaneDark.primaryContainer else PaneDark.surfaceContainerHigh,
        contentColor = when {
            !enabled -> PaneDark.onSurface.copy(alpha = 0.38f)
            active -> PaneDark.primary
            else -> PaneDark.onSurface
        },
    ) {
        Column(Modifier.heightIn(min = 78.dp).padding(4.dp, 8.dp),
            horizontalAlignment = Alignment.CenterHorizontally, verticalArrangement = Arrangement.Center) {
            Icon(icon, null, Modifier.size(22.dp))
            Spacer(Modifier.height(4.dp))
            Text(label, style = MaterialTheme.typography.labelLarge, maxLines = 1, overflow = TextOverflow.Ellipsis)
            if (subtitle != null) Text(subtitle, style = MaterialTheme.typography.labelSmall,
                color = if (active) PaneDark.onPrimaryContainer else PaneDark.onSurfaceVariant,
                maxLines = 1, overflow = TextOverflow.Ellipsis)
        }
    }
}

@Composable
internal fun AudioModeOptions(source: AudioSource, select: (AudioMode) -> Unit) {
    if (source.canSwitch) {
        ChoiceStrip(AudioMode.entries, source.mode, {
            if (it == AudioMode.LISTEN) "收听 · 双端放" else "接管 · 电脑静音"
        }, select)
    }
    source.notice?.let { Text(it, style = MaterialTheme.typography.bodySmall, color = PaneDark.warning) }
}

@Composable
internal fun ExpandedGroup(group: ControlGroup, content: @Composable ColumnScope.() -> Unit) {
    val requester = remember { BringIntoViewRequester() }
    // Reveal expanded controls on short screens and above an open keyboard.
    LaunchedEffect(group) {
        withFrameNanos { }
        requester.bringIntoView()
    }
    Column(Modifier.fillMaxWidth().bringIntoViewRequester(requester),
        verticalArrangement = Arrangement.spacedBy(8.dp), content = content)
}

@Composable
internal fun GestureOptions(mode: GestureMode, select: (GestureMode) -> Unit, rate: Float, setRate: (Float) -> Unit) {
    ChoiceStrip(GestureMode.entries, mode, { it.title }, select)
    if (mode == GestureMode.TRACKPAD) {
        val speeds = listOf(0.5f, 0.75f, 1f, 1.5f, 2f, 2.5f)
        Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(12.dp)) {
            Text("灵敏度", style = MaterialTheme.typography.labelLarge)
            Slider(
                value = speeds.indexOf(rate).toFloat(), valueRange = 0f..speeds.lastIndex.toFloat(),
                steps = speeds.size - 2, modifier = Modifier.weight(1f),
                onValueChange = { setRate(speeds[kotlin.math.round(it).toInt()]) },
            )
            Text("${rate}×", style = MaterialTheme.typography.labelMedium, color = PaneDark.primary)
        }
    }
}

internal fun AdaptiveWindows.description(id: Long) = when {
    !enabledFor(id) -> "原尺寸"
    states[id] == AdaptiveStatus.PAUSED -> "已暂停"
    states[id] == AdaptiveStatus.FULLSCREEN -> "原生全屏"
    else -> "自适应 · ${preset.percent}%"
}

@Composable
internal fun LayoutOptions(layout: AdaptiveWindows, id: Long, ready: Boolean, change: (AdaptiveAction) -> Unit) {
    ChoiceStrip(listOf(false, true), layout.enabledFor(id), { if (it) "手机自适应" else "原尺寸" },
        { change(if (it) AdaptiveAction.Enable else AdaptiveAction.Restore) }, enabled = ready)
    when {
        layout.canResize(id) -> {
            Text("视野密度 · ${layout.preset.percent}%", style = MaterialTheme.typography.labelMedium,
                color = PaneDark.onSurfaceVariant)
            ChoiceStrip(FieldDensity.entries, layout.preset, {
                when (it) {
                    FieldDensity.COMPACT -> "视野大"
                    FieldDensity.STANDARD -> "适中"
                    FieldDensity.LARGE -> "清晰"
                }
            }, { change(AdaptiveAction.Density(it)) }, enabled = ready)
        }
        layout.states[id] == AdaptiveStatus.PAUSED -> {
            FilledTonalButton({ change(AdaptiveAction.Refit) }, Modifier.fillMaxWidth(), enabled = ready) {
                ActionLabel(UiIcons.Refresh, "重新适配")
            }
        }
        layout.states[id] == AdaptiveStatus.FULLSCREEN -> Muted("原生全屏窗口保持原样显示。")
    }
}

@Composable
internal fun WindowOptions(state: RemoteState, select: (Long) -> Unit) {
    Column(Modifier.fillMaxWidth().heightIn(max = 200.dp).verticalScroll(rememberScrollState())) {
        state.windows.forEach { window ->
            Surface({ select(window.id) }, shape = RoundedCornerShape(12.dp),
                color = if (window.id == state.selected) PaneDark.primaryContainer else Color.Transparent) {
                Row(Modifier.fillMaxWidth().heightIn(min = 48.dp).padding(horizontal = 12.dp),
                    verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                    Icon(UiIcons.Windows, null, Modifier.size(18.dp))
                    Text(window.title, Modifier.weight(1f), maxLines = 1, overflow = TextOverflow.Ellipsis)
                    if (!window.visible) Text("恢复", color = PaneDark.primary, style = MaterialTheme.typography.labelMedium)
                    else if (state.selected == window.id) Icon(UiIcons.Check, "当前窗口", tint = PaneDark.primary)
                }
            }
        }
    }
}

@Composable
internal fun KeyboardShortcuts(controls: RemoteInputView, enabled: Boolean) {
    Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(6.dp)) {
        modifiers.forEach { (name, code) ->
            val active = code in controls.sticky
            Surface(selected = active, onClick = { controls.toggle(code) }, enabled = enabled,
                modifier = Modifier.weight(1f), shape = RoundedCornerShape(10.dp),
                color = if (active) PaneDark.primary else PaneDark.surfaceContainerHigh,
                contentColor = if (active) PaneDark.onPrimary else PaneDark.onSurface) {
                Box(Modifier.heightIn(min = 42.dp), contentAlignment = Alignment.Center) {
                    Text(if (code == KeyEvent.KEYCODE_META_LEFT) "Cmd" else name, style = MaterialTheme.typography.labelLarge)
                }
            }
        }
    }
    val directions = mapOf(
        KeyEvent.KEYCODE_DPAD_LEFT to 180f, KeyEvent.KEYCODE_DPAD_UP to -90f,
        KeyEvent.KEYCODE_DPAD_DOWN to 90f, KeyEvent.KEYCODE_DPAD_RIGHT to 0f,
    )
    val (arrows, keys) = shortcuts.partition { it.second in directions }
    for (row in listOf(keys, arrows)) {
        Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(5.dp)) {
            row.forEach { (name, code) ->
                FilledTonalButton({ controls.tap(code) }, Modifier.weight(1f), enabled = enabled,
                    contentPadding = PaddingValues(0.dp), shape = RoundedCornerShape(10.dp)) {
                    val rotation = directions[code]
                    if (rotation != null) Icon(UiIcons.Arrow, name, Modifier.size(18.dp).rotate(rotation))
                    else Text(name, style = MaterialTheme.typography.labelMedium, maxLines = 1)
                }
            }
        }
    }
}
