package com.tulipskun.aixodia.term

import java.util.Base64

/**
 * The Kitty graphics protocol, as much of it as a phone terminal can honour:
 * transmit an image (PNG, RGB or RGBA, possibly in base64 chunks), place it
 * over a rectangle of cells, delete it again, and answer the query programs
 * like chafa send before they commit to the protocol.
 *
 * This file is the pure half — parsing, storage and placement bookkeeping.
 * Turning stored bytes into pixels is the view's job, so everything here is
 * unit-testable without Android.
 *
 * A placement is anchored to the [TerminalRow] it was printed on, not to a
 * row number: rows move between the live screen and the scrollback as output
 * arrives, and the image has to travel with its line the way text does.
 */
class KittyGraphics {

    /** One transmitted image, kept until it is deleted or replaced. */
    class Image(
        val id: Int,
        val number: Int,
        /** 100 = PNG, 32 = RGBA, 24 = RGB. */
        val format: Int,
        /** Pixel size; for PNG read from the IHDR, so placement can size it. */
        val pixelWidth: Int,
        val pixelHeight: Int,
        val data: ByteArray,
        /** Bumped on retransmit so the view knows its bitmap is stale. */
        val version: Int,
    )

    /** An image shown over a rectangle of cells, anchored to a row object. */
    class Placement(
        val imageId: Int,
        val placementId: Int,
        val row: TerminalRow,
        val col: Int,
        val cols: Int,
        val rows: Int,
        /** Negative draws under the text, zero and above over it. */
        val z: Int,
        val xOffsetPx: Int,
        val yOffsetPx: Int,
        /** Source rectangle in image pixels; width/height 0 means "to the edge". */
        val srcX: Int,
        val srcY: Int,
        val srcWidth: Int,
        val srcHeight: Int,
        /** Placements belong to the screen they were printed on. */
        val alternate: Boolean,
    )

    val images = LinkedHashMap<Int, Image>()
    val placements = ArrayList<Placement>()

    // A chunked transmission in flight: the control data of its first chunk
    // and the base64 gathered so far.
    private var pendingControl: Map<Char, String>? = null
    private val pendingPayload = StringBuilder()

    private var nextId = 1
    private var versionCounter = 0

    fun clear() {
        images.clear()
        placements.clear()
        pendingControl = null
        pendingPayload.setLength(0)
    }

    /** The result of one APC sequence: an optional reply and a cursor move. */
    class Result(
        /** Bytes to send back to the program, or null for silence. */
        val reply: ByteArray?,
        /** Cells to move the cursor right / down after a placement. */
        val cursorRight: Int = 0,
        val cursorDown: Int = 0,
    )

    /**
     * Handles one `APC G <control>;<payload> ST` body (the leading G already
     * stripped). [cursorRow]/[cursorCol] are where a placement lands;
     * [cellWidthPx]/[cellHeightPx] size an image the program did not give a
     * cell rectangle for.
     */
    fun handle(
        body: String,
        cursorRow: TerminalRow,
        cursorCol: Int,
        alternate: Boolean,
        columns: Int,
        cellWidthPx: Int,
        cellHeightPx: Int,
    ): Result {
        val sep = body.indexOf(';')
        val controlText = if (sep < 0) body else body.substring(0, sep)
        val payload = if (sep < 0) "" else body.substring(sep + 1)
        val control = parseControl(controlText)

        // Continuation chunks carry almost no control data of their own; the
        // first chunk's keys govern the whole transmission.
        val pending = pendingControl
        if (pending != null) {
            pendingPayload.append(payload)
            if (control['m'] == "1") return Result(null)
            val full = pendingPayload.toString()
            pendingControl = null
            pendingPayload.setLength(0)
            return execute(pending, full, cursorRow, cursorCol, alternate, columns, cellWidthPx, cellHeightPx)
        }
        if (control['m'] == "1") {
            pendingControl = control
            pendingPayload.setLength(0)
            pendingPayload.append(payload)
            return Result(null)
        }
        return execute(control, payload, cursorRow, cursorCol, alternate, columns, cellWidthPx, cellHeightPx)
    }

    private fun execute(
        control: Map<Char, String>,
        payload: String,
        cursorRow: TerminalRow,
        cursorCol: Int,
        alternate: Boolean,
        columns: Int,
        cellWidthPx: Int,
        cellHeightPx: Int,
    ): Result {
        val action = control['a']?.firstOrNull() ?: 't'
        val quiet = control['q']?.toIntOrNull() ?: 0
        var id = control['i']?.toIntOrNull() ?: 0
        val number = control['I']?.toIntOrNull() ?: 0

        fun reply(message: String, isError: Boolean = false): ByteArray? {
            if (quiet >= 2 || (quiet == 1 && !isError)) return null
            val keys = StringBuilder()
            if (id != 0) keys.append("i=").append(id)
            if (number != 0) {
                if (keys.isNotEmpty()) keys.append(',')
                keys.append("I=").append(number)
            }
            val head = if (keys.isEmpty()) "" else "$keys;"
            return "\u001b_G$head$message\u001b\\".toByteArray(Charsets.US_ASCII)
        }

        when (action) {
            'q' -> {
                // The support query: chafa and friends send a tiny image with
                // a=q and only use the protocol if OK comes back.
                if (id == 0 && number == 0) id = allocateId()
                return Result(reply("OK"))
            }
            'd' -> {
                delete(control, cursorRow, cursorCol, alternate)
                return Result(reply("OK"))
            }
            't', 'T' -> {
                val format = control['f']?.toIntOrNull() ?: 32
                if (format != 100 && format != 32 && format != 24) {
                    return Result(reply("EINVAL:unsupported format", isError = true))
                }
                val data = try {
                    Base64.getMimeDecoder().decode(payload)
                } catch (e: IllegalArgumentException) {
                    return Result(reply("EINVAL:bad base64", isError = true))
                }
                var width = control['s']?.toIntOrNull() ?: 0
                var height = control['v']?.toIntOrNull() ?: 0
                if (format == 100) {
                    val png = pngSize(data)
                        ?: return Result(reply("EINVAL:not a PNG", isError = true))
                    width = png.first
                    height = png.second
                } else {
                    val bytesPerPixel = if (format == 32) 4 else 3
                    if (width <= 0 || height <= 0 || data.size < width * height * bytesPerPixel) {
                        return Result(reply("EINVAL:image data too short", isError = true))
                    }
                }
                if (id == 0 && number == 0) id = allocateId()
                val storeId = if (id != 0) id else -number
                images[storeId] = Image(
                    id = storeId,
                    number = number,
                    format = format,
                    pixelWidth = width,
                    pixelHeight = height,
                    data = data,
                    version = ++versionCounter,
                )
                trimImages()
                if (action == 't') return Result(reply("OK"))
                return place(
                    control, storeId, cursorRow, cursorCol, alternate, columns,
                    cellWidthPx, cellHeightPx, reply("OK"),
                )
            }
            'p' -> {
                val storeId = when {
                    id != 0 -> id
                    number != 0 -> images.values.firstOrNull { it.number == number }?.id ?: -number
                    else -> return Result(reply("EINVAL:no image id", isError = true))
                }
                if (storeId !in images) {
                    return Result(reply("ENOENT:no such image", isError = true))
                }
                return place(
                    control, storeId, cursorRow, cursorCol, alternate, columns,
                    cellWidthPx, cellHeightPx, reply("OK"),
                )
            }
            else -> return Result(reply("EINVAL:unsupported action", isError = true))
        }
    }

    private fun place(
        control: Map<Char, String>,
        storeId: Int,
        cursorRow: TerminalRow,
        cursorCol: Int,
        alternate: Boolean,
        columns: Int,
        cellWidthPx: Int,
        cellHeightPx: Int,
        reply: ByteArray?,
    ): Result {
        val image = images[storeId] ?: return Result(reply)
        val cellW = cellWidthPx.coerceAtLeast(1)
        val cellH = cellHeightPx.coerceAtLeast(1)
        var cols = control['c']?.toIntOrNull() ?: 0
        var rows = control['r']?.toIntOrNull() ?: 0
        if (cols <= 0 && rows <= 0) {
            cols = ceilDiv(image.pixelWidth, cellW)
            rows = ceilDiv(image.pixelHeight, cellH)
        } else if (cols <= 0) {
            // One dimension given: keep the image's aspect ratio.
            val scaled = image.pixelWidth.toLong() * rows * cellH / maxOf(1, image.pixelHeight)
            cols = ceilDiv(scaled.toInt(), cellW)
        } else if (rows <= 0) {
            val scaled = image.pixelHeight.toLong() * cols * cellW / maxOf(1, image.pixelWidth)
            rows = ceilDiv(scaled.toInt(), cellH)
        }
        cols = cols.coerceIn(1, maxOf(1, columns - cursorCol))
        rows = rows.coerceAtLeast(1)
        val placementId = control['p']?.toIntOrNull() ?: 0
        // Re-placing the same placement id replaces it, it does not stack.
        if (placementId != 0) {
            placements.removeAll { it.imageId == storeId && it.placementId == placementId }
        }
        placements += Placement(
            imageId = storeId,
            placementId = placementId,
            row = cursorRow,
            col = cursorCol,
            cols = cols,
            rows = rows,
            z = control['z']?.toIntOrNull() ?: 0,
            xOffsetPx = control['X']?.toIntOrNull() ?: 0,
            yOffsetPx = control['Y']?.toIntOrNull() ?: 0,
            srcX = control['x']?.toIntOrNull() ?: 0,
            srcY = control['y']?.toIntOrNull() ?: 0,
            srcWidth = control['w']?.toIntOrNull() ?: 0,
            srcHeight = control['h']?.toIntOrNull() ?: 0,
            alternate = alternate,
        )
        val moveCursor = control['C']?.toIntOrNull() != 1
        return Result(
            reply = reply,
            cursorRight = if (moveCursor) cols else 0,
            cursorDown = if (moveCursor) rows - 1 else 0,
        )
    }

    private fun delete(
        control: Map<Char, String>,
        cursorRow: TerminalRow,
        cursorCol: Int,
        alternate: Boolean,
    ) {
        // d= selects what goes; lowercase keeps the image data, uppercase
        // frees it too. No d= at all means "all visible placements".
        val what = control['d']?.firstOrNull() ?: 'a'
        val freeData = what.isUpperCase()
        val id = control['i']?.toIntOrNull() ?: 0
        val number = control['I']?.toIntOrNull() ?: 0
        val placementId = control['p']?.toIntOrNull() ?: 0
        val z = control['z']?.toIntOrNull() ?: 0
        val x = (control['x']?.toIntOrNull() ?: 1) - 1
        val y = (control['y']?.toIntOrNull() ?: 1) - 1

        val removedImageIds = HashSet<Int>()
        placements.removeAll { placement ->
            val hit = when (what.lowercaseChar()) {
                'a' -> placement.alternate == alternate
                'i' -> {
                    val image = images[placement.imageId]
                    (id != 0 && placement.imageId == id || number != 0 && image?.number == number) &&
                        (placementId == 0 || placement.placementId == placementId)
                }
                'c' -> placement.row === cursorRow &&
                    cursorCol in placement.col until placement.col + placement.cols
                'p' -> placement.col == x && placement.alternate == alternate &&
                    // y is a screen row; the anchor row object is all we keep,
                    // so a cell delete matches the column on this screen.
                    y >= 0
                'z' -> placement.z == z && placement.alternate == alternate
                'r' -> placement.row === cursorRow
                else -> false
            }
            if (hit && freeData) removedImageIds += placement.imageId
            hit
        }
        if (freeData) {
            when (what.lowercaseChar()) {
                'a' -> {
                    val stillPlaced = placements.map { it.imageId }.toSet()
                    images.keys.removeAll { it !in stillPlaced }
                }
                'i' -> {
                    if (id != 0) images.remove(id)
                    if (number != 0) images.values.removeAll { it.number == number }
                }
                else -> removedImageIds.forEach { images.remove(it) }
            }
        }
    }

    /** Stores a decoded sixel image and returns its id. */
    fun transmitRaw(image: Sixel.Image): Int {
        val id = allocateId()
        images[id] = Image(
            id = id,
            number = 0,
            format = 32,
            pixelWidth = image.width,
            pixelHeight = image.height,
            data = image.rgba,
            version = ++versionCounter,
        )
        trimImages()
        return id
    }

    /** Places a stored image at the cursor with no control keys. */
    fun placeRaw(
        storeId: Int,
        cursorRow: TerminalRow,
        cursorCol: Int,
        alternate: Boolean,
        columns: Int,
        cellWidthPx: Int,
        cellHeightPx: Int,
    ): Result = place(
        emptyMap(), storeId, cursorRow, cursorCol, alternate, columns,
        cellWidthPx, cellHeightPx, reply = null,
    )

    /** Drops placements anchored to rows the buffer no longer holds. */
    fun prune(liveRows: Set<TerminalRow>) {
        placements.removeAll { it.row !in liveRows }
    }

    /** ED 2/3 on a screen takes that screen's placements with it. */
    fun clearScreen(alternate: Boolean) {
        placements.removeAll { it.alternate == alternate }
    }

    private fun allocateId(): Int {
        while (nextId in images) nextId++
        return nextId++
    }

    /** A runaway program must not pin unbounded image data in the process. */
    private fun trimImages() {
        var total = images.values.sumOf { it.data.size.toLong() }
        val iterator = images.entries.iterator()
        while (total > MAX_IMAGE_BYTES && iterator.hasNext()) {
            val entry = iterator.next()
            if (placements.any { it.imageId == entry.key }) continue
            total -= entry.value.data.size
            iterator.remove()
        }
    }

    private fun parseControl(text: String): Map<Char, String> {
        if (text.isEmpty()) return emptyMap()
        val out = HashMap<Char, String>()
        for (part in text.split(',')) {
            val eq = part.indexOf('=')
            if (eq == 1) out[part[0]] = part.substring(2)
        }
        return out
    }

    private fun ceilDiv(a: Int, b: Int): Int = if (a <= 0) 1 else (a + b - 1) / b

    companion object {
        private const val MAX_IMAGE_BYTES = 64L * 1024 * 1024

        /** Width/height from a PNG IHDR, or null when the bytes are not PNG. */
        fun pngSize(data: ByteArray): Pair<Int, Int>? {
            if (data.size < 24) return null
            val signature = byteArrayOf(-119, 80, 78, 71, 13, 10, 26, 10)
            for (i in signature.indices) if (data[i] != signature[i]) return null
            fun be32(at: Int): Int =
                (data[at].toInt() and 0xFF shl 24) or (data[at + 1].toInt() and 0xFF shl 16) or
                    (data[at + 2].toInt() and 0xFF shl 8) or (data[at + 3].toInt() and 0xFF)
            val width = be32(16)
            val height = be32(20)
            return if (width > 0 && height > 0) width to height else null
        }
    }
}
