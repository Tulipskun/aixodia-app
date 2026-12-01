package com.tulipskun.aixodia.data.remote

import java.io.ByteArrayInputStream
import java.io.ByteArrayOutputStream
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

/** Reading the phone's own video packets, where a length is the only boundary. */
class H264PacketsTest {

    private fun packet(kind: Int, payload: ByteArray): ByteArray {
        val length = payload.size
        return byteArrayOf(
            kind.toByte(),
            (length ushr 24).toByte(),
            (length ushr 16).toByte(),
            (length ushr 8).toByte(),
            length.toByte(),
        ) + payload
    }

    /** Size, parameter sets, a key frame: each arrives whole and in order. */
    @Test
    fun every_packet_comes_out_whole_and_in_order() {
        val body = packet(H264Packets.KIND_META, byteArrayOf(0, 0, 2, 208.toByte(), 0, 0, 5, 0))
        val sps = packet(H264Packets.KIND_SPS, byteArrayOf(0x67, 0x42, 0x00))
        val key = packet(H264Packets.KIND_KEY, ByteArray(64) { it.toByte() })
        val seen = mutableListOf<H264Packets.Packet>()

        val delivered = H264Packets.read(ByteArrayInputStream(body + sps + key)) { seen.add(it) }

        assertEquals(3, delivered)
        assertEquals(H264Packets.KIND_META, seen[0].kind)
        assertEquals(720 to 1280, H264Packets.size(seen[0].payload))
        assertArrayEquals(byteArrayOf(0x67, 0x42, 0x00), seen[1].payload)
        assertArrayEquals(ByteArray(64) { it.toByte() }, seen[2].payload)
    }

    /** Half a packet is not a packet: a dropped connection must not be painted. */
    @Test
    fun a_packet_cut_off_by_a_dropped_connection_is_not_delivered() {
        val whole = packet(H264Packets.KIND_DELTA, ByteArray(32) { 7 })
        val cut = packet(H264Packets.KIND_DELTA, ByteArray(200) { 9 }).copyOf(40)
        val seen = mutableListOf<H264Packets.Packet>()

        val delivered = H264Packets.read(ByteArrayInputStream(whole + cut)) { seen.add(it) }

        assertEquals(1, delivered)
        assertEquals(1, seen.size)
        assertArrayEquals(ByteArray(32) { 7 }, seen[0].payload)
    }

    /** A length nobody could mean is a stream this reader gives up on. */
    @Test
    fun a_length_that_is_not_a_packet_ends_the_reading() {
        val nonsense = ByteArrayOutputStream().apply {
            write(byteArrayOf(3, 0x7F, 0xFF.toByte(), 0xFF.toByte(), 0xFF.toByte()))
        }.toByteArray()
        val seen = mutableListOf<H264Packets.Packet>()

        val delivered = H264Packets.read(ByteArrayInputStream(nonsense)) { seen.add(it) }

        assertEquals(0, delivered)
        assertEquals(0, seen.size)
    }

    /** A size that is not a size is said to be nothing, not zero. */
    @Test
    fun a_short_meta_packet_is_not_a_size() {
        assertNull(H264Packets.size(byteArrayOf(0, 0, 0)))
        assertNull(H264Packets.size(byteArrayOf(0, 0, 0, 0, 0, 0, 0, 0)))
    }
}
