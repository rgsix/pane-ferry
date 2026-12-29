package io.lanremoteapp.android

import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.StrokeJoin
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.graphics.vector.PathParser
import androidx.compose.ui.unit.dp

/** Original 24 dp line icons. Only the paths used by PaneFerry ship with the app. */
internal object UiIcons {
    private fun icon(name: String, path: String) =
        ImageVector.Builder(name, 24.dp, 24.dp, 24f, 24f).addPath(
            pathData = PathParser().parsePathString(path).toNodes(),
            stroke = SolidColor(Color.Black), strokeLineWidth = 1.85f,
            strokeLineCap = StrokeCap.Round, strokeLineJoin = StrokeJoin.Round,
        ).build()

    val Workbench = icon("Workbench", "M5 3H19Q21 3 21 5V19Q21 21 19 21H5Q3 21 3 19V5Q3 3 5 3ZM3 9H21M10 9V21")
    val Devices = icon("Devices", "M4 16V5Q4 4 5 4H19Q20 4 20 5V16M2 17H22L20 20H4ZM10 17V18H14V17")
    val Refresh = icon("Refresh", "M20 5V10H15M20 10A8 8 0 1 0 19 16")
    val Scan = icon("Scan", "M3 7V3H7M17 3H21V7M21 17V21H17M7 21H3V17M7 7H10V10H7ZM14 7H17V10H14ZM7 14H10V17H7ZM14 14H17V17M14 17H14.1")
    val AddDevice = icon("AddDevice", "M12 5H4Q3 5 3 6V16H15M2 19H18M18 5V13M14 9H22")
    val Search = icon("Search", "M18 10.5A7.5 7.5 0 1 1 3 10.5A7.5 7.5 0 0 1 18 10.5ZM16 16L21 21")
    val Close = icon("Close", "M6 6L18 18M18 6L6 18")
    val Clear = icon("Clear", "M21 12A9 9 0 1 1 3 12A9 9 0 0 1 21 12ZM9 9L15 15M15 9L9 15")
    val ChevronRight = icon("ChevronRight", "M9 6L15 12L9 18")
    val ExpandMore = icon("ExpandMore", "M6 9L12 15L18 9")
    val Tune = icon("Tune", "M3 6H7M11 6H21M3 12H13M17 12H21M3 18H7M11 18H21M7 4H11V8H7ZM13 10H17V14H13ZM7 16H11V20H7Z")
    val Check = icon("Check", "M4 12L10 18L20 6")
    val Edit = icon("Edit", "M4 16L16 4Q17 3 18 4L20 6Q21 7 20 8L8 20L3 21ZM14 6L18 10M13 20H21")
    val Unpair = icon("Unpair", "M12 5H4Q3 5 3 6V16H15M2 19H18M15 6L21 12M21 6L15 12")
    val Nearby = icon("Nearby", "M8 7Q3 12 8 17M16 7Q21 12 16 17M5 4Q-3 12 5 20M19 4Q27 12 19 20M14 12A2 2 0 1 1 10 12A2 2 0 1 1 14 12Z")
    val Apps = icon("Apps", "M4 4H10V10H4ZM14 4H20V10H14ZM4 14H10V20H4ZM14 14H20V20H14Z")
    val Windows = icon("Windows", "M3 7H17V21H3ZM3 11H17M7 3H21V17")
    val VolumeUp = icon("VolumeUp", "M3 9H7L12 5V19L7 15H3ZM16 9Q19 12 16 15M19 6Q25 12 19 18")
    val VolumeOff = icon("VolumeOff", "M3 9H7L12 5V19L7 15H3ZM16 9L22 15M22 9L16 15")
    val Keyboard = icon("Keyboard", "M4 5H20Q22 5 22 7V17Q22 19 20 19H4Q2 19 2 17V7Q2 5 4 5ZM6 9H6.1M10 9H10.1M14 9H14.1M18 9H18.1M6 12H6.1M10 12H10.1M14 12H14.1M18 12H18.1M8 15H16")
    val Rotate = icon("Rotate", "M10 2L22 14L14 22L2 10ZM16 2Q22 3 22 9M22 9L19 7M8 22Q2 21 2 15M2 15L5 17")
    val Fit = icon("Fit", "M3 9V4H9M15 4H21V9M21 15V20H15M9 20H3V15M8 9H16V15H8Z")
    val Touch = icon("Touch", "M5 9A6 6 0 1 1 16 6M9 14V7A1.6 1.6 0 0 1 12.2 7V11L18 12Q21 12.5 20 16L18 21H10L4 15Q3 13 5 12.5L9 15")
    val Mouse = icon("Mouse", "M5 10Q5 3 12 3Q19 3 19 10V14Q19 21 12 21Q5 21 5 14ZM12 7V11")
    val Layers = icon("Layers", "M2 8L12 3L22 8L12 13ZM3 12L12 17L21 12M3 16L12 21L21 16")
    val OpenInNew = icon("OpenInNew", "M11 4H4V20H20V13M14 3H21V10M21 3L11 13")
    val Bolt = icon("Bolt", "M14 2L4 14H11L10 22L20 10H13Z")
    val Cast = icon("Cast", "M3 8V5Q3 4 4 4H20Q21 4 21 5V18Q21 19 20 19H14M3 11A9 9 0 0 1 12 20M3 15A5 5 0 0 1 8 20M3 19L4 20")
    val Monitor = icon("Monitor", "M4 4H20Q22 4 22 6V15Q22 17 20 17H4Q2 17 2 15V6Q2 4 4 4ZM12 17V21M8 21H16")
    private const val Latch = "M5 10H19V21H5ZM12 14V17"
    val Lock = icon("Lock", Latch + "M8 10V7A4 4 0 0 1 16 7V10")
    val LockOpen = icon("LockOpen", Latch + "M8 10V7A4 4 0 0 1 16 7")
    val Copy = icon("Copy", "M8 8H20V21H8ZM4 16V3H15")
    val Paste = icon("Paste", "M8 5H4V21H20V5H16M8 3H16V7H8ZM8 12H16M8 16H13")
    val Power = icon("Power", "M12 3V12M6 6A9 9 0 1 0 18 6")
    val DragHandle = icon("DragHandle", "M5 10H19M5 14H19")
    val Arrow = icon("Arrow", "M4 12H20M13 5L20 12L13 19")
}
