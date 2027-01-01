package io.lanremoteapp.android

import android.content.SharedPreferences
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import kotlinx.coroutines.yield
import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Test
import java.lang.reflect.Proxy
import java.util.UUID
import kotlin.time.Duration.Companion.milliseconds
import kotlin.time.TestTimeSource

class DisplayAutoAcceptTest {
    private val first = "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa"
    private val second = "bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb"
    private val pin = "a".repeat(64)
    private fun peer(id: String, fingerprint: String = pin, connected: Boolean = true) =
        Peer(JSONObject().put("device_id", id).put("name", "Studio").put("address", "192.0.2.1")
            .put("fingerprint", fingerprint).put("connected", connected))

    // Exercise the real SharedPreferences extension and Editor.apply without
    // an Android runtime. Do not give the code a mutable copy on read.
    private val storage = mutableMapOf<String, Set<String>>()
    private val prefs = Proxy.newProxyInstance(
        javaClass.classLoader, arrayOf(SharedPreferences::class.java, SharedPreferences.Editor::class.java),
    ) { proxy, method, args ->
        when (method.name) {
            "getStringSet" -> storage[args[0]] ?: args[1]
            "edit" -> proxy
            "putStringSet" -> {
                storage[args[0] as String] = (args[1] as Set<*>).mapTo(mutableSetOf()) { it as String }
                proxy
            }
            "apply" -> null
            else -> error("Unexpected preference operation ${method.name}")
        }
    } as SharedPreferences

    @Test fun defaultsOffAndPersistsOnlyTheChosenPeerEvenWhileOffline() {
        val a = peer(first)
        val b = peer(second, connected = false)
        val settings = DisplayAutoAcceptSettings(prefs)
        assertTrue(settings.keepPaired(listOf(a, b)).isEmpty())
        assertTrue(storage.isEmpty())
        assertEquals(setOf(second), settings.set(b, true))
        val restored = DisplayAutoAcceptSettings(prefs)
        assertTrue(restored.set(a, true).isEmpty()) // No pairing snapshot yet.
        assertEquals(setOf(second), restored.keepPaired(listOf(a, peer(second))))
        assertEquals(setOf(first, second), restored.set(a, true))
        assertEquals(setOf(first), restored.set(b, false))
        assertEquals(setOf(first), DisplayAutoAcceptSettings(prefs).keepPaired(listOf(a, b)))
    }

    @Test fun revokeDropsThePinAndRejectsAnOldCardEvenBeforeTheNextRefresh() {
        val a = peer(first)
        val b = peer(second)
        val settings = DisplayAutoAcceptSettings(prefs)
        settings.keepPaired(listOf(a, b))
        settings.set(a, true)
        settings.set(b, true)
        val otherScreen = DisplayAutoAcceptSettings(prefs)
        otherScreen.keepPaired(listOf(a, b))
        assertEquals(setOf(second), settings.revoke(first))
        assertEquals(setOf(second), settings.set(a, true))
        assertTrue(otherScreen.set(b, false).isEmpty())
        assertEquals(setOf(second), settings.set(b, true))
        assertEquals(setOf(second), DisplayAutoAcceptSettings(prefs).keepPaired(listOf(a, b)))
        assertTrue(settings.keepPaired(listOf(a)).isEmpty())
        assertTrue(DisplayAutoAcceptSettings(prefs).keepPaired(listOf(a, b)).isEmpty())
    }

    @Test fun identityChangesInvalidIdsAndMalformedLocalEntriesFailClosed() {
        storage["autoAcceptDisplayPeers"] = setOf("$first:$pin", "bad:$pin", second, "$second:short")
        val settings = DisplayAutoAcceptSettings(prefs)
        val replacement = peer(first, "b".repeat(64))
        val invalid = listOf(peer("bad"), peer(first.uppercase()), peer(second, "short"))
        assertTrue(settings.keepPaired(invalid + replacement).isEmpty())
        for (bad in invalid + peer(first) + peer(second)) assertTrue(settings.set(bad, true).isEmpty())
        assertTrue(storage.values.single().isEmpty())
        assertEquals(setOf(first), settings.set(replacement, true))
        assertTrue(settings.keepPaired(listOf(peer(first))).isEmpty())
        assertTrue(DisplayAutoAcceptSettings(prefs).keepPaired(listOf(replacement)).isEmpty())
    }

    private val policy = DisplayAutoAcceptPolicy()
    private fun attempt(
        id: String = first, offer: String? = "one", enabled: Set<String> = setOf(first, second),
        foreground: Boolean = true, busy: Boolean = false,
    ) = policy.tryAutoAccept(id, offer, enabled, foreground, busy)

    @Test fun blockedOffersAreNotConsumedUntilAnIdleForegroundOptIn() {
        assertFalse(attempt(enabled = emptySet()))
        assertFalse(attempt(enabled = setOf(second)))
        assertFalse(attempt(foreground = false))
        assertFalse(attempt(busy = true))
        assertFalse(attempt(offer = null))
        assertFalse(attempt(offer = ""))
        assertFalse(attempt(offer = "invalid/id"))
        assertFalse(attempt(id = "bad", enabled = setOf("bad")))
        assertTrue(attempt())
        assertFalse(attempt())
    }

    @Test fun launchFailureBackAndManualRetriesNeverReenterButAnotherOfferCanLaunch() {
        assertTrue(attempt())
        assertFalse(attempt())
        assertFalse(attempt(enabled = emptySet()))
        assertFalse(attempt())
        assertTrue(attempt(offer = "two"))
        assertFalse(attempt(offer = "one"))
        assertTrue(attempt(second, "one"))
        policy.markHandled(second, "manual")
        policy.markHandled(second, "manual")
        assertFalse(attempt(second, "manual"))
        assertTrue(attempt(second, "next"))
    }

    @Test fun expiredAndMalformedInvitesAreIgnoredAndLegacyOnesStayReadOnly() {
        fun parse(fields: String) = DisplayInvitation.from(JSONObject("""{"extension":{$fields}}"""))
        assertNull(parse(""" "offer":"one","pending_ms":0 """))
        assertNull(parse(""" "offer":"one","pending_ms":120001 """))
        assertNull(parse(""" "offer":"one","pending_ms":"5" """))
        assertNull(parse(""" "offer":"../bad" """))
        assertEquals(DisplayInvitation("one", false, null), parse(""" "offer":"one" """))
        assertEquals(DisplayInvitation("one", true, 120000L),
            parse(""" "offer":"one","pending_ms":120000,"allow_input":true """))
    }

    @Test fun pollsConnectedOptInsOnlyAndIsolatesAnUnavailablePeer() = runBlocking {
        val reads = mutableSetOf<String>()
        val results = mutableListOf<String>()
        val offline = peer(UUID.randomUUID().toString(), connected = false)
        pollDisplayInvitations(
            listOf(peer(first), offline, peer(second), peer(UUID.randomUUID().toString())),
            setOf(first, second, offline.id), { true },
            read = {
                reads.add(it)
                if (it == first) error("peer disconnected")
                DisplayInvitation("offer", false, null)
            },
        ) { peer, _ -> results.add(peer.id) }
        assertEquals(setOf(first, second), reads)
        assertEquals(listOf(second), results)
    }

    @Test fun simultaneousOffersStopAsSoonAsOneLaunchIsReserved() = runBlocking {
        val peers = List(8) { peer(UUID.randomUUID().toString()) }
        val offered = mutableListOf<String>()
        val reply = CompletableDeferred<DisplayInvitation>()
        var reads = 0
        val poll = launch {
            pollDisplayInvitations(peers, peers.map { it.id }.toSet(), { offered.isEmpty() },
                read = { reads++; reply.await() },
            ) { peer, _ -> offered.add(peer.id) }
        }
        withTimeout(2000) { while (reads < 3) yield() }
        assertEquals(3, reads)
        reply.complete(DisplayInvitation("one", false, null))
        poll.join()
        assertEquals(1, offered.size)
        assertEquals(3, reads)
    }

    @Test fun theQueryTimeCountsAgainstTheRemainingInvitationLifetime() = runBlocking {
        val clock = TestTimeSource()
        val offers = mutableListOf<DisplayInvitation?>()
        pollDisplayInvitations(listOf(peer(first)), setOf(first), { true }, clock,
            read = {
                clock += 25.milliseconds
                DisplayInvitation("expiring", false, 25)
            },
        ) { _, invite -> offers.add(invite) }
        assertNull(offers.single())
    }

    @Test fun pauseAndCancellationSuppressLateResults() = runBlocking {
        for (cancel in listOf(false, true)) {
            var ready = true
            val started = CompletableDeferred<Unit>()
            val reply = CompletableDeferred<DisplayInvitation>()
            val poll = launch {
                pollDisplayInvitations(listOf(peer(first)), setOf(first), { ready },
                    read = { started.complete(Unit); reply.await() },
                ) { _, _ -> fail("Started an Activity after pause") }
            }
            started.await()
            if (cancel) poll.cancelAndJoin() else ready = false
            reply.complete(DisplayInvitation("late", false, null))
            poll.join()
        }
    }
}
