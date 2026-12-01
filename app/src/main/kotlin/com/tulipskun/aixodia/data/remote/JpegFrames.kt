package com.tulipskun.aixodia.data.remote

import java.io.ByteArrayOutputStream
import java.io.InputStream

/**
 * The pictures in a multipart stream, as they arrive.
 *
 * A device stream is not JSON and it is not one picture: it is a boundary line,
 * a part header and then JPEG bytes, over and over, with nothing saying how many
 * parts there will be. What marks a frame is the picture itself — JPEG starts
 * with `FF D8` and ends with `FF D9`, and inside a JPEG those two bytes can only
 * mean that, because a `FF` in the coded data is always followed by `00`. So the
 * frames are found by their own ends rather than by trusting a length header,
 * and a frame cut off by a dropped connection is dropped instead of painted.
 */
object JpegFrames {

    /**
     * Hands every whole frame in [input] to [onFrame] and returns how many it
     * delivered. Reads until the stream ends.
     */
    fun read(input: InputStream, onFrame: (ByteArray) -> Unit): Int {
        val frame = ByteArrayOutputStream(256 * 1024)
        var inside = false
        var previous = 0
        var delivered = 0
        val buffer = ByteArray(32 * 1024)
        while (true) {
            val count = input.read(buffer)
            if (count <= 0) break
            for (index in 0 until count) {
                val byte = buffer[index].toInt() and 0xFF
                if (!inside) {
                    if (previous == 0xFF && byte == 0xD8) {
                        frame.reset()
                        frame.write(0xFF)
                        frame.write(0xD8)
                        inside = true
                    }
                    previous = byte
                    continue
                }
                frame.write(byte)
                if (previous == 0xFF && byte == 0xD9) {
                    onFrame(frame.toByteArray())
                    delivered++
                    inside = false
                }
                previous = byte
            }
        }
        return delivered
    }
}
