package io.github.jrm224.einkcompanion

import android.annotation.SuppressLint
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.RemoteInput
import android.app.Service
import android.bluetooth.BluetoothDevice
import android.bluetooth.BluetoothGatt
import android.bluetooth.BluetoothGattCallback
import android.bluetooth.BluetoothGattCharacteristic
import android.bluetooth.BluetoothGattDescriptor
import android.bluetooth.BluetoothManager
import android.bluetooth.BluetoothProfile
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.os.Bundle
import android.os.IBinder
import android.os.PowerManager
import android.util.Log
import java.util.ArrayDeque
import java.util.TimeZone
import java.util.UUID

/**
 * Foreground service holding the BLE link to the handheld (GATT client of
 * its chat service). Lines are framed: first byte = flags (bit 0: more
 * fragments follow), rest = UTF-8 payload.
 */
@SuppressLint("MissingPermission") // BLUETOOTH_CONNECT is requested in MainActivity.
class LinkService : Service() {

    private var gatt: BluetoothGatt? = null
    private var rx: BluetoothGattCharacteristic? = null
    @Volatile private var attMtu = 23
    private var payload = 20
    @Volatile private var discovered = false
    private var rediscoveries = 0
    /** The last text frame sent had more of its line to follow (guarded by `writesLock`). */
    private var midLine = false
    private val writesLock = Any()
    /** Text lines get priority over speech and OTA packets so control lines never stall. */
    private val textWrites = ArrayDeque<ByteArray>()
    private val speechWrites = ArrayDeque<ByteArray>()
    private val otaWrites = ArrayDeque<ByteArray>()
    private var speech: BluetoothGattCharacteristic? = null
    private var ota: BluetoothGattCharacteristic? = null
    /** Bumped to cancel the speech stream being sent. */
    @Volatile private var playGen = 0
    private var writing = false
    private var writeGen = 0
    private val inbox = java.io.ByteArrayOutputStream()
    private var voiceWakeLock: PowerManager.WakeLock? = null
    private var txWakeLock: PowerManager.WakeLock? = null

    // Voice recording being received.
    private var voiceId: String? = null
    private var voice = Adpcm.Blocks()
    private var purpose: Purpose = Purpose.Dictation

    /** What a voice recording is for (`V begin <id> [<purpose> …]`). */
    private sealed interface Purpose {
        /** A chat reply: transcribed. */
        data object Dictation : Purpose
        /** A Rozmowa turn. */
        data object Talk : Purpose
        /** A Gemini question (new conversation, speak the answer). */
        data class Ask(val newChat: Boolean, val speak: Boolean) : Purpose
        /** The answer to Powiedz to situation `situation`. */
        data class Say(val situation: Long) : Purpose
        /** A Tłumacz recording in course language `lang`. */
        data class Translate(val lang: String) : Purpose
        /** A sentence card said aloud: `expected` in `lang`, for the Polish `pl`. */
        data class Check(val lang: String, val expected: String, val pl: String) : Purpose
    }

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onCreate() {
        super.onCreate()
        instance = this
        logFile = java.io.File(filesDir, "link.log")
        getSystemService(PowerManager::class.java)?.let { pm ->
            voiceWakeLock = pm.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "eink:voice").apply { setReferenceCounted(false) }
            txWakeLock = pm.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "eink:ble_tx").apply { setReferenceCounted(false) }
        }
        val nm = getSystemService(NotificationManager::class.java)
        nm.createNotificationChannel(NotificationChannel(CHANNEL, "Połączenie z E-Ink", NotificationManager.IMPORTANCE_MIN))
        // The microphone type lets the speech recognizer run while the phone is
        // locked. Android only grants it when the service is started while the
        // app is open (e.g. not after a phone reboot): then fall back.
        try {
            startForeground(
                1, notification("Łączenie…"),
                ServiceInfo.FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE or ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE,
            )
            micAllowed = true
        } catch (e: SecurityException) {
            startForeground(1, notification("Łączenie…"), ServiceInfo.FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE)
            micAllowed = false
            log("voice: open the app once to enable speech recognition")
        }
        connect()
        MediaApps.watch(this)
        if (Store.offline(this)) Thread { LocalLlm.warmUp(applicationContext) }.start()
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        if (gatt == null) connect()
        return START_STICKY
    }

    override fun onDestroy() {
        instance = null
        Flights.stop()
        Ota.onDisconnect()
        stopSpeech()
        runCatching { if (voiceWakeLock?.isHeld == true) voiceWakeLock?.release() }
        runCatching { if (txWakeLock?.isHeld == true) txWakeLock?.release() }
        gatt?.close()
        gatt = null
        super.onDestroy()
    }

    private fun notification(text: String): Notification =
        Notification.Builder(this, CHANNEL)
            .setSmallIcon(android.R.drawable.stat_sys_data_bluetooth)
            .setContentTitle("E-Ink Companion")
            .setContentText(text)
            .setOngoing(true)
            .build()

    private fun status(text: String) {
        lastStatus = text
        getSystemService(NotificationManager::class.java).notify(1, notification(text))
        log(text)
    }

    /** Drops Android's cached service list for the handheld (hidden API). */
    private fun refreshCache(g: BluetoothGatt) {
        try {
            val ok = g.javaClass.getMethod("refresh").invoke(g) as Boolean
            log("GATT cache refresh: $ok")
        } catch (e: Exception) {
            log("GATT cache refresh unavailable: ${e.javaClass.simpleName}")
        }
    }

    private fun connect() {
        val address = Store.deviceAddress(this) ?: return status("Brak sparowanego urządzenia")
        val adapter = getSystemService(BluetoothManager::class.java).adapter
        val device: BluetoothDevice = adapter.getRemoteDevice(address)
        // autoConnect: the stack reconnects whenever the handheld is in range.
        gatt = device.connectGatt(this, true, callback, BluetoothDevice.TRANSPORT_LE)
        status("Czekam na E-Ink…")
    }

    private val callback = object : BluetoothGattCallback() {
        override fun onConnectionStateChange(g: BluetoothGatt, st: Int, newState: Int) {
            log("connection state $newState (status $st)")
            if (newState == BluetoothProfile.STATE_CONNECTED) {
                status("Połączono, konfiguracja…")
                discovered = false
                g.requestConnectionPriority(BluetoothGatt.CONNECTION_PRIORITY_HIGH)
                g.setPreferredPhy(BluetoothDevice.PHY_LE_2M_MASK, BluetoothDevice.PHY_LE_2M_MASK, BluetoothDevice.PHY_OPTION_NO_PREFERRED)
                g.requestMtu(517)
            } else if (newState == BluetoothProfile.STATE_DISCONNECTED) {
                discovered = false
                attMtu = 23
                rx = null
                speech = null
                ota = null
                inbox.reset() // a half-received line would corrupt the first one after reconnecting
                stopSpeech()
                Flights.stop()
                Ota.onDisconnect()
                runCatching { if (voiceWakeLock?.isHeld == true) voiceWakeLock?.release() }
                runCatching { if (txWakeLock?.isHeld == true) txWakeLock?.release() }
                synchronized(writesLock) {
                    // Keep queued lines for after the reconnect (note acks, tutor
                    // turns, translations…), but not the rest of a half-sent line,
                    // which the handheld can no longer join to its start.
                    if (midLine) {
                        while (textWrites.isNotEmpty()) {
                            val b = textWrites.poll()!!
                            if (b[0].toInt() and 1 == 0) break
                        }
                    }
                    speechWrites.clear()
                    otaWrites.clear()
                    midLine = false
                    writing = false
                }
                status("Czekam na E-Ink…")
                // autoConnect keeps trying; connect() again if the stack gave up.
                if (st != BluetoothGatt.GATT_SUCCESS) g.connect()
            }
        }

        override fun onMtuChanged(g: BluetoothGatt, mtu: Int, st: Int) {
            attMtu = mtu
            payload = (mtu - 3 - 1).coerceIn(19, 508)
            if (discovered) {
                log("MTU $mtu (already discovered)")
                return
            }
            discovered = true
            log("MTU $mtu, discovering services")
            g.discoverServices()
        }

        override fun onServicesDiscovered(g: BluetoothGatt, st: Int) {
            if (rx != null) return // duplicate callback on this connection
            log("services (status $st): ${g.services.map { it.uuid.toString().take(8) }}")
            val svc = g.getService(SERVICE)
            if (svc == null) {
                if (rediscoveries++ < 3) {
                    refreshCache(g)
                    android.os.Handler(mainLooper).postDelayed({ g.discoverServices() }, 1500)
                }
                return status("Brak usługi czatu na E-Ink")
            }
            val rxChar = svc.getCharacteristic(RX)
            val missingOta = svc.getCharacteristic(OTA) == null
            if ((rxChar != null && (rxChar.properties and BluetoothGattCharacteristic.PROPERTY_WRITE_NO_RESPONSE) == 0 || missingOta) && rediscoveries++ == 0) {
                log("GATT cache stale (missing OTA or WRITE_NO_RSP), refreshing once")
                refreshCache(g)
                android.os.Handler(mainLooper).postDelayed({ g.discoverServices() }, 500)
                return
            }
            rediscoveries = 0
            subscribe(g, TX)
        }

        override fun onDescriptorWrite(g: BluetoothGatt, d: BluetoothGattDescriptor, st: Int) {
            log("subscribe result ${d.characteristic.uuid.toString().take(8)}: $st")
            if (st != BluetoothGatt.GATT_SUCCESS) return status("Błąd szyfrowania ($st)")
            // GATT allows one operation at a time. Chain: TX -> AUDIO -> NOTES.
            when (d.characteristic.uuid) {
                TX -> subscribe(g, AUDIO)
                AUDIO -> subscribe(g, NOTES)
                else -> {
                    // All subscribed: only now may lines go out (they would collide with the subscriptions).
                    val svc = g.getService(SERVICE) ?: return
                    rx = svc.getCharacteristic(RX)
                    speech = svc.getCharacteristic(SPEECH)
                    ota = svc.getCharacteristic(OTA)
                    status("Połączono z E-Ink")
                    pump()
                }
            }
        }

        override fun onCharacteristicChanged(g: BluetoothGatt, c: BluetoothGattCharacteristic, value: ByteArray) {
            if (c.uuid == AUDIO) {
                if (voiceId == null) return
                voice.add(value)
                // Rozmowa Live: each block goes on to Gemini right away.
                if (purpose == Purpose.Talk) Tutor.audio(value)
                return
            }
            if (c.uuid == NOTES) return Notes.onAudio(value)
            if (c.uuid != TX || value.isEmpty()) return
            inbox.write(value, 1, value.size - 1)
            if (value[0].toInt() and 1 == 0) {
                val line = inbox.toString(Charsets.UTF_8)
                inbox.reset()
                handle(line)
            }
        }

        override fun onCharacteristicWrite(g: BluetoothGatt, c: BluetoothGattCharacteristic, st: Int) {
            if (st != BluetoothGatt.GATT_SUCCESS) log("write result: $st")
            synchronized(writesLock) {
                writing = false
                writeGen++
            }
            pump()
        }
    }

    /** A line from the handheld. */
    private fun handle(line: String) {
        if (Ota.onLine(this, line)) return
        log("<- ${line.take(50)}")
        val f = line.split('\t', limit = 3)
        when (f[0]) {
            "H" -> {
                val last = f.getOrNull(1)?.toLongOrNull() ?: 0
                enqueue(clockLine())
                Store.messages(this).filter { it.id > last }.takeLast(50).forEach { enqueue(it.line()) }
                // Read on the phone while the handheld was away: clear its B.
                if (WaListener.instance?.contactUnread() == false) enqueue("U")
                Notes.onHello(this) { enqueue(it) }
                MediaApps.hello { enqueue(it) }
                if (Store.takePendingConfigSync(this)) enqueue(Store.configLine(this))
                if (Store.takePendingWeightsSync(this)) enqueue(Store.dailyWeightsLine(this))
                if (Store.takePendingQrSync(this) || Store.qrCodes(this).isNotEmpty()) {
                    QrCodes.syncLines(this).forEach { enqueue(it) }
                }
                // A hello means the handheld (re)started: nothing it was
                // playing or talking about is on its screen any more.
                stopSpeech()
                Flights.stop()
                Tutor.abandon(this)
            }
            "N" -> {
                val p = line.split('\t')
                val id = p.getOrNull(2)?.toLongOrNull() ?: return
                when (p[1]) {
                    "begin" -> Notes.begin(id, p.getOrNull(3)?.toLongOrNull() ?: 0)
                    "cancel" -> Notes.cancel(id)
                    "end" -> Notes.end(this, id, p.getOrNull(3)?.toIntOrNull() ?: 0) { enqueue(it) }
                }
            }
            "MP", "MB", "MI" -> {
                val p = line.split('\t', limit = 3)
                when (p[0]) {
                    "MP" -> MediaApps.play(this, p.getOrElse(1) { "" }, toHandheld)
                    "MB" -> MediaApps.browse(this, p.getOrElse(1) { "" }, p.getOrElse(2) { "" }, toHandheld)
                    else -> if (p.size == 3) MediaApps.playItem(this, p[1], p[2], toHandheld)
                }
            }
            "MK" -> {
                when (f.getOrNull(1)) {
                    "back", "now" -> Sampler.start(this, f[1] == "back", NtsPlayer.title(), toHandheld)
                    else -> Sampler.stop(this, toHandheld)
                }
            }
            "RS" -> Tutor.start(this, line, toHandheld)
            "GX" -> Tutor.explain(this, line, toHandheld)
            "PX" -> Tutor.explainPoker(this, line, toHandheld)
            "FW" -> {
                val p = line.split('\t')
                val zoom = p.getOrNull(1)?.toIntOrNull() ?: 10
                val on = p.getOrNull(2) == "1"
                Flights.watch(this, zoom, on, toHandheld)
            }
            "FR" -> f.getOrNull(1)?.let { Flights.route(it, toHandheld) }
            "RD" -> Tutor.delete(this, line)
            "TS" -> Translator.save(this, line)
            "PS" -> Practice.situation(this, line, toHandheld)
            "RE" -> Tutor.end(this, toHandheld)
            "NU" -> Notes.onUpdate(this, line)
            "ND" -> f.getOrNull(1)?.toLongOrNull()?.let { Notes.onDelete(this, it) }
            "Y" -> {
                val p = line.split('\t', limit = 3)
                if (p.size == 3) Speaker.say(this, p[1], p[2])
            }
            "P" -> if (f.getOrNull(1) == "stop") {
                log("speech stopped on the handheld")
                stopSpeech()
                Tutor.stopped()
            }
            "V" -> {
                val parts = line.split('\t')
                val id = parts.getOrNull(2) ?: return
                when (parts[1]) {
                    "begin" -> {
                        voiceWakeLock?.acquire(60_000L)
                        voiceId = id; voice = Adpcm.Blocks()
                        val arg = parts.getOrNull(4)
                        purpose = when (parts.getOrNull(3)) {
                            "tutor" -> Purpose.Talk
                            "gemini" -> Purpose.Ask(arg == "1", parts.getOrNull(5) == "1")
                            "say" -> arg?.toLongOrNull()?.let { Purpose.Say(it) }
                            "translate" -> arg?.let { Purpose.Translate(it) }
                            "check" -> arg?.let { Purpose.Check(it, parts.getOrElse(5) { "" }, parts.getOrElse(6) { "" }) }
                            else -> null
                        } ?: Purpose.Dictation
                        if (purpose == Purpose.Talk) Tutor.begin()
                    }
                    "cancel" -> if (voiceId == id) {
                        voiceId = null
                        runCatching { if (voiceWakeLock?.isHeld == true) voiceWakeLock?.release() }
                        if (purpose == Purpose.Talk) Tutor.cancel()
                    }
                    "end" -> if (voiceId == id) {
                        voiceId = null
                        // Keep CPU awake through decode + worker thread handoff (GeminiClient/LocalLlm take their own).
                        voiceWakeLock?.acquire(5_000L)
                        val pcm = Adpcm.decodeAll(voice.bytes(parts.getOrNull(3)?.toIntOrNull()?.coerceAtMost(1600) ?: 0))
                        log("voice $id: ${pcm.size / 16000.0}s received")
                        when (val p = purpose) {
                            Purpose.Talk -> Tutor.turn(this, pcm, toHandheld)
                            is Purpose.Translate -> Translator.translate(this, id, p.lang, pcm, toHandheld)
                            is Purpose.Say -> Practice.answer(this, p.situation, pcm, toHandheld)
                            is Purpose.Check -> Practice.check(this, id, p.lang, p.expected, p.pl, pcm, toHandheld)
                            is Purpose.Ask -> GeminiClient.ask(this, pcm, p.newChat) { r ->
                                r.onSuccess { (q, a, lang) ->
                                    enqueue("A\t$id\t${field(q)}\t$a")
                                    if (p.speak) Speaker.say(this, lang, a)
                                }
                                    .onFailure { enqueue("E\t$id\t${field(it.message)}") }
                            }
                            Purpose.Dictation -> dictation(id, pcm)
                        }
                    }
                }
            }
            "R" -> {
                val id = f.getOrNull(1) ?: return
                val ok = reply(f.getOrNull(2) ?: "")
                enqueue("S\t$id\t${if (ok) "ok" else "err"}")
            }
        }
    }

    /** A chat reply: Gemini transcribes (fast, robust); Android's recognizer is the fallback. */
    private fun dictation(id: String, pcm: ShortArray) = GeminiClient.transcribe(this, pcm) { r ->
        r.onSuccess { enqueue("X\t$id\t${field(it)}") }
            .onFailure { e ->
                // Silence, or a timeout (bad network): the recognizer would only add waiting.
                if (e.message == GeminiClient.NO_SPEECH || e.message?.contains("zbyt długo") == true) return@onFailure enqueue("E\t$id\t${field(e.message)}")
                log("gemini transcription failed (${e.message}), trying the phone recognizer")
                Transcriber.transcribe(this, pcm) { r2 ->
                    r2.onSuccess { enqueue("X\t$id\t${field(it)}") }
                        .onFailure { enqueue("E\t$id\t${field(it.message)}") }
                }
            }
    }

    /** Sends a reply through WhatsApp's notification "Reply" action. */
    private fun reply(text: String): Boolean {
        val action = Store.replyAction ?: return false.also { log("reply: no WhatsApp reply action yet") }
        return try {
            val inputs = action.remoteInputs ?: return false
            val results = Bundle().apply { inputs.forEach { putCharSequence(it.resultKey, text) } }
            val intent = Intent()
            RemoteInput.addResultsToIntent(inputs, intent, results)
            action.actionIntent.send(this, 0, intent)
            log("reply sent via WhatsApp")
            true
        } catch (e: Exception) {
            log("reply failed: $e")
            Log.w(TAG, "reply failed", e)
            false
        }
    }

    /** Enables notifications of `uuid`; retried while the GATT queue is busy (another discovery's chain). */
    private fun subscribe(g: BluetoothGatt, uuid: java.util.UUID, tries: Int = 10) {
        val c = g.getService(SERVICE)?.getCharacteristic(uuid) ?: return status("Brak usługi czatu na E-Ink")
        val d = c.getDescriptor(CCCD) ?: return status("Brak CCCD")
        g.setCharacteristicNotification(c, true)
        val r = g.writeDescriptor(d, BluetoothGattDescriptor.ENABLE_NOTIFICATION_VALUE)
        if (r != BluetoothGatt.GATT_SUCCESS && tries > 0 && gatt === g) {
            android.os.Handler(mainLooper).postDelayed({ subscribe(g, uuid, tries - 1) }, 200)
        }
    }

    /** Sends a reply line to the handheld (logged). */
    private val toHandheld = { line: String -> log("-> ${line.take(60)}"); enqueue(line) }

    private fun enqueue(line: String) {
        // Replies of slow work started by a service instance that is gone go to the current one.
        instance?.takeIf { it !== this }?.let { return it.enqueue(line) }
        val bytes = line.toByteArray(Charsets.UTF_8)
        synchronized(writesLock) {
            var i = 0
            do {
                val end = minOf(bytes.size, i + payload)
                val frame = ByteArray(1 + end - i)
                frame[0] = if (end < bytes.size) 1 else 0
                System.arraycopy(bytes, i, frame, 1, end - i)
                textWrites.add(frame)
                i = end
            } while (i < bytes.size)
        }
        txWakeLock?.acquire(5_000L)
        pump()
    }

    private fun pump() {
        val g = gatt ?: return
        // Kind: 0 = text line (RX), 1 = speech (SPEECH), 2 = OTA chunk (OTA).
        val (kind, bytes) = synchronized(writesLock) {
            if (writing) return
            val t = textWrites.poll()
            if (t != null) {
                writing = true
                0 to t
            } else {
                val s = speechWrites.poll()
                if (s != null) {
                    writing = true
                    1 to s
                } else {
                    val o = otaWrites.poll() ?: run {
                        runCatching { if (txWakeLock?.isHeld == true) txWakeLock?.release() }
                        return
                    }
                    writing = true
                    2 to o
                }
            }
        }
        val c = when (kind) {
            0 -> rx
            1 -> speech
            else -> ota
        } ?: run {
            // Not connected: speech/OTA are dropped, text lines wait for the reconnect.
            synchronized(writesLock) {
                if (kind == 0) {
                    textWrites.addFirst(bytes)
                    while (textWrites.size > MAX_QUEUED) textWrites.pollLast()
                }
                writing = false
            }
            return
        }
        val noRsp = (c.properties and BluetoothGattCharacteristic.PROPERTY_WRITE_NO_RESPONSE) != 0
        val type = if (kind != 0 || noRsp) BluetoothGattCharacteristic.WRITE_TYPE_NO_RESPONSE else BluetoothGattCharacteristic.WRITE_TYPE_DEFAULT
        val r = g.writeCharacteristic(c, bytes, type)
        if (r == BluetoothGatt.GATT_SUCCESS) {
            val gen = synchronized(writesLock) {
                if (kind == 0) midLine = bytes[0].toInt() and 1 == 1
                ++writeGen
            }
            // Watchdog: if Android's BLE stack drops an onCharacteristicWrite callback while asleep, recover cleanly.
            pacer.schedule({
                val stalled = synchronized(writesLock) {
                    if (writing && writeGen == gen) {
                        writing = false
                        true
                    } else {
                        false
                    }
                }
                if (stalled) {
                    log("ble: write callback stalled, resuming pump")
                    pump()
                }
            }, 2000, java.util.concurrent.TimeUnit.MILLISECONDS)
        } else {
            Log.w(TAG, "write failed ($r), retrying")
            synchronized(writesLock) {
                when (kind) {
                    0 -> textWrites.addFirst(bytes)
                    1 -> speechWrites.addFirst(bytes)
                    else -> otaWrites.addFirst(bytes)
                }
                writing = false
            }
            pacer.schedule({ pump() }, 5, java.util.concurrent.TimeUnit.MILLISECONDS)
        }
    }

    /** Streams a whole utterance of 16 kHz speech (1.5 s head start, see [Speech]). */
    private fun stream(pcm: ShortArray) = Speech(75).run { append(pcm); finish() }

    /**
     * One utterance streamed to the handheld speaker while it is produced:
     * 16 kHz speech as numbered IMA-ADPCM blocks of 20 ms, packed up to 3 per
     * BLE packet (when MTU allows) and paced at real time after a head start
     * of `head` blocks. The handheld plays through a jitter buffer, so the lead
     * absorbs slow patches of a weak BLE link. Starting another utterance (or a
     * stop) cancels this one.
     */
    inner class Speech(private val head: Int) {
        private val gen = ++playGen
        private val enc = Adpcm.Encoder()
        private var rest = ShortArray(0)
        private var seq = 0
        private var start = 0L
        private val batch = ((attMtu - 5) / Adpcm.BLOCK).coerceIn(1, 3)
        private var pktSeq = 0
        private var pktBlocks = 0
        private val pkt = java.io.ByteArrayOutputStream(2 + batch * Adpcm.BLOCK)

        init {
            synchronized(writesLock) { speechWrites.clear() }
        }

        @Synchronized fun append(pcm: ShortArray) {
            rest += pcm
            var from = 0
            while (rest.size - from >= 320) {
                block(rest, from, 320)
                from += 320
            }
            rest = rest.copyOfRange(from, rest.size)
        }

        /** Sends the last partial block and flushes any buffered blocks. */
        @Synchronized fun finish() {
            if (rest.isNotEmpty()) block(rest, 0, rest.size)
            rest = ShortArray(0)
            flush()
        }

        /** Stops this utterance (if it is still the current one). */
        fun cancel() {
            if (playGen == gen) stopSpeech()
        }

        private fun block(pcm: ShortArray, from: Int, n: Int) {
            if (playGen != gen) return
            val i = seq++
            if (pktBlocks == 0) {
                if (i == 0) start = android.os.SystemClock.uptimeMillis()
                pktSeq = i
                pkt.reset()
                pkt.write(i and 0xFF)
                pkt.write((i shr 8) and 0xFF)
            }
            pkt.write(enc.encode(pcm, from, n))
            pktBlocks++
            if (pktBlocks >= batch) flush()
        }

        private fun flush() {
            if (pktBlocks == 0 || playGen != gen) {
                pktBlocks = 0
                return
            }
            val frame = pkt.toByteArray()
            val firstSeq = pktSeq
            pktBlocks = 0
            val now = android.os.SystemClock.uptimeMillis()
            pacer.schedule({
                if (playGen != gen) return@schedule
                synchronized(writesLock) { speechWrites.add(frame) }
                pump()
            }, maxOf(0L, start + maxOf(0, firstSeq - head) * 20L - now), java.util.concurrent.TimeUnit.MILLISECONDS)
        }
    }

    private fun stopSpeech() {
        playGen++
        synchronized(writesLock) { speechWrites.clear() }
    }

    companion object {
        private const val TAG = "LinkService"
        /** Paces speech frames and write retries (one per process, shared by service instances). */
        private val pacer = java.util.concurrent.Executors.newSingleThreadScheduledExecutor()
        /** Writes `link.log` off the GATT callback thread so disk I/O never stalls BLE. */
        private val logWriter = java.util.concurrent.Executors.newSingleThreadExecutor()
        /** Frames kept while disconnected (the newest are dropped beyond this). */
        private const val MAX_QUEUED = 2000
        private const val CHANNEL = "link"
        val SERVICE: UUID = UUID.fromString("5b1e0001-8d6a-4c7e-9f3b-2a6d4e1c7b90")
        val RX: UUID = UUID.fromString("5b1e0002-8d6a-4c7e-9f3b-2a6d4e1c7b90")
        val TX: UUID = UUID.fromString("5b1e0003-8d6a-4c7e-9f3b-2a6d4e1c7b90")
        val SPEECH: UUID = UUID.fromString("5b1e0005-8d6a-4c7e-9f3b-2a6d4e1c7b90")
        val AUDIO: UUID = UUID.fromString("5b1e0004-8d6a-4c7e-9f3b-2a6d4e1c7b90")
        val NOTES: UUID = UUID.fromString("5b1e0006-8d6a-4c7e-9f3b-2a6d4e1c7b90")
        val OTA: UUID = UUID.fromString("5b1e0007-8d6a-4c7e-9f3b-2a6d4e1c7b90")
        val CCCD: UUID = UUID.fromString("00002902-0000-1000-8000-00805f9b34fb")

        @Volatile var instance: LinkService? = null
            private set
        @Volatile var lastStatus = "Nie uruchomiono"
        /** Whether this service run may use speech recognition in the background. */
        @Volatile var micAllowed = false
        private val debug = ArrayDeque<String>()

        /** Recent link events, shown in the app for debugging. */
        fun debugLog(): List<String> = synchronized(debug) { debug.toList() }

        fun log(msg: String) {
            Log.i(TAG, msg)
            val now = java.util.Date()
            val t = java.text.SimpleDateFormat("HH:mm:ss", java.util.Locale.ROOT).format(now)
            synchronized(debug) {
                debug.addFirst("$t $msg")
                while (debug.size > 25) debug.removeLast()
            }
            val line = java.text.SimpleDateFormat("MM-dd HH:mm:ss.SSS ", java.util.Locale.ROOT).format(now) + msg + "\n"
            logFile?.let { f ->
                logWriter.execute {
                    runCatching {
                        if (f.length() > LOG_MAX) f.renameTo(java.io.File(f.path + ".1"))
                        f.appendText(line)
                    }
                }
            }
        }

        /**
         * Rolling copy of [log] in app storage (`files/link.log`, the previous
         * one as `link.log.1`): Android's log only keeps a few minutes.
         */
        @Volatile private var logFile: java.io.File? = null
        private const val LOG_MAX = 512 * 1024

        /**
         * Head start of live speech: up to 1 s is sent as soon as Gemini
         * produces it. The handheld still starts after its 400 ms prebuffer,
         * so this adds no delay, only slack against Bluetooth hiccups (with
         * 400 ms the first tests had 2 dropouts per reply).
         */
        private const val LIVE_HEAD = 50

        /** A new utterance to stream to the handheld as it is produced (null if not connected). */
        fun speech(): Speech? = instance?.let { s -> s.Speech(LIVE_HEAD) }

        /** Plays 16 kHz speech on the handheld (if connected). */
        fun playOnHandheld(pcm: ShortArray) {
            instance?.stream(pcm) ?: log("speech: handheld not connected")
        }

        fun start(ctx: Context) {
            ctx.startForegroundService(Intent(ctx, LinkService::class.java))
        }

        /** `T` line: phone time + UTC offset (the handheld syncs its clock to it). */
        fun clockLine(): String {
            val now = System.currentTimeMillis()
            return "T\t${now / 1000}\t${TimeZone.getDefault().getOffset(now) / 1000}"
        }

        /** Sends a line only if the handheld is connected right now. */
        fun sendIfConnected(line: String): Boolean {
            val s = instance ?: return false
            if (s.rx == null) return false
            s.enqueue(line)
            return true
        }

        fun hasOtaChannel(): Boolean {
            val s = instance ?: return false
            return s.rx != null && s.ota != null
        }

        fun otaMtuPayload(): Int {
            val s = instance ?: return 200
            return (s.attMtu - 3 - 4).coerceIn(16, 504)
        }

        fun sendOtaChunk(frame: ByteArray) {
            val s = instance ?: return
            synchronized(s.writesLock) { s.otaWrites.add(frame) }
            s.txWakeLock?.acquire(15_000L)
            s.pump()
        }

        fun clearOtaQueue() {
            val s = instance ?: return
            synchronized(s.writesLock) { s.otaWrites.clear() }
        }

        /** Sends a line if the link is up (otherwise the next hello resyncs). */
        fun send(ctx: Context, line: String) {
            instance?.enqueue(line) ?: start(ctx)
        }
    }
}
