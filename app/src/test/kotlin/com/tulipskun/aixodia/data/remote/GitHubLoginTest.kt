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
    fun aRepositoryWithoutTheVariableIsNotAnEngine() = runBlocking {
        server.enqueue(MockResponse().setResponseCode(404).setBody("""{"message":"Not Found"}"""))
        assertEquals(emptyList<GitHubLogin.Rendezvous>(), GitHubLogin.rendezvous("tok", "owner/repo", server.url("/").toString()))
    }
}
