package io.lanremoteapp.android

import android.content.SharedPreferences
import androidx.core.content.edit
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Semaphore
import kotlinx.coroutines.sync.withPermit
import org.json.JSONObject
import kotlin.time.TimeSource

private const val DISPLAY_PEERS = "autoAcceptDisplayPeers"
private val peerUuid = Regex("[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}")
private val certificatePin = Regex("[0-9a-f]{64}")
private val offerId = Regex("[A-Za-z0-9_-]{1,100}")

// Main thread only. Only the authenticated local status supplies pins. The
// preference is inert until that status has confirmed the current pairing.
internal class DisplayAutoAcceptSettings(private val prefs: SharedPreferences) {
    private var paired = emptyMap<String, String>()

    private fun update(change: (Set<String>) -> Set<String>): Set<String> {
        // Read the current value on every edit. An older screen must not
        // restore another peer's preference from its previous snapshot.
        val saved = try {
            prefs.getStringSet(DISPLAY_PEERS, null).orEmpty()
        } catch (_: ClassCastException) {
            emptySet()
        }
        val entries = change(saved)
        if (entries != saved) prefs.edit { putStringSet(DISPLAY_PEERS, entries) }
        return paired.filter { (id, pin) -> "$id:$pin" in entries }.keys
    }

    fun keepPaired(peers: List<Peer>): Set<String> {
        paired = peers.filter { peerUuid.matches(it.id) && certificatePin.matches(it.fingerprint) }
            .associate { it.id to it.fingerprint }
        val valid = paired.mapTo(mutableSetOf()) { (id, pin) -> "$id:$pin" }
        return update { it.intersect(valid) }
    }

    fun set(peer: Peer, enabled: Boolean): Set<String> {
        val entry = "${peer.id}:${peer.fingerprint}"
        return update {
            when {
                paired[peer.id] != peer.fingerprint -> it
                enabled -> it + entry
                else -> it - entry
            }
        }
    }

    fun revoke(peerId: String): Set<String> {
        paired = paired - peerId
        return update { saved -> saved.filterNotTo(mutableSetOf()) { it.substringBefore(':') == peerId } }
    }
}

internal class DisplayAutoAcceptPolicy {
    private val handled = mutableSetOf<Pair<String, String>>()

    // Do not evict an older ID and accidentally replay it. At saturation
    // automatic launches stop for this process, manual retries still work.
    fun markHandled(peerId: String, offer: String): Boolean =
        handled.size < 4096 && peerUuid.matches(peerId) && offerId.matches(offer) && handled.add(peerId to offer)

    fun tryAutoAccept(
        peerId: String,
        offer: String?,
        enabledPeers: Set<String>,
        isForeground: Boolean,
        isLaunchingOrBusy: Boolean,
    ): Boolean = isForeground && !isLaunchingOrBusy && peerId in enabledPeers &&
        offer != null && markHandled(peerId, offer)
}

internal data class DisplayInvitation(val offer: String, val allowInput: Boolean, val pendingMs: Long?) {
    companion object {
        fun from(data: JSONObject): DisplayInvitation? {
            val extension = data.optJSONObject("extension") ?: return null
            val offer = extension.text("offer")?.takeIf(offerId::matches) ?: return null
            val remaining = if (extension.isNull("pending_ms")) null
                else (extension.opt("pending_ms") as? Number)?.toLong()?.takeIf { it in 1..120_000 } ?: return null
            return DisplayInvitation(offer, extension.opt("allow_input") == true, remaining)
        }
    }
}

// Only connected opted-in peers get a query. Bound concurrent JNI work and
// isolate failures so one slow/offline device cannot suppress another invite.
internal suspend fun pollDisplayInvitations(
    peers: List<Peer>,
    enabledPeers: Set<String>,
    available: () -> Boolean,
    clock: TimeSource = TimeSource.Monotonic,
    read: suspend (String) -> DisplayInvitation?,
    result: (Peer, DisplayInvitation?) -> Unit,
) = coroutineScope {
    val permits = Semaphore(3)
    for (peer in peers) {
        if (!peer.connected || peer.id !in enabledPeers) continue
        launch {
            permits.withPermit {
                if (!available()) return@withPermit
                val started = clock.markNow()
                val invite = try {
                    read(peer.id)
                } catch (e: CancellationException) {
                    throw e
                } catch (_: Exception) {
                    return@withPermit
                }
                ensureActive()
                if (!available()) return@withPermit
                result(peer, invite?.takeIf {
                    it.pendingMs == null || started.elapsedNow().inWholeMilliseconds < it.pendingMs
                })
            }
        }
    }
}
