// The phone layout's native side (D160), added by mobile/android/patch.py:
//
// - `window.AbhothNative` in the webview: share a kept media file, or save it to the gallery
//   (Pictures, Music or Movies / Abhoth). Only files in the app's own media folder
//   (<files>/media, what the Media screen keeps, mobile/src-tauri/src/media.rs) are accepted.
// - The webview stays clear of the status bar, the navigation bar and the keyboard (the app is
//   drawn edge to edge), on the dark background of the app's pages.
package app.abhoth.mobile

import android.app.Activity
import android.content.ContentValues
import android.content.Intent
import android.os.Build
import android.os.Environment
import android.provider.MediaStore
import android.view.View
import android.webkit.JavascriptInterface
import android.webkit.WebView
import androidx.activity.ComponentActivity
import androidx.activity.OnBackPressedCallback
import androidx.core.content.FileProvider
import androidx.core.view.ViewCompat
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import java.io.File

/** Its own class, so it never clashes with a FileProvider another library declares. */
class AbhothFileProvider : FileProvider()

class AbhothBridge(private val activity: Activity) {
    companion object {
        const val BACKGROUND = 0xFF0E1017.toInt()

        fun attach(activity: Activity, webView: WebView) {
            webView.addJavascriptInterface(AbhothBridge(activity), "AbhothNative")
            webView.setBackgroundColor(BACKGROUND)
            activity.window.decorView.setBackgroundColor(BACKGROUND)
            WindowCompat.getInsetsController(activity.window, activity.window.decorView).apply {
                isAppearanceLightStatusBars = false
                isAppearanceLightNavigationBars = false
            }
            // The bars' room is padding on the webview's PARENT (the activity's content frame):
            // a WebView ignores its own padding (the page is still drawn under the bars), and
            // wry calls this before setContentView, so the parent is not there yet. Insets only
            // arrive once the webview is in the window, by when it has its parent. Consuming
            // them also keeps the page's env(safe-area-inset-*) at 0, so nothing pads twice.
            ViewCompat.setOnApplyWindowInsetsListener(webView) { v, insets ->
                val b = insets.getInsets(
                    WindowInsetsCompat.Type.systemBars() or
                        WindowInsetsCompat.Type.displayCutout() or
                        WindowInsetsCompat.Type.ime()
                )
                val frame = v.parent as? View
                if (frame != null) {
                    frame.setBackgroundColor(BACKGROUND)
                    if (frame.paddingLeft != b.left || frame.paddingTop != b.top ||
                        frame.paddingRight != b.right || frame.paddingBottom != b.bottom
                    ) {
                        frame.setPadding(b.left, b.top, b.right, b.bottom)
                    }
                }
                WindowInsetsCompat.CONSUMED
            }
            webView.post { ViewCompat.requestApplyInsets(webView) }
            backButton(activity, webView)
        }

        /**
         * The back button asks the page first (`window.abhothBack()`: it closes a viewer or a
         * sheet, or returns to the first tab); when the page has nothing to close, the usual
         * back (the webview's history, then leaving the app). Added after the webview's own
         * callback, so it runs first.
         */
        private fun backButton(activity: Activity, webView: WebView) {
            val owner = activity as? ComponentActivity ?: return
            val cb = object : OnBackPressedCallback(true) {
                override fun handleOnBackPressed() {
                    webView.evaluateJavascript("(window.abhothBack ? window.abhothBack() : false)") { handled ->
                        if (handled != "true") {
                            isEnabled = false
                            owner.onBackPressedDispatcher.onBackPressed()
                            isEnabled = true
                        }
                    }
                }
            }
            owner.onBackPressedDispatcher.addCallback(owner, cb)
        }
    }

    private fun mediaFile(path: String): File? {
        val dir = File(activity.filesDir, "media").canonicalFile
        val f = File(path).canonicalFile
        return if (f.parentFile == dir && f.isFile) f else null
    }

    @JavascriptInterface
    fun saveMedia(path: String, mime: String, name: String): String {
        val f = mediaFile(path) ?: return "That file is not one of Abhoth's."
        if (Build.VERSION.SDK_INT < 29) return "Saving to the gallery needs Android 10 or later; use Share."
        val (collection, folder) = when {
            mime.startsWith("image/") -> MediaStore.Images.Media.EXTERNAL_CONTENT_URI to Environment.DIRECTORY_PICTURES
            mime.startsWith("video/") -> MediaStore.Video.Media.EXTERNAL_CONTENT_URI to Environment.DIRECTORY_MOVIES
            else -> MediaStore.Audio.Media.EXTERNAL_CONTENT_URI to Environment.DIRECTORY_MUSIC
        }
        return try {
            val resolver = activity.contentResolver
            val values = ContentValues().apply {
                put(MediaStore.MediaColumns.DISPLAY_NAME, name.ifBlank { f.name })
                put(MediaStore.MediaColumns.MIME_TYPE, mime)
                put(MediaStore.MediaColumns.RELATIVE_PATH, "$folder/Abhoth")
                put(MediaStore.MediaColumns.IS_PENDING, 1)
            }
            val uri = resolver.insert(collection, values) ?: return "The gallery refused the file."
            resolver.openOutputStream(uri)?.use { out -> f.inputStream().use { it.copyTo(out) } }
            values.clear()
            values.put(MediaStore.MediaColumns.IS_PENDING, 0)
            resolver.update(uri, values, null, null)
            "ok"
        } catch (e: Exception) {
            "Could not save: ${e.message}"
        }
    }

    @JavascriptInterface
    fun shareMedia(path: String, mime: String): String {
        val f = mediaFile(path) ?: return "That file is not one of Abhoth's."
        return try {
            val uri = FileProvider.getUriForFile(activity, activity.packageName + ".abhoth.files", f)
            val send = Intent(Intent.ACTION_SEND).apply {
                type = mime
                putExtra(Intent.EXTRA_STREAM, uri)
                addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
            }
            activity.runOnUiThread {
                activity.startActivity(Intent.createChooser(send, "Share").addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION))
            }
            "ok"
        } catch (e: Exception) {
            "Could not share: ${e.message}"
        }
    }
}
