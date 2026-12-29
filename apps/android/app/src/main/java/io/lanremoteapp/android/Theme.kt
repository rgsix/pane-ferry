package io.lanremoteapp.android

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material3.ColorScheme
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.luminance
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.dp

private val Light = lightColorScheme(
    primary = Color(0xFF365BA0), onPrimary = Color.White,
    primaryContainer = Color(0xFFE9EFFB), onPrimaryContainer = Color(0xFF1B2639),
    secondary = Color(0xFF465D81), onSecondary = Color.White,
    secondaryContainer = Color(0xFFE6ECF6), onSecondaryContainer = Color(0xFF253044),
    tertiaryContainer = Color(0xFFDDEFF4), onTertiaryContainer = Color(0xFF214C60),
    background = Color(0xFFF5F7FA), onBackground = Color(0xFF253044),
    surface = Color.White, onSurface = Color(0xFF253044),
    surfaceContainerLowest = Color.White, surfaceContainerLow = Color.White,
    surfaceContainer = Color.White, surfaceContainerHigh = Color(0xFFEEF2F7),
    surfaceContainerHighest = Color(0xFFE6ECF6), surfaceVariant = Color(0xFFEEF2F7),
    onSurfaceVariant = Color(0xFF556379), outline = Color(0xFF75839A),
    outlineVariant = Color(0xFFDBE2EC), error = Color(0xFFB33A46),
    errorContainer = Color(0xFFFAEEF0), onErrorContainer = Color(0xFF832837),
    surfaceTint = Color(0xFF365BA0),
)

internal val PaneDark = darkColorScheme(
    primary = Color(0xFF8FB4F5), onPrimary = Color(0xFF0D2347),
    primaryContainer = Color(0xFF24395C), onPrimaryContainer = Color(0xFFDCE8FC),
    secondary = Color(0xFFB9CDF5), onSecondary = Color(0xFF14274A),
    secondaryContainer = Color(0xFF26364F), onSecondaryContainer = Color(0xFFD7E2F4),
    tertiaryContainer = Color(0xFF20414F), onTertiaryContainer = Color(0xFFBDE7F8),
    background = Color(0xFF0F1622), onBackground = Color(0xFFEEF3FB),
    surface = Color(0xFF141D2C), onSurface = Color(0xFFEEF3FB),
    surfaceContainerLowest = Color(0xFF0F1622), surfaceContainerLow = Color(0xFF141D2C),
    surfaceContainer = Color(0xFF1B2639), surfaceContainerHigh = Color(0xFF24334B),
    surfaceContainerHighest = Color(0xFF304565), surfaceVariant = Color(0xFF24334B),
    onSurfaceVariant = Color(0xFFA2B1C7), outline = Color(0xFF8299BB),
    outlineVariant = Color(0xFF2A3B56), error = Color(0xFFF28B95),
    errorContainer = Color(0xFF482632), onErrorContainer = Color(0xFFFFD9DE),
    surfaceTint = Color(0xFF8FB4F5),
)

internal val ColorScheme.online get() = if (background.luminance() < 0.5f) Color(0xFF5FD49A) else Color(0xFF2E8B57)
internal val ColorScheme.warning get() = if (background.luminance() < 0.5f) Color(0xFFFFC470) else Color(0xFFD98A2B)
internal val ColorScheme.danger get() = if (background.luminance() < 0.5f) Color(0xFFF28B95) else Color(0xFFC2414E)
internal val ColorScheme.cardBorder get() = BorderStroke(1.dp, outlineVariant)
internal val FloatingNavy = Color(0xE8141D2C)
internal val FloatingBorder = BorderStroke(1.dp, Color(0x33FFFFFF))

@Composable
internal fun PaneTheme(dark: Boolean = isSystemInDarkTheme(), content: @Composable () -> Unit) {
    MaterialTheme(colorScheme = if (dark) PaneDark else Light, content = content)
}

@Composable
internal fun StatusDot(online: Boolean, pending: Boolean = false) {
    val colors = MaterialTheme.colorScheme
    val tint = when {
        pending -> colors.warning
        online -> colors.online
        else -> colors.outline
    }
    Box(Modifier.size(8.dp).background(tint, CircleShape).semantics {
        contentDescription = when {
            pending -> "等待中"
            online -> "在线"
            else -> "未连接"
        }
    })
}
