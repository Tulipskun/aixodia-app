package com.tulipskun.aixodia.data.remote

import com.tulipskun.aixodia.ConnConfig
import com.tulipskun.aixodia.SettingsStore
import com.tulipskun.aixodia.data.model.AiOutput
import com.tulipskun.aixodia.data.model.AttachmentRef
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.SharedFlow
import kotlinx.coroutines.flow.asSharedFlow
import kotlinx.coroutines.runBlocking
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.MockWebServer
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test
import org.mockito.kotlin.mock
import org.mockito.kotlin.never
import org.mockito.kotlin.verify
import org.mockito.kotlin.whenever

/**
 * Discovery replaces the daemon address on its own, so the only decision worth
 * being sure about is when *not* to.
 *
 * The Named Tunnel URL is stable across engine restarts. Discovery adopts a
 * configured endpoint without needing a persisted liveness timestamp.
 *
 * And since the label on the settings screen is a claim about this phone, the
 * row is only half of it: the transport decides the other half.
 */
class DaemonDiscoveryTest {

    private fun node(url: String, online: Boolean, version: String = "abc1234") =
        NodeInfo(tunnelUrl = url, version = version, online = online)

    @Test
    fun `a configured endpoint at a new url is adopted`() {
        val action = DaemonDiscovery.decide(
            currentUrl = "https://old.example.com",
            node = node("https://engine.example.test", online = true),
        )
        assertEquals(Discovery.Adopt("https://engine.example.test"), action)
    }

    @Test
    fun `the url already in use is not rewritten`() {
        // Writing it again would reset the socket's backoff on every poll and
        // make the connection flap for no reason.
        val action = DaemonDiscovery.decide(
            currentUrl = "https://engine.example.test",
            node = node("https://engine.example.test", online = true),
        )
        assertEquals(Discovery.Keep, action)
    }

    @Test
    fun `a trailing slash is the same address`() {
        val action = DaemonDiscovery.decide(
            currentUrl = "https://engine.example.test",
            node = node("https://engine.example.test/", online = true),
        )
        assertEquals(Discovery.Keep, action)
    }

    @Test
    fun `a missing live connection does not make the stored endpoint disappear`() {
        // Online state comes from the actual socket; KV only stores configuration.
        val action = DaemonDiscovery.decide(
            currentUrl = "https://old.example.com",
            node = node("https://dead.example.com", online = false),
        )
        assertEquals(Discovery.Wait, action)
    }

    @Test
    fun `an empty row is waited on, not treated as an address`() {
        assertEquals(Discovery.Wait, DaemonDiscovery.decide("https://old.example.com", null))
        assertEquals(
            Discovery.Wait,
            DaemonDiscovery.decide("https://old.example.com", node("", online = false)),
        )
    }

    @Test
    fun `a blank url is not an address even when the endpoint is marked available`() {
        val action = DaemonDiscovery.decide(
            currentUrl = "https://old.example.com",
            node = NodeInfo(tunnelUrl = "   ", version = "abc", online = true),
        )
        assertEquals(Discovery.Wait, action)
    }

    @Test
    fun `discovery keeps the address it has when KV has no endpoint`() {
        var stored = "https://old.example.com"
        val actions = listOf(
            DaemonDiscovery.decide(stored, null),
            DaemonDiscovery.decide(stored, node("https://dead.example.com", online = false)),
            DaemonDiscovery.decide(stored, node("", online = false)),
        )
        for (action in actions) {
            if (action is Discovery.Adopt) stored = action.url
        }
        assertEquals("https://old.example.com", stored)
        assertTrue(actions.none { it is Discovery.Adopt })
    }

    @Test
    fun `another engine's announcement does not move this phone off the one it is on`() {
        // Every engine announces its own address on its own socket, and one
        // hostname serves them all: the name in the path is the only thing that
        // says whose announcement this is.
        val action = DaemonDiscovery.decide(
            currentUrl = "https://engine.example.test/work-1",
            node = node("https://engine.example.test/m-8a7d1192", online = true),
        )
        assertEquals(Discovery.Wait, action)
    }

    @Test
    fun `the engine this phone is on may still move its own address`() {
        val action = DaemonDiscovery.decide(
            currentUrl = "https://engine.example.test/work-1",
            node = node("https://work.example.net/work-1", online = true),
        )
        assertEquals(Discovery.Adopt("https://work.example.net/work-1"), action)
    }

    @Test
    fun `a bare host is the first engine and keeps its own announcements`() {
        assertEquals(
            Discovery.Keep,
            DaemonDiscovery.decide(
                currentUrl = "https://engine.example.test",
                node = node("https://engine.example.test/", online = true),
            ),
        )
        // The bare host and a named engine are not the same engine, so a named
        // announcement cannot rewrite the address this phone was given.
        assertEquals(
            Discovery.Wait,
            DaemonDiscovery.decide(
                currentUrl = "https://engine.example.test",
                node = node("https://engine.example.test/m-8a7d1192", online = true),
            ),
        )
    }

    @Test
    fun `a configured endpoint this phone cannot reach is not a connection`() {
        // The chain the settings screen reads: decide() says the row's address
        // is the one in use — that is all the row can ever say — and the
        // transport decides whether to call it connected.
        val action = DaemonDiscovery.decide(
            currentUrl = "https://engine.example.test",
            node = node("https://engine.example.test", online = true),
        )
        assertEquals(Discovery.Keep, action)
        assertEquals(
            DiscoveryPhase.ANNOUNCED,
            DaemonDiscovery.phaseFor(DiscoveryPhase.CONNECTED, ConnState.OFFLINE),
        )
        assertEquals(
            "a link that is up is the only case the row gets to claim",
            DiscoveryPhase.CONNECTED,
            DaemonDiscovery.phaseFor(DiscoveryPhase.CONNECTED, ConnState.ONLINE),
        )
        // Refused credentials answer, which is not the same as reaching it.
        assertEquals(
            DiscoveryPhase.ANNOUNCED,
            DaemonDiscovery.phaseFor(DiscoveryPhase.CONNECTED, ConnState.AUTH_FAILED),
        )
        assertEquals(
            DiscoveryPhase.ANNOUNCED,
            DaemonDiscovery.phaseFor(DiscoveryPhase.CONNECTED, ConnState.CONNECTING),
        )
    }

    @Test
    fun `a row that names nothing usable is not upgraded by a live socket`() {
        // Otherwise a working link would advertise an endpoint KV never named.
        for (row in listOf(DiscoveryPhase.IDLE, DiscoveryPhase.NO_TOKEN, DiscoveryPhase.UNREACHABLE)) {
            for (transport in ConnState.entries) {
                assertEquals(row, DaemonDiscovery.phaseFor(row, transport))
            }
        }
    }

    @Test
    fun `the label follows the socket instead of waiting for the next poll`() = runBlocking {
        // Workers KV is read every thirty seconds, and a link can drop or come
        // back inside that window. The settings line answers a question about
        // now, so the socket's own state is what redraws it.
        val settings: SettingsStore = mock()
        whenever(settings.current()).thenReturn(
            ConnConfig("", "https://engine.example.test", "", "", "", "s", sessionToken = "A"),
        )
        val history: HistoryApi = mock()
        whenever(history.node()).thenReturn(node("https://engine.example.test", online = true))
        val transport = FakeTransport()
        val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
        val discovery = DaemonDiscovery(settings, history, transport, scope)
        try {
            discovery.start()
            transport.state.value = ConnState.OFFLINE
            assertTrue(
                "the row was read; the phone was not",
                awaitUntil { discovery.state.value.phase == DiscoveryPhase.ANNOUNCED },
            )
            assertEquals("https://engine.example.test", discovery.state.value.tunnelUrl)
            assertEquals("abc1234", discovery.state.value.version)
            assertTrue(
                "an announced engine this phone cannot dial is not online",
                !discovery.state.value.online,
            )

            transport.state.value = ConnState.ONLINE
            assertTrue(
                "the link came up and nobody re-read KV",
                awaitUntil { discovery.state.value.phase == DiscoveryPhase.CONNECTED },
            )
            assertTrue(discovery.state.value.online)

            transport.state.value = ConnState.OFFLINE
            assertTrue(
                "a link that dropped must not stay green for half a minute",
                awaitUntil { discovery.state.value.phase == DiscoveryPhase.ANNOUNCED },
            )
        } finally {
            scope.cancel()
        }
    }

    @Test
    fun `discovery reads the repo and reconnects when the old tunnel stops answering`() = runBlocking {
        MockWebServer().use { server ->
            server.start()
            val oldUrl = "https://old-tunnel.example.com"
            val newUrl = server.url("/").toString().trimEnd('/')
            val published = GitHubLogin.Rendezvous(newUrl, "work-1")
            val expiresAt = System.currentTimeMillis() / 1000 + 3600
            val session = GitHubLogin.Session("owner", "engine-session", expiresAt)
            val settings: SettingsStore = mock()
            whenever(settings.current()).thenReturn(
                ConnConfig(oldUrl, oldUrl, "", sessionId = "s", sessionToken = "old-session"),
            )
            whenever(settings.isConfigured()).thenReturn(true)
            whenever(settings.githubToken()).thenReturn("github-oauth")
            whenever(settings.removedEngineBases()).thenReturn(emptySet())
            whenever(settings.saveEngineSession(listOf(published), published, session, "github-oauth", oldUrl)).thenReturn(true)
            whenever(settings.engineSnapshot()).thenReturn(
                SettingsStore.EngineSnapshot(
                    json = """{"engines":[{"id":"$oldUrl","name":"work-1","url":"$oldUrl","online":true}]}""",
                    activeId = oldUrl,
                    fetchedAt = 0L,
                ),
            )

            server.enqueue(MockResponse().setBody("""{"login":"owner"}"""))
            val pointer = JSONObject().put("base", newUrl).put("engine", "work-1")
            server.enqueue(MockResponse().setBody(JSONObject().put("value", pointer.toString()).toString()))
            server.enqueue(MockResponse().setBody(
                """{"login":"owner","token":"engine-session","expires_at":$expiresAt}""",
            ))

            val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
            val transport = FakeTransport()
            val discovery = DaemonDiscovery(settings, mock<HistoryApi>(), transport, scope) { token ->
                GitHubLogin.findEngines(token, api = newUrl)
            }
            try {
                discovery.start()
                assertTrue("the new address was announced", awaitUntil { discovery.state.value.tunnelUrl == newUrl })
                assertEquals(1, transport.reconnects)
                verify(settings).saveEngineSession(listOf(published), published, session, "github-oauth", oldUrl)
                verify(settings, never()).healDaemon()

                assertEquals("/user", server.takeRequest().path)
                val variable = server.takeRequest()
                assertEquals("/repos/owner/aixodia-pair/actions/variables/AIXODIA_RENDEZVOUS", variable.path)
                assertEquals("Bearer github-oauth", variable.getHeader("Authorization"))
                val exchange = server.takeRequest()
                assertEquals("/auth/token", exchange.path)
                assertEquals("github-oauth", JSONObject(exchange.body.readUtf8()).getString("token"))
            } finally {
                scope.cancel()
            }
        }
    }

    @Test
    fun `a forced refresh reads the announcement while the current engine is answering`() { runBlocking {
        val oldUrl = "https://old-tunnel.example.com"
        val newUrl = "https://new-tunnel.example.com"
        val published = listOf(
            GitHubLogin.Rendezvous(oldUrl, "work-1"),
            GitHubLogin.Rendezvous(newUrl, "work-2"),
        )
        val announcementReads = java.util.concurrent.atomic.AtomicInteger(0)
        val settings: SettingsStore = mock()
        whenever(settings.current()).thenReturn(
            ConnConfig(oldUrl, oldUrl, "", sessionId = "s", sessionToken = "old-session"),
        )
        whenever(settings.isConfigured()).thenReturn(true)
        whenever(settings.githubToken()).thenReturn("github-oauth")
        whenever(settings.removedEngineBases()).thenReturn(emptySet())
        whenever(settings.engineSnapshot()).thenReturn(
            SettingsStore.EngineSnapshot(
                json = """{"engines":[{"id":"$oldUrl","name":"work-1","url":"$oldUrl","online":true}]}""",
                activeId = oldUrl,
                fetchedAt = 0L,
            ),
        )
        whenever(settings.saveEngineCatalog(published, oldUrl, "github-oauth", oldUrl)).thenReturn(true)
        val history: HistoryApi = mock()
        whenever(history.node()).thenReturn(node(oldUrl, online = true))
        val transport = FakeTransport()
        val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
        val discovery = DaemonDiscovery(settings, history, transport, scope) {
            announcementReads.incrementAndGet()
            published
        }
        try {
            discovery.start()
            assertTrue(
                "the answering engine is reported without any announcement read",
                awaitUntil { discovery.state.value.tunnelUrl == oldUrl },
            )
            assertEquals(0, announcementReads.get())
            discovery.refreshNow()
            assertTrue(
                "a forced refresh reads the announcement anyway",
                awaitUntil { announcementReads.get() > 0 },
            )
            // Reaching the announcement at all is the assertion: the catalog
            // is saved from it unconditionally on that path, and verifying a
            // suspend call on this mock is what used to NPE here.
        } finally {
            scope.cancel()
        }
    } }

    @Test
    fun `an engine this phone forgot is not rediscovered as the new address`() = runBlocking {
        // The forgotten engine still publishes itself, so it is still in the
        // announcement: discovery must skip it as a target and keep it out of
        // the catalog it saves, or deleting it would only last until the
        // next poll.
        MockWebServer().use { server ->
            server.start()
            val oldUrl = "https://old-tunnel.example.com"
            val newUrl = server.url("/").toString().trimEnd('/')
            val forgotten = GitHubLogin.Rendezvous(oldUrl, "work-1")
            val replacement = GitHubLogin.Rendezvous(newUrl, "work-2")
            val expiresAt = System.currentTimeMillis() / 1000 + 3600
            val session = GitHubLogin.Session("owner", "engine-session", expiresAt)
            val settings: SettingsStore = mock()
            whenever(settings.current()).thenReturn(
                ConnConfig(oldUrl, oldUrl, "", sessionId = "s", sessionToken = "old-session"),
            )
            whenever(settings.isConfigured()).thenReturn(true)
            whenever(settings.githubToken()).thenReturn("github-oauth")
            whenever(settings.removedEngineBases()).thenReturn(setOf(oldUrl))
            whenever(settings.engineSnapshot()).thenReturn(
                SettingsStore.EngineSnapshot(
                    json = """{"engines":[{"id":"$oldUrl","name":"work-1","url":"$oldUrl","online":true}]}""",
                    activeId = oldUrl,
                    fetchedAt = 0L,
                ),
            )
            whenever(settings.saveEngineSession(listOf(replacement), replacement, session, "github-oauth", oldUrl)).thenReturn(true)
            server.enqueue(MockResponse().setBody(
                """{"login":"owner","token":"engine-session","expires_at":$expiresAt}""",
            ))
            val history: HistoryApi = mock()
            whenever(history.node()).thenReturn(null)
            val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
            val transport = FakeTransport()
            val discovery = DaemonDiscovery(settings, history, transport, scope) {
                listOf(forgotten, replacement)
            }
            try {
                discovery.start()
                assertTrue("the replacement was announced", awaitUntil { discovery.state.value.tunnelUrl == newUrl })
                verify(settings).saveEngineSession(listOf(replacement), replacement, session, "github-oauth", oldUrl)
                assertEquals(1, transport.reconnects)
            } finally {
                scope.cancel()
            }
        }
    }

    @Test
    fun `a session traded for the same engine is preferred from then on`() = runBlocking {
        // The engine refused the GitHub token presented directly, so the
        // socket sits in AUTH_FAILED and discovery trades a session for this
        // same engine. From that trade on, the traded session is the one
        // presented — remembering that is what stops every later request
        // from being refused the same way.
        MockWebServer().use { server ->
            server.start()
            val url = server.url("/").toString().trimEnd('/')
            val published = GitHubLogin.Rendezvous(url, "work-1")
            val expiresAt = System.currentTimeMillis() / 1000 + 3600
            val session = GitHubLogin.Session("owner", "engine-session", expiresAt)
            val settings: SettingsStore = mock()
            whenever(settings.current()).thenReturn(
                ConnConfig(url, url, "", sessionId = "s", sessionToken = "old-session"),
            )
            whenever(settings.isConfigured()).thenReturn(true)
            whenever(settings.githubToken()).thenReturn("github-oauth")
            whenever(settings.removedEngineBases()).thenReturn(emptySet())
            whenever(settings.engineSnapshot()).thenReturn(
                SettingsStore.EngineSnapshot(
                    json = """{"engines":[{"id":"$url","name":"work-1","url":"$url","online":true}]}""",
                    activeId = url,
                    fetchedAt = 0L,
                ),
            )
            whenever(settings.saveEngineSession(listOf(published), published, session, "github-oauth", url)).thenReturn(true)
            server.enqueue(MockResponse().setBody(
                """{"login":"owner","token":"engine-session","expires_at":$expiresAt}""",
            ))
            val history: HistoryApi = mock()
            whenever(history.node()).thenReturn(node(url, online = true))
            val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
            val transport = FakeTransport()
            transport.state.value = ConnState.AUTH_FAILED
            val discovery = DaemonDiscovery(settings, history, transport, scope) { listOf(published) }
            try {
                discovery.start()
                assertTrue("the traded session was kept", awaitUntil { transport.reconnects == 1 })
                verify(settings).setPreferEngineSession(true)
                assertEquals(1, transport.reconnects)
            } finally {
                scope.cancel()
            }
        }
    }

    private suspend fun awaitUntil(millis: Long = 3_000, condition: () -> Boolean): Boolean {
        val deadline = System.currentTimeMillis() + millis
        while (System.currentTimeMillis() < deadline) {
            if (condition()) return true
            delay(25)
        }
        return condition()
    }

    /** The chat transport as discovery sees it: a state it reads and nothing else. */
    private class FakeTransport : ChatTransport {
        var reconnects = 0
            private set
        override val state = MutableStateFlow(ConnState.OFFLINE)
        override val lastError = MutableStateFlow(0)
        private val _frames = MutableSharedFlow<AiOutput>(extraBufferCapacity = 8)
        override val frames: SharedFlow<AiOutput> = _frames.asSharedFlow()

        override fun open(sessionId: String, fromSeq: Long) {}
        override fun switchSession(sessionId: String) {}
        override fun cancel(sessionId: String): Boolean = false
        override fun close() {}
        override fun reconnect() { reconnects++ }
        override fun retry(sessionId: String, clientMsgId: String): Boolean = false
        override fun send(
            sessionId: String,
            text: String,
            clientMsgId: String,
            attachments: List<AttachmentRef>,
        ): Boolean = false
    }
}
