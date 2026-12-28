package io.lanremoteapp.android

import kotlin.math.floor
import kotlin.math.min
import kotlin.math.roundToInt
import kotlin.math.sqrt

internal data class Pixel(val x: Float, val y: Float)

internal data class Dimensions(val width: Int, val height: Int) {
    val encodedWidth get() = width + width % 2
    val encodedHeight get() = height + height % 2

    fun constrained(): Dimensions {
        val scale = minOf(1.0, 4096.0 / maxOf(width, height), sqrt(8_000_000.0 / width / height))
        return Dimensions((width * scale).toInt().coerceAtLeast(1), (height * scale).toInt().coerceAtLeast(1))
    }

    fun clamp(point: Pixel) = Pixel(point.x.coerceIn(0f, width - 1f), point.y.coerceIn(0f, height - 1f))

    fun move(from: Pixel, dx: Float, dy: Float, sensitivity: Float) = clamp(
        Pixel(from.x + dx * sensitivity, from.y + dy * sensitivity)
    )
}

/** Coordinates refer to visible pixels. Only the decoder's rectangle includes right/bottom padding. */
internal class Viewport(val source: Dimensions, host: Dimensions) {
    private val scale = min(host.width.toDouble() / source.width, host.height.toDouble() / source.height)
    val width = (source.width * scale).roundToInt().coerceAtLeast(1)
    val height = (source.height * scale).roundToInt().coerceAtLeast(1)
    val left = (host.width - width) / 2
    val top = (host.height - height) / 2
    val paddedWidth = (source.encodedWidth * scale).roundToInt().coerceAtLeast(width)
    val paddedHeight = (source.encodedHeight * scale).roundToInt().coerceAtLeast(height)

    fun sourceAt(x: Float, y: Float, clamp: Boolean = false): Pixel? {
        if (!clamp && (x < left || y < top || x >= left + width || y >= top + height)) return null
        return source.clamp(Pixel(floor((x - left) * source.width / width), floor((y - top) * source.height / height)))
    }

    fun screenAt(point: Pixel) = Pixel(
        left + (point.x + 0.5f) * width / source.width,
        top + (point.y + 0.5f) * height / source.height,
    )
}
