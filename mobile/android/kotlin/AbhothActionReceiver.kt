// Abhoth notifications (D160): a notification's action (Allow, Deny, Answer, Approve, Reject)
// answers the web UI host with this phone's device key. See AbhothPush.kt.
package app.abhoth.mobile

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import androidx.core.app.RemoteInput
import org.json.JSONObject

class AbhothActionReceiver : BroadcastReceiver() {
    override fun onReceive(ctx: Context, intent: Intent) {
        val kind = intent.getStringExtra("kind") ?: return
        val id = intent.getStringExtra("id") ?: return
        val session = intent.getStringExtra("session") ?: ""
        val choice = intent.getStringExtra("choice") ?: return
        val nid = intent.getIntExtra("nid", 0)
        val title = intent.getStringExtra("title") ?: "Abhoth"
        val answer = RemoteInput.getResultsFromIntent(intent)?.getCharSequence(AbhothPush.ANSWER)?.toString()
        val pending = goAsync()
        Thread {
            try {
                val e = AbhothPush::enc
                val (path, body) = when (kind) {
                    "permission" -> "/api/synced/${e(session)}/relay" to
                        JSONObject().put("kind", "permission").put("id", id).put("decision", choice)
                    "question" -> "/api/synced/${e(session)}/relay" to
                        JSONObject().put("kind", "answer").put("id", id).put("answer", answer ?: "")
                    "config" -> "/api/synced/devices/${e(session)}/config/${e(id)}" to
                        JSONObject().put("approve", choice == "yes")
                    "keyRequest" -> "/api/admin/key-requests/${e(id)}/${if (choice == "yes") "approve" else "deny"}" to
                        JSONObject()
                    else -> null to null
                }
                val err = when {
                    path == null || body == null -> "unknown kind"
                    kind == "question" && answer.isNullOrBlank() -> "no answer given"
                    else -> AbhothPush.post(ctx, path, body)
                }
                AbhothPush.done(ctx, nid, title, if (err == null) "Sent" else "Not sent: $err")
            } finally {
                pending.finish()
            }
        }.start()
    }
}
