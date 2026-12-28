package com.tulipskun.aixodia.term

/**
 * A sixel image decoder: the DCS form chafa and older tools emit when Kitty
 * graphics is not on offer. Pure logic — bytes in, RGBA pixels out — so the
 * view only has to blit the result like any other inline image.
 *
 * The format in brief: `#n;2;r;g;b` defines palette colour n (channels are
 * percentages), `#n` selects it, characters 0x3F..0x7E each paint a vertical
 * strip of six pixels, `!n` repeats the next character, `$` returns to the
 * left edge and `-` moves down one six-pixel band.
 */
object Sixel {

    class Image(val width: Int, val height: Int, val rgba: ByteArray)

    private const val MAX_WIDTH = 4096
    private const val MAX_HEIGHT = 4096

    /** The xterm default palette, for colours a sender never defines. */
    private val DEFAULT_PALETTE = arrayOf(
        intArrayOf(0, 0, 0), intArrayOf(0, 0, 100), intArrayOf(100, 0, 0),
        intArrayOf(100, 0, 100), intArrayOf(0, 100, 0), intArrayOf(0, 100, 100),
        intArrayOf(100, 100, 0), intArrayOf(100, 100, 100), intArrayOf(33, 33, 33),
        intArrayOf(20, 20, 80), intArrayOf(80, 20, 20), intArrayOf(80, 20, 80),
        intArrayOf(20, 80, 20), intArrayOf(20, 80, 80), intArrayOf(80, 80, 20),
        intArrayOf(80, 80, 80),
    )

    fun decode(data: String): Image? {
        val palette = HashMap<Int, IntArray>()
        var color = 0
        var x = 0
        var band = 0
        var width = 0
        var height = 0

        // First pass only measures, so the pixel buffer is allocated once.
        // Painting needs the final width because bands are stored row-major.
        var measureX = 0
        var measureBand = 0
        var i = 0
        fun readNumber(from: Int): Pair<Int, Int> {
            var value = 0
            var at = from
            var any = false
            while (at < data.length && data[at].isDigit()) {
                value = value * 10 + (data[at] - '0')
                at++
                any = true
            }
            return (if (any) value else -1) to at
        }
        while (i < data.length) {
            when (val ch = data[i]) {
                '#' -> {
                    val (_, after) = readNumber(i + 1)
                    i = after
                    // A definition carries ;mode;... — skip to its end.
                    while (i < data.length && (data[i] == ';' || data[i].isDigit())) i++
                }
                '!' -> {
                    val (count, after) = readNumber(i + 1)
                    if (after < data.length && data[after] in '?'..'~') {
                        measureX += maxOf(1, count)
                        width = maxOf(width, measureX)
                        i = after + 1
                    } else {
                        i = after
                    }
                }
                '$' -> { measureX = 0; i++ }
                '-' -> {
                    measureX = 0
                    measureBand++
                    height = maxOf(height, (measureBand + 1) * 6)
                    i++
                }
                '"' -> {
                    // Raster attributes: "Pan;Pad;Ph;Pv — Ph/Pv are the size.
                    var at = i + 1
                    val values = ArrayList<Int>()
                    while (at < data.length && (data[at].isDigit() || data[at] == ';')) {
                        if (data[at] == ';') {
                            at++
                        } else {
                            val (value, after) = readNumber(at)
                            values += value
                            at = after
                        }
                    }
                    if (values.size >= 4) {
                        width = maxOf(width, values[2])
                        height = maxOf(height, values[3])
                    }
                    i = at
                }
                in '?'..'~' -> {
                    measureX++
                    width = maxOf(width, measureX)
                    height = maxOf(height, (measureBand + 1) * 6)
                    i++
                }
                else -> i++
            }
        }
        if (width <= 0 || height <= 0) return null
        width = minOf(width, MAX_WIDTH)
        height = minOf(height, MAX_HEIGHT)
        val rgba = ByteArray(width * height * 4)

        fun paint(column: Int, top: Int, bits: Int) {
            if (column >= width) return
            val rgb = palette[color] ?: DEFAULT_PALETTE.getOrElse(color) { intArrayOf(100, 100, 100) }
            for (bit in 0 until 6) {
                if (bits and (1 shl bit) == 0) continue
                val row = top + bit
                if (row >= height) continue
                val at = (row * width + column) * 4
                rgba[at] = (rgb[0] * 255 / 100).toByte()
                rgba[at + 1] = (rgb[1] * 255 / 100).toByte()
                rgba[at + 2] = (rgb[2] * 255 / 100).toByte()
                rgba[at + 3] = 0xFF.toByte()
            }
        }

        i = 0
        while (i < data.length) {
            when (val ch = data[i]) {
                '#' -> {
                    val (index, afterIndex) = readNumber(i + 1)
                    if (index >= 0) color = index
                    i = afterIndex
                    if (i < data.length && data[i] == ';') {
                        // Definition: ;2;r;g;b (RGB %) or ;1;h;l;s (HLS).
                        val values = ArrayList<Int>()
                        while (i < data.length && (data[i] == ';' || data[i].isDigit())) {
                            if (data[i] == ';') {
                                i++
                            } else {
                                val (value, after) = readNumber(i)
                                values += value
                                i = after
                            }
                        }
                        if (index >= 0 && values.size >= 4) {
                            palette[index] = if (values[0] == 1) {
                                hlsToRgb(values[1], values[2], values[3])
                            } else {
                                intArrayOf(values[1], values[2], values[3])
                            }
                        }
                    }
                }
                '!' -> {
                    val (count, after) = readNumber(i + 1)
                    if (after < data.length && data[after] in '?'..'~') {
                        val bits = data[after].code - 0x3F
                        repeat(maxOf(1, count)) { paint(x++, band * 6, bits) }
                        i = after + 1
                    } else {
                        i = after
                    }
                }
                '$' -> { x = 0; i++ }
                '-' -> { x = 0; band++; i++ }
                '"' -> {
                    i++
                    while (i < data.length && (data[i].isDigit() || data[i] == ';')) i++
                }
                in '?'..'~' -> {
                    paint(x++, band * 6, ch.code - 0x3F)
                    i++
                }
                else -> i++
            }
        }
        return Image(width, height, rgba)
    }

    /** HLS with hue in degrees, lightness/saturation in percent, to RGB %. */
    private fun hlsToRgb(hue: Int, lightness: Int, saturation: Int): IntArray {
        val h = ((hue % 360) + 360) % 360 / 360.0
        val l = lightness / 100.0
        val s = saturation / 100.0
        if (s == 0.0) {
            val grey = (l * 100).toInt()
            return intArrayOf(grey, grey, grey)
        }
        val m2 = if (l <= 0.5) l * (1 + s) else l + s - l * s
        val m1 = 2 * l - m2
        fun channel(offset: Double): Int {
            var t = h + offset
            if (t < 0) t += 1
            if (t > 1) t -= 1
            val v = when {
                t < 1.0 / 6 -> m1 + (m2 - m1) * 6 * t
                t < 0.5 -> m2
                t < 2.0 / 3 -> m1 + (m2 - m1) * (2.0 / 3 - t) * 6
                else -> m1
            }
            return (v * 100).toInt().coerceIn(0, 100)
        }
        return intArrayOf(channel(1.0 / 3), channel(0.0), channel(-1.0 / 3))
    }
}
