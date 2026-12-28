package io.lanremoteapp.android

import com.google.zxing.BarcodeFormat
import com.google.zxing.EncodeHintType
import com.google.zxing.qrcode.QRCodeWriter
import com.google.zxing.qrcode.decoder.ErrorCorrectionLevel
import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Test
import java.nio.ByteBuffer
import java.util.Base64

class DevicesTest {
    private fun fixtureCode(certificateLength: Int = 0): String {
        val data = JSONObject().put("version", 2)
            .put("peer", JSONObject().put("certificate", "x".repeat(certificateLength)))
            .put("expires", 100).put("token", "fixture")
        return Base64.getUrlEncoder().withoutPadding().encodeToString(data.toString().toByteArray())
    }

    @Test fun onlyIpv4OrDnsAddressesWithOptionalValidPorts() {
        listOf("localhost", "pc-1.local:42424", "192.168.1.20", "my-pc:65535").forEach {
            assertTrue(it, validAddress(it))
        }
        listOf("", "0.0.0.0", "255.255.255.255", "226.2.3.4", "1.2.3.300", "a..b",
            "-pc:42", "host:0", "host:65536", "pc:1:2", "host:\n", "a/b", "http://pc").forEach {
            assertFalse(it, validAddress(it))
        }
    }

    @Test fun extractsCombinedInviteAndRejectsMalformedOrUnboundedPaste() {
        val code = fixtureCode()
        val parts = pastedFields("地址：192.168.1.20:42424\n邀请码：$code")!!
        assertEquals("192.168.1.20:42424", parts.address)
        assertEquals(code, parts.invitation)
        val ascii = pastedFields("地址:office.local:42424 邀请码:$code")!!
        assertEquals("office.local:42424", ascii.address)
        assertEquals(code, ascii.invitation)
        assertEquals("", pastedFields(code)!!.address)
        assertEquals("studio", pastedFields("address: studio\r\ninvite: $code")!!.address)
        assertTrue(validInvitation(code))
        assertFalse(validInvitation("1234"))
        assertFalse(validInvitation("$code="))
        assertFalse(validInvitation("x".repeat(16384)))
        assertNull(pastedFields("a".repeat(32769)))
    }

    @Test fun pairingUriDecodesOnceWithOrWithoutAnAddress() {
        val code = fixtureCode()
        val encoded = "%${code.first().code.toString(16)}${code.drop(1)}"
        val fields = pastedFields("paneferry://pair?addr=192.168.1.87%3A42424&invite=$encoded")!!
        assertEquals("192.168.1.87:42424", fields.address)
        assertTrue(fields.invitation == code)
        assertEquals("office.local:5000", pastedFields("paneferry://pair?invite=$code&addr=office%2Elocal%3a5000")!!.address)
        assertEquals("pc", pastedFields("paneferry://pair?addr=pc&invite=$code")!!.address)
        val onlyCode = pastedFields("paneferry://pair?invite=$code")!!
        assertEquals("", onlyCode.address)
        assertTrue(onlyCode.invitation == code)
    }

    @Test fun rejectsMalformedAmbiguousAndUnsafePayloadsWithoutFallingBackToText() {
        val code = fixtureCode()
        val uri = "paneferry://pair?invite=$code"
        listOf(
            "http://pair?invite=$code", "https://pc 邀请码:$code", "evil:$code", "paneferry://other?invite=$code",
            "paneferry://pair/?invite=$code", "paneferry://usr@pair?invite=$code", "paneferry://pair:42?invite=$code",
            "paneferry://pair?addr=pc", "paneferry://pair?invite=", "paneferry://pair?invite=bad",
            "$uri&addr=", "$uri&", "$uri#foo", "$uri&other=ignored", "$uri&invite=$code",
            "$uri&addr=pc&addr=other", "$uri&addr=host%3A65536", "$uri&addr=http%3A%2F%2Fpc",
            "$uri&addr=pc%253A42424", "$uri&addr=pc%ZZ", "$uri&addr=pc%", "$uri&addr=pc+1",
            "$uri&addr=pc%00", "$uri&addr=pc%0D%0A", "$uri%0A", "$uri%3D", "$uri%26addr%3Dpc",
            "$uri\n", "$uri\u0000", "$uri&addr=pc\t", "$uri\n邀请码：$code", "\n$uri", "$code\n",
            "$code\nother", "$code\rhost", "地址:pc\u0000 邀请码:$code", "地址:pc\n邀请码:$code\nother",
            "paneferry://pair?invite=${"A".repeat(16384)}", "$uri&addr=${"x".repeat(32768)}",
        ).forEachIndexed { index, raw -> assertNull("case $index", pastedFields(raw)) }
    }

    @Test fun zxingRoundTripFromRotatedPaddedCameraLuminance() {
        val code = fixtureCode(640)
        val payload = "paneferry://pair?addr=192.168.1.87%3A42424&invite=$code"
        val side = 640
        val matrix = QRCodeWriter().encode(payload, BarcodeFormat.QR_CODE, side, side,
            mapOf(EncodeHintType.ERROR_CORRECTION to ErrorCorrectionLevel.M))
        val decoder = PairQrDecoder()
        for (pixelStride in 1..2) {
            val width = if (pixelStride == 1) side + 160 else side
            val height = if (pixelStride == 1) side else side + 160
            val rowStride = width * pixelStride + 12
            val start = 3
            val buffer = ByteBuffer.allocateDirect(start + rowStride * height)
            buffer.position(start)
            val origin = start + (height - side) / 2 * rowStride + (width - side) / 2 * pixelStride
            for (y in 0 until side) for (x in 0 until side) {
                buffer.put(origin + y * rowStride + x * pixelStride, if (matrix[y, side - x - 1]) 0 else -1)
            }
            val decoded = decoder.decode(buffer, width, height, rowStride, pixelStride)
            assertTrue(payload == decoded)
            val fields = pastedFields(decoded!!)!!
            assertEquals("192.168.1.87:42424", fields.address)
            assertTrue(code == fields.invitation)
            assertEquals(start, buffer.position())
            buffer.limit(origin + rowStride)
            assertNull(decoder.decode(buffer, width, height, rowStride, pixelStride))
        }
    }

    @Test fun blankAndInvalidCameraFramesAreIgnored() {
        val decoder = PairQrDecoder()
        val frame = ByteBuffer.allocate(128 * 128)
        assertNull(decoder.decode(frame, 128, 128, 128, 1))
        assertNull(decoder.decode(frame, 128, 128, 120, 1))
        assertNull(decoder.decode(frame, 128, 128, 128, 0))
        assertNull(decoder.decode(frame, 0, 0, 0, 1))
    }

    @Test fun errorsAreLocalAndTextIsLimitedByUtf8Bytes() {
        assertEquals("请检查设备地址和端口", messageFor("invalid_address"))
        assertEquals("此设备仅支持远端剪贴板", messageFor("clipboard_remote_only"))
        assertEquals(messageFor(null), messageFor("untrusted remote content"))
        assertTrue(validText("中".repeat(2730)))
        assertFalse(validText("中".repeat(2731)))
        assertFalse(validText("a\u0000"))
        assertFalse(validText(""))
    }

    @Test fun approvedActionsNeverForwardUntrustedFieldsOrImplicitlyIsolate() {
        val entry = Entry(JSONObject("""{"id":"editor","exec":"not-for-forwarding","launch_modes":["desktop","isolated"]}"""))
        assertEquals("auto", entry.launchApp().getString("launch_mode"))
        assertEquals(3, entry.launchApp().length())
        assertEquals("isolated", entry.launchApp(true).getString("launch_mode"))
        val old = Entry(JSONObject("""{"id":"window","session_id":"existing"}"""))
        assertEquals("resume_session", old.connect().getString("type"))
        assertFalse(old.supports("isolated"))
        assertThrows(IllegalArgumentException::class.java) { old.launchApp(true) }
    }
}
