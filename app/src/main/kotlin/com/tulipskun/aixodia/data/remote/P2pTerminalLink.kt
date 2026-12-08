package com.tulipskun.aixodia.data.remote

import android.content.Context
import android.util.Log
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.delay
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.suspendCancellableCoroutine
import kotlinx.coroutines.withContext
import okhttp3.MediaType.Companion.toMediaType
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.RequestBody.Companion.toRequestBody
import okio.ByteString.Companion.toByteString
import org.json.JSONObject
import org.webrtc.DataChannel
import org.webrtc.IceCandidate
import org.webrtc.MediaConstraints
import org.webrtc.PeerConnection
import org.webrtc.PeerConnectionFactory
import org.webrtc.SessionDescription
import org.webrtc.SdpObserver
import java.nio.ByteBuffer
import java.util.concurrent.TimeUnit
import kotlin.coroutines.resume

private const val TAG = "P2pTerminal"

/** One tab's wire, whichever transport won the dial: the WebSocket, or a
 *  WebRTC data channel. Sends report whether the bytes were queued. */
internal interface TabTransport {
    fun sendBytes(bytes: ByteArray): Boolean
    fun sendText(text: String): Boolean
    fun close()
}

internal class WsTabTransport(private val ws: okhttp3.WebSocket) : TabTransport {
    override fun sendBytes(bytes: ByteArray): Boolean = ws.send(bytes.toByteString())
    override fun sendText(text: String): Boolean = ws.send(text)
    override fun close() {
        ws.close(1000, "client closed")
    }
}

internal class DcTabTransport(
    private val pc: PeerConnection,
    private val dc: DataChannel,
) : TabTransport {
    override fun sendBytes(bytes: ByteArray): Boolean = try {
        dc.state() == DataChannel.State.OPEN &&
            dc.send(DataChannel.Buffer(ByteBuffer.wrap(bytes), true))
    } catch (_: Throwable) {
        false
    }

    override fun sendText(text: String): Boolean = try {
        dc.state() == DataChannel.State.OPEN &&
            dc.send(DataChannel.Buffer(ByteBuffer.wrap(text.toByteArray(Charsets.UTF_8)), false))
    } catch (_: Throwable) {
        false
    }

    override fun close() {
        try {
            dc.unregisterObserver()
        } catch (_: Throwable) {
        }
        try {
            dc.close()
        } catch (_: Throwable) {
        }
        try {
            pc.close()
        } catch (_: Throwable) {
        }
        try {
            pc.dispose()
        } catch (_: Throwable) {
        }
    }
}

/** Where a data channel's frames go: the same handlers the WebSocket
 *  listener feeds, so ready/exit/output semantics are transport-blind. */
internal interface P2pCallbacks {
    fun onBytes(bytes: ByteArray)
    fun onText(text: String)
    fun onClosed()
}

internal sealed interface P2pDialResult {
    class Connected(val transport: DcTabTransport) : P2pDialResult

    /** [unsupported] is set when the engine answered that it has no such
     *  route (an older build): retrying P2P against it every dial would
     *  only tax the fallback path. */
    class Failed(val unsupported: Boolean) : P2pDialResult
}

/** The one process-wide factory. Native init is once-only per process, and
 *  optional here: any failure (no library on this device, a JVM unit test)
 *  reads as "no P2P" rather than a dead terminal. */
internal object P2pFactoryHolder {
    @Volatile
    private var factory: PeerConnectionFactory? = null

    @Synchronized
    fun get(context: Context): PeerConnectionFactory? {
        factory?.let { return it }
        return try {
            PeerConnectionFactory.initialize(
                PeerConnectionFactory.InitializationOptions.builder(context.applicationContext)
                    .createInitializationOptions(),
            )
            // Data channels only: no video factories are configured, so no
            // EglBase is created for a surface this app never draws to.
            PeerConnectionFactory.builder()
                .createPeerConnectionFactory()
                .also { factory = it }
        } catch (t: Throwable) {
            Log.w(TAG, "webrtc factory unavailable", t)
            null
        }
    }
}

internal sealed interface P2pSignalAnswer {
    class Answer(val sdp: String) : P2pSignalAnswer
    data object Unsupported : P2pSignalAnswer
    data object Failed : P2pSignalAnswer
}

/**
 * The signaling exchange with the engine: one authenticated POST carrying
 * the complete offer, answered with the complete answer. Blocking by
 * design — the dialer calls it on Dispatchers.IO — so a unit test can drive
 * it against an in-memory transport with no native WebRTC involved.
 */
internal object P2pSignaling {
    fun exchange(
        client: OkHttpClient,
        daemonUrl: String,
        authToken: String,
        offerSdp: String,
        terminalId: String,
        cols: Int,
        rows: Int,
    ): P2pSignalAnswer {
        val base = daemonUrl.trim().trimEnd('/')
        if (base.isBlank() || authToken.isBlank()) return P2pSignalAnswer.Failed
        val body = JSONObject()
            .put("sdp", offerSdp)
            .put("terminal_id", terminalId)
            .put("cols", cols)
            .put("rows", rows)
            .toString()
        val signalingClient = client.newBuilder()
            .connectTimeout(10, TimeUnit.SECONDS)
            .readTimeout(10, TimeUnit.SECONDS)
            .callTimeout(15, TimeUnit.SECONDS)
            .build()
        val req = Request.Builder()
            .url("$base/api/p2p/terminal")
            .header("Authorization", "Bearer $authToken")
            .header("Content-Type", "application/json")
            .header("Accept", "application/json")
            .post(body.toRequestBody("application/json".toMediaType()))
            .build()
        return try {
            signalingClient.newCall(req).execute().use { r ->
                if (r.code == 404 || r.code == 405) {
                    P2pSignalAnswer.Unsupported
                } else if (!r.isSuccessful) {
                    Log.i(TAG, "signaling HTTP ${r.code}")
                    P2pSignalAnswer.Failed
                } else {
                    val sdp = JSONObject(r.body?.string().orEmpty()).optString("sdp")
                    if (sdp.isBlank()) P2pSignalAnswer.Failed else P2pSignalAnswer.Answer(sdp)
                }
            }
        } catch (t: Throwable) {
            Log.i(TAG, "signaling failed: ${t.message}")
            P2pSignalAnswer.Failed
        }
    }
}

/**
 * Dials one terminal tab over WebRTC: complete SDPs are exchanged through
 * the engine's authenticated signaling endpoint (the same bearer the
 * ticket fetch spends), then the data channel carries the stream directly
 * when ICE can pair the sides. No TURN by design in this experiment — a
 * pair ICE cannot connect simply falls back to the tunnel WebSocket.
 */
internal class P2pDialer(private val client: OkHttpClient) {

    suspend fun dial(
        context: Context,
        daemonUrl: String,
        authToken: String,
        terminalId: String,
        cols: Int,
        rows: Int,
        callbacks: P2pCallbacks,
    ): P2pDialResult {
        val factory = P2pFactoryHolder.get(context) ?: return P2pDialResult.Failed(unsupported = true)
        val pcObserver = object : PeerConnection.Observer {
            override fun onSignalingChange(state: PeerConnection.SignalingState) {}
            override fun onIceConnectionChange(state: PeerConnection.IceConnectionState) {}
            override fun onIceConnectionReceivingChange(receiving: Boolean) {}
            override fun onIceGatheringChange(state: PeerConnection.IceGatheringState) {}
            override fun onIceCandidate(candidate: IceCandidate) {}
            override fun onIceCandidatesRemoved(candidates: Array<IceCandidate>) {}
            @Suppress("DEPRECATION")
            override fun onAddStream(stream: org.webrtc.MediaStream) {}
            override fun onRemoveStream(stream: org.webrtc.MediaStream) {}
            override fun onDataChannel(channel: DataChannel) {}
            override fun onRenegotiationNeeded() {}
            override fun onAddTrack(receiver: org.webrtc.RtpReceiver, streams: Array<out org.webrtc.MediaStream>) {}
            override fun onConnectionChange(state: PeerConnection.PeerConnectionState) {
                if (state == PeerConnection.PeerConnectionState.FAILED ||
                    state == PeerConnection.PeerConnectionState.CLOSED
                ) {
                    callbacks.onClosed()
                }
            }
        }
        val iceServers = listOf(
            PeerConnection.IceServer.builder("stun:stun.l.google.com:19302").createIceServer(),
        )
        val pc = try {
            factory.createPeerConnection(PeerConnection.RTCConfiguration(iceServers), pcObserver)
        } catch (t: Throwable) {
            Log.w(TAG, "peer connection create failed", t)
            null
        } ?: return P2pDialResult.Failed(unsupported = true)

        fun cleanupOnFail(): P2pDialResult.Failed {
            try { pc.close() } catch (_: Throwable) {}
            try { pc.dispose() } catch (_: Throwable) {}
            return P2pDialResult.Failed(unsupported = false)
        }

        val dc = try {
            pc.createDataChannel(TERMINAL_LABEL, DataChannel.Init().apply { ordered = true })
        } catch (t: Throwable) {
            Log.w(TAG, "data channel create failed", t)
            null
        } ?: return cleanupOnFail()

        dc.registerObserver(object : DataChannel.Observer {
            override fun onBufferedAmountChange(previousAmount: Long) {}
            override fun onStateChange() {
                if (dc.state() == DataChannel.State.CLOSED) callbacks.onClosed()
            }

            override fun onMessage(buffer: DataChannel.Buffer) {
                val bytes = ByteArray(buffer.data.remaining()).also { buffer.data.get(it) }
                if (buffer.binary) {
                    callbacks.onBytes(bytes)
                } else {
                    callbacks.onText(bytes.toString(Charsets.UTF_8))
                }
            }
        })

        return try {
            val offer = suspendCancellableCoroutine<SessionDescription?> { cont ->
                pc.createOffer(object : SdpObserver {
                    override fun onCreateSuccess(desc: SessionDescription) {
                        if (cont.isActive) cont.resume(desc)
                    }

                    override fun onCreateFailure(error: String?) {
                        if (cont.isActive) cont.resume(null)
                    }

                    override fun onSetSuccess() {}
                    override fun onSetFailure(error: String?) {}
                }, MediaConstraints())
            } ?: return cleanupOnFail().also { dcSafeClose(dc) }

            val localSet = suspendCancellableCoroutine { cont ->
                pc.setLocalDescription(object : SdpObserver {
                    override fun onCreateSuccess(desc: SessionDescription) {}
                    override fun onSetSuccess() {
                        if (cont.isActive) cont.resume(true)
                    }

                    override fun onCreateFailure(error: String?) {}
                    override fun onSetFailure(error: String?) {
                        if (cont.isActive) cont.resume(false)
                    }
                }, offer)
            }
            if (localSet != true) return cleanupOnFail().also { dcSafeClose(dc) }

            // Non-trickle: the offer is only complete once gathering is.
            var waited = 0L
            while (pc.iceGatheringState() != PeerConnection.IceGatheringState.COMPLETE && waited < 3_000L) {
                currentCoroutineContext().ensureActive()
                delay(100)
                waited += 100
            }
            val localSdp = pc.localDescription?.description
            if (localSdp.isNullOrBlank()) return cleanupOnFail().also { dcSafeClose(dc) }
            val offerSdp: String = localSdp

            val answer = withContext(Dispatchers.IO) {
                P2pSignaling.exchange(client, daemonUrl, authToken, offerSdp, terminalId, cols, rows)
            }
            when (answer) {
                is P2pSignalAnswer.Answer -> {
                    val remoteSet = suspendCancellableCoroutine { cont ->
                        pc.setRemoteDescription(object : SdpObserver {
                            override fun onCreateSuccess(desc: SessionDescription) {}
                            override fun onSetSuccess() {
                                if (cont.isActive) cont.resume(true)
                            }

                            override fun onCreateFailure(error: String?) {}
                            override fun onSetFailure(error: String?) {
                                if (cont.isActive) cont.resume(false)
                            }
                        }, SessionDescription(SessionDescription.Type.ANSWER, answer.sdp))
                    }
                    if (remoteSet != true) return cleanupOnFail().also { dcSafeClose(dc) }
                }

                is P2pSignalAnswer.Unsupported -> {
                    try { dc.unregisterObserver() } catch (_: Throwable) {}
                    try { pc.close() } catch (_: Throwable) {}
                    try { pc.dispose() } catch (_: Throwable) {}
                    return P2pDialResult.Failed(unsupported = true)
                }

                P2pSignalAnswer.Failed -> return cleanupOnFail().also { dcSafeClose(dc) }
            }

            // Await the channel opening: ICE pairing decides it, and the
            // tunnel fallback is what a failure here costs.
            var waitedOpen = 0L
            while (dc.state() != DataChannel.State.OPEN && waitedOpen < 8_000L) {
                currentCoroutineContext().ensureActive()
                if (dc.state() == DataChannel.State.CLOSED) break
                delay(100)
                waitedOpen += 100
            }
            if (dc.state() != DataChannel.State.OPEN) {
                Log.i(TAG, "data channel never opened (state=${dc.state()}); falling back")
                return cleanupOnFail().also { dcSafeClose(dc) }
            }
            P2pDialResult.Connected(DcTabTransport(pc, dc))
        } catch (e: kotlinx.coroutines.CancellationException) {
            dcSafeClose(dc)
            try { pc.close() } catch (_: Throwable) {}
            try { pc.dispose() } catch (_: Throwable) {}
            throw e
        } catch (t: Throwable) {
            Log.w(TAG, "p2p dial failed", t)
            dcSafeClose(dc)
            cleanupOnFail()
        }
    }

    private fun dcSafeClose(dc: DataChannel) {
        try {
            dc.unregisterObserver()
        } catch (_: Throwable) {
        }
        try {
            dc.close()
        } catch (_: Throwable) {
        }
    }

    companion object {
        const val TERMINAL_LABEL = "terminal"
    }
}
