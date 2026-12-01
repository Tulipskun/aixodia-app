package com.tulipskun.aixodia.data.remote

import java.io.DataInputStream
import java.io.InputStream

/**
 * The packets in a device's video stream.
 *
 * The phone encodes its screen as H.264 and frames each packet itself:
 * `[kind][length: 4 bytes big-endian][payload]`, where the kind says whether the
 * payload is the SPS, the PPS, the picture's size, a key frame or a delta. The
 * length is what makes a reader able to read: an encoded delta has no marker that
 * says where it ends, unlike the JPEG frames of the picture stream.
 */
object H264Packets {
    const val KIND_SPS = 1
    const val KIND_PPS = 2
    const val KIND_KEY = 3
    const val KIND_DELTA = 4
    const val KIND_META = 5

    data class Packet(val kind: Int, val payload: ByteArray)

    /**
     * Reads packets until [input] ends, handing each one to [onPacket]. Returns
     * how many arrived; a packet cut off by a dropped connection is not delivered,
     * because half a frame cannot be decoded and pretending otherwise is a torn
     * screen.
     */
    fun read(input: InputStream, onPacket: (Packet) -> Unit): Int {
        val stream = DataInputStream(input.buffered(64 * 1024))
        var delivered = 0
        val header = ByteArray(5)
        while (true) {
            try {
                stream.readFully(header)
            } catch (_: Throwable) {
                break
            }
            val kind = header[0].toInt() and 0xFF
            val length = ((header[1].toInt() and 0xFF) shl 24) or
                ((header[2].toInt() and 0xFF) shl 16) or
                ((header[3].toInt() and 0xFF) shl 8) or
                (header[4].toInt() and 0xFF)
            if (length <= 0 || length > MAX_PACKET) break
            val payload = ByteArray(length)
            try {
                stream.readFully(payload)
            } catch (_: Throwable) {
                break
            }
            onPacket(Packet(kind, payload))
            delivered++
        }
        return delivered
    }

    /** The picture's size, carried as two big-endian ints in a meta packet. */
    fun size(payload: ByteArray): Pair<Int, Int>? {
        if (payload.size < 8) return null
        val width = int(payload, 0)
        val height = int(payload, 4)
        if (width <= 0 || height <= 0) return null
        return width to height
    }

    private fun int(bytes: ByteArray, at: Int): Int =
        ((bytes[at].toInt() and 0xFF) shl 24) or
            ((bytes[at + 1].toInt() and 0xFF) shl 16) or
            ((bytes[at + 2].toInt() and 0xFF) shl 8) or
            (bytes[at + 3].toInt() and 0xFF)

    /** A screen is not a 64 MB packet; anything larger is a stream that is not one. */
    private const val MAX_PACKET = 8 * 1024 * 1024
}
