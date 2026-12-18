package io.github.jrm224.einkcompanion

import android.app.Notification
import android.service.notification.NotificationListenerService
import android.service.notification.StatusBarNotification
import android.util.Log
import androidx.core.app.NotificationCompat

/**
 * Forwards WhatsApp messages from the allow-listed contact to the handheld.
 * Everything else is ignored and stays on the phone.
 */
class WaListener : NotificationListenerService() {

    /**
     * The reply action lives only in memory: after an app restart / update,
     * recover it from WhatsApp notifications that are still showing.
     */
    override fun onListenerConnected() {
        instance = this
        // The system rebinds the listener after an app update, which kills
        // the link service; bring it back (the handheld waits for it).
        if (LinkService.instance == null && Store.deviceAddress(this) != null) {
            runCatching { LinkService.start(this) }.onFailure { Log.w("WaListener", "link service restart refused: $it") }
        }
        val active = runCatching { activeNotifications }.getOrNull() ?: return
        active.filter { it.packageName == WHATSAPP }.sortedBy { it.postTime }.forEach { onNotificationPosted(it) }
        LinkService.log("listener connected, reply action ${if (Store.replyAction != null) "recovered" else "not available"}")
    }

    override fun onListenerDisconnected() {
        instance = null
    }

    /** The contact's conversation notification (not the group summary), if `sbn` is one. */
    private fun isContactChat(sbn: StatusBarNotification): Boolean {
        if (sbn.packageName != WHATSAPP) return false
        val n = sbn.notification
        if (n.flags and Notification.FLAG_GROUP_SUMMARY != 0) return false
        val style = NotificationCompat.MessagingStyle.extractMessagingStyleFromNotification(n)
        if (style?.isGroupConversation == true) return false
        val contact = Store.contact(this)
        if (contact.isBlank()) return false
        val title = (style?.conversationTitle ?: n.extras.getCharSequence(Notification.EXTRA_TITLE))?.toString() ?: return false
        return title.contains(contact, ignoreCase = true)
    }

    /** WhatsApp removes the chat's notification once it's read on the phone: clear the handheld's B. */
    override fun onNotificationRemoved(sbn: StatusBarNotification, rankingMap: RankingMap, reason: Int) {
        if (!isContactChat(sbn)) return
        LinkService.log("WhatsApp: chat notification removed (reason $reason), marking read")
        LinkService.sendIfConnected("U")
    }

    /** True if the contact's chat notification is still showing (unread on the phone). */
    fun contactUnread(): Boolean = runCatching { activeNotifications }.getOrNull().orEmpty().any { isContactChat(it) }

    override fun onNotificationPosted(sbn: StatusBarNotification) {
        if (sbn.packageName != WHATSAPP) return
        val n = sbn.notification
        if (n.flags and Notification.FLAG_GROUP_SUMMARY != 0) return
        val style = NotificationCompat.MessagingStyle.extractMessagingStyleFromNotification(n) ?: return
        if (style.isGroupConversation) return
        val contact = Store.contact(this)
        if (contact.isBlank()) return
        val title = (style.conversationTitle ?: n.extras.getCharSequence(Notification.EXTRA_TITLE))?.toString() ?: return
        if (!title.contains(contact, ignoreCase = true)) return

        n.actions?.firstOrNull { !it.remoteInputs.isNullOrEmpty() }?.let { Store.replyAction = it }

        val me = style.user.name?.toString()
        val msgs = style.messages.mapNotNull { m ->
            val text = m.text?.toString() ?: return@mapNotNull null
            val sender = m.person?.name?.toString()
            val mine = sender == null || sender == me
            Triple(mine, m.timestamp / 1000, text)
        }
        val added = Store.addNew(this, msgs)
        if (added.isNotEmpty()) LinkService.log("WhatsApp: ${added.size} new message(s)")
        if (added.isNotEmpty()) LinkService.send(this, LinkService.clockLine())
        added.forEach { LinkService.send(this, it.line()) }
    }

    companion object {
        @Volatile var instance: WaListener? = null
        const val WHATSAPP = "com.whatsapp"
        private const val TAG = "WaListener"
    }
}
