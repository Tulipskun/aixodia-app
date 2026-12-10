package com.tulipskun.aixodia.data.remote

import com.tulipskun.aixodia.ConnConfig
import com.tulipskun.aixodia.SettingsStore
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.test.runTest
import okhttp3.MediaType.Companion.toMediaType
import okhttp3.Protocol
import okhttp3.Request
import okhttp3.Response
import okhttp3.ResponseBody.Companion.toResponseBody
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test
import org.mockito.kotlin.any
import org.mockito.kotlin.doSuspendableAnswer
import org.mockito.kotlin.mock
import org.mockito.kotlin.whenever

/** A real history reader, with only the Engine transport mocked. */
class HistoryReadFailureTest {
    private val settings: SettingsStore = mock()
    private val requests: EngineRequests = mock()

    private fun assertOriginalFailure(expected: Exception, actual: Throwable?) {
        // withContext may copy an exception to recover its coroutine stack.
        // Its original cause must still be preserved, not replaced or swallowed.
        assertEquals(expected.javaClass, actual?.javaClass)
        assertTrue(generateSequence(actual) { it.cause }.any { it === expected })
    }

    private suspend fun api(code: Int = 200, body: String = "{}", url: String = "https://daemon.test"): HistoryApi {
        whenever(settings.current()).thenReturn(ConnConfig("", url, "", "", "", "A", sessionToken = "test-token"))
        whenever(requests.execute(any(), any())).doSuspendableAnswer { invocation ->
            Response.Builder().request(invocation.getArgument<Request>(1))
                .protocol(Protocol.HTTP_1_1).code(code).message("test response")
                .body(body.toResponseBody("application/json".toMediaType())).build()
        }
        return HistoryApi(settings, requests)
    }

    @Test
    fun `an unreachable Engine returns no remote history page`() = runTest {
        val api = api(url = "")
        assertEquals(emptyList<TurnRow>(), api.turns("A", 100, 60))
    }

    @Test
    fun `a cancelled daemon read never starts the D1 fallback`() = runTest {
        val api = api()
        val cancelled = CancellationException("left the chat")
        whenever(requests.execute(any(), any())).doSuspendableAnswer { throw cancelled }
        assertOriginalFailure(cancelled, runCatching { api.turns("A", 100, 60) }.exceptionOrNull())
    }

    @Test
    fun `an unsuccessful Engine response is not treated as a successful empty page`() = runTest {
        val api = api(code = 503, body = "{\"turns\":[]}")
        assertEquals(emptyList<TurnRow>(), api.turns("A", 100, 60))
    }

    @Test
    fun `a successful empty page is authoritative`() = runTest {
        val api = api(body = "{\"turns\":[]}")
        assertEquals(emptyList<TurnRow>(), api.turns("A", 100, 60))
    }

    @Test
    fun `a refused sign-in is told apart from a silent engine`() = runTest {
        // 401/403 means the engine answered and rejected the stored session:
        // another engine's token, or an expired one. Reporting it as
        // unreachable sends the reader to check a machine that is in fact
        // up and waiting for a fresh session.
        assertEquals(TerminalShells.AuthFailed, api(code = 401).terminalShells())
        assertEquals(TerminalShells.AuthFailed, api(code = 403).terminalShells())
    }

    @Test
    fun `a refused room upgrade is a refused sign-in too`() = runTest {
        val api = api()
        whenever(requests.execute(any(), any())).doSuspendableAnswer {
            throw RoomUpgradeException(401)
        }
        assertEquals(TerminalShells.AuthFailed, api.terminalShells())
    }

    @Test
    fun `a silent engine stays unreachable`() = runTest {
        assertEquals(TerminalShells.Unreachable, api(code = 502).terminalShells())
        val api = api()
        whenever(requests.execute(any(), any())).doSuspendableAnswer {
            throw java.io.IOException("no route to engine")
        }
        assertEquals(TerminalShells.Unreachable, api.terminalShells())
    }

    @Test
    fun `an engine with no list route is unlisted, and a listing engine lists`() = runTest {
        assertEquals(TerminalShells.Unlisted, api(code = 404).terminalShells())
        val listed = api(body = "{\"terminals\":[{\"id\":\"t-1\",\"pid\":4242,\"alive\":true}]}")
            .terminalShells()
        assertTrue(listed is TerminalShells.Listed)
        assertEquals(1, (listed as TerminalShells.Listed).rows.size)
    }
}
