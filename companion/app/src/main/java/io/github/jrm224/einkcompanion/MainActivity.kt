package io.github.jrm224.einkcompanion

import android.Manifest
import android.annotation.SuppressLint
import android.app.Activity
import android.bluetooth.BluetoothManager
import android.content.ComponentName
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Bundle
import android.provider.Settings
import android.text.InputType
import android.view.Gravity
import android.view.View
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.widget.Button
import android.widget.CheckBox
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
    private lateinit var modeButton: Button
    private lateinit var autoOtaButton: Button
    private lateinit var otaButton: Button
    private lateinit var appUpdateButton: Button
    private lateinit var launcherSummary: TextView
    private lateinit var weightsSummary: TextView
    private lateinit var qrSummary: TextView
    private lateinit var qrListBox: LinearLayout
    private val appChecks = mutableMapOf<String, CheckBox>()
    private val slotLabels = arrayOfNulls<TextView>(9)
    private lateinit var goalLabel: TextView
    private val langChecks = arrayOfNulls<CheckBox>(3)
    private val weightLabels = arrayOfNulls<TextView>(13)
    private var suppressCheckCallback = false
    private val ticker = android.os.Handler(android.os.Looper.getMainLooper())
    private val tick = object : Runnable {
        override fun run() {
            refresh()
            ticker.postDelayed(this, 1000)
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        // Keys/config handed over by adb (`am start … --es gemini_key …`), never in code.
        applyExtras(intent)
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

        // --- E-Ink device mode, launcher layout & Dzisiaj topic weights ---
        root.addView(TextView(this).apply { text = "\nKonfiguracja E-Ink:"; textSize = 15f })
        modeButton = button("") {
            val next = if (Store.deviceMode(this) == 1) 0 else 1
            Store.setDeviceMode(this, next)
            pushDeviceConfig()
            refreshConfigViews()
            refresh()
        }

        val launcherPanel = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            visibility = View.GONE
            setPadding((8 * resources.displayMetrics.density).toInt(), 0, 0, (8 * resources.displayMetrics.density).toInt())
        }
        val launcherToggle = button("▸ Aplikacje i układ Launchera (3×3)") {
            val open = launcherPanel.visibility != View.VISIBLE
            launcherPanel.visibility = if (open) View.VISIBLE else View.GONE
            refreshConfigViews()
        }
        launcherSummary = TextView(this).apply { textSize = 12f }
        root.addView(launcherSummary, MATCH_PARENT, WRAP_CONTENT)
        buildLauncherPanel(launcherPanel)
        root.addView(launcherPanel, MATCH_PARENT, WRAP_CONTENT)

        val weightsPanel = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            visibility = View.GONE
            setPadding((8 * resources.displayMetrics.density).toInt(), 0, 0, (8 * resources.displayMetrics.density).toInt())
        }
        val weightsToggle = button("▸ Częstotliwość tematów w Dzisiaj") {
            val open = weightsPanel.visibility != View.VISIBLE
            weightsPanel.visibility = if (open) View.VISIBLE else View.GONE
            refreshConfigViews()
        }
        weightsSummary = TextView(this).apply { textSize = 12f }
        root.addView(weightsSummary, MATCH_PARENT, WRAP_CONTENT)
        buildWeightsPanel(weightsPanel)
        root.addView(weightsPanel, MATCH_PARENT, WRAP_CONTENT)

        val qrPanel = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            visibility = View.GONE
            setPadding((8 * resources.displayMetrics.density).toInt(), 0, 0, (8 * resources.displayMetrics.density).toInt())
        }
        val qrToggle = button("▸ Kody QR (portfel offline)") {
            val open = qrPanel.visibility != View.VISIBLE
            qrPanel.visibility = if (open) View.VISIBLE else View.GONE
            refreshConfigViews()
        }
        qrSummary = TextView(this).apply { textSize = 12f }
        root.addView(qrSummary, MATCH_PARENT, WRAP_CONTENT)
        buildQrPanel(qrPanel)
        root.addView(qrPanel, MATCH_PARENT, WRAP_CONTENT)

        // Keep arrow glyphs in sync when toggling collapsible panels.
        launcherToggle.setOnClickListener {
            val open = launcherPanel.visibility != View.VISIBLE
            launcherPanel.visibility = if (open) View.VISIBLE else View.GONE
            launcherToggle.text = "${if (open) "▾" else "▸"} Aplikacje i układ Launchera (3×3)"
            refreshConfigViews()
        }
        weightsToggle.setOnClickListener {
            val open = weightsPanel.visibility != View.VISIBLE
            weightsPanel.visibility = if (open) View.VISIBLE else View.GONE
            weightsToggle.text = "${if (open) "▾" else "▸"} Częstotliwość tematów w Dzisiaj"
            refreshConfigViews()
        }
        qrToggle.setOnClickListener {
            val open = qrPanel.visibility != View.VISIBLE
            qrPanel.visibility = if (open) View.VISIBLE else View.GONE
            qrToggle.text = "${if (open) "▾" else "▸"} Kody QR (portfel offline)"
            refreshConfigViews()
        }

        root.addView(TextView(this).apply { text = "\nKlucz Gemini API (opcjonalny – funkcje AI/głosowe):" })
        val apiKey = EditText(this).apply {
            hint = "AIza..."
            inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_PASSWORD
            setSingleLine()
        }
        root.addView(apiKey, MATCH_PARENT, WRAP_CONTENT)
        button("Zapisz klucz Gemini") {
            val k = apiKey.text.toString().trim()
            if (k.isNotEmpty()) {
                Store.setGeminiKey(this, k)
                apiKey.setText("")
                Toast.makeText(this, "Klucz Gemini zapisany", Toast.LENGTH_SHORT).show()
                refresh()
            }
        }

        root.addView(TextView(this).apply { text = "\nAktualizacje OTA (GitHub owner/repo lub URL .bin):" })
        val ghRepo = EditText(this).apply {
            hint = "np. user/eink-handheld"
            setText(Store.githubRepo(this@MainActivity))
            setSingleLine()
        }
        root.addView(ghRepo, MATCH_PARENT, WRAP_CONTENT)
        button("Zapisz repozytorium GitHub") { Store.setGithubRepo(this, ghRepo.text.toString()); refresh() }
        autoOtaButton = button("") {
            Store.setAutoOtaOnCharge(this, !Store.autoOtaOnCharge(this))
            refresh()
        }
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
        appUpdateButton = button("Sprawdź aktualizację aplikacji (APK)") {
            Store.setGithubRepo(this, ghRepo.text.toString())
            AppUpdater.updateNow(this)
            refresh()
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

        refreshConfigViews()
        AppUpdater.checkQuietly(this)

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
        intent.getStringExtra("contact")?.let { Store.setContact(this, it); intent.removeExtra("contact") }
        intent.getStringExtra("device")?.let { Store.setDeviceAddress(this, it); intent.removeExtra("device") }
        if (intent.hasExtra("offline")) {
            Store.setOffline(this, intent.getBooleanExtra("offline", false))
            intent.removeExtra("offline")
        }
        intent.getStringExtra("github_repo")?.let { Store.setGithubRepo(this, it); intent.removeExtra("github_repo") }
        intent.getStringExtra("github_token")?.let { Store.setGithubToken(this, it); intent.removeExtra("github_token") }
        intent.getStringExtra("qr_text")?.let { qrText ->
            val qrLabel = intent.getStringExtra("qr_label")
            intent.removeExtra("qr_text")
            intent.removeExtra("qr_label")
            QrCodes.createEntry(qrText, qrLabel)?.let { entry ->
                Store.addOrUpdateQrCode(this, entry)
                pushQrCodes(silent = true)
            }
        }
        intent.extras?.takeIf { it.containsKey("bench") }?.let { Bench.start(this, it); intent.removeExtra("bench") }
    }

    @Deprecated("Deprecated in Java")
    override fun onActivityResult(requestCode: Int, resultCode: Int, data: Intent?) {
        super.onActivityResult(requestCode, resultCode, data)
        if (resultCode != RESULT_OK || data == null) return
        when (requestCode) {
            REQ_OTA_FILE -> {
                data.data?.let { uri ->
                    Ota.updateFromUri(this, uri, uri.lastPathSegment?.substringAfterLast('/') ?: "firmware.bin")
                    refresh()
                }
            }
            REQ_QR_SCAN -> {
                val text = data.getStringExtra(QrScanActivity.EXTRA_QR_TEXT) ?: return
                promptAndSaveQr(text)
            }
            REQ_QR_IMAGE -> {
                val uri = data.data ?: return
                Thread {
                    val decoded = QrCodes.decodeUri(applicationContext, uri)
                    runOnUiThread {
                        if (decoded != null) {
                            promptAndSaveQr(decoded)
                        } else {
                            Toast.makeText(this, "Nie znaleziono kodu QR na obrazku", Toast.LENGTH_LONG).show()
                        }
                    }
                }.start()
            }
        }
    }

    override fun onResume() {
        super.onResume()
        Flights.warmUpLocation(this)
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
            val cachedLoc = Store.lastLocation(this@MainActivity)
            val locText = when {
                !hasLoc -> "BRAK"
                cachedLoc != null -> "przyznana (%.2f, %.2f)".format(cachedLoc.first, cachedLoc.second)
                else -> "przyznana (czekam na GPS…)"
            }
            append("Lokalizacja (Radar): $locText\n")
            append("Gemini: ${if (Store.geminiKey(this@MainActivity).isNullOrBlank()) "brak klucza" else "klucz ustawiony"}\n")
            val contactName = Store.contact(this@MainActivity)
            append("Kontakt: ${contactName.ifBlank { "nie ustawiono" }}\n")
            append("Link: ${LinkService.lastStatus}\n")
            append("Aplikacja: ${AppUpdater.installedVersion(this@MainActivity)}")
            if (AppUpdater.status.isNotEmpty()) append(" · ${AppUpdater.status}")
            append("\n")
            append("Firmware E-Ink: ${Ota.deviceInfo()}\n")
            append("OTA: ${Ota.status}\n")
            append("Zapisane wiadomości: ${Store.messages(this@MainActivity).size}\n")
            val missingHint = if (contactName.isBlank()) "ustaw kontakt WhatsApp" else "$contactName musi najpierw napisać"
            append("Akcja odpowiedzi WhatsApp: ${if (Store.replyAction != null) "jest" else "brak ($missingHint)"}")
        }
        debug.text = LinkService.debugLog().joinToString("\n")
        modelButton.text = when {
            !Store.offline(this) -> "Model: Gemini (online) – dotknij, by przełączyć"
            LocalLlm.available(this) -> "Model: Gemma na telefonie (offline) – dotknij, by przełączyć"
            else -> "Model: offline, ale brak pliku modelu – używam Gemini"
        }
        modeButton.text = if (Store.deviceMode(this) == 1) {
            "Tryb E-Ink: Tylko Dzisiaj – dotknij, by przełączyć"
        } else {
            "Tryb E-Ink: Launcher (3×3) – dotknij, by przełączyć"
        }
        autoOtaButton.text = if (Store.autoOtaOnCharge(this)) {
            "Auto-OTA przy ładowaniu: WŁ. – dotknij, by wyłączyć"
        } else {
            "Auto-OTA przy ładowaniu: WYŁ. – dotknij, by włączyć"
        }
        otaButton.text = if (Ota.isRunning()) "Anuluj aktualizację OTA" else "Sprawdź i wgraj aktualizację z GitHub"
        appUpdateButton.text = when {
            AppUpdater.isBusy() -> AppUpdater.status.ifBlank { "Sprawdzam aktualizację aplikacji…" }
            AppUpdater.availableTag != null -> "Zainstaluj aktualizację aplikacji (${AppUpdater.availableTag})"
            else -> "Sprawdź aktualizację aplikacji (APK)"
        }
    }

    private fun buildLauncherPanel(panel: LinearLayout) {
        panel.addView(TextView(this).apply { text = "Zainstalowane aplikacje:"; textSize = 13f })
        for ((tok, label) in APPS) {
            val cb = CheckBox(this).apply {
                text = label
                setOnCheckedChangeListener { _, checked ->
                    if (suppressCheckCallback) return@setOnCheckedChangeListener
                    val slots = Store.launcherSlots(this@MainActivity).toMutableList()
                    if (checked) {
                        if (tok !in slots) {
                            val empty = slots.indexOf("-")
                            if (empty >= 0) slots[empty] = tok
                        }
                    } else {
                        val idx = slots.indexOf(tok)
                        if (idx >= 0) {
                            if (slots.count { it != "-" } <= 1) {
                                Toast.makeText(this@MainActivity, "Musi zostać przynajmniej 1 aplikacja", Toast.LENGTH_SHORT).show()
                                suppressCheckCallback = true
                                isChecked = true
                                suppressCheckCallback = false
                                return@setOnCheckedChangeListener
                            }
                            slots[idx] = "-"
                        }
                    }
                    Store.setLauncherSlots(this@MainActivity, slots)
                    refreshConfigViews()
                }
            }
            appChecks[tok] = cb
            panel.addView(cb, MATCH_PARENT, WRAP_CONTENT)
        }

        panel.addView(TextView(this).apply { text = "\nKolejność kafelków w siatce 3×3:"; textSize = 13f })
        val btnW = (44 * resources.displayMetrics.density).toInt()
        for (i in 0 until 9) {
            val row = LinearLayout(this).apply {
                orientation = LinearLayout.HORIZONTAL
                gravity = Gravity.CENTER_VERTICAL
            }
            val tv = TextView(this).apply { textSize = 13f }
            slotLabels[i] = tv
            row.addView(tv, LinearLayout.LayoutParams(0, WRAP_CONTENT, 1f))
            row.addView(Button(this).apply {
                text = "↑"
                setOnClickListener {
                    if (i > 0) {
                        val slots = Store.launcherSlots(this@MainActivity).toMutableList()
                        val tmp = slots[i - 1]; slots[i - 1] = slots[i]; slots[i] = tmp
                        Store.setLauncherSlots(this@MainActivity, slots)
                        refreshConfigViews()
                    }
                }
            }, LinearLayout.LayoutParams(btnW, WRAP_CONTENT))
            row.addView(Button(this).apply {
                text = "↓"
                setOnClickListener {
                    if (i < 8) {
                        val slots = Store.launcherSlots(this@MainActivity).toMutableList()
                        val tmp = slots[i + 1]; slots[i + 1] = slots[i]; slots[i] = tmp
                        Store.setLauncherSlots(this@MainActivity, slots)
                        refreshConfigViews()
                    }
                }
            }, LinearLayout.LayoutParams(btnW, WRAP_CONTENT))
            panel.addView(row, MATCH_PARENT, WRAP_CONTENT)
        }

        panel.addView(Button(this).apply {
            text = "Wyślij tryb i układ na E-Ink"
            setOnClickListener { pushDeviceConfig() }
        }, MATCH_PARENT, WRAP_CONTENT)
        panel.addView(Button(this).apply {
            text = "Przywróć domyślny układ"
            setOnClickListener {
                Store.setLauncherSlots(this@MainActivity, Store.DEFAULT_SLOTS)
                refreshConfigViews()
                pushDeviceConfig()
            }
        }, MATCH_PARENT, WRAP_CONTENT)
    }

    private fun buildQrPanel(panel: LinearLayout) {
        panel.addView(Button(this).apply {
            text = "Skanuj kod QR (aparat)"
            setOnClickListener {
                startActivityForResult(Intent(this@MainActivity, QrScanActivity::class.java), REQ_QR_SCAN)
            }
        }, MATCH_PARENT, WRAP_CONTENT)
        panel.addView(Button(this).apply {
            text = "Importuj kod QR z obrazka / zrzutu"
            setOnClickListener {
                val pick = Intent(Intent.ACTION_OPEN_DOCUMENT).apply {
                    addCategory(Intent.CATEGORY_OPENABLE)
                    type = "image/*"
                }
                startActivityForResult(pick, REQ_QR_IMAGE)
            }
        }, MATCH_PARENT, WRAP_CONTENT)
        panel.addView(Button(this).apply {
            text = "Dodaj kod QR z tekstu / linku"
            setOnClickListener { showManualQrDialog() }
        }, MATCH_PARENT, WRAP_CONTENT)

        qrListBox = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }
        panel.addView(qrListBox, MATCH_PARENT, WRAP_CONTENT)

        panel.addView(Button(this).apply {
            text = "Wyślij kody QR na E-Ink"
            setOnClickListener { pushQrCodes(silent = false) }
        }, MATCH_PARENT, WRAP_CONTENT)
    }

    private fun promptAndSaveQr(qrText: String) {
        val suggested = QrCodes.suggestLabel(qrText)
        val input = EditText(this).apply {
            setText(suggested)
            setSingleLine()
            setSelection(text.length)
        }
        val pad = (16 * resources.displayMetrics.density).toInt()
        val box = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(pad, pad / 2, pad, 0)
            addView(TextView(this@MainActivity).apply {
                text = "Zeskanowano (${qrText.length} znaków). Nazwa na E-Ink:"
                textSize = 13f
            })
            addView(input, MATCH_PARENT, WRAP_CONTENT)
        }
        android.app.AlertDialog.Builder(this)
            .setTitle("Zapisz kod QR")
            .setView(box)
            .setPositiveButton("Zapisz") { _, _ ->
                val entry = QrCodes.createEntry(qrText, input.text.toString())
                if (entry == null) {
                    Toast.makeText(this, "Kod QR za duży (maks. 65×65 modułów)", Toast.LENGTH_LONG).show()
                    return@setPositiveButton
                }
                Store.addOrUpdateQrCode(this, entry)
                refreshConfigViews()
                pushQrCodes(silent = false)
            }
            .setNegativeButton("Anuluj", null)
            .show()
    }

    private fun showManualQrDialog() {
        val pad = (16 * resources.displayMetrics.density).toInt()
        val labelIn = EditText(this).apply { hint = "Nazwa (np. Wi-Fi, Karta)"; setSingleLine() }
        val textIn = EditText(this).apply { hint = "Treść lub link URL"; setSingleLine() }
        val box = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(pad, pad / 2, pad, 0)
            addView(labelIn, MATCH_PARENT, WRAP_CONTENT)
            addView(textIn, MATCH_PARENT, WRAP_CONTENT)
        }
        android.app.AlertDialog.Builder(this)
            .setTitle("Nowy kod QR")
            .setView(box)
            .setPositiveButton("Dodaj") { _, _ ->
                val raw = textIn.text.toString().trim()
                val entry = QrCodes.createEntry(raw, labelIn.text.toString())
                if (entry == null) {
                    Toast.makeText(this, "Wpisz poprawną treść (maks. 65×65 modułów)", Toast.LENGTH_LONG).show()
                    return@setPositiveButton
                }
                Store.addOrUpdateQrCode(this, entry)
                refreshConfigViews()
                pushQrCodes(silent = false)
            }
            .setNegativeButton("Anuluj", null)
            .show()
    }

    private fun pushQrCodes(silent: Boolean) {
        val lines = QrCodes.syncLines(this)
        var allSent = true
        for (line in lines) {
            if (!LinkService.sendIfConnected(line)) {
                allSent = false
                break
            }
        }
        if (allSent) {
            Store.setPendingQrSync(this, false)
            if (!silent) Toast.makeText(this, "Wysłano kody QR na E-Ink", Toast.LENGTH_SHORT).show()
        } else {
            Store.setPendingQrSync(this, true)
            if (!silent) Toast.makeText(this, "Zapisano – wyśle się po połączeniu z E-Ink", Toast.LENGTH_SHORT).show()
        }
    }

    private fun buildWeightsPanel(panel: LinearLayout) {
        val btnW = (48 * resources.displayMetrics.density).toInt()
        val goalRow = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
        }
        goalLabel = TextView(this).apply { textSize = 14f }
        goalRow.addView(goalLabel, LinearLayout.LayoutParams(0, WRAP_CONTENT, 1f))
        goalRow.addView(Button(this).apply {
            text = "-5"
            setOnClickListener {
                Store.setDailyGoal(this@MainActivity, (Store.dailyGoal(this@MainActivity) - 5).coerceAtLeast(5))
                refreshConfigViews()
            }
        }, LinearLayout.LayoutParams(btnW, WRAP_CONTENT))
        goalRow.addView(Button(this).apply {
            text = "+5"
            setOnClickListener {
                Store.setDailyGoal(this@MainActivity, (Store.dailyGoal(this@MainActivity) + 5).coerceAtMost(200))
                refreshConfigViews()
            }
        }, LinearLayout.LayoutParams(btnW, WRAP_CONTENT))
        panel.addView(goalRow, MATCH_PARENT, WRAP_CONTENT)

        panel.addView(TextView(this).apply { text = "Języki (włącz cały język i ustaw wagi Słówka / Zdania / Gramatyka):"; textSize = 12f })
        val indent = (16 * resources.displayMetrics.density).toInt()
        fun addWeightRow(parent: LinearLayout, i: Int) {
            val row = LinearLayout(this).apply {
                orientation = LinearLayout.HORIZONTAL
                gravity = Gravity.CENTER_VERTICAL
            }
            val tv = TextView(this).apply { textSize = 13f }
            weightLabels[i] = tv
            row.addView(tv, LinearLayout.LayoutParams(0, WRAP_CONTENT, 1f))
            row.addView(Button(this).apply {
                text = "−"
                setOnClickListener {
                    val w = Store.dailyWeights(this@MainActivity)
                    val mask = Store.dailyLangMask(this@MainActivity)
                    if (w[i] > 0) {
                        val candidate = w.copyOf().also { it[i] = w[i] - 1 }
                        if (Store.totalEffectiveWeight(candidate, mask) <= 0) {
                            Toast.makeText(this@MainActivity, "Musi być aktywny przynajmniej 1 temat", Toast.LENGTH_SHORT).show()
                            return@setOnClickListener
                        }
                        Store.setDailyWeights(this@MainActivity, candidate)
                        refreshConfigViews()
                    }
                }
            }, LinearLayout.LayoutParams(btnW, WRAP_CONTENT))
            row.addView(Button(this).apply {
                text = "+"
                setOnClickListener {
                    val w = Store.dailyWeights(this@MainActivity)
                    var mask = Store.dailyLangMask(this@MainActivity)
                    if (w[i] < 5) {
                        w[i] = w[i] + 1
                        if (i in 0..8) mask = mask or (1 shl (i / 3))
                        Store.setDailyLangMask(this@MainActivity, mask)
                        Store.setDailyWeights(this@MainActivity, w)
                        refreshConfigViews()
                    }
                }
            }, LinearLayout.LayoutParams(btnW, WRAP_CONTENT))
            parent.addView(row, MATCH_PARENT, WRAP_CONTENT)
        }

        for (lg in LANG_GROUPS.indices) {
            val subPanel = LinearLayout(this).apply {
                orientation = LinearLayout.VERTICAL
                setPadding(indent, 0, 0, (4 * resources.displayMetrics.density).toInt())
            }
            val cb = CheckBox(this).apply {
                text = LANG_GROUPS[lg]
                setOnCheckedChangeListener { _, checked ->
                    if (suppressCheckCallback) return@setOnCheckedChangeListener
                    val w = Store.dailyWeights(this@MainActivity)
                    var mask = Store.dailyLangMask(this@MainActivity)
                    val bit = 1 shl lg
                    if (checked) {
                        mask = mask or bit
                        if ((0..2).all { w[lg * 3 + it] == 0 }) {
                            for (k in 0..2) w[lg * 3 + k] = 2
                            Store.setDailyWeights(this@MainActivity, w)
                        }
                        Store.setDailyLangMask(this@MainActivity, mask)
                    } else {
                        val nextMask = mask and bit.inv()
                        if (Store.totalEffectiveWeight(w, nextMask) <= 0) {
                            Toast.makeText(this@MainActivity, "Musi być aktywny przynajmniej 1 temat", Toast.LENGTH_SHORT).show()
                            suppressCheckCallback = true
                            isChecked = true
                            suppressCheckCallback = false
                            return@setOnCheckedChangeListener
                        }
                        Store.setDailyLangMask(this@MainActivity, nextMask)
                    }
                    refreshConfigViews()
                }
            }
            langChecks[lg] = cb
            panel.addView(cb, MATCH_PARENT, WRAP_CONTENT)
            for (k in 0..2) addWeightRow(subPanel, lg * 3 + k)
            panel.addView(subPanel, MATCH_PARENT, WRAP_CONTENT)
        }

        panel.addView(TextView(this).apply { text = "\nPoker i Scrabble:"; textSize = 12f })
        for (i in 9..12) addWeightRow(panel, i)

        panel.addView(Button(this).apply {
            text = "Wyślij wagi Dzisiaj na E-Ink"
            setOnClickListener { pushDailyWeights() }
        }, MATCH_PARENT, WRAP_CONTENT)
    }

    private fun refreshConfigViews() {
        val slots = Store.launcherSlots(this)
        val installed = slots.count { it != "-" }
        launcherSummary.text = "Kafelki na ekranie głównym: $installed / 9"

        suppressCheckCallback = true
        for ((tok, cb) in appChecks) {
            cb.isChecked = tok in slots
        }
        suppressCheckCallback = false

        val labelsByTok = APPS.toMap()
        for (i in 0 until 9) {
            val r = i / 3 + 1
            val c = i % 3 + 1
            val name = labelsByTok[slots[i]] ?: "(puste)"
            slotLabels[i]?.text = "${i + 1} [$r,$c]  $name"
        }

        val codes = Store.qrCodes(this)
        qrSummary.text = if (codes.isEmpty()) {
            "Zapisane kody QR: 0"
        } else {
            "Zapisane kody QR: ${codes.size} (${codes.take(3).joinToString(", ") { it.label }})"
        }
        qrListBox.removeAllViews()
        val btnW = (44 * resources.displayMetrics.density).toInt()
        val delW = (64 * resources.displayMetrics.density).toInt()
        for (idx in codes.indices) {
            val entry = codes[idx]
            val row = LinearLayout(this).apply {
                orientation = LinearLayout.HORIZONTAL
                gravity = Gravity.CENTER_VERTICAL
            }
            row.addView(
                TextView(this).apply {
                    text = "${idx + 1}. ${entry.label} (${entry.size}×${entry.size})"
                    textSize = 13f
                },
                LinearLayout.LayoutParams(0, WRAP_CONTENT, 1f),
            )
            row.addView(Button(this).apply {
                text = "↑"
                isEnabled = idx > 0
                setOnClickListener {
                    val list = Store.qrCodes(this@MainActivity).toMutableList()
                    if (idx in 1 until list.size) {
                        val tmp = list[idx - 1]; list[idx - 1] = list[idx]; list[idx] = tmp
                        Store.setQrCodes(this@MainActivity, list)
                        refreshConfigViews()
                        pushQrCodes(silent = true)
                    }
                }
            }, LinearLayout.LayoutParams(btnW, WRAP_CONTENT))
            row.addView(Button(this).apply {
                text = "Usuń"
                setOnClickListener {
                    val list = Store.qrCodes(this@MainActivity).toMutableList()
                    if (idx in list.indices) {
                        list.removeAt(idx)
                        Store.setQrCodes(this@MainActivity, list)
                        refreshConfigViews()
                        pushQrCodes(silent = false)
                    }
                }
            }, LinearLayout.LayoutParams(delW, WRAP_CONTENT))
            qrListBox.addView(row, MATCH_PARENT, WRAP_CONTENT)
        }

        val goal = Store.dailyGoal(this)
        val w = Store.dailyWeights(this)
        val mask = Store.dailyLangMask(this)
        val total = Store.totalEffectiveWeight(w, mask).coerceAtLeast(1)
        val activeTopics = (0 until 13).count { Store.effectiveWeight(w, mask, it) > 0 }
        weightsSummary.text = "Cel: $goal / dzień · Aktywne tematy: $activeTopics / ${TOPICS.size}"
        goalLabel.text = "Cel dzienny: $goal"
        suppressCheckCallback = true
        for (lg in LANG_GROUPS.indices) {
            val on = (mask and (1 shl lg)) != 0
            val lw = if (on) (0..2).sumOf { w[lg * 3 + it] } else 0
            val pct = (lw * 100 + total / 2) / total
            langChecks[lg]?.isChecked = on
            langChecks[lg]?.text = if (on && lw > 0) "${LANG_GROUPS[lg]} (~$pct%)" else "${LANG_GROUPS[lg]} (wyłączony)"
        }
        suppressCheckCallback = false
        for (i in TOPICS.indices) {
            val eff = Store.effectiveWeight(w, mask, i)
            val desc = when {
                i in 0..8 && (mask and (1 shl (i / 3))) == 0 ->
                    if (w[i] > 0) "wył. (${w[i]}x)" else "wył."
                eff == 0 -> "wył."
                else -> {
                    val pct = (eff * 100 + total / 2) / total
                    "${eff}x (~$pct%)"
                }
            }
            weightLabels[i]?.text = "${TOPICS[i]}: $desc"
        }
    }

    private fun pushDeviceConfig() {
        val line = Store.configLine(this)
        if (LinkService.sendIfConnected(line)) {
            Store.setPendingConfigSync(this, false)
            Toast.makeText(this, "Wysłano konfigurację na E-Ink", Toast.LENGTH_SHORT).show()
        } else {
            Store.setPendingConfigSync(this, true)
            Toast.makeText(this, "Zapisano – wyśle się po połączeniu z E-Ink", Toast.LENGTH_SHORT).show()
        }
    }

    private fun pushDailyWeights() {
        val line = Store.dailyWeightsLine(this)
        if (LinkService.sendIfConnected(line)) {
            Store.setPendingWeightsSync(this, false)
            Toast.makeText(this, "Wysłano wagi Dzisiaj na E-Ink", Toast.LENGTH_SHORT).show()
        } else {
            Store.setPendingWeightsSync(this, true)
            Toast.makeText(this, "Zapisano – wyśle się po połączeniu z E-Ink", Toast.LENGTH_SHORT).show()
        }
    }

    companion object {
        private const val REQ_OTA_FILE = 42
        private const val REQ_QR_SCAN = 43
        private const val REQ_QR_IMAGE = 44
        private val APPS = listOf(
            "radar" to "Radar (loty)",
            "learn" to "Nauka (Języki, Poker, Scrabble)",
            "qr" to "QR (kody QR)",
            "chat" to "Czat (WhatsApp)",
            "notes" to "Notatki",
            "gemini" to "Gemini",
            "media" to "Media",
            "today" to "Dzisiaj",
            "lang" to "Języki (osobny kafelek)",
            "poker" to "Poker (osobny kafelek)",
            "scrabble" to "Scrabble (osobny kafelek)",
        )
        private val LANG_GROUPS = listOf("Русский", "Deutsch", "Italiano")
        private val TOPICS = listOf(
            "Słówka",
            "Zdania",
            "Gramatyka",
            "Słówka",
            "Zdania",
            "Gramatyka",
            "Słówka",
            "Zdania",
            "Gramatyka",
            "Poker preflop",
            "Poker postflop",
            "Poker Heads-Up",
            "Scrabble",
        )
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
