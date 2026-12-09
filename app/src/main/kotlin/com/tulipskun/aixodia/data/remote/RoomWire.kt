package com.tulipskun.aixodia.data.remote

import java.io.IOException
import okio.Buffer
import okio.ByteString

internal const val ROOM_WINDOW = 32
internal const val ROOM_MAX_PAYLOAD = 16 * 1024
private const val HEADER_BYTES = 14

internal enum class RoomChannel(val label: String) {
    RPC("rpc"), TERM("term"), SCREEN("screen"), FILES("files"),
}

internal enum class RoomKind(val usesCredit: Boolean = false) {
    OPEN, DATA(true), TEXT(true), BINARY(true), END, ERROR, CANCEL,
}

internal data class RoomPacket(
    val channel: RoomChannel,
    val seq: Long,
    val stream: Int,
    val kind: RoomKind,
    val bytes: ByteString,
) {
    fun encode(): ByteString = Buffer()
        .writeByte(channel.ordinal)
        .writeByte(kind.ordinal + 1)
        .writeLong(seq)
        .writeInt(stream)
        .write(bytes)
        .readByteString()

    companion object {
        fun decode(bytes: ByteString): RoomPacket {
            if (bytes.size !in HEADER_BYTES..(HEADER_BYTES + ROOM_MAX_PAYLOAD)) {
                throw IOException("Invalid room packet size")
            }
            val input = Buffer().write(bytes)
            val channel = RoomChannel.entries.getOrNull(input.readByte().toInt())
                ?: throw IOException("Unknown room channel")
            val kind = RoomKind.entries.getOrNull(input.readByte().toInt() - 1)
                ?: throw IOException("Unknown room packet kind")
            val seq = input.readLong()
            val stream = input.readInt()
            if (seq <= 0 || stream <= 0) throw IOException("Invalid room packet sequence or stream")
            return RoomPacket(channel, seq, stream, kind, input.readByteString())
        }
    }
}
