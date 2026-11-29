// Abhoth notifications (D160, docs/design/SESSION-SYNC.md 6). Copied into the generated Android
// project by mobile/android/patch.py, only in APKs built with Firebase (google-services.json).
//
// A notification carries an id and a generic title, never a session's content. Its actions
// (Allow / Deny, Answer, Approve / Reject) answer the web UI host directly with this phone's
// device key, which the app's Rust side keeps in device.json (its folder is named in
// files/abhoth-device-dir).
package app.abhoth.mobile

import android.Manifest
import android.app.Activity
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build
import android.util.Log
import androidx.core.app.NotificationCompat
import androidx.core.app.NotificationManagerCompat
import androidx.core.app.RemoteInput
import com.google.firebase.messaging.FirebaseMessaging
import org.json.JSONObject
import java.io.File
import java.net.HttpURLConnection
import java.net.URL
import java.net.URLEncoder

object AbhothPush {
    const val CHANNEL = "abhoth-waiting"
    const val ANSWER = "answer"
    private const val TAG = "AbhothPush"

    /** At start: the channel, the permission (Android 13+), the token. */
    fun start(activity: Activity) {
        channel(activity)
        if (Build.VERSION.SDK_INT >= 33 &&
            activity.checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED
        ) {
            activity.requestPermissions(arrayOf(Manifest.permission.POST_NOTIFICATIONS), 7160)
        }
        try {
            FirebaseMessaging.getInstance().token.addOnCompleteListener { t ->
                if (t.isSuccessful && t.result != null) saveToken(activity, t.result)
                else Log.w(TAG, "no FCM token: ${t.exception?.message}")
            }
        } catch (e: Exception) {
            Log.w(TAG, "Firebase is not set up: ${e.message}")
        }
    }

    fun saveToken(ctx: Context, token: String) {
        File(ctx.filesDir, "fcm-token").writeText(token)
    }

    private fun channel(ctx: Context) {
        if (Build.VERSION.SDK_INT >= 26) {
            val c = NotificationChannel(CHANNEL, "Waiting for you", NotificationManager.IMPORTANCE_HIGH)
            c.description = "Questions, approvals and key requests from your Abhoth sessions"
            ctx.getSystemService(NotificationManager::class.java).createNotificationChannel(c)
        }
    }

    private fun notificationId(kind: String, session: String, id: String) = "$kind:$session:$id".hashCode()

    /** A data message from the hub: {kind, id, session, title, device}. */
    fun show(ctx: Context, data: Map<String, String>) {
        channel(ctx)
        val kind = data["kind"] ?: return
        val id = data["id"] ?: return
        val session = data["session"] ?: ""
        val title = data["title"] ?: "Something is waiting"
        val device = data["device"] ?: ""
        val nid = notificationId(kind, session, id)
        val open = ctx.packageManager.getLaunchIntentForPackage(ctx.packageName)?.let {
            PendingIntent.getActivity(ctx, nid, it, PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT)
        }
        val b = NotificationCompat.Builder(ctx, CHANNEL)
            .setSmallIcon(ctx.applicationInfo.icon)
            .setContentTitle(title)
            .setContentText(if (device.isNotEmpty()) "on $device" else "Abhoth")
            .setPriority(NotificationCompat.PRIORITY_HIGH)
            .setCategory(NotificationCompat.CATEGORY_MESSAGE)
            .setAutoCancel(true)
        if (open != null) b.setContentIntent(open)
        fun action(label: String, choice: String, n: Int): PendingIntent {
            val i = Intent(ctx, AbhothActionReceiver::class.java)
                .putExtra("kind", kind).putExtra("id", id).putExtra("session", session)
                .putExtra("choice", choice).putExtra("nid", nid).putExtra("title", title)
            val flags = PendingIntent.FLAG_UPDATE_CURRENT or
                (if (Build.VERSION.SDK_INT >= 31) PendingIntent.FLAG_MUTABLE else 0)
            return PendingIntent.getBroadcast(ctx, nid * 4 + n, i, flags)
        }
        when (kind) {
            "permission" -> {
                b.addAction(0, "Allow", action("Allow", "yes", 0))
                b.addAction(0, "Deny", action("Deny", "no", 1))
            }
            "config", "keyRequest" -> {
                b.addAction(0, "Approve", action("Approve", "yes", 0))
                b.addAction(0, if (kind == "config") "Reject" else "Deny", action("Deny", "no", 1))
            }
            "question" -> {
                val input = RemoteInput.Builder(ANSWER).setLabel("Your answer").build()
                b.addAction(
                    NotificationCompat.Action.Builder(0, "Answer", action("Answer", "answer", 2))
                        .addRemoteInput(input).build()
                )
            }
        }
        try {
            NotificationManagerCompat.from(ctx).notify(nid, b.build())
        } catch (e: SecurityException) {
            Log.w(TAG, "notifications are not allowed: ${e.message}")
        }
    }

    /** Replace the notification with what the action did. */
    fun done(ctx: Context, nid: Int, title: String, text: String) {
        val b = NotificationCompat.Builder(ctx, CHANNEL)
            .setSmallIcon(ctx.applicationInfo.icon)
            .setContentTitle(title)
            .setContentText(text)
            .setTimeoutAfter(15_000)
        try {
            NotificationManagerCompat.from(ctx).notify(nid, b.build())
        } catch (e: SecurityException) {
        }
    }

    private fun device(ctx: Context): Pair<String, String>? {
        val dir = File(ctx.filesDir, "abhoth-device-dir").takeIf { it.exists() }?.readText()?.trim() ?: return null
        val f = File(dir, "device.json").takeIf { it.exists() } ?: return null
        val j = JSONObject(f.readText())
        val hub = j.optString("hub", "")
        val key = j.optString("key", "")
        return if (hub.isEmpty() || key.isEmpty()) null else Pair(hub, key)
    }

    fun enc(s: String): String = URLEncoder.encode(s, "UTF-8").replace("+", "%20")

    /** POST to the hub with the device key. null: done; otherwise why not. */
    fun post(ctx: Context, path: String, body: JSONObject): String? {
        val (hub, key) = device(ctx) ?: return "this phone is signed out"
        return try {
            val c = URL(hub + path).openConnection() as HttpURLConnection
            c.requestMethod = "POST"
            c.connectTimeout = 15_000
            c.readTimeout = 20_000
            c.doOutput = true
            c.setRequestProperty("Authorization", "Bearer $key")
            c.setRequestProperty("Content-Type", "application/json")
            c.outputStream.use { it.write(body.toString().toByteArray()) }
            val code = c.responseCode
            val text = (if (code < 400) c.inputStream else c.errorStream)?.bufferedReader()?.readText() ?: ""
            val j = try { JSONObject(text) } catch (e: Exception) { JSONObject() }
            when {
                code >= 400 -> j.optString("error", "HTTP $code")
                j.has("ok") && !j.optBoolean("ok") -> j.optString("error", "refused")
                else -> null
            }
        } catch (e: Exception) {
            e.message ?: "no connection"
        }
    }
}
