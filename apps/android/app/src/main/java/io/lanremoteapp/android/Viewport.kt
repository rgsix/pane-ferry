package io.lanremoteapp.android

import kotlin.math.floor
import kotlin.math.min
import kotlin.math.roundToInt
import kotlin.math.sqrt

internal data class Pixel(val x: Float, val y: Float)
internal data class ZoomState(val zoom: Float = 1f, val panX: Float = 0f, val panY: Float = 0f)

internal data class Dimensions(val width: Int, val height: Int) {
    val encodedWidth get() = width + width % 2
    val encodedHeight get() = height + height % 2

    fun constrained(requestedScale: Double = 1.0): Dimensions {
        val scale = minOf(requestedScale, 4096.0 / maxOf(width, height), sqrt(8_000_000.0 / width / height))
        // Restore exact integer boundaries lost to division/multiplication round-off.
        fun side(value: Int) = Math.nextUp(value * scale).toInt().coerceAtLeast(1)
        return Dimensions(side(width), side(height))
    }

    fun clamp(point: Pixel) = Pixel(point.x.coerceIn(0f, width - 1f), point.y.coerceIn(0f, height - 1f))

    fun move(from: Pixel, dx: Float, dy: Float, sensitivity: Float) = clamp(
        Pixel(from.x + dx * sensitivity, from.y + dy * sensitivity)
    )
}

/** Coordinates refer to visible pixels. Only the decoder's rectangle includes right/bottom padding. */
internal class Viewport(
    val source: Dimensions,
    val host: Dimensions,
    zoom: Float = 1f,
    panX: Float = 0f,
    panY: Float = 0f,
    val imeInset: Int = 0,
    val imeFocusY: Float? = null,
) {
    val zoom = zoom.coerceIn(1f, 4f)
    private val scale = min(host.width.toDouble() / source.width, host.height.toDouble() / source.height) * this.zoom
    val width = (source.width * scale).roundToInt().coerceAtLeast(1)
    val height = (source.height * scale).roundToInt().coerceAtLeast(1)
    val panX = boundedPan(panX, width - host.width)
    val panY = boundedPan(panY, height - host.height)
    private val baseTop = (host.height - height) / 2f + this.panY
    val imeShiftY = computeImeShift()
    val left = ((host.width - width) / 2f + this.panX).roundToInt()
    val top = (baseTop + imeShiftY).roundToInt()
    val paddedWidth = (width.toDouble() * source.encodedWidth / source.width).roundToInt()
    val paddedHeight = (height.toDouble() * source.encodedHeight / source.height).roundToInt()
    val transform get() = ZoomState(zoom, panX, panY)

    private fun computeImeShift(): Float {
        if (imeInset <= 0 || imeFocusY == null) return 0f
        val visibleBottom = (host.height - imeInset).coerceAtLeast(1).toFloat()
        val videoBottom = baseTop + height
        if (videoBottom <= visibleBottom) return 0f
        val minShift = (visibleBottom - videoBottom).coerceAtMost(0f)
        val cursorScreenY = baseTop + (imeFocusY.coerceIn(0f, source.height - 1f) + 0.5f) * height / source.height
        val margin = (visibleBottom * 0.2f).coerceIn(32f, 96f)
        val desired = ((visibleBottom - margin) - cursorScreenY).coerceAtMost(0f)
        return desired.coerceIn(minShift, 0f)
    }

    private fun boundedPan(pan: Float, overflow: Int) =
        if (zoom <= 1.001f || overflow <= 0) 0f else pan.coerceIn(-overflow / 2f, overflow / 2f)

    // Preserve the continuous position under the fingers, without quantizing to a source pixel.
    fun zoomAt(zoom: Float, focus: Pixel, movedTo: Pixel = focus): Viewport {
        val next = Viewport(source, host, zoom, imeInset = imeInset, imeFocusY = imeFocusY)
        val x = movedTo.x - (focus.x - left) * next.width / width
        val y = movedTo.y - (focus.y - top) * next.height / height
        return Viewport(source, host, next.zoom,
            x - (host.width - next.width) / 2f, y - (host.height - next.height) / 2f - next.imeShiftY,
            imeInset = imeInset, imeFocusY = imeFocusY)
    }

    fun visibleCursor(point: Pixel): Pixel {
        // A pan must not leave a trackpad tap targeting a hidden part of the window.
        val start = sourceAt(0f, 0f, clamp = true)!!
        val end = sourceAt(host.width - 0.001f, host.height - 0.001f, clamp = true)!!
        return Pixel(point.x.coerceIn(start.x, end.x), point.y.coerceIn(start.y, end.y))
    }

    fun trackpadMove(from: Pixel, dx: Float, dy: Float, sensitivity: Float) = visibleCursor(
        source.move(from, dx * source.width / width, dy * source.height / height, sensitivity)
    )

    // Move the cursor in source space and pan the zoomed viewport if it reaches the visible edge.
    fun trackpadMoveWithPan(from: Pixel, dx: Float, dy: Float, sensitivity: Float): Pair<Pixel, Viewport> {
        val nextCursor = source.move(from, dx * source.width / width, dy * source.height / height, sensitivity)
        if (zoom <= 1.001f) return nextCursor to this
        val screen = screenAt(nextCursor)
        val shiftX = when {
            screen.x < 0f -> -screen.x
            screen.x > host.width -> host.width - screen.x
            else -> 0f
        }
        val shiftY = when {
            screen.y < 0f -> -screen.y
            screen.y > host.height -> host.height - screen.y
            else -> 0f
        }
        if (shiftX == 0f && shiftY == 0f) return nextCursor to this
        val panned = Viewport(source, host, zoom, panX + shiftX, panY + shiftY)
        return panned.visibleCursor(nextCursor) to panned
    }

    fun sourceAt(x: Float, y: Float, clamp: Boolean = false): Pixel? {
        if (!clamp && (x < left || y < top || x >= left + width || y >= top + height)) return null
        return source.clamp(Pixel(floor((x - left) * source.width / width), floor((y - top) * source.height / height)))
    }

    fun screenAt(point: Pixel) = Pixel(
        left + (point.x + 0.5f) * width / source.width,
        top + (point.y + 0.5f) * height / source.height,
    )
}
