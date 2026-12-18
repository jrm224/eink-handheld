package io.github.jrm224.einkcompanion

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent

class BootReceiver : BroadcastReceiver() {
    override fun onReceive(ctx: Context, intent: Intent) {
        if (intent.action == Intent.ACTION_BOOT_COMPLETED && Store.deviceAddress(ctx) != null) {
            LinkService.start(ctx)
        }
    }
}
