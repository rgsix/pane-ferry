package io.lanremoteapp.android

import android.graphics.BitmapFactory
import android.util.LruCache
import androidx.compose.animation.Crossfade
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.produceState
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.graphics.asAndroidBitmap
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import java.security.MessageDigest
import java.util.Base64

internal fun validIconBounds(mime: String?, width: Int, height: Int) =
    mime == "image/png" && width in 1..256 && height in 1..256

private val pngSignature = byteArrayOf(0x89.toByte(), 0x50, 0x4E, 0x47, 13, 10, 26, 10)

internal fun iconBytes(encoded: String): ByteArray? {
    if (encoded.length > MAX_ICON_CHARS || encoded.length % 4 != 0) return null
    val bytes = try {
        Base64.getDecoder().decode(encoded)
    } catch (_: IllegalArgumentException) {
        return null
    }
    return bytes.takeIf { it.size in 33..65_536 && pngSignature.indices.all { i -> it[i] == pngSignature[i] } }
}

private object AppIconCache {
    // At most 128 images and 8 MiB of bitmap allocations. Never retain catalog strings or peer IDs.
    private val images = object : LruCache<String, ImageBitmap>(8 * 1024 * 1024) {
        override fun sizeOf(key: String, value: ImageBitmap) = maxOf(64 * 1024, value.asAndroidBitmap().allocationByteCount)
    }

    suspend fun load(encoded: String): ImageBitmap? = withContext(Dispatchers.Default) {
        val bytes = iconBytes(encoded) ?: return@withContext null
        val digest = MessageDigest.getInstance("SHA-256").digest(bytes)
        val key = Base64.getEncoder().encodeToString(digest)
        images.get(key) ?: decode(bytes)?.also { images.put(key, it) }
    }

    private fun decode(bytes: ByteArray): ImageBitmap? {
        val options = BitmapFactory.Options().apply {
            inJustDecodeBounds = true
            inScaled = false
        }
        return try {
            BitmapFactory.decodeByteArray(bytes, 0, bytes.size, options)
            if (!validIconBounds(options.outMimeType, options.outWidth, options.outHeight)) return null
            options.inJustDecodeBounds = false
            BitmapFactory.decodeByteArray(bytes, 0, bytes.size, options)?.asImageBitmap()
        } catch (_: RuntimeException) {
            // Some platform decoders throw on corrupt data instead of returning null.
            null
        }
    }
}

@Composable
internal fun CatalogIcon(item: Entry) {
    val name = item.appName ?: item.name
    val icon = item.iconPng
    // Reused list slots must never briefly show another app's icon.
    key(icon) {
        Box(Modifier.size(38.dp).clip(RoundedCornerShape(10.dp))) {
            if (icon == null) {
                InitialBadge(name)
            } else {
                val bitmap by produceState<ImageBitmap?>(null, icon) { value = AppIconCache.load(icon) }
                Crossfade(bitmap, label = "应用图标") { image ->
                    if (image == null) InitialBadge(name)
                    else Image(image, contentDescription = null,
                        modifier = Modifier.fillMaxSize().background(MaterialTheme.colorScheme.surfaceContainerHigh).padding(3.dp))
                }
            }
        }
    }
}

@Composable
private fun InitialBadge(name: String) {
    val colors = MaterialTheme.colorScheme
    val (background, foreground) = when (name.hashCode().ushr(1) % 3) {
        0 -> colors.primaryContainer to colors.primary
        1 -> colors.secondaryContainer to colors.onSecondaryContainer
        else -> colors.tertiaryContainer to colors.onTertiaryContainer
    }
    Box(Modifier.fillMaxSize().background(background), contentAlignment = Alignment.Center) {
        val initial = if (name.isEmpty()) "?" else name.take(Character.charCount(name.codePointAt(0))).uppercase()
        Text(initial, color = foreground, style = MaterialTheme.typography.titleMedium, maxLines = 1)
    }
}
