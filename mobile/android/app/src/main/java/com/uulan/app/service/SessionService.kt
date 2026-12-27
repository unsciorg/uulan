package com.uulan.app.service

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.os.Build
import android.os.IBinder
import com.uulan.app.MainActivity
import com.uulan.app.R
import com.uulan.app.core.SessionEngine

/**
 * Connected-device foreground service that keeps the active remote desktop session alive
 * and responsive across brief app switches, with a notification disconnect action.
 */
class SessionService : Service() {
    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        if (intent?.action == ACTION_DISCONNECT) {
            SessionEngine.get(applicationContext).disconnect()
            quit()
            return START_NOT_STICKY
        }
        try {
            val notification = buildNotification(this, hostName)
            if (Build.VERSION.SDK_INT >= 29) {
                startForeground(NOTIFICATION_ID, notification, ServiceInfo.FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE)
            } else {
                startForeground(NOTIFICATION_ID, notification)
            }
            running = true
        } catch (_: Exception) {
            stopSelf()
            return START_NOT_STICKY
        }
        if (!wanted) quit()
        return START_NOT_STICKY
    }

    override fun onTaskRemoved(rootIntent: Intent?) {
        if (wanted) SessionEngine.get(applicationContext).disconnect()
        quit()
    }

    override fun onDestroy() {
        running = false
        super.onDestroy()
    }

    private fun quit() {
        stopForeground(STOP_FOREGROUND_REMOVE)
        stopSelf()
        running = false
    }

    companion object {
        private const val CHANNEL_ID = "uulan_session"
        private const val NOTIFICATION_ID = 1001
        private const val ACTION_DISCONNECT = "com.uulan.app.ACTION_DISCONNECT"

        @Volatile private var wanted = false
        @Volatile private var running = false
        @Volatile private var hostName = ""
        @Volatile private var screen = false

        /** [asScreen]: this phone is that computer's second screen. */
        fun start(context: Context, name: String, asScreen: Boolean) {
            if (wanted && running && name == hostName && asScreen == screen) return
            hostName = name
            screen = asScreen
            if (wanted && running) {
                runCatching {
                    context.getSystemService(NotificationManager::class.java)
                        ?.notify(NOTIFICATION_ID, buildNotification(context, name))
                }
                return
            }
            wanted = true
            runCatching {
                context.startForegroundService(Intent(context, SessionService::class.java))
            }.onFailure { wanted = false }
        }

        fun stop(context: Context) {
            if (!wanted) return
            wanted = false
            if (running) {
                runCatching { context.stopService(Intent(context, SessionService::class.java)) }
            }
        }

        private fun buildNotification(context: Context, name: String): Notification {
            val nm = context.getSystemService(NotificationManager::class.java)
            nm?.createNotificationChannel(
                NotificationChannel(
                    CHANNEL_ID,
                    context.getString(R.string.session_channel),
                    NotificationManager.IMPORTANCE_LOW,
                ),
            )
            val openIntent = PendingIntent.getActivity(
                context,
                0,
                Intent(context, MainActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP),
                PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
            )
            val disconnectIntent = PendingIntent.getService(
                context,
                1,
                Intent(context, SessionService::class.java).setAction(ACTION_DISCONNECT),
                PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
            )
            return Notification.Builder(context, CHANNEL_ID)
                .setSmallIcon(R.drawable.ic_session)
                .setContentTitle(context.getString(if (screen) R.string.screen_notification_title else R.string.session_notification_title, name.ifBlank { "远程桌面" }))
                .setContentText(context.getString(R.string.session_notification_text))
                .setOngoing(true)
                .setOnlyAlertOnce(true)
                .setContentIntent(openIntent)
                .addAction(
                    Notification.Action.Builder(null, context.getString(if (screen) R.string.screen_end else R.string.disconnect), disconnectIntent).build(),
                )
                .build()
        }
    }
}
