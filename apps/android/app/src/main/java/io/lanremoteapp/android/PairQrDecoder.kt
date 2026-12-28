package io.lanremoteapp.android

import com.google.zxing.BinaryBitmap
import com.google.zxing.DecodeHintType
import com.google.zxing.PlanarYUVLuminanceSource
import com.google.zxing.ReaderException
import com.google.zxing.common.HybridBinarizer
import com.google.zxing.qrcode.QRCodeReader
import java.nio.ByteBuffer

/** Confined to the analysis executor. QR finder patterns handle sensor rotation. */
internal class PairQrDecoder {
    private val reader = QRCodeReader()
    private val hints = mapOf(DecodeHintType.TRY_HARDER to true)
    private var pixels = ByteArray(0)

    fun decode(y: ByteBuffer, width: Int, height: Int, rowStride: Int, pixelStride: Int): String? {
        // CameraX usually gives a direct buffer, possibly with row padding. Copy only
        // the centered square of luminance, without allocating an RGB bitmap per frame.
        val side = minOf(width, height)
        if (side !in 1..4096 || pixelStride <= 0 || rowStride < (width - 1L) * pixelStride + 1) return null
        val left = (width - side) / 2
        val top = (height - side) / 2
        val start = y.position() + top.toLong() * rowStride + left.toLong() * pixelStride
        if (start + (side - 1L) * (rowStride.toLong() + pixelStride) >= y.limit()) return null
        if (pixels.size != side * side) pixels = ByteArray(side * side)
        val buffer = y.duplicate()
        for (row in 0 until side) {
            val offset = start.toInt() + row * rowStride
            if (pixelStride == 1) {
                buffer.position(offset)
                buffer.get(pixels, row * side, side)
            } else {
                for (x in 0 until side) pixels[row * side + x] = buffer.get(offset + x * pixelStride)
            }
        }
        val source = PlanarYUVLuminanceSource(pixels, side, side, 0, 0, side, side, false)
        return try {
            reader.decode(BinaryBitmap(HybridBinarizer(source)), hints).text
        } catch (_: ReaderException) {
            null
        } finally {
            reader.reset()
        }
    }
}
