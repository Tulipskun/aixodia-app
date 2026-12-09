package com.tulipskun.aixodia.data.remote

import android.content.Context
import android.os.Handler
import android.os.Looper
import android.util.Log
import android.webkit.JavascriptInterface
import android.webkit.RenderProcessGoneDetail
import android.webkit.WebResourceRequest
import android.webkit.WebView
import android.webkit.WebViewClient
import org.json.JSONObject

/** Only the bundled page has access to this bridge. The room bearer stays in OkHttp. */
internal class WebViewRoomRtc(context: Context, private val receive: (String) -> Unit) : RoomRtc {
    private val main = Handler(Looper.getMainLooper())
    private var view: WebView? = null

    init {
        main.post {
            try {
                val html = context.assets.open("room.html").bufferedReader().use { it.readText() }
                view = WebView(context).apply {
                    settings.javaScriptEnabled = true
                    settings.allowFileAccess = false
                    settings.allowContentAccess = false
                    settings.blockNetworkLoads = true
                    webViewClient = object : WebViewClient() {
                        override fun shouldOverrideUrlLoading(view: WebView, request: WebResourceRequest) = true

                        override fun onRenderProcessGone(view: WebView, detail: RenderProcessGoneDetail): Boolean {
                            destroy()
                            unavailable()
                            return true
                        }
                    }
                    addJavascriptInterface(Bridge(receive), "RoomBridge")
                }
                view?.loadDataWithBaseURL("https://room.aixodia.invalid/", html, "text/html", "UTF-8", null)
            } catch (err: Exception) {
                Log.w("Room", "WebRTC page unavailable", err)
                destroy()
                unavailable()
            }
        }
    }

    override fun post(command: JSONObject): Boolean {
        val json = JSONObject.quote(command.toString())
        return main.post { view?.evaluateJavascript("window.room(JSON.parse($json))", null) }
    }

    override fun close() {
        main.post { destroy() }
    }

    private fun destroy() {
        val active = view ?: return
        view = null
        active.removeJavascriptInterface("RoomBridge")
        active.destroy()
    }

    private fun unavailable() = receive("""{"type":"unavailable"}""")

    private class Bridge(private val receive: (String) -> Unit) {
        @JavascriptInterface
        fun post(message: String) = receive(message)
    }
}
