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
    fun rendezvousReadsTheAddressAndTheOneTimeLink() = runBlocking {
        server.enqueue(
            MockResponse().setBody(
                """{"name":"AIXODIA_RENDEZVOUS","value":"{\"base\":\"http://172.16.0.2:8787\",\"engine\":\"m-1\",\"pair\":\"/auth/connect?code=abc\",\"expires\":2000}"}""",
            ),
        )
        val found = GitHubLogin.rendezvous("tok", repo = "owner/repo", api = server.url("/").toString())
        assertEquals("http://172.16.0.2:8787", found?.base)
        assertEquals("m-1", found?.engine)
        assertEquals("/auth/connect?code=abc", found?.pair)
        assertEquals(2000L, found?.expires)
    }

    @Test
    fun theRepositoryIsUnderTheAccountThatSignedIn() {
        assertEquals("alice/aixodia-pair", GitHubLogin.rendezvousRepo("alice"))
        assertEquals("bob/aixodia-pair", GitHubLogin.rendezvousRepo(" bob "))
    }

    @Test
    fun aRepositoryWithoutTheVariableIsNotAnEngine() = runBlocking {
        server.enqueue(MockResponse().setResponseCode(404).setBody("""{"message":"Not Found"}"""))
        assertNull(GitHubLogin.rendezvous("tok", "owner/repo", server.url("/").toString()))
    }

    @Test
    fun aPairLinkThatHasExpiredIsNotOffered() {
        val row = GitHubLogin.Rendezvous(
            base = "http://172.16.0.2:8787",
            engine = "m-1",
            pair = "/auth/connect?code=abc",
            expires = 1_000,
        )
        assertEquals("", row.pairLink(nowSeconds = 1_001))
        assertEquals("http://172.16.0.2:8787/auth/connect?code=abc", row.pairLink(nowSeconds = 999))
    }

    @Test
    fun theEngineExchangeReturnsTheSessionItWasGiven() = runBlocking {
        server.enqueue(
            MockResponse().setBody("""{"login":"owner","token":"owner.123.sig","expires_at":999}"""),
        )
        val (login, session) = GitHubLogin.engineSession(server.url("/").toString(), "tok")
        assertEquals("owner", login)
        assertEquals("owner.123.sig", session)
    }

    @Test
    fun aRefusalCarriesTheEnginesWording() {
        server.enqueue(MockResponse().setResponseCode(403).setBody("""{"error":"not the owner","login":"x"}"""))
        val failure = runCatching {
            runBlocking { GitHubLogin.engineSession(server.url("/").toString(), "tok") }
        }.exceptionOrNull()
        assertTrue("expected a refusal, got $failure", failure is GitHubLogin.Refused)
        assertEquals("not the owner", (failure as GitHubLogin.Refused).code)
    }

    @Test
    fun anAddressThatIsNotAnEngineIsRefusedBeforeDialing() {
        val failure = runCatching {
            runBlocking { GitHubLogin.engineSession("not-a-url", "tok") }
        }.exceptionOrNull()
        assertTrue("expected a refusal, got $failure", failure is GitHubLogin.Refused)
        assertEquals("NO_ADDRESS", (failure as GitHubLogin.Refused).code)
        assertNull(null)
    }
}
