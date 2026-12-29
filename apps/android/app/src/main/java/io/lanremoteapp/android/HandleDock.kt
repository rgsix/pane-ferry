package io.lanremoteapp.android

/** Persist a fraction of the available travel, never a screen coordinate. */
internal data class HandleDock(val left: Boolean = false, val fraction: Float = 0.35f) {
    val side get() = if (left) "left" else "right"

    companion object {
        fun restore(side: String?, fraction: Float) = HandleDock(side == "left", clamp(fraction))

        fun clamp(fraction: Float) = if (fraction.isFinite()) fraction.coerceIn(0.15f, 0.85f) else 0.35f
    }
}

/** The caller already excluded safe drawing insets and the outside margin. */
internal class HandleBounds(width: Int, height: Int, pillWidth: Int, pillHeight: Int) {
    val maxX = (width - pillWidth).coerceAtLeast(0).toFloat()
    val maxY = (height - pillHeight).coerceAtLeast(0).toFloat()

    fun x(dock: HandleDock) = if (dock.left) 0f else maxX
    fun y(dock: HandleDock) = maxY * dock.fraction

    fun snap(x: Float, y: Float, previous: HandleDock): HandleDock {
        // Comparing the two possible left offsets accounts for the full pill width.
        val left = if (maxX > 0f && x.isFinite()) x < maxX / 2 else previous.left
        val fraction = if (maxY > 0f && y.isFinite()) y / maxY else previous.fraction
        return HandleDock(left, HandleDock.clamp(fraction))
    }
}
