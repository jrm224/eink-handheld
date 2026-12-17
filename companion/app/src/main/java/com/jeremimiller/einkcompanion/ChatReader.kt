package com.jeremimiller.einkcompanion

import android.accessibilityservice.AccessibilityService
import android.graphics.Rect
import android.os.Handler
import android.os.Looper
import android.view.accessibility.AccessibilityEvent
import android.view.accessibility.AccessibilityNodeInfo
import java.util.Calendar

/**
 * Read-only accessibility service: while the allow-listed contact's chat is
 * open in WhatsApp, it reads the visible message bubbles and forwards new
 * ones (messages typed on the phone, and incoming ones WhatsApp doesn't
 * notify about while the chat is open). It never performs any action.
 */
class ChatReader : AccessibilityService() {

    private val handler = Handler(Looper.getMainLooper())
    private val scan = Runnable { scanWindow() }

    override fun onServiceConnected() {
        LinkService.log("chat reader: enabled")
    }

    override fun onAccessibilityEvent(event: AccessibilityEvent) {
        if (event.packageName != WaListener.WHATSAPP) return
        // Content events come in bursts while scrolling/typing: debounce.
        handler.removeCallbacks(scan)
        handler.postDelayed(scan, 600)
    }

    override fun onInterrupt() {}

    private fun scanWindow() {
        val root = rootInActiveWindow ?: return
        if (root.packageName != WaListener.WHATSAPP) return
        val contact = Store.contact(this)
        if (contact.isBlank()) return
        val title = root.findAccessibilityNodeInfosByViewId("$ID_PREFIX:id/conversation_contact_name")
            .firstOrNull()?.text?.toString() ?: return
        if (!title.contains(contact, ignoreCase = true)) return

        val screen = Rect().also { root.getBoundsInScreen(it) }
        val texts = root.findAccessibilityNodeInfosByViewId("$ID_PREFIX:id/message_text")
        val found = mutableListOf<Triple<Boolean, Long, String>>()
        var lastMinute = -1L
        var sameMinute = 0
        for (node in texts) {
            val text = node.text?.toString()?.trim().orEmpty()
            if (text.isEmpty()) continue
            val bubble = bubbleOf(node)
            val time = bubble?.let { findTime(it) } ?: continue
            val minute = toUnix(time) ?: continue
            // Keep on-screen order for messages within the same minute.
            sameMinute = if (minute == lastMinute) sameMinute + 1 else 0
            lastMinute = minute
            found += Triple(isMine(bubble, screen), minute + sameMinute, text)
        }
        if (found.isEmpty()) return
        val added = Store.addNew(this, found)
        if (added.isNotEmpty()) {
            LinkService.log("chat reader: ${added.size} new message(s)")
            LinkService.send(this, LinkService.clockLine())
            added.forEach { LinkService.send(this, it.line()) }
        }
    }

    /** Nearest ancestor (up to 4 levels) that also holds the bubble's time. */
    private fun bubbleOf(node: AccessibilityNodeInfo): AccessibilityNodeInfo? {
        var n: AccessibilityNodeInfo? = node.parent
        repeat(4) {
            val cur = n ?: return null
            if (cur.findAccessibilityNodeInfosByViewId("$ID_PREFIX:id/date").isNotEmpty()) return cur
            n = cur.parent
        }
        return null
    }

    private fun findTime(bubble: AccessibilityNodeInfo): String? =
        bubble.findAccessibilityNodeInfosByViewId("$ID_PREFIX:id/date").firstOrNull()?.text?.toString()

    /**
     * Outgoing bubbles reach the right edge; incoming ones never extend past
     * ~77% of the width (measured on WhatsApp 2.26, Pixel 10 Pro XL).
     */
    private fun isMine(bubble: AccessibilityNodeInfo, screen: Rect): Boolean {
        val r = Rect().also { bubble.getBoundsInScreen(it) }
        return r.right > screen.left + screen.width() * 0.85
    }

    /**
     * "13:20" (or "1:20 PM") -> unix seconds today; yesterday if that would
     * be in the future. Older days come out wrong but dedupe by text keeps
     * them from multiplying (v1 limitation).
     */
    private fun toUnix(s: String): Long? {
        val m = Regex("""(\d{1,2})[:.](\d{2})\s*([AaPp][Mm])?""").find(s) ?: return null
        var h = m.groupValues[1].toInt()
        val min = m.groupValues[2].toInt()
        when (m.groupValues[3].lowercase()) {
            "pm" -> if (h < 12) h += 12
            "am" -> if (h == 12) h = 0
        }
        val c = Calendar.getInstance().apply {
            set(Calendar.HOUR_OF_DAY, h)
            set(Calendar.MINUTE, min)
            set(Calendar.SECOND, 0)
            set(Calendar.MILLISECOND, 0)
        }
        if (c.timeInMillis > System.currentTimeMillis() + 60_000) c.add(Calendar.DAY_OF_YEAR, -1)
        return c.timeInMillis / 1000
    }

    companion object {
        private const val ID_PREFIX = "com.whatsapp"
    }
}
