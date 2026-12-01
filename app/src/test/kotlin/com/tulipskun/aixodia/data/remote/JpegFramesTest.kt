package com.tulipskun.aixodia.data.remote

import java.io.ByteArrayInputStream
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Test

/** Finding the pictures in a stream that says nothing about where they start. */
class JpegFramesTest {

    private fun frame(body: ByteArray): ByteArray =
        byteArrayOf(0xFF.toByte(), 0xD8.toByte()) + body + byteArrayOf(0xFF.toByte(), 0xD9.toByte())

    private fun part(bytes: ByteArray): ByteArray =
        "--frame\r\nContent-Type: image/jpeg\r\nContent-Length: ${bytes.size}\r\n\r\n".toByteArray() +
            bytes + "\r\n".toByteArray()

    /** Two frames, two pictures: the boundary and the headers are not the picture. */
    @Test
    fun every_whole_frame_is_handed_over_and_nothing_else_is() {
        val first = frame(byteArrayOf(1, 2, 3))
        val second = frame(byteArrayOf(9, 8, 7, 6))
        val stream = part(first) + part(second)
        val seen = mutableListOf<ByteArray>()

        val delivered = JpegFrames.read(ByteArrayInputStream(stream)) { seen.add(it) }

        assertEquals(2, delivered)
        assertArrayEquals("the boundary is not part of the frame", first, seen[0])
        assertArrayEquals(second, seen[1])
    }

    /**
     * A frame cut off by a dropped connection has no end marker, so it is not a
     * picture: painting half of one shows a torn screen and reads as a fault.
     */
    @Test
    fun a_frame_without_its_end_is_dropped() {
        val whole = frame(byteArrayOf(1, 2, 3))
        val cut = frame(byteArrayOf(4, 5, 6)).copyOf(5)
        val seen = mutableListOf<ByteArray>()

        val delivered = JpegFrames.read(ByteArrayInputStream(part(whole) + part(cut))) { seen.add(it) }

        assertEquals(1, delivered)
        assertEquals(1, seen.size)
        assertArrayEquals(whole, seen[0])
    }

    /** A byte of noise before the first frame is not a frame. */
    @Test
    fun a_stream_that_carries_no_picture_delivers_none() {
        val seen = mutableListOf<ByteArray>()
        val delivered = JpegFrames.read(ByteArrayInputStream("--frame\r\nContent-Type: image/jpeg\r\n\r\n".toByteArray())) {
            seen.add(it)
        }
        assertEquals(0, delivered)
        assertEquals(0, seen.size)
    }
}
