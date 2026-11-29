// Abhoth notifications (D160): FCM data messages from the web UI host. See AbhothPush.kt.
package app.abhoth.mobile

import com.google.firebase.messaging.FirebaseMessagingService
import com.google.firebase.messaging.RemoteMessage

class AbhothMessagingService : FirebaseMessagingService() {
    override fun onNewToken(token: String) {
        AbhothPush.saveToken(this, token)
    }

    override fun onMessageReceived(message: RemoteMessage) {
        AbhothPush.show(this, message.data)
    }
}
