package com.tulipskun.aixodia.ui.screen

import android.graphics.SurfaceTexture
import android.media.MediaCodec
import android.media.MediaFormat
import android.os.Handler
import android.os.HandlerThread
import android.os.Looper
import android.os.SystemClock
import android.util.Log
import android.view.Surface
import android.view.TextureView
import java.nio.ByteBuffer

/**
 * Decodes the H.264 stream onto a Surface.
 *
 * The engine sends Annex B access units, which is what MediaCodec reads, so there
 * is no conversion between the wire and the decoder. Frames are fed one at a
 * time on a thread of their own: decoding a 720p frame takes a few milliseconds
 * and doing it on the main thread would stutter the touch handling that has to
 * stay immediate.
 *
 * The UI owns the stream size and the attached texture. All codec operations,
 * including release, run on that texture's worker in order.
 */
class VideoSurface(
    private val onPictureChanged: (Boolean) -> Unit,
    private val onNeedKeyframe: () -> Unit = {},
) {
    private val mainHandler by lazy { Handler(Looper.getMainLooper()) }
    private var output: Output? = null
    private var decoder: Decoder? = null
    private var width = 0
    private var height = 0

    fun textureListener(): TextureView.SurfaceTextureListener = object : TextureView.SurfaceTextureListener {
        private var target: Output? = null

        override fun onSurfaceTextureAvailable(texture: SurfaceTexture, width: Int, height: Int) {
            val attached = Output(texture)
            target = attached
            output = attached
            start()
        }

        override fun onSurfaceTextureSizeChanged(texture: SurfaceTexture, width: Int, height: Int) = Unit

        override fun onSurfaceTextureDestroyed(texture: SurfaceTexture): Boolean {
            val attached = target ?: return true
            if (output === attached) {
                stopDecoder()
                output = null
            }
            target = null
            // Take ownership of the texture so it stays valid until the worker
            // has released the codec and its Surface.
            attached.close()
            return false
        }

        override fun onSurfaceTextureUpdated(texture: SurfaceTexture) {
            val active = decoder ?: return
            if (target !== active.output || active.cancelled || active.pictureShown) return
            val first = active.firstFrameTimestamp ?: return
            // The callback runs during draw, before the render thread applies
            // the texture update. Check the latched timestamp after that draw.
            mainHandler.post {
                if (decoder === active && !active.cancelled && !active.pictureShown && texture.timestamp >= first) {
                    active.pictureShown = true
                    onPictureChanged(true)
                }
            }
        }
    }

    fun sizeTo(width: Int, height: Int) {
        if (this.width == width && this.height == height) return
        this.width = width
        this.height = height
        start()
    }

    fun submit(accessUnit: ByteArray, keyframe: Boolean, seq: Long) {
        val active = decoder ?: return
        active.output.handler.postAtTime(
            { active.decode(accessUnit, keyframe, seq) },
            active,
            SystemClock.uptimeMillis(),
        )
    }

    fun stop() {
        width = 0
        height = 0
        stopDecoder()
    }

    private fun start(minInputSize: Int = 0) {
        stopDecoder()
        val target = output ?: return
        if (width <= 0 || height <= 0) return
        decoder = Decoder(target, width, height, minInputSize)
        // A frame requested at hello can arrive before the texture exists.
        onNeedKeyframe()
    }

    private fun stopDecoder() {
        val active = decoder ?: return
        decoder = null
        active.cancelled = true
        active.output.handler.removeCallbacksAndMessages(active)
        active.output.handler.post { active.release() }
        onPictureChanged(false)
    }

    private class Output(private val texture: SurfaceTexture) {
        val surface = Surface(texture)
        private val thread = HandlerThread("aixodia-video").also { it.start() }
        val handler = Handler(thread.looper)

        fun close() {
            handler.post {
                surface.release()
                texture.release()
            }
            thread.quitSafely()
        }
    }

    private inner class Decoder(
        val output: Output,
        private val width: Int,
        private val height: Int,
        private val minInputSize: Int,
    ) {
        @Volatile var cancelled = false
        @Volatile var firstFrameTimestamp: Long? = null
            private set
        var pictureShown = false // Set by TextureView on the main thread.

        private var codec: MediaCodec? = null
        private var awaitingKeyframe = true
        private var expectedSeq: Long? = null
        private var frameTime = 0L
        private val info = MediaCodec.BufferInfo()

        private fun openCodec(accessUnit: ByteArray): MediaCodec? {
            val (sps, pps) = parameterSets(accessUnit) ?: return null
            return try {
                val format = MediaFormat.createVideoFormat(MIME, width, height).apply {
                    setByteBuffer("csd-0", ByteBuffer.wrap(sps))
                    setByteBuffer("csd-1", ByteBuffer.wrap(pps))
                    setInteger(MediaFormat.KEY_MAX_INPUT_SIZE, maxOf(width * height, minInputSize, accessUnit.size))
                }
                val created = MediaCodec.createDecoderByType(MIME)
                codec = created
                created.configure(format, output.surface, null, 0)
                created.start()
                created
            } catch (error: Exception) {
                Log.w(TAG, "could not start h264 decoder for ${width}x$height", error)
                release()
                null
            }
        }

        fun decode(accessUnit: ByteArray, keyframe: Boolean, seq: Long) {
            if (cancelled) return
            val next = expectedSeq
            expectedSeq = (seq + 1) and SEQUENCE_MASK
            if (next != null && seq != next && !keyframe && !awaitingKeyframe) requestKeyframe()
            if (needsKeyframe(awaitingKeyframe, keyframe)) return
            val active = codec ?: openCodec(accessUnit) ?: return

            try {
                val input = active.dequeueInputBuffer(TIMEOUT_US)
                if (input < 0) {
                    drain(active, 0)
                    requestKeyframe()
                    return
                }
                val buffer = checkNotNull(active.getInputBuffer(input))
                buffer.clear()
                if (buffer.remaining() < accessUnit.size) {
                    Log.w(TAG, "h264 access unit exceeds the decoder input buffer")
                    restart(accessUnit.size)
                    return
                }
                buffer.put(accessUnit)
                frameTime += FRAME_INTERVAL_US
                active.queueInputBuffer(input, 0, accessUnit.size, frameTime, 0)
                awaitingKeyframe = false
                drain(active, TIMEOUT_US)
            } catch (error: Exception) {
                Log.w(TAG, "h264 decode failed", error)
                restart(minInputSize)
            }
        }

        private fun drain(codec: MediaCodec, waitUs: Long) {
            var timeoutUs = waitUs
            while (!cancelled) {
                val index = codec.dequeueOutputBuffer(info, timeoutUs)
                when {
                    index >= 0 -> {
                        if (info.size > 0) {
                            val timestamp = System.nanoTime()
                            if (firstFrameTimestamp == null) firstFrameTimestamp = timestamp
                            codec.releaseOutputBuffer(index, timestamp)
                        } else {
                            codec.releaseOutputBuffer(index, false)
                        }
                        timeoutUs = 0
                    }
                    index == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED -> Unit
                    else -> return
                }
            }
        }

        private fun requestKeyframe() {
            awaitingKeyframe = true
            onMain(onNeedKeyframe)
        }

        private fun restart(minInputSize: Int) {
            cancelled = true
            onMain { this@VideoSurface.start(minInputSize) }
        }

        private fun onMain(action: () -> Unit) {
            mainHandler.post { if (decoder === this) action() }
        }

        fun release() {
            try {
                codec?.release()
            } catch (error: IllegalStateException) {
                Log.w(TAG, "could not release h264 decoder", error)
            } finally {
                codec = null
            }
        }
    }

    /**
     * Whether an access unit has to be dropped because the decoder has no
     * picture it can predict from. Kept on its own so the decision that leaves
     * a reopened pane black is a tested one rather than a line in a thread.
     */
    internal fun needsKeyframe(awaiting: Boolean, keyframe: Boolean): Boolean =
        awaiting && !keyframe

    companion object {
        /** A cold decoder needs both parameter sets and an IDR in the same access unit. */
        internal fun parameterSets(accessUnit: ByteArray): Pair<ByteArray, ByteArray>? {
            var sps: ByteArray? = null
            var pps: ByteArray? = null
            var start = startCode(accessUnit, 0)
            while (start < accessUnit.size) {
                val header = start + if (accessUnit[start + 2] == 1.toByte()) 3 else 4
                if (header >= accessUnit.size) break
                val nalType = accessUnit[header].toInt() and NAL_TYPE_MASK
                if (nalType == NAL_IDR) {
                    return if (sps != null && pps != null) sps to pps else null
                }
                val end = startCode(accessUnit, header + 1)
                if (end > header + 1) {
                    when (nalType) {
                        NAL_SPS -> sps = CSD_START_CODE + accessUnit.copyOfRange(header, end)
                        NAL_PPS -> pps = CSD_START_CODE + accessUnit.copyOfRange(header, end)
                    }
                }
                start = end
            }
            return null
        }

        private fun startCode(bytes: ByteArray, from: Int): Int {
            for (offset in from until bytes.size - 2) {
                if (bytes[offset] != 0.toByte() || bytes[offset + 1] != 0.toByte()) continue
                if (bytes[offset + 2] == 1.toByte()) return offset
                if (offset + 3 < bytes.size && bytes[offset + 2] == 0.toByte() && bytes[offset + 3] == 1.toByte()) {
                    return offset
                }
            }
            return bytes.size
        }

        private val CSD_START_CODE = byteArrayOf(0, 0, 0, 1)
        private const val NAL_TYPE_MASK = 0x1f
        private const val NAL_IDR = 5
        private const val NAL_SPS = 7
        private const val NAL_PPS = 8
        private const val TAG = "AixodiaVideo"
        private const val MIME = "video/avc"
        /** The engine's frame counter wraps at 32 bits. */
        private const val SEQUENCE_MASK = 0xffff_ffffL
        /** How long to wait for a decoder buffer before giving up on this frame. */
        private const val TIMEOUT_US = 10_000L
        /** A nominal frame interval for the decoder's ordering. */
        private const val FRAME_INTERVAL_US = 16_666L
    }
}
