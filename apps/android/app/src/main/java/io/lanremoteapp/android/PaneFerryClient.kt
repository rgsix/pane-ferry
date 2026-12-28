package io.lanremoteapp.android

import android.content.Context
import android.os.Build
import io.lanremoteapp.android.nativebridge.NativeBridge
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import org.json.JSONObject
import java.io.File

/** The client lives for the process. Only session handles belong to an Activity's ViewModel. */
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

    private suspend fun <T> query(context: Context, request: JSONObject, parse: (JSONObject) -> T) =
        withContext(Dispatchers.IO) {
            parse(JSONObject(NativeBridge.nativeClient(handle(context), request.toString())))
        }

    suspend fun status(context: Context) = query(context, op("status"), ::Devices)
    suspend fun overview(context: Context, peer: String) =
        query(context, op("list_remote_overview").put("peer_id", peer), ::Overview)

    suspend fun pair(context: Context, address: String, invitation: String) =
        query(context, op("pair").put("address", address).put("invitation", invitation), ::Peer)

    suspend fun edit(context: Context, peer: String, address: String) =
        query(context, op("update_peer_address").put("peer_id", peer).put("address", address)) { Unit }

    suspend fun revoke(context: Context, peer: String) =
        query(context, op("revoke_peer").put("peer_id", peer)) { Unit }

    // Called inside the session's IO job. Keep ownership in that job until nativeClose,
    // including when the Activity goes away while the blocking open is still running.
    fun openOnIo(context: Context, launch: Launch, callbacks: NativeBridge.Callbacks): Long {
        val id = handle(context)
        return when (launch) {
            is Launch.Window -> NativeBridge.nativeOpenWindow(id, launch.request().toString(), callbacks)
            is Launch.Display -> NativeBridge.nativeOpenDisplay(id, launch.peerId, launch.offer, callbacks)
        }
    }

    fun commandOnIo(session: Long, request: JSONObject): String =
        NativeBridge.nativeCommand(session, request.toString())

    fun closeOnIo(session: Long) = NativeBridge.nativeClose(session)
}

internal fun op(name: String): JSONObject = JSONObject().put("op", name)
