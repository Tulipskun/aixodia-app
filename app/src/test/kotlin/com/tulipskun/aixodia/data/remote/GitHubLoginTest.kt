package com.tulipskun.aixodia.data.remote

import kotlinx.coroutines.runBlocking
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.MockWebServer
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test

/**
 * The rendezvous read and the engine exchange, over a fake server.
 *
 * These are the two decisions that decide whether the app can meet the engine
 * at all, so they are tested against a real HTTP answer rather than a mock
 * object: a wrong field name is exactly the failure that made the old sign-in
 * look successful and change nothing.
 */
class GitHubLoginTest {
    private lateinit var server: MockWebServer

    @Before
    fun setUp() {
        server = MockWebServer().apply { start() }
    }

    @After
    fun tearDown() {
        server.shutdown()
    }

    @Test
    fun rendezvousReadsEveryPublishedEngine() = runBlocking {
        server.enqueue(
            MockResponse().setBody(
                """{"name":"AIXODIA_RENDEZVOUS","value":"{\"engines\":[{\"base\":\"http://172.16.0.2:8787\",\"engine\":\"m-1\"},{\"base\":\"https://engine.example.test/work-1\",\"engine\":\"work-1\"}]}"}""",
            ),
        )
        val found = GitHubLogin.rendezvous("tok", repo = "owner/repo", api = server.url("/").toString())
        assertEquals(
            listOf(
                GitHubLogin.Rendezvous("http://172.16.0.2:8787", "m-1"),
                GitHubLogin.Rendezvous("https://engine.example.test/work-1", "work-1"),
            ),
            found,
        )
    }

    @Test
    fun theAnnouncementCarriesTheSharedSessionToken() = runBlocking {
        server.enqueue(
            MockResponse().setBody(
                """{"name":"AIXODIA_RENDEZVOUS","value":"{\"engines\":[{\"base\":\"https://engine.example.test\",\"engine\":\"m-1\"}],\"session_token\":\"shared-secret\"}"}""",
            ),
        )
        val published = GitHubLogin.announcement("tok", repo = "owner/repo", api = server.url("/").toString())
        assertEquals(listOf(GitHubLogin.Rendezvous("https://engine.example.test", "m-1")), published.engines)
        assertEquals("shared-secret", published.sessionToken)
        assertEquals(200, published.httpStatus)
        assertTrue(published.variablePresent)
    }

    @Test
    fun aLegacySinglePointerStillReadsAsOneEngine() = runBlocking {
        server.enqueue(
            MockResponse().setBody(
                """{"name":"AIXODIA_RENDEZVOUS","value":"{\"base\":\"http://172.16.0.2:8787\",\"engine\":\"m-1\",\"pair\":\"/auth/connect?code=abc\",\"expires\":2000}"}""",
            ),
        )
        val found = GitHubLogin.rendezvous("tok", repo = "owner/repo", api = server.url("/").toString())
        assertEquals(listOf(GitHubLogin.Rendezvous("http://172.16.0.2:8787", "m-1")), found)
    }

    @Test
    fun theRepositoryIsUnderTheAccountThatSignedIn() {
        assertEquals("alice/aixodia-pair", GitHubLogin.rendezvousRepo("alice"))
        assertEquals("bob/aixodia-pair", GitHubLogin.rendezvousRepo(" bob "))
    }

    @Test
    fun unpublishingRewritesTheVariableWithoutThatEngine() = runBlocking {
        server.enqueue(MockResponse().setBody("""{"login":"alice"}"""))
        server.enqueue(
            MockResponse().setBody(
                """{"name":"AIXODIA_RENDEZVOUS","value":"{\"engines\":[{\"base\":\"https://dead.example.test\",\"engine\":\"m-dead\"},{\"base\":\"https://live.example.test\",\"engine\":\"m-live\"}],\"session_token\":\"shared-secret\"}"}""",
            ),
        )
        server.enqueue(MockResponse().setResponseCode(204))

        val done = GitHubLogin.unpublishEngine(
            "tok",
            "https://dead.example.test",
            server.url("/").toString(),
        )

        assertTrue(done)
        // Who the token belongs to, the read, then the rewrite — in that order.
        assertEquals("/user", server.takeRequest().path)
        assertEquals(
            "/repos/alice/aixodia-pair/actions/variables/AIXODIA_RENDEZVOUS",
            server.takeRequest().path,
        )
        val rewrite = server.takeRequest()
        assertEquals("PATCH", rewrite.method)
        assertEquals(
            "/repos/alice/aixodia-pair/actions/variables/AIXODIA_RENDEZVOUS",
            rewrite.path,
        )
        val body = org.json.JSONObject(rewrite.body.readUtf8())
        val value = org.json.JSONObject(body.getString("value"))
        val engines = value.getJSONArray("engines")
        assertEquals(1, engines.length())
        assertEquals("https://live.example.test", engines.getJSONObject(0).getString("base"))
        assertEquals("m-live", engines.getJSONObject(0).getString("engine"))
        // The credential the whole fleet shares survives deleting one engine.
        assertEquals("shared-secret", value.getString("session_token"))
    }

    @Test
    fun unpublishingAnAbsentEngineWritesNothing() = runBlocking {
        server.enqueue(MockResponse().setBody("""{"login":"alice"}"""))
        server.enqueue(
            MockResponse().setBody(
                """{"name":"AIXODIA_RENDEZVOUS","value":"{\"engines\":[{\"base\":\"https://live.example.test\",\"engine\":\"m-live\"}]}"}""",
            ),
        )

        val done = GitHubLogin.unpublishEngine(
            "tok",
            "https://dead.example.test",
            server.url("/").toString(),
        )

        assertTrue(done)
        assertEquals(2, server.requestCount)
    }

    @Test
    fun refreshingExchangesTheRefreshTokenForANewGrant() = runBlocking {
        server.enqueue(
            MockResponse().setBody(
                """{"access_token":"ghu_new","refresh_token":"ghr_new","expires_in":28800}""",
            ),
        )

        val grant = GitHubLogin.refreshToken("ghr_old", tokenEndpoint = server.url("/token").toString())

        assertEquals("ghu_new", grant?.accessToken)
        assertEquals("ghr_new", grant?.refreshToken)
        assertEquals(28800, grant?.expiresInSeconds)
        val exchange = server.takeRequest()
        assertEquals("POST", exchange.method)
        val sent = exchange.body.readUtf8()
        assertTrue(sent.contains("grant_type=refresh_token"))
        assertTrue(sent.contains("refresh_token=ghr_old"))
    }

    @Test
    fun aRefusedRefreshReturnsNullInsteadOfAGrant() = runBlocking {
        server.enqueue(MockResponse().setBody("""{"error":"bad_refresh_token"}"""))

        val grant = GitHubLogin.refreshToken("ghr_dead", tokenEndpoint = server.url("/token").toString())

        assertNull(grant)
    }

    @Test
    fun aRepositoryWithoutTheVariableIsNotAnEngine() = runBlocking {
        server.enqueue(MockResponse().setResponseCode(404).setBody("""{"message":"Not Found"}"""))
        assertEquals(emptyList<GitHubLogin.Rendezvous>(), GitHubLogin.rendezvous("tok", "owner/repo", server.url("/").toString()))
    }
}
