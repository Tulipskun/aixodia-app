package com.tulipskun.aixodia.data.remote

import com.tulipskun.aixodia.DeviceCatalog
import com.tulipskun.aixodia.DeviceEntry
import com.tulipskun.aixodia.EngineCatalog
import com.tulipskun.aixodia.SettingsStore
import java.util.concurrent.TimeUnit
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.withContext
import okhttp3.OkHttpClient
import okhttp3.MediaType.Companion.toMediaType
import okhttp3.Request
import okhttp3.RequestBody.Companion.toRequestBody
import org.json.JSONObject

/**
 * The phones DroidIME runs on, which are not engines and are not listed with them.
 *
 * The list is `GET /api/devices` on the same host the engine list comes from —
 * one gateway, two namespaces — and the only thing asked of a device itself is
 * whether it answers. It answers through the gateway, which attaches the Access
 * service token, so a phone never holds a credential for somebody's device.
 */
/** How long a stream may be silent before the phone is called away. */
private const val STREAM_SILENCE_SECONDS = 15L

class DeviceDirectory(
    private val settings: SettingsStore,
    private val client: OkHttpClient = EngineDirectory.client(),
) {
    /**
     * Reads the list. A gateway that cannot be reached is said out loud rather
     * than drawn as an empty shelf: "no devices" and "I could not ask" are two
     * different things, and only one of them is a fact about the person's phones.
     */
    suspend fun devices(): DeviceRead = withContext(Dispatchers.IO) {
        val base = EngineCatalog.registryUrl(settings.current().daemonUrl)
            ?: return@withContext DeviceRead.Failed("this phone has no gateway address")
        val request = Request.Builder().url("$base/api/devices")
            .header("Accept", "application/json")
            .get()
            .build()
        try {
            client.newCall(request).execute().use { response ->
                if (!response.isSuccessful) {
                    return@withContext DeviceRead.Failed("HTTP ${response.code}")
                }
                DeviceRead.Listing(DeviceCatalog.parse(response.body?.string().orEmpty()))
            }
        } catch (e: CancellationException) {
            // The Droidime list was closed; that is not a device being silent.
            throw e
        } catch (e: Exception) {
            android.util.Log.w("Devices", "listing: $e")
            DeviceRead.Failed("couldn't reach the gateway")
        }
    }

    /** Whether one device answers at all. Its own `/healthz`, through the gateway. */
    suspend fun health(id: String): Boolean = withContext(Dispatchers.IO) {
        val base = EngineCatalog.registryUrl(settings.current().daemonUrl) ?: return@withContext false
        val request = Request.Builder().url("$base/api/devices/$id/healthz")
            .header("Accept", "application/json")
            .get()
            .build()
        try {
            client.newCall(request).execute().use { it.isSuccessful }
        } catch (_: Exception) {
            false
        }
    }

    /**
     * The device's screen, drawn by its own MCP server. PNG bytes, or null when
     * the phone did not answer. The picture is taken by the gateway, which holds
     * the Access service token, so this app never keeps a key to somebody's phone.
     */
    suspend fun screen(id: String): ByteArray? = withContext(Dispatchers.IO) {
        val base = EngineCatalog.registryUrl(settings.current().daemonUrl) ?: return@withContext null
        val request = Request.Builder().url("$base/api/devices/$id/screen")
            .header("Accept", "image/png")
            .get()
            .build()
        try {
            client.newCall(request).execute().use { response ->
                if (!response.isSuccessful) return@use null
                response.body?.bytes()
            }
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            android.util.Log.w("Devices", "screen $id: $e")
            null
        }
    }

    /**
     * The device's own live picture: every frame the phone sends, as it arrives,
     * until the pane goes away or the phone stops sending.
     *
     * This is not the same question as [screen]. One screenshot per request costs
     * a whole round trip per frame — measured at 1.2-1.7 s through the gateway —
     * so a pane built out of them shows still pictures with a lag on each one.
     * The stream is one connection that keeps delivering frames at whatever rate
     * the phone can take them, and the reading of its parts is [JpegFrames]'.
     *
     * Returns false when the phone would not stream at all, so a caller can say
     * so instead of showing an empty pane.
     */
    suspend fun stream(id: String, onFrame: (ByteArray) -> Unit): Boolean = withContext(Dispatchers.IO) {
        val base = EngineCatalog.registryUrl(settings.current().daemonUrl) ?: return@withContext false
        val request = Request.Builder().url("$base/api/devices/$id/stream")
            .header("Accept", "multipart/x-mixed-replace")
            .get()
            .build()
        // A stream is open for as long as it is watched, so the read timeout is
        // the only thing that can call a silent phone dead.
        val streaming = client.newBuilder()
            .readTimeout(STREAM_SILENCE_SECONDS, TimeUnit.SECONDS)
            .build()
        val call = streaming.newCall(request)
        // Closing the pane cancels this coroutine; cancelling the call is what
        // stops the blocking read, so a closed pane does not keep reading a
        // thread's worth of frames nobody draws.
        currentCoroutineContext()[Job]?.invokeOnCompletion { call.cancel() }
        try {
            call.execute().use { response ->
                if (!response.isSuccessful) return@use false
                val body = response.body ?: return@use false
                JpegFrames.read(body.byteStream(), onFrame)
                true
            }
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            android.util.Log.w("Devices", "stream $id: $e")
            false
        }
    }

    /**
     * The device's screen as video: encoded packets as the phone makes them.
     *
     * The picture stream paints JPEGs, which costs a capture and a copy per frame
     * on the phone — about three frames a second. This is the phone's own encoder,
     * fed by the display, so the pane can show motion. False means the phone has
     * no projection running, and the caller should fall back to pictures.
     */
    suspend fun video(id: String, onPacket: (H264Packets.Packet) -> Unit): Boolean =
        withContext(Dispatchers.IO) {
            val base = EngineCatalog.registryUrl(settings.current().daemonUrl) ?: return@withContext false
            val request = Request.Builder().url("$base/api/devices/$id/stream.h264")
                .header("Accept", "application/x-droidime-h264")
                .get()
                .build()
            val streaming = client.newBuilder()
                .readTimeout(STREAM_SILENCE_SECONDS, TimeUnit.SECONDS)
                .build()
            val call = streaming.newCall(request)
            currentCoroutineContext()[Job]?.invokeOnCompletion { call.cancel() }
            try {
                call.execute().use { response ->
                    if (!response.isSuccessful) return@use false
                    val body = response.body ?: return@use false
                    H264Packets.read(body.byteStream(), onPacket)
                    true
                }
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                android.util.Log.w("Devices", "video $id: $e")
                false
            }
        }

    /** The device's own idea of its screen size, in the pixels a tap speaks. */
    suspend fun screenSize(id: String): Pair<Int, Int>? =
        tool(id, "screen_size", JSONObject())?.let { DeviceTools.size(it) }

    /** One touch on a device, in its own pixels. True when the phone took it. */
    suspend fun tap(id: String, x: Int, y: Int): Boolean =
        tool(id, "tap", JSONObject().put("x", x).put("y", y)) != null

    /**
     * A drag on the device: from ([x1], [y1]) to ([x2], [y2]), over
     * [durationMs]. A phone scrolls by being swiped, so this is the verb that
     * makes a screen usable — a pane that can only tap can open a list and never
     * move it.
     */
    suspend fun swipe(
        id: String,
        x1: Int,
        y1: Int,
        x2: Int,
        y2: Int,
        durationMs: Int,
    ): Boolean = tool(
        id,
        "swipe",
        JSONObject()
            .put("x1", x1).put("y1", y1)
            .put("x2", x2).put("y2", y2)
            .put("duration_ms", durationMs),
    ) != null

    /**
     * One tool call on a device, answered as its raw body or null.
     *
     * Every verb here is the same request with a different name and arguments,
     * so the gateway's address, the headers and the failure are said once. The
     * answer is returned whole: what different callers need from it — a size, a
     * confirmation — is [DeviceTools]' business, not this one's.
     */
    private suspend fun tool(id: String, name: String, arguments: JSONObject): String? =
        withContext(Dispatchers.IO) {
            val base = EngineCatalog.registryUrl(settings.current().daemonUrl) ?: return@withContext null
            val body = JSONObject().put("name", name).put("arguments", arguments).toString()
            val request = Request.Builder().url("$base/api/devices/$id/tool")
                .header("Accept", "application/json")
                .header("Content-Type", "application/json")
                .post(body.toRequestBody("application/json".toMediaType()))
                .build()
            try {
                client.newCall(request).execute().use { response ->
                    if (!response.isSuccessful) return@use null
                    response.body?.string()
                }
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                android.util.Log.w("Devices", "$name $id: $e")
                null
            }
        }

    /** Two answers, because an empty list is only one of them. */
    sealed interface DeviceRead {
        data class Listing(val devices: List<DeviceEntry>) : DeviceRead
        data class Failed(val reason: String) : DeviceRead
    }
}
