package com.jeremimiller.einkcompanion

import android.media.AudioAttributes
import android.media.AudioFormat
import android.media.AudioTrack
import android.media.MediaCodec
import android.media.MediaFormat
import java.io.BufferedInputStream
import java.io.IOException
import java.io.InputStream
import java.net.HttpURLConnection
import java.net.URL
import kotlin.concurrent.thread

/**
 * Plays an endless MP3 stream (NTS live / Infinite Mixtapes).
 *
 * MediaPlayer is unusable for these: the servers send `Accept-Ranges: none`,
 * so after any network hiccup MediaPlayer can't resume and stops, and it
 * buffers too little to ride out a slow edge server. Here a network thread
 * splits the stream into MP3 frames and queues up to [MAX_MS] of them,
 * reconnecting transparently when the connection drops (MP3 frames are
 * independent, so the splice is inaudible apart from the gap). A player
 * thread starts after [INITIAL_MS] of audio and re-buffers [REBUFFER_MS]
 * after an underrun, decoding with MediaCodec into an AudioTrack.
 */
class Mp3Stream(
    private val url: String,
    private val attrs: AudioAttributes,
    private val onEvent: (Event) -> Unit,
    /** Each decoded PCM buffer (16-bit interleaved) before it plays; must not consume it. */
    private val onPcm: ((java.nio.ByteBuffer, Int, Int) -> Unit)? = null,
) {
    enum class Event { PLAYING, BUFFERING, FAILED }

    private class Frame(val data: ByteArray, val sampleRate: Int, val channels: Int, val samples: Int)

    private val lock = Object()
    private val queue = ArrayDeque<Frame>()
    private var queuedUs = 0L
    @Volatile private var running = true
    @Volatile private var paused = false
    @Volatile private var conn: HttpURLConnection? = null
    /** Locked to the first frame's (network thread only). */
    private var sampleRate = 0

    fun start() {
        thread(name = "mp3-net", isDaemon = true) { download() }
        thread(name = "mp3-play", isDaemon = true) { play() }
    }

    fun pause() = synchronized(lock) { paused = true; lock.notifyAll() }
    fun resume() = synchronized(lock) { paused = false; lock.notifyAll() }

    fun release() {
        synchronized(lock) { running = false; lock.notifyAll() }
        runCatching { conn?.disconnect() }
    }

    // --- Network ---------------------------------------------------------------

    private fun download() {
        var failures = 0
        while (running) {
            var got = false
            try {
                val c = URL(url).openConnection() as HttpURLConnection
                conn = c
                c.connectTimeout = 8000
                c.readTimeout = 10000
                c.setRequestProperty("Icy-MetaData", "0")
                BufferedInputStream(c.inputStream, 32 * 1024).use { input ->
                    while (running) {
                        val f = nextFrame(input) ?: break
                        got = true
                        failures = 0
                        push(f)
                    }
                }
                if (running) LinkService.log("nts: stream ended, reconnecting")
            } catch (e: IOException) {
                if (running) LinkService.log("nts: stream error: $e")
            } finally {
                conn?.disconnect()
                conn = null
            }
            if (!running) break
            if (!got && ++failures >= 6) {
                running = false
                onEvent(Event.FAILED)
                break
            }
            Thread.sleep(500L * failures.coerceAtMost(6))
        }
    }

    private fun push(f: Frame) = synchronized(lock) {
        while (running && queuedUs > MAX_MS * 1000) lock.wait(500)
        queue.addLast(f)
        queuedUs += f.durationUs()
        lock.notifyAll()
    }

    private fun Frame.durationUs() = samples * 1_000_000L / sampleRate

    /** Reads up to the next valid Layer III frame (resyncing on garbage); null at end of stream. */
    private fun nextFrame(input: InputStream): Frame? {
        var h = 0
        var have = 0
        while (true) {
            val b = input.read()
            if (b < 0) return null
            h = (h shl 8) or b
            if (++have < 4) continue
            val f = header(h) ?: continue
            val data = ByteArray(f.first)
            data[0] = (h ushr 24).toByte(); data[1] = (h ushr 16).toByte(); data[2] = (h ushr 8).toByte(); data[3] = h.toByte()
            var off = 4
            while (off < data.size) {
                val n = input.read(data, off, data.size - off)
                if (n < 0) return null
                off += n
            }
            return Frame(data, f.second, f.third, if ((h ushr 19) and 3 == 3) 1152 else 576)
        }
    }

    /** (frame length, sample rate, channels) for a Layer III header, else null. */
    private fun header(h: Int): Triple<Int, Int, Int>? {
        if (h ushr 21 != 0x7FF) return null
        val version = (h ushr 19) and 3 // 3 = MPEG1, 2 = MPEG2, 0 = MPEG2.5
        if (version == 1 || (h ushr 17) and 3 != 1) return null
        val brIdx = (h ushr 12) and 15
        val srIdx = (h ushr 10) and 3
        if (brIdx == 0 || brIdx == 15 || srIdx == 3) return null
        val kbps = (if (version == 3) BR1 else BR2)[brIdx]
        val sr = SR[srIdx] shr when (version) { 3 -> 0; 2 -> 1; else -> 2 }
        // After a reconnect the stream may start mid-frame: a false sync
        // would have to match the stream's sample rate too.
        if (sampleRate != 0 && sr != sampleRate) return null
        sampleRate = sr
        val pad = (h ushr 9) and 1
        val len = (if (version == 3) 144000 else 72000) * kbps / sr + pad
        val channels = if ((h ushr 6) and 3 == 3) 1 else 2
        return Triple(len, sr, channels)
    }

    // --- Playback --------------------------------------------------------------

    private fun play() {
        var codec: MediaCodec? = null
        var track: AudioTrack? = null
        val info = MediaCodec.BufferInfo()
        var pts = 0L
        var started = false
        try {
            while (running) {
                // Buffer (short on initial start, longer after an underrun), honouring pause.
                val frame = synchronized(lock) {
                    if (queue.isEmpty() || paused) {
                        val empty = queue.isEmpty()
                        track?.pause()
                        if (empty && !paused) onEvent(Event.BUFFERING)
                        val needUs = (if (empty && started) REBUFFER_MS else INITIAL_MS) * 1000
                        while (running && (paused || queuedUs < needUs)) lock.wait(500)
                        if (!running) return@synchronized null
                        started = true
                        track?.play()
                        onEvent(Event.PLAYING)
                    }
                    queue.removeFirst().also { queuedUs -= it.durationUs(); lock.notifyAll() }
                } ?: break
                if (codec == null) {
                    codec = MediaCodec.createDecoderByType(MediaFormat.MIMETYPE_AUDIO_MPEG).apply {
                        configure(MediaFormat.createAudioFormat(MediaFormat.MIMETYPE_AUDIO_MPEG, frame.sampleRate, frame.channels), null, null, 0)
                        start()
                    }
                }
                var i = codec.dequeueInputBuffer(10_000)
                while (i < 0 && running) {
                    track = drain(codec, info, track)
                    i = codec.dequeueInputBuffer(10_000)
                }
                if (i < 0) break
                codec.getInputBuffer(i)!!.apply { clear(); put(frame.data) }
                codec.queueInputBuffer(i, 0, frame.data.size, pts, 0)
                pts += frame.durationUs()
                track = drain(codec, info, track)
            }
        } catch (e: Exception) {
            LinkService.log("nts: decoder failed: $e")
            if (running) onEvent(Event.FAILED)
            running = false
        } finally {
            runCatching { codec?.stop() }
            codec?.release()
            runCatching { track?.stop() }
            track?.release()
        }
    }

    /** Writes decoded PCM to the track (creating it on the first output format); returns the track. */
    private fun drain(codec: MediaCodec, info: MediaCodec.BufferInfo, current: AudioTrack?): AudioTrack? {
        var track = current
        while (running) {
            val o = codec.dequeueOutputBuffer(info, 0)
            when {
                o == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED -> {
                    val f = codec.outputFormat
                    track?.release()
                    track = newTrack(f.getInteger(MediaFormat.KEY_SAMPLE_RATE), f.getInteger(MediaFormat.KEY_CHANNEL_COUNT))
                    if (!paused) track.play()
                }
                o >= 0 -> {
                    val buf = codec.getOutputBuffer(o)!!
                    val t = track ?: newTrack(44100, 2).also { track = it; it.play() }
                    buf.position(info.offset)
                    buf.limit(info.offset + info.size)
                    onPcm?.invoke(buf, t.sampleRate, t.channelCount)
                    while (running && buf.hasRemaining()) {
                        if (t.write(buf, buf.remaining(), AudioTrack.WRITE_BLOCKING) < 0) break
                    }
                    codec.releaseOutputBuffer(o, false)
                }
                else -> return track
            }
        }
        return track
    }

    private fun newTrack(rate: Int, channels: Int): AudioTrack {
        val mask = if (channels == 1) AudioFormat.CHANNEL_OUT_MONO else AudioFormat.CHANNEL_OUT_STEREO
        val fmt = AudioFormat.Builder().setSampleRate(rate).setChannelMask(mask).setEncoding(AudioFormat.ENCODING_PCM_16BIT).build()
        val min = AudioTrack.getMinBufferSize(rate, mask, AudioFormat.ENCODING_PCM_16BIT)
        return AudioTrack.Builder().setAudioAttributes(attrs).setAudioFormat(fmt)
            .setBufferSizeInBytes(maxOf(min * 4, rate * channels * 2 / 2)) // ≥ 0.5 s
            .setTransferMode(AudioTrack.MODE_STREAM).build()
    }

    private companion object {
        const val INITIAL_MS = 1000L
        const val REBUFFER_MS = 4000L
        const val MAX_MS = 60_000L
        val BR1 = intArrayOf(0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320)
        val BR2 = intArrayOf(0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160)
        val SR = intArrayOf(44100, 48000, 32000)
    }
}
