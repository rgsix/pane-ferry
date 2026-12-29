package io.lanremoteapp.android

import org.json.JSONObject

internal data class DisplayExtensionState(val mode: DisplayExtensionMode, val inputEnabled: Boolean, val generation: Long) {
    constructor(window: JSONObject, generation: Long) :
        this(DisplayExtensionMode.fromWindow(window), window.opt("input_enabled") == true, generation)
}

internal data class DisplayExtensionMode(
    val width: Int,
    val height: Int,
    val scale: Int,
    val logicalSize: Dimensions = Dimensions(width / scale, height / scale),
) {
    val label get() = "$width×$height" + if (scale == 2) " · HiDPI 2×" else ""

    companion object {
        fun forScreen(width: Int, height: Int, density: Float): DisplayExtensionMode {
            val long = maxOf(width, height)
            val short = minOf(width, height)
            if (short <= 0) return DisplayExtensionMode(1920, 1080, 1)
            val scale = if (density >= 2f && long >= 1600) 2 else 1
            val minWidth = 640 * scale
            val minHeight = 360 * scale
            // At most 4,096,000 pixels per frame, including on nearly square tablets.
            // Use one factor for both axes unless the source's minimums cannot fit.
            val lower = maxOf(minWidth.toDouble() / long, minHeight.toDouble() / short)
            val upper = minOf(2560.0 / long, 1600.0 / short)
            val factor = minOf(upper, maxOf(1.0, lower))
            fun even(side: Int, minimum: Int) = maxOf(minimum, (side * factor).toInt() and -2)
            return DisplayExtensionMode(even(long, minWidth), even(short, minHeight), scale)
        }

        fun fromWindow(window: JSONObject): DisplayExtensionMode {
            val width = window.getInt("width")
            val height = window.getInt("height")
            val scale = window.optInt("scale", 1)
            require(scale == 1 || scale == 2)
            val logical = Dimensions(window.optInt("logical_width", width / scale),
                window.optInt("logical_height", height / scale))
            return DisplayExtensionMode(width, height, scale, logical)
        }
    }
}
