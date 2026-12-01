package com.tulipskun.aixodia.ui.droidime

import android.media.MediaCodec
import android.media.MediaFormat
import android.view.Surface
import com.tulipskun.aixodia.data.remote.H264Packets
import java.nio.ByteBuffer

/**
 * The phone's video, decoded onto a surface.
 *
 * The viewer is a decoder and nothing else: SPS and PPS are kept until the size
 * is known, then a codec is built for that surface; key and delta packets are
 * queued in the order they arrived, each with a timestamp one frame on from the
 * last, because H.264 needs a monotonic clock and the stream carries no timestamps
 * of its own. A delta that arrives before the first key frame is dropped — it has
 * nothing to be relative to.
 */
class DeviceVideo(var surface: Surface? = null) {
    private var decoder: MediaCodec? = null
    private var sps: ByteArray? = null
    private var pps: ByteArray? = null
    private var pictureSize: Pair<Int, Int>? = null
    private var started = false
    private var clock = 0L

    /** The encoded picture's size, once the stream has said it. */
    fun size(): Pair<Int, Int>? = pictureSize

    /** Hands one packet on. Called from the reader. */
    fun feed(packet: H264Packets.Packet) {
        when (packet.kind) {
            H264Packets.KIND_META -> {
                pictureSize = H264Packets.size(packet.payload)
                configure()
            }
            H264Packets.KIND_SPS -> {
                sps = packet.payload
                configure()
            }
            H264Packets.KIND_PPS -> {
                pps = packet.payload
                configure()
            }
            H264Packets.KIND_KEY -> queue(packet.payload, key = true)
            H264Packets.KIND_DELTA -> queue(packet.payload, key = false)
        }
    }

    /** The surface is ready (or gone): a decoder built without one is built now. */
    fun attach(surface: Surface?) {
        this.surface = surface
        if (surface == null) close() else configure()
    }

    fun close() {
        try { decoder?.stop() } catch (_: Throwable) {}
        try { decoder?.release() } catch (_: Throwable) {}
        decoder = null
        started = false
    }

    private fun configure() {
        val target = surface ?: return
        val dimensions = pictureSize ?: return
        val parameterSps = sps ?: return
        val parameterPps = pps ?: return
        if (decoder != null) return
        val format = MediaFormat.createVideoFormat("video/avc", dimensions.first, dimensions.second).apply {
            setByteBuffer("csd-0", ByteBuffer.wrap(parameterSps))
            setByteBuffer("csd-1", ByteBuffer.wrap(parameterPps))
        }
        decoder = try {
            MediaCodec.createDecoderByType("video/avc").also {
                it.configure(format, target, null, 0)
                it.start()
            }
        } catch (error: Throwable) {
            android.util.Log.w("DeviceVideo", "decoder would not start: ${error.message}")
            close()
            return
        }
        started = false
    }

    private fun queue(payload: ByteArray, key: Boolean) {
        val codec = decoder ?: return
        if (!started && !key) return
        try {
            val index = codec.dequeueInputBuffer(10_000)
            if (index < 0) return
            val buffer = codec.getInputBuffer(index) ?: return
            buffer.clear()
            buffer.put(payload)
            clock += FRAME_MICROS
            codec.queueInputBuffer(index, 0, payload.size, clock, 0)
            started = true
        } catch (error: Throwable) {
            android.util.Log.w("DeviceVideo", "packet dropped: ${error.message}")
        }
    }

    /**
     * Draws whatever the decoder has finished. Called on a tick so a finished
     * picture is never left sitting inside the codec.
     */
    fun drain() {
        val codec = decoder ?: return
        val info = MediaCodec.BufferInfo()
        while (true) {
            val index = try {
                codec.dequeueOutputBuffer(info, 0)
            } catch (_: Throwable) {
                return
            }
            if (index < 0) return
            codec.releaseOutputBuffer(index, true)
        }
    }

    private companion object {
        const val FRAME_MICROS = 33_333L
    }
}
