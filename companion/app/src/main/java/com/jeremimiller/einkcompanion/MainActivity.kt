package com.jeremimiller.einkcompanion

import android.Manifest
import android.annotation.SuppressLint
import android.app.Activity
import android.bluetooth.BluetoothManager
import android.content.ComponentName
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Bundle
import android.provider.Settings
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.widget.Button
import android.widget.EditText
import android.widget.LinearLayout
import android.widget.TextView
import android.widget.Toast

/** Setup screen: pick the handheld, grant notification access, contact name. */
@SuppressLint("MissingPermission", "SetTextI18n")
class MainActivity : Activity() {

    private lateinit var status: TextView
    private lateinit var debug: TextView
    private lateinit var modelButton: Button
    private lateinit var otaButton: Button
    private val ticker = android.os.Handler(android.os.Looper.getMainLooper())
    private val tick = object : Runnable {
        override fun run() {
            refresh()
            ticker.postDelayed(this, 1000)
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        val pad = (16 * resources.displayMetrics.density).toInt()
        val root = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(pad, pad, pad, pad)
        }
        fun button(label: String, onClick: () -> Unit) =
            Button(this).apply { text = label; setOnClickListener { onClick() } }.also { root.addView(it, MATCH_PARENT, WRAP_CONTENT) }

        status = TextView(this).apply { textSize = 16f }
        root.addView(status, MATCH_PARENT, WRAP_CONTENT)

        button("1. Wybierz E-Ink (sparowany przez Bluetooth)") { pickDevice() }
        button("2. Dostęp do powiadomień") { startActivity(Intent(Settings.ACTION_NOTIFICATION_LISTENER_SETTINGS)) }
        button("3. Uruchom połączenie") { LinkService.start(this); refresh() }
        button("4. Odczyt czatu (Ułatwienia dostępu)") { startActivity(Intent(Settings.ACTION_ACCESSIBILITY_SETTINGS)) }

        root.addView(TextView(this).apply { text = "\nKontakt (nazwa czatu w WhatsApp):" })
        val contact = EditText(this).apply { setText(Store.contact(this@MainActivity)); setSingleLine() }
        root.addView(contact, MATCH_PARENT, WRAP_CONTENT)
        button("Zapisz kontakt") { Store.setContact(this, contact.text.toString()); refresh() }

        modelButton = button("") {
            Store.setOffline(this, !Store.offline(this))
            if (Store.offline(this)) Thread { LocalLlm.warmUp(applicationContext) }.start()
            refresh()
        }

        root.addView(TextView(this).apply { text = "\nAktualizacje OTA (GitHub owner/repo lub URL .bin):" })
        val ghRepo = EditText(this).apply {
            hint = "np. user/eink-handheld"
            setText(Store.githubRepo(this@MainActivity))
            setSingleLine()
        }
        root.addView(ghRepo, MATCH_PARENT, WRAP_CONTENT)
        button("Zapisz repozytorium GitHub") { Store.setGithubRepo(this, ghRepo.text.toString()); refresh() }
        otaButton = button("Sprawdź i wgraj aktualizację z GitHub") {
            if (Ota.isRunning()) {
                Ota.cancel()
            } else {
                Store.setGithubRepo(this, ghRepo.text.toString())
                Ota.updateFromGithub(this)
            }
            refresh()
        }
        button("Wgraj plik .bin z telefonu (lokalnie)") {
            val pick = Intent(Intent.ACTION_OPEN_DOCUMENT).apply {
                addCategory(Intent.CATEGORY_OPENABLE)
                type = "*/*"
            }
            startActivityForResult(pick, REQ_OTA_FILE)
        }

        button("Test: wyślij wiadomość na E-Ink") {
            val now = System.currentTimeMillis() / 1000
            Store.addNew(this, listOf(Triple(false, now, "Test z telefonu ${java.text.DateFormat.getTimeInstance().format(now * 1000)}")))
                .forEach { LinkService.send(this, it.line()) }
        }
        debug = TextView(this).apply { textSize = 11f; typeface = android.graphics.Typeface.MONOSPACE }
        root.addView(TextView(this).apply { text = "\nLog połączenia:" })
        root.addView(debug, MATCH_PARENT, WRAP_CONTENT)
        setContentView(android.widget.ScrollView(this).apply { addView(root) })

        // Keys/config handed over by adb (`am start … --es gemini_key …`), never in code.
        applyExtras(intent)

        val wanted = arrayOf(
            Manifest.permission.BLUETOOTH_CONNECT,
            Manifest.permission.POST_NOTIFICATIONS,
            Manifest.permission.RECORD_AUDIO,
            Manifest.permission.ACCESS_FINE_LOCATION,
            Manifest.permission.ACCESS_COARSE_LOCATION,
        ).filter { checkSelfPermission(it) != PackageManager.PERMISSION_GRANTED }
        if (wanted.isNotEmpty()) requestPermissions(wanted.toTypedArray(), 1)
        if (Store.deviceAddress(this) != null) {
            // Restart if it was started in the background without the mic type.
            if (!LinkService.micAllowed) stopService(Intent(this, LinkService::class.java))
            LinkService.start(this)
        }
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        applyExtras(intent)
    }

    private fun applyExtras(intent: Intent?) {
        intent ?: return
        intent.getStringExtra("gemini_key")?.let { Store.setGeminiKey(this, it); intent.removeExtra("gemini_key") }
        intent.getStringExtra("github_repo")?.let { Store.setGithubRepo(this, it); intent.removeExtra("github_repo") }
        intent.getStringExtra("github_token")?.let { Store.setGithubToken(this, it); intent.removeExtra("github_token") }
        intent.extras?.takeIf { it.containsKey("bench") }?.let { Bench.start(this, it); intent.removeExtra("bench") }
    }

    @Deprecated("Deprecated in Java")
    override fun onActivityResult(requestCode: Int, resultCode: Int, data: Intent?) {
        super.onActivityResult(requestCode, resultCode, data)
        if (requestCode == REQ_OTA_FILE && resultCode == RESULT_OK) {
            data?.data?.let { uri ->
                Ota.updateFromUri(this, uri, uri.lastPathSegment?.substringAfterLast('/') ?: "firmware.bin")
                refresh()
            }
        }
    }

    override fun onResume() {
        super.onResume()
        ticker.post(tick)
    }

    override fun onPause() {
        ticker.removeCallbacks(tick)
        super.onPause()
    }

    private fun listenerEnabled(): Boolean {
        val flat = Settings.Secure.getString(contentResolver, "enabled_notification_listeners") ?: return false
        return flat.contains(ComponentName(this, WaListener::class.java).flattenToString())
    }

    private fun readerEnabled(): Boolean {
        val flat = Settings.Secure.getString(contentResolver, Settings.Secure.ENABLED_ACCESSIBILITY_SERVICES) ?: return false
        return flat.contains(ComponentName(this, ChatReader::class.java).flattenToString())
    }

    private fun refresh() {
        status.text = buildString {
            append("Urządzenie: ${Store.deviceAddress(this@MainActivity) ?: "nie wybrano"}\n")
            append("Powiadomienia: ${if (listenerEnabled()) "dostęp przyznany" else "BRAK dostępu"}\n")
            append("Odczyt czatu: ${if (readerEnabled()) "włączony" else "wyłączony"}\n")
            val hasLoc = checkSelfPermission(Manifest.permission.ACCESS_FINE_LOCATION) == PackageManager.PERMISSION_GRANTED ||
                checkSelfPermission(Manifest.permission.ACCESS_COARSE_LOCATION) == PackageManager.PERMISSION_GRANTED
            append("Lokalizacja (Radar): ${if (hasLoc) "przyznana" else "BRAK"}\n")
            append("Gemini: ${if (Store.geminiKey(this@MainActivity).isNullOrBlank()) "brak klucza" else "klucz ustawiony"}\n")
            append("Kontakt: ${Store.contact(this@MainActivity)}\n")
            append("Link: ${LinkService.lastStatus}\n")
            append("Firmware E-Ink: ${Ota.deviceInfo()}\n")
            append("OTA: ${Ota.status}\n")
            append("Zapisane wiadomości: ${Store.messages(this@MainActivity).size}\n")
            append("Akcja odpowiedzi WhatsApp: ${if (Store.replyAction != null) "jest" else "brak (Basia musi najpierw napisać)"}")
        }
        debug.text = LinkService.debugLog().joinToString("\n")
        modelButton.text = when {
            !Store.offline(this) -> "Model: Gemini (online) – dotknij, by przełączyć"
            LocalLlm.available(this) -> "Model: Gemma na telefonie (offline) – dotknij, by przełączyć"
            else -> "Model: offline, ale brak pliku modelu – używam Gemini"
        }
        otaButton.text = if (Ota.isRunning()) "Anuluj aktualizację OTA" else "Sprawdź i wgraj aktualizację z GitHub"
    }

    companion object {
        private const val REQ_OTA_FILE = 42
    }

    private fun pickDevice() {
        if (checkSelfPermission(Manifest.permission.BLUETOOTH_CONNECT) != PackageManager.PERMISSION_GRANTED) {
            requestPermissions(arrayOf(Manifest.permission.BLUETOOTH_CONNECT), 1)
            return
        }
        val bonded = getSystemService(BluetoothManager::class.java).adapter.bondedDevices
        val dev = bonded.firstOrNull { it.name == "E-Ink Remote" }
        if (dev == null) {
            Toast.makeText(this, "Najpierw sparuj \"E-Ink Remote\" w ustawieniach Bluetooth", Toast.LENGTH_LONG).show()
            return
        }
        Store.setDeviceAddress(this, dev.address)
        LinkService.start(this)
        refresh()
    }
}
