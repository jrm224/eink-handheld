package com.jeremimiller.einkcompanion

import android.util.Base64
import java.io.BufferedInputStream
import java.io.BufferedOutputStream
import java.io.ByteArrayOutputStream
import java.io.Closeable
import java.io.DataInputStream
import java.io.IOException
import java.net.InetSocketAddress
import java.net.URI
import java.security.MessageDigest
import java.security.SecureRandom
import javax.net.ssl.HttpsURLConnection
import javax.net.ssl.SNIHostName
import javax.net.ssl.SSLSocket
import javax.net.ssl.SSLSocketFactory

/**
 * Minimal RFC 6455 WebSocket client over TLS (`wss://` only): handshake,
 * masked client frames, text / binary messages (with continuation frames),
 * ping / pong and close. Writes are thread-safe; [read] is meant for one
 * reader thread.
 */
class WebSocket private constructor(private val socket: SSLSocket) : Closeable {
    private val input = DataInputStream(BufferedInputStream(socket.inputStream, 16 * 1024))
    private val output = BufferedOutputStream(socket.outputStream, 16 * 1024)
    private val random = SecureRandom()
    @Volatile private var closed = false

    class HandshakeException(val status: Int, message: String) : IOException(message)

    companion object {
        private const val GUID = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11"
        private const val MAX_MESSAGE = 16 shl 20

        /** Connects and upgrades; `headers` are extra request headers (e.g. an API key). */
        fun connect(url: String, headers: Map<String, String>, timeoutMs: Int = 10_000): WebSocket {
            val uri = URI(url)
            require(uri.scheme == "wss") { "wss only" }
            val host = uri.host
            val socket = SSLSocketFactory.getDefault().createSocket() as SSLSocket
            try {
                socket.connect(InetSocketAddress(host, if (uri.port > 0) uri.port else 443), timeoutMs)
                socket.soTimeout = timeoutMs
                socket.tcpNoDelay = true
                // A raw TLS socket neither sends SNI nor checks the certificate's name by itself.
                socket.sslParameters = socket.sslParameters.apply { serverNames = listOf(SNIHostName(host)) }
                socket.startHandshake()
                if (!HttpsURLConnection.getDefaultHostnameVerifier().verify(host, socket.session)) {
                    throw IOException("TLS certificate doesn't match $host")
                }
                val ws = WebSocket(socket)
                ws.handshake(host, uri.rawPath + (uri.rawQuery?.let { "?$it" } ?: ""), headers)
                return ws
            } catch (e: Exception) {
                runCatching { socket.close() }
                throw e
            }
        }
    }

    private fun handshake(host: String, path: String, headers: Map<String, String>) {
        val key = Base64.encodeToString(ByteArray(16).also(random::nextBytes), Base64.NO_WRAP)
        val req = StringBuilder("GET $path HTTP/1.1\r\nHost: $host\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n")
            .append("Sec-WebSocket-Key: $key\r\nSec-WebSocket-Version: 13\r\n")
        headers.forEach { (k, v) -> req.append("$k: $v\r\n") }
        output.write(req.append("\r\n").toString().toByteArray())
        output.flush()
        val status = readHttpLine()
        val code = status.split(' ').getOrNull(1)?.toIntOrNull() ?: 0
        val response = generateSequence { readHttpLine().ifEmpty { null } }
            .associate { it.substringBefore(':').trim().lowercase() to it.substringAfter(':').trim() }
        if (code != 101) {
            // A short error body, if any (never contains the request headers).
            val body = runCatching {
                val n = response["content-length"]?.toIntOrNull()?.coerceAtMost(500) ?: 0
                ByteArray(n).also { input.readFully(it) }.toString(Charsets.UTF_8)
            }.getOrDefault("")
            throw HandshakeException(code, "HTTP $code ${body.replace('\n', ' ').take(200)}")
        }
        val expected = Base64.encodeToString(MessageDigest.getInstance("SHA-1").digest((key + GUID).toByteArray()), Base64.NO_WRAP)
        if (response["sec-websocket-accept"] != expected) throw IOException("bad Sec-WebSocket-Accept")
    }

    private fun readHttpLine(): String {
        val b = ByteArrayOutputStream()
        while (true) {
            val c = input.read()
            if (c < 0) throw IOException("connection closed during handshake")
            if (c == '\n'.code) break
            if (c != '\r'.code) b.write(c)
            if (b.size() > 8192) throw IOException("header line too long")
        }
        return b.toString(Charsets.UTF_8.name())
    }

    fun sendText(text: String) = send(0x1, text.toByteArray(Charsets.UTF_8))

    /** Sends a close frame (status `code`), once, and closes the socket. */
    override fun close() = close(1000)

    fun close(code: Int) {
        synchronized(output) {
            if (!closed) runCatching { send(0x8, byteArrayOf((code shr 8).toByte(), code.toByte())) }
            closed = true
        }
        runCatching { socket.close() }
    }

    val isOpen get() = !closed

    /** Read timeout in ms (0: none); [connect] leaves it at its `timeoutMs`. */
    var readTimeout: Int
        get() = socket.soTimeout
        set(ms) { socket.soTimeout = ms }

    private fun send(opcode: Int, payload: ByteArray) = synchronized(output) {
        if (closed) throw IOException("closed")
        val mask = ByteArray(4).also(random::nextBytes)
        output.write(0x80 or opcode)
        val n = payload.size
        when {
            n < 126 -> output.write(0x80 or n)
            n < 65536 -> { output.write(0x80 or 126); output.write(n shr 8); output.write(n) }
            else -> { output.write(0x80 or 127); for (i in 7 downTo 0) output.write(((n.toLong() shr (8 * i)) and 0xFF).toInt()) }
        }
        output.write(mask)
        val masked = ByteArray(n) { (payload[it].toInt() xor mask[it and 3].toInt()).toByte() }
        output.write(masked)
        output.flush()
    }

    /**
     * The next text or binary message (binary as UTF-8 too: callers here
     * only exchange JSON), or null once the server closed the connection.
     * Answers pings itself; throws on network errors and timeouts.
     */
    fun read(): String? {
        val message = ByteArrayOutputStream()
        while (true) {
            val b0 = input.read()
            if (b0 < 0) { close(); return null }
            val b1 = input.readUnsignedByte()
            val opcode = b0 and 0x0F
            var len = (b1 and 0x7F).toLong()
            if (len == 126L) len = input.readUnsignedShort().toLong()
            else if (len == 127L) len = input.readLong()
            val mask = if (b1 and 0x80 != 0) ByteArray(4).also { input.readFully(it) } else null
            if (len < 0 || len + message.size() > MAX_MESSAGE) throw IOException("message too large")
            val payload = ByteArray(len.toInt()).also { input.readFully(it) }
            if (mask != null) for (i in payload.indices) payload[i] = (payload[i].toInt() xor mask[i and 3].toInt()).toByte()
            when (opcode) {
                0x0, 0x1, 0x2 -> {
                    message.write(payload)
                    if (b0 and 0x80 != 0) return message.toString(Charsets.UTF_8.name())
                }
                0x8 -> {
                    val code = if (payload.size >= 2) ((payload[0].toInt() and 0xFF) shl 8) or (payload[1].toInt() and 0xFF) else 1005
                    closeReason = "$code ${String(payload, minOf(2, payload.size), maxOf(0, payload.size - 2), Charsets.UTF_8)}".trim()
                    close(if (code == 1005) 1000 else code)
                    return null
                }
                0x9 -> runCatching { send(0xA, payload) }
                0xA -> {}
                else -> throw IOException("bad opcode $opcode")
            }
        }
    }

    /** Status code and reason of the server's close frame, if it sent one. */
    @Volatile var closeReason: String? = null
        private set
}
