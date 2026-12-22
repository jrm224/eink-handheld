package io.github.jrm224.einkcompanion

/** IMA-ADPCM block decoder matching handheld_ui::adpcm (header: pred i16 LE, index u8, pad). */
object Adpcm {
    private val INDEX = intArrayOf(-1, -1, -1, -1, 2, 4, 6, 8, -1, -1, -1, -1, 2, 4, 6, 8)
    private val STEP = intArrayOf(
        7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60, 66, 73, 80, 88, 97, 107,
        118, 130, 143, 157, 173, 190, 209, 230, 253, 279, 307, 337, 371, 408, 449, 494, 544, 598, 658, 724, 796, 876, 963,
        1060, 1166, 1282, 1411, 1552, 1707, 1878, 2066, 2272, 2499, 2749, 3024, 3327, 3660, 4026, 4428, 4871, 5358, 5894,
        6484, 7132, 7845, 8630, 9493, 10442, 11487, 12635, 13899, 15289, 16818, 18500, 20350, 22385, 24623, 27086, 29794,
        32767,
    )

    /** Encoder state carried across blocks (each block still has its own header). */
    class Encoder {
        private var pred = 0
        private var index = 0

        fun encode(pcm: ShortArray, from: Int, n: Int): ByteArray {
            val out = ByteArray(4 + (n + 1) / 2)
            out[0] = pred.toByte(); out[1] = (pred shr 8).toByte(); out[2] = index.toByte()
            var o = 4
            var byte = 0
            for (i in 0 until n) {
                val nib = sample(pcm[from + i].toInt())
                if (i % 2 == 0) byte = nib else { out[o++] = (byte or (nib shl 4)).toByte() }
            }
            if (n % 2 == 1) out[o] = byte.toByte()
            return out
        }

        private fun sample(s: Int): Int {
            val step = STEP[index]
            var diff = s - pred
            var nib = 0
            if (diff < 0) { nib = 8; diff = -diff }
            var delta = step shr 3
            if (diff >= step) { nib = nib or 4; diff -= step; delta += step }
            if (diff >= step shr 1) { nib = nib or 2; diff -= step shr 1; delta += step shr 1 }
            if (diff >= step shr 2) { nib = nib or 1; delta += step shr 2 }
            pred = (if (nib and 8 != 0) pred - delta else pred + delta).coerceIn(-32768, 32767)
            index = (index + INDEX[nib]).coerceIn(0, 88)
            return nib
        }
    }

    /** Decodes `block` (`offset until end`) into 16-bit samples. */
    fun decode(block: ByteArray, offset: Int, end: Int = block.size): ShortArray {
        var pred = ((block[offset].toInt() and 0xFF) or (block[offset + 1].toInt() shl 8)).toShort().toInt()
        var index = block[offset + 2].toInt() and 0xFF
        val n = (end - offset - 4) * 2
        val out = ShortArray(n)
        var o = 0
        for (i in offset + 4 until end) {
            val b = block[i].toInt() and 0xFF
            for (nib in intArrayOf(b and 0x0F, b shr 4)) {
                val step = STEP[index]
                var delta = step shr 3
                if (nib and 4 != 0) delta += step
                if (nib and 2 != 0) delta += step shr 1
                if (nib and 1 != 0) delta += step shr 2
                pred = (if (nib and 8 != 0) pred - delta else pred + delta).coerceIn(-32768, 32767)
                index = (index + INDEX[nib]).coerceIn(0, 88)
                out[o++] = pred.toShort()
            }
        }
        return out
    }

    /** 20 ms block size on the wire (4-byte header + 320 samples). */
    const val BLOCK = 164

    /** Decodes back-to-back blocks into one recording. */
    fun decodeAll(bytes: ByteArray): ShortArray {
        val out = ShortArray(bytes.size / BLOCK * 320)
        for (i in 0 until bytes.size / BLOCK) decode(bytes.copyOfRange(i * BLOCK, (i + 1) * BLOCK), 0).copyInto(out, i * 320)
        return out
    }

    /** Numbered blocks from the handheld (u16 LE starting seq + 1..N blocks), in any order. */
    class Blocks {
        private val blocks = HashMap<Int, ByteArray>()
        fun add(value: ByteArray) {
            if (value.size < 6) return
            var seq = (value[0].toInt() and 0xFF) or ((value[1].toInt() and 0xFF) shl 8)
            var off = 2
            while (off + 4 < value.size) {
                val end = minOf(off + BLOCK, value.size)
                blocks[seq++] = value.copyOfRange(off, end)
                off = end
            }
        }
        fun missing(total: Int) = (0 until total).count { it !in blocks }
        /** Blocks 0 until `total` back to back; gaps become silence. */
        fun bytes(total: Int): ByteArray {
            val out = ByteArray(total * BLOCK)
            for (i in 0 until total) blocks[i]?.copyInto(out, i * BLOCK)
            return out
        }
    }
}
