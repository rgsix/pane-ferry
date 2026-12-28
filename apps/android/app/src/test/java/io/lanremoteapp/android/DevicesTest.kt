package io.lanremoteapp.android

import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Test
import java.util.Base64

class DevicesTest {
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
        val data = JSONObject().put("version", 2).put("peer", JSONObject())
            .put("expires", 100).put("token", "fixture")
        val code = Base64.getUrlEncoder().withoutPadding().encodeToString(data.toString().toByteArray())
        val parts = pastedFields("地址：192.168.1.20:42424\n邀请码：$code")!!
        assertEquals("192.168.1.20:42424", parts.address)
        assertEquals(code, parts.invitation)
        val ascii = pastedFields("地址:office.local:42424 邀请码:$code")!!
        assertEquals("office.local:42424", ascii.address)
        assertEquals(code, ascii.invitation)
        assertTrue(validInvitation(code))
        assertFalse(validInvitation("1234"))
        assertFalse(validInvitation("$code="))
        assertFalse(validInvitation("x".repeat(16384)))
        assertNull(pastedFields("a".repeat(32769)))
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
