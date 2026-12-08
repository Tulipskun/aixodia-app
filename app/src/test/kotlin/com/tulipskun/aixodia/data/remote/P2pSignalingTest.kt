package com.tulipskun.aixodia.data.remote

import okhttp3.Interceptor
import okhttp3.OkHttpClient
import okhttp3.Protocol
import okhttp3.Response
import okhttp3.ResponseBody.Companion.toResponseBody
import okio.Buffer
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

/**
 * The signaling contract with the engine, driven against an in-memory
 * OkHttp interceptor — no native WebRTC, no real engine. The dialer around
 * it (factory, ICE, data channel) needs a device; the wire shape does not.
 */
class P2pSignalingTest {

    private class Capture {
        var path: String? = null
        var auth: String? = null
        var body: String? = null
    }

    private fun client(capture: Capture, body: String, code: Int = 200): OkHttpClient =
        OkHttpClient.Builder().addInterceptor(Interceptor { chain ->
            val req = chain.request()
            capture.path = req.url.encodedPath
            capture.auth = req.header("Authorization")
            capture.body = Buffer().also { sink -> req.body?.writeTo(sink) }.readUtf8()
            Response.Builder()
                .request(req)
                .protocol(Protocol.HTTP_1_1)
                .code(code)
                .message("test")
                .body(body.toResponseBody())
                .build()
        }).build()

    @Test
    fun exchangePostsTheCompleteOfferAndReadsTheAnswer() {
        val capture = Capture()
        val answer = P2pSignaling.exchange(
            client = client(capture, """{"id":"p1","sdp":"v=0 answer-sdp"}"""),
            daemonUrl = "https://engine.example.test/m-abc123",
            authToken = "tok-1",
            offerSdp = "v=0 offer-sdp",
            terminalId = "t-42",
            cols = 120,
            rows = 40,
        )
        assertTrue(answer is P2pSignalAnswer.Answer)
        assertEquals("v=0 answer-sdp", (answer as P2pSignalAnswer.Answer).sdp)
        // The engine addresses its routes under its public name prefix, which
        // the daemon URL already carries.
        assertEquals("/m-abc123/api/p2p/terminal", capture.path)
        assertEquals("Bearer tok-1", capture.auth)
        val sent = JSONObject(capture.body.orEmpty())
        assertEquals("v=0 offer-sdp", sent.optString("sdp"))
        assertEquals("t-42", sent.optString("terminal_id"))
        assertEquals(120, sent.optInt("cols"))
        assertEquals(40, sent.optInt("rows"))
    }

    @Test
    fun exchangeReportsUnsupportedWhenTheEngineHasNoRoute() {
        val capture = Capture()
        val answer = P2pSignaling.exchange(
            client = client(capture, "not found", code = 404),
            daemonUrl = "https://engine.example.test",
            authToken = "tok-1",
            offerSdp = "v=0 offer-sdp",
            terminalId = "",
            cols = 80,
            rows = 24,
        )
        assertTrue(answer is P2pSignalAnswer.Unsupported)
    }
}
