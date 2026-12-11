package com.tulipskun.aixodia.data.remote

import com.tulipskun.aixodia.SettingsStore
import kotlinx.coroutines.runBlocking
import org.junit.Assert.assertEquals
import org.junit.Assert.assertThrows
import org.junit.Test
import org.mockito.kotlin.mock
import org.mockito.kotlin.whenever

/**
 * Which credential a request presents: the shared session token from the
 * rendezvous announcement, accepted by every engine the account owns.
 * The GitHub token is never presented to an engine — it only ever talks
 * to GitHub — so when no session token is stored there is nothing to
 * present, and that is the announcement not having carried one yet.
 */
class ClientTokenTest {

    private suspend fun settings(session: String = "", github: String = ""): SettingsStore {
        val settings: SettingsStore = mock()
        whenever(settings.sessionToken()).thenReturn(session)
        whenever(settings.githubToken()).thenReturn(github)
        return settings
    }

    @Test
    fun `the shared session token is presented to every engine`() = runBlocking {
        assertEquals(
            "session-token",
            ClientToken().get(settings(session = "session-token", github = "gh-token")),
        )
    }

    @Test
    fun `with no session token there is nothing to present`() = runBlocking {
        assertThrows(IllegalArgumentException::class.java) {
            runBlocking { ClientToken().get(settings(session = "", github = "gh-token")) }
        }
        Unit
    }
}
