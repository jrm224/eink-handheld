package com.jeremimiller.einkcompanion

import java.nio.ByteBuffer
import java.nio.ByteOrder

/** The samples as 16-bit little-endian PCM bytes. */
fun ShortArray.toLeBytes(): ByteArray =
    ByteBuffer.allocate(size * 2).order(ByteOrder.LITTLE_ENDIAN).also { it.asShortBuffer().put(this) }.array()

/** The 44-byte header of a 16-bit PCM WAV file with `dataLen` bytes of samples. */
fun wavHeader(dataLen: Long, rate: Int, channels: Int): ByteArray {
    val len = dataLen.coerceAtMost(Int.MAX_VALUE - 36L).toInt()
    return ByteBuffer.allocate(44).order(ByteOrder.LITTLE_ENDIAN).apply {
        put("RIFF".toByteArray()).putInt(36 + len).put("WAVE".toByteArray())
        put("fmt ".toByteArray()).putInt(16).putShort(1).putShort(channels.toShort()).putInt(rate)
            .putInt(rate * channels * 2).putShort((channels * 2).toShort()).putShort(16)
        put("data".toByteArray()).putInt(len)
    }.array()
}
