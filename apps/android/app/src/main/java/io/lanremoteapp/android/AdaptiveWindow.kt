package io.lanremoteapp.android

import org.json.JSONObject

internal enum class FieldDensity(val percent: Int, val label: String) {
    COMPACT(85, "紧凑"), STANDARD(100, "标准"), LARGE(125, "大字");

    companion object {
        fun from(percent: Int) = entries.firstOrNull { it.percent == percent } ?: STANDARD
    }
}

// Measure outside imePadding. Also tolerate a temporary root resize on older adjustResize devices.
// A width change (rotation, folding, split screen) starts a new measurement even with the IME open.
internal fun stableHost(previous: Dimensions?, available: Dimensions, imeVisible: Boolean): Dimensions? = when {
    available.width <= 1 || available.height <= 1 -> previous
    imeVisible && previous?.width == available.width && previous.height > available.height -> previous
    else -> available
}

internal data class AdaptiveViewport(val host: Dimensions, val density: Float) {
    fun target(preset: FieldDensity): Dimensions {
        // At 100% use two remote pixels per Android dp. Scale both axes together, giving
        // the encoder limits priority over the 480 px minimum on extremely narrow displays.
        val dpiScale = density.takeIf { it.isFinite() && it > 0f } ?: 1f
        val scale = maxOf(200.0 / (dpiScale.toDouble() * preset.percent), 480.0 / minOf(host.width, host.height))
        val size = host.constrained(scale)
        return Dimensions(maxOf(2, size.width and -2), maxOf(2, size.height and -2))
    }
}

internal enum class AdaptiveStatus(val wire: String) {
    ACTIVE("active"), RESTORED("restored"), PAUSED("paused_local"), FULLSCREEN("unsupported_fullscreen")
}

internal sealed interface AdaptiveAction {
    data object Follow : AdaptiveAction
    data object Enable : AdaptiveAction
    data object Restore : AdaptiveAction
    data object Refit : AdaptiveAction
    data class Density(val preset: FieldDensity) : AdaptiveAction
}

internal data class AdaptiveChange(val next: AdaptiveWindows, val command: JSONObject)

/** One layout preference for the session. Local takeover and fullscreen belong to individual windows. */
internal data class AdaptiveWindows(
    val enabled: Boolean = false,
    val preset: FieldDensity = FieldDensity.STANDARD,
    private val appSession: Boolean = false,
    val supported: Boolean = false,
    val states: Map<Long, AdaptiveStatus> = emptyMap(),
    private val requested: Map<Long, Dimensions> = emptyMap(),
) {
    fun disconnected() = copy(appSession = false, supported = false, requested = emptyMap(),
        states = states.filterValues { it == AdaptiveStatus.PAUSED || it == AdaptiveStatus.FULLSCREEN })

    fun snapshot(data: JSONObject, appLaunch: Boolean): AdaptiveWindows {
        val windows = data.objects("windows") { it }
        val app = appLaunch && data.optString("mode", "app") == "app" && windows.none { window ->
            listOf("role", "surface_type").any { window.optString(it) in listOf("desktop", "session") }
        }
        val ids = windows.map { it.getLong("window_id") }.toSet()
        val reset = disconnected()
        return reset.copy(appSession = app, states = reset.states.filterKeys { it in ids })
    }

    fun connected(data: JSONObject) = copy(supported = appSession && data.opt("adaptive_window") == true)

    fun forget(id: Long) = copy(states = states - id, requested = requested - id)

    fun event(id: Long, value: String): AdaptiveWindows {
        if (!supported || !enabled) return this
        val status = AdaptiveStatus.entries.firstOrNull { it.wire == value } ?: return this
        return copy(states = states + (id to status),
            requested = if (status == AdaptiveStatus.RESTORED) requested - id else requested)
    }

    fun enabledFor(id: Long) = supported && enabled && states[id] != AdaptiveStatus.RESTORED

    fun canResize(id: Long, force: Boolean = false) = enabledFor(id) && when (states[id]) {
        AdaptiveStatus.FULLSCREEN -> false
        AdaptiveStatus.PAUSED -> force
        else -> !force
    }

    fun plan(id: Long, viewport: AdaptiveViewport, action: AdaptiveAction): AdaptiveChange? {
        if (!supported) return null
        if (action == AdaptiveAction.Restore) {
            // The layout switch applies to every child visited in this session, including hidden ones.
            return AdaptiveChange(copy(enabled = false, states = emptyMap(), requested = emptyMap()), op("restore_window"))
        }
        val next = when (action) {
            AdaptiveAction.Enable -> if (enabledFor(id)) return null else copy(enabled = true, states = states - id)
            is AdaptiveAction.Density -> copy(preset = action.preset)
            else -> this
        }
        val force = action == AdaptiveAction.Refit
        if (!next.canResize(id, force)) return null
        val size = viewport.target(next.preset)
        if (action == AdaptiveAction.Follow && requested[id] == size) return null
        val command = op("resize").put("window_id", id).put("adaptive", true)
            .put("width", size.width).put("height", size.height)
        if (force) command.put("force", true)
        return AdaptiveChange(next.copy(requested = requested + (id to size)), command)
    }
}
