package io.lanremoteapp.android

import android.content.Context
import android.net.wifi.WifiManager
import android.os.Build
import io.lanremoteapp.android.nativebridge.NativeBridge
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import org.json.JSONArray
import org.json.JSONObject
import java.io.File

/** Video sessions belong to Activity ViewModels. Audio is shared by the visible application. */
internal object PaneFerryClient {
    private var client = 0L

    @Synchronized
    private fun handle(context: Context): Long {
        if (client == 0L) {
            val dir = File(context.noBackupFilesDir, "paneferry")
            val name = Build.MODEL.take(32).filterNot(Char::isISOControl).ifBlank { "Android" }
            client = NativeBridge.nativeCreate(dir.absolutePath, name)
        }
        return client
    }

    private fun acquireMulticastLock(context: Context): WifiManager.MulticastLock? = try {
        context.applicationContext.getSystemService(WifiManager::class.java)
            ?.createMulticastLock("PaneFerry:discovery")?.apply {
                setReferenceCounted(false)
                acquire()
            }
    } catch (_: RuntimeException) {
        // Some emulators and devices have no functioning Wi-Fi service. QUIC can still work.
        null
    }

    private suspend fun <T> query(
        context: Context,
        request: JSONObject,
        multicast: Boolean = false,
        parse: (JSONObject) -> T,
    ) = withContext(Dispatchers.IO) {
        val id = handle(context)
        val lock = if (multicast) acquireMulticastLock(context) else null
        val response = try {
            NativeBridge.nativeClient(id, request.toString())
        } finally {
            try {
                if (lock?.isHeld == true) lock.release()
            } catch (_: RuntimeException) {
                // A disappearing Wi-Fi service must not mask the native call's result.
            }
        }
        parse(JSONObject(response))
    }

    suspend fun status(context: Context) = query(context, op("status"), parse = ::Devices)
    suspend fun overview(context: Context, peer: String) =
        query(context, op("list_remote_overview").put("peer_id", peer), parse = ::Overview)

    suspend fun displayInvitation(context: Context, peer: String) =
        query(context, op("display_extension_status").put("peer_id", peer), parse = DisplayInvitation::from)

    suspend fun discoverLan(context: Context): List<DiscoveredDevice> =
        query(context, op("discover_lan"), multicast = true) { it.objects("devices", ::DiscoveredDevice) }

    suspend fun pair(
        context: Context,
        invitation: String,
        address: String? = null,
        addresses: List<String> = emptyList(),
    ) = query(context, pairRequest(invitation, address, addresses), multicast = true, parse = ::Peer)

    suspend fun edit(context: Context, peer: String, address: String) =
        query(context, op("update_peer_address").put("peer_id", peer).put("address", address)) { Unit }

    suspend fun revoke(context: Context, peer: String) {
        context.systemAudio.stop(peer)
        query(context, op("revoke_peer").put("peer_id", peer)) { Unit }
    }

    fun openAudioOnIo(context: Context, request: String, callbacks: NativeBridge.AudioCallbacks) =
        NativeBridge.nativeOpenAudio(handle(context), request, callbacks)

    // Called inside the session's IO job. Keep ownership in that job until nativeClose,
    // including when the Activity goes away while the blocking open is still running.
    fun openOnIo(context: Context, launch: Launch, callbacks: NativeBridge.Callbacks): Long {
        val id = handle(context)
        return when (launch) {
            is Launch.Window -> NativeBridge.nativeOpenWindow(id, launch.request().toString(), callbacks)
            is Launch.Display -> NativeBridge.nativeOpenDisplay(id, launch.peerId, launch.request().toString(), callbacks)
        }
    }

    fun commandOnIo(session: Long, request: JSONObject): String =
        NativeBridge.nativeCommand(session, request.toString())

    fun closeOnIo(session: Long) = NativeBridge.nativeClose(session)
}

internal fun op(name: String): JSONObject = JSONObject().put("op", name)

internal fun pairRequest(
    invitation: String,
    address: String? = null,
    addresses: List<String> = emptyList(),
): JSONObject {
    val primary = address.orEmpty().trim()
    val routes = pairingCandidates(primary, addresses.asSequence()) ?: throw IllegalArgumentException("invalid_address")
    return op("pair").put("invitation", invitation).apply {
        if (primary.isNotEmpty()) put("address", primary)
        if (routes.isNotEmpty()) put("addresses", JSONArray(routes))
    }
}
