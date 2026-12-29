package io.lanremoteapp.android

import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Test
import java.util.Base64

class AppIconTest {
    private val png = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII="

    @Test fun invalidPayloadsAreRejectedBeforeThePlatformDecoder() {
        val bytes = Base64.getDecoder().decode(png)
        fun encoded(data: ByteArray) = Base64.getEncoder().encodeToString(data)
        assertArrayEquals(bytes, iconBytes(png))
        assertEquals(65_536, iconBytes(encoded(bytes.copyOf(65_536)))?.size)
        assertNull(iconBytes(encoded(bytes.copyOf(65_537))))
        assertNull(iconBytes(encoded(bytes.copyOf(32))))
        assertNull(iconBytes(encoded(bytes.clone().apply { this[7] = 0 })))
        assertNull(iconBytes(png.dropLast(1)))
        assertNull(iconBytes("!!!!"))
    }

    @Test fun iconIsBoundedDisplayMetadataOnly() {
        val data = JSONObject().put("id", "editor").put("icon_png", png)
        val overview = Overview(JSONObject().append("apps", data).append("windows", data))
        assertEquals(png, overview.apps.single().iconPng)
        assertEquals(png, overview.windows.single().iconPng)
        assertFalse(overview.apps.single().launchApp().has("icon_png"))
        assertEquals(90_000, Entry(data.put("icon_png", "a".repeat(90_000))).iconPng?.length)
        listOf("a".repeat(90_001), "", " ", JSONObject.NULL, 123, false, JSONObject()).forEach {
            assertNull(Entry(data.put("icon_png", it)).iconPng)
        }
        data.remove("icon_png")
        assertNull(Entry(data).iconPng)
    }

    @Test fun onlyBoundedPngDecoderResultsCanAllocatePixels() {
        assertTrue(validIconBounds("image/png", 1, 256))
        assertTrue(validIconBounds("image/png", 256, 1))
        for (size in listOf(-1, 0, 257, Int.MAX_VALUE)) {
            assertFalse(validIconBounds("image/png", size, 1))
            assertFalse(validIconBounds("image/png", 1, size))
        }
        assertFalse(validIconBounds(null, 16, 16))
        assertFalse(validIconBounds("image/webp", 16, 16))
    }

    @Test fun bundledVectorPathsParseTogether() {
        assertEquals("Arrow", UiIcons.Arrow.name)
    }
}
