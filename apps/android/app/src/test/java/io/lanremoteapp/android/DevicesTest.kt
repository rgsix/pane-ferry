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
        assertTrue(onlyCode.canPair)
        assertTrue(onlyCode.addresses.isEmpty())
    }

    @Test fun pairingNeedsAnInvitationButOnlyValidatesTheAddressWhenProvided() {
        val code = fixtureCode()
        assertTrue(pastedFields(code)!!.canPair)
        assertTrue(PairFields("office.local:5000", code).canPair)
        assertFalse(PairFields("office.local:0", code).canPair)
        assertFalse(PairFields("", "invalid").canPair)
        assertFalse(validAddress("")) // Editing an existing peer still requires an address.
        for (address in listOf(null, "", "  ")) {
            val request = pairRequest(code, address)
            assertEquals(2, request.length())
            assertEquals("pair", request.getString("op"))
            assertTrue(code == request.getString("invitation"))
            assertFalse(request.has("address"))
            assertFalse(request.has("addresses"))
        }
        val explicit = pairRequest(code, " office.local ")
        assertEquals("office.local", explicit.getString("address"))
        assertFalse(explicit.has("addresses"))
        assertThrows(IllegalArgumentException::class.java) { pairRequest(code, "office:0") }
        assertThrows(IllegalArgumentException::class.java) { pairRequest(code, addresses = listOf("host.local")) }
    }

    @Test fun addHidesManualAddressForAutomaticAndScannedRoutes() {
        val code = fixtureCode()
        val add = Edit.Add()
        val automatic = PairFields("", code)
        assertFalse(add.showsAddress(PairFields("", "")))
        assertFalse(add.showsAddress(automatic))
        assertTrue(automatic.canPair)
        assertEquals("将自动查找对方设备。", automatic.routeHint(fromInvite = false))

        val scanned = pastedFields("paneferry://pair?addr=192.168.1.20&addrs=10.0.0.2&invite=$code")!!
        val confirm = Edit.Add(scanned)
        assertFalse(confirm.showsAddress(scanned))
        assertEquals("已自动识别地址 192.168.1.20。另有 1 个候选地址。", scanned.routeHint(fromInvite = true))
        confirm.addressExpanded = true
        assertTrue(confirm.showsAddress(scanned))
        val manual = PairFields("studio.local", code, scanned.addresses)
        assertEquals("优先尝试 studio.local。另有 1 个候选地址。", manual.routeHint(fromInvite = false))
        assertTrue(manual.canPair)
        assertFalse(Edit.Add().showsAddress(automatic))
    }

    @Test fun nearbySelectionInvalidInputAndAddressEditsExposeTheField() {
        val fields = PairFields("10.0.0.8:42424", fixtureCode())
        assertTrue(Edit.Add(initialAddress = fields.address).showsAddress(fields))
        val invalid = PairFields("bad:0", fields.invitation)
        assertTrue(Edit.Add().showsAddress(invalid))
        assertFalse(invalid.canPair)
        val peer = Peer(JSONObject("""{"device_id":"id","name":"Studio","address":"10.0.0.8:42424","connected":false}"""))
        assertTrue(Edit.Address(peer).showsAddress(fields))
        assertFalse(Edit.Revoke(peer).showsAddress(fields))
    }

    @Test fun extraRoutesAreOrderedDeduplicatedAgainstThePrimaryAndCappedAtEight() {
        val code = fixtureCode()
        val raw = "192.168.1.20%3A42424,10.1.1.1,10.1.1.1%3A42424,10.1.1.1%3A5000," +
            (2..12).joinToString(",") { "10.1.1.$it" }
        val fields = pastedFields("paneferry://pair?addrs=$raw&invite=$code&addr=192.168.1.20")!!
        assertEquals("192.168.1.20", fields.address)
        val expected = listOf("10.1.1.1", "10.1.1.1:5000") + (2..7).map { "10.1.1.$it" }
        assertEquals(expected, fields.addresses)
        val edited = pairRequest(code, "10.1.1.1:42424", fields.addresses).getJSONArray("addresses")
        assertEquals(expected.drop(1), List(edited.length()) { edited.getString(it) })
        val noPrimary = pastedFields("paneferry://pair?invite=$code&addrs=10.1.1.1%2C10.1.1.2")!!
        assertTrue(noPrimary.canPair)
        val request = pairRequest(code, noPrimary.address, noPrimary.addresses)
        assertFalse(request.has("address"))
        assertEquals(2, request.getJSONArray("addresses").length())
    }

    @Test fun malformedAndNonLiteralQrCandidatesAreRejectedBeforePairing() {
        val prefix = "paneferry://pair?addr=office.local&invite=${fixtureCode()}&addrs="
        listOf(
            "", "10.0.0.2,", ",10.0.0.2", "10.0.0.2%2C%2C10.0.0.3", "10.0.0.2&addrs=10.0.0.3",
            "office.local", "10.0.0.2,host%3A42424", "256.0.0.1", "0.0.0.0", "224.1.2.3", "255.255.255.255",
            "10.0.0.2%3A0", "10.0.0.2:65536", "10.0.0.2%253A5000", "10.0.0.2%26addr%3Dpc",
            "10.0.0.2%00", "10.0.0.2%0A", "10.0.0.2%20", "10.0.0.2%ZZ", "10.0.0.2/path",
        ).forEachIndexed { index, routes -> assertNull("case $index", pastedFields(prefix + routes)) }
    }

    @Test fun nearbyHintsHaveShortFingerprintsAndPairingFlagsWithoutConnectionState() {
        val data = JSONObject("""{"devices":[
            {"device_id":"aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa","name":"办公电脑",
             "address":"192.168.1.20:42424","fingerprint":"0123456789abcdef","paired":true},
            {"device_id":"bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb","name":"Studio",
             "address":"10.0.0.8:5000","fingerprint":"ffeeddccbbaa9988","paired":false}
        ]}""")
        val nearby = data.objects("devices", ::DiscoveredDevice)
        assertEquals(2, nearby.size)
        assertEquals("aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa", nearby.first().id)
        assertEquals("办公电脑", nearby.first().name)
        assertEquals("0123456789abcdef", nearby.first().fingerprint)
        assertTrue(nearby.first().paired)
        assertFalse(nearby.last().paired)
        assertEquals("10.0.0.8:5000", nearby.last().address)
        assertTrue(JSONObject("""{"devices":[]}""").objects("devices", ::DiscoveredDevice).isEmpty())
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

    @Test fun desktopMultiAddressPayloadFromRotatedPaddedCameraLuminanceReachesNativePairRequest() {
        val code = fixtureCode(640)
        // Same encoded address fields as apps/launcher/tests/pairing-qr.test.mjs.
        val payload = "paneferry://pair?addr=192.168.1.87%3A42424&addrs=10.0.0.2%3A42424%2C10.0.0.2%3A5000%2C172.16.0.3%2C172.16.0.4&invite=$code"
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
            assertTrue(fields.canPair)
            assertEquals(listOf("10.0.0.2:42424", "10.0.0.2:5000", "172.16.0.3", "172.16.0.4"), fields.addresses)
            val request = pairRequest(fields.invitation, fields.address, fields.addresses)
            assertEquals(fields.address, request.getString("address"))
            assertTrue(code == request.getString("invitation"))
            val extras = request.getJSONArray("addresses")
            assertEquals(fields.addresses, List(extras.length()) { extras.getString(it) })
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
        assertEquals("本地组件初始化失败，请重启应用后重试", messageFor("client_init_failed"))
        assertEquals("本地服务正在占用，请稍后重试", messageFor("service_locked"))
        assertTrue(messageFor("pair_failed").contains("IP:42424"))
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

    @Test fun windowMetadataDoesNotReplaceTheListedConnectionTarget() {
        val data = JSONObject("""{"id":"window-17","app_id":"editor","session_id":"session-1",
            "name":"Editor","title":" Notes ","width":1440,"height":900,"minimized":true}""")
        val entry = Entry(data)
        assertEquals("editor", entry.appId)
        assertEquals("Editor", entry.appName)
        assertEquals("Notes", entry.name)
        assertEquals(1440, entry.width)
        assertEquals(900, entry.height)
        assertEquals("Editor · 1440 × 900 · 已最小化", entry.detail)
        assertEquals("session-1", entry.session)
        val resume = entry.connect()
        assertEquals("resume_session", resume.getString("type"))
        assertEquals("session-1", resume.getString("session_id"))
        assertEquals(2, resume.length())
        val unclaimed = Entry(data.put("session_id", JSONObject.NULL).put("title", "  "))
        assertNull(unclaimed.session)
        assertEquals("Editor", unclaimed.name)
        assertEquals("window-17", unclaimed.connect().getString("app_id"))
    }

    @Test fun onlyMatchingWindowSessionsAreRemovedFromTheResumeList() {
        val overview = Overview(JSONObject("""{
            "apps":[{"id":"editor","name":"Editor"}],
            "windows":[
                {"id":"window-1","app_id":"editor","session_id":"active","title":"First"},
                {"id":"window-2","app_id":"editor","session_id":"active","title":"Dialog"},
                {"id":"window-3","app_id":"editor","session_id":"busy","controlled":true},
                {"id":"window-4","session_id":null}
            ],
            "sessions":[
                {"session_id":"active","app_id":"editor"},
                {"session_id":"saved","app_id":"editor"},
                {"session_id":"busy","controlled":true},
                {"session_id":"window-4","app_id":"other"}
            ]
        }"""))
        assertEquals(4, overview.windows.size)
        assertEquals("Editor", overview.windows.first().detail)
        assertEquals(messageFor("session_busy"), overview.windows[2].reason)
        assertEquals(listOf("saved", "window-4"), overview.sessions.map { it.session })
        assertEquals("Editor", overview.sessions.first().name)
        assertEquals("saved", overview.sessions.first().connect().getString("session_id"))
    }

    @Test fun oldAndMalformedEntriesOmitIncompleteDimensions() {
        val old = Entry(JSONObject("""{"id":"legacy","name":"Browser"}"""))
        assertNull(old.width)
        assertNull(old.height)
        assertNull(old.appId)
        assertNull(old.detail)
        val incomplete = Entry(JSONObject("""{"id":"window","width":1440,"height":-1,"session_id":" "}"""))
        assertNull(incomplete.detail)
        assertNull(incomplete.session)
        val invalid = Entry(JSONObject("""{"id":"window","width":4294967297,"height":"100"}"""))
        assertNull(invalid.width)
        assertNull(invalid.height)
        assertNull(invalid.detail)
    }

    @Test fun isolatedAttachmentUsesOnlyTheListedWindowEvenWithAResumableDesktopSession() {
        val overview = Overview(JSONObject("""{
            "concurrent_window":true,
            "windows":[
                {"id":"window-42-17-1","window_id":17,"app_id":"editor","pid":42,"argv":["ignored"]},
                {"id":"window-42-18-2","session_id":"saved"}
            ],
            "sessions":[{"session_id":"saved","launch_mode":"desktop"}]
        }"""))
        assertTrue(overview.concurrentWindow)
        assertEquals("并发隔离", isolationName(overview.concurrentWindow))
        for (window in overview.windows) {
            assertTrue(window.canAttachIsolated)
            val target = window.connect(isolated = true)
            assertEquals(3, target.length())
            assertEquals("attach_window", target.getString("type"))
            assertEquals(window.id, target.getString("id"))
            assertEquals(true, target.get("isolated"))
        }
        assertEquals("auto", overview.windows.first().connect().getString("launch_mode"))
        assertEquals("saved", overview.windows.last().connect().getString("session_id"))
    }

    @Test fun sessionBadgesReachEveryLinkedWindowAndBusyWindowsCannotBeTakenOver() {
        val overview = Overview(JSONObject("""{
            "concurrent_window":true,
            "windows":[
                {"id":"main","session_id":"active"},
                {"id":"dialog","session_id":"active"},
                {"id":"busy","session_id":"other"},
                {"id":"locked","controlled":true},
                {"id":"stale","session_id":"missing"}
            ],
            "sessions":[
                {"session_id":"active","launch_mode":"isolated"},
                {"session_id":"other","launch_mode":"desktop","controlled":true},
                {"session_id":"saved","launch_mode":"isolated"}
            ]
        }"""))
        for (entry in overview.windows + overview.sessions) {
            assertFalse(entry.canAttachIsolated)
            assertThrows(IllegalArgumentException::class.java) { entry.connect(isolated = true) }
        }
        assertEquals("并发隔离", overview.sessions.single().isolationBadge)
        for (window in overview.windows.take(2)) {
            assertEquals("并发隔离", window.isolationBadge)
            assertEquals("active", window.connect().getString("session_id"))
        }
        assertEquals(messageFor("session_busy"), overview.windows[2].reason)
        assertNull(overview.windows[2].isolationBadge)
    }

    @Test fun ubuntuAndOldCatalogsNeverOfferMacAttachment() {
        val data = JSONObject("""{
            "apps":[{"id":"editor","launch_modes":["isolated"]}],
            "windows":[{"id":"window-1","concurrent_window":true}],
            "sessions":[{"session_id":"saved","launch_mode":"isolated"}]
        }""")
        for (flag in listOf(null, false, "true", 1)) {
            val overview = Overview(data.put("concurrent_window", flag))
            assertFalse(overview.concurrentWindow)
            val app = overview.apps.single()
            assertFalse(app.desktop)
            assertThrows(IllegalArgumentException::class.java) { app.launchApp() }
            assertEquals("isolated", app.launchApp(isolated = true).getString("launch_mode"))
            assertEquals("独立运行", overview.sessions.single().isolationBadge)
            val window = overview.windows.single()
            assertFalse(window.canAttachIsolated)
            assertThrows(IllegalArgumentException::class.java) { window.connect(isolated = true) }
            assertNull(window.isolationBadge)
        }
    }

    @Test fun preferredActionsDefaultToIsolationOnlyWhenHostEnablesConcurrentWindow() {
        val enabled = Overview(JSONObject("""{
            "concurrent_window":true,
            "apps":[{"id":"edge","launch_modes":["desktop","isolated"]}],
            "windows":[{"id":"win-1"},{"id":"win-2","session_id":"iso-1"}],
            "sessions":[{"session_id":"iso-1","launch_mode":"isolated"}]
        }"""))
        val w1 = enabled.windows[0].preferredWindowConnect()
        assertEquals("attach_window", w1.getString("type"))
        assertEquals(true, w1.getBoolean("isolated"))
        val w2 = enabled.windows[1].preferredWindowConnect()
        assertEquals("resume_session", w2.getString("type"))
        assertEquals("iso-1", w2.getString("session_id"))
        assertEquals("isolated", enabled.apps.single().preferredAppLaunch(true).getString("launch_mode"))

        val disabled = Overview(JSONObject("""{
            "concurrent_window":false,
            "apps":[{"id":"edge","launch_modes":["desktop","isolated"]}],
            "windows":[{"id":"win-1"}]
        }"""))
        assertEquals("launch_app", disabled.windows.single().preferredWindowConnect().getString("type"))
        assertEquals("auto", disabled.apps.single().preferredAppLaunch(false).getString("launch_mode"))
    }
}
