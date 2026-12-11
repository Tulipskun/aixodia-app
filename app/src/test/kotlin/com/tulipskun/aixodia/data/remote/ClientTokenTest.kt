package com.tulipskun.aixodia.data.remote

import com.tulipskun.aixodia.ConnConfig
import com.tulipskun.aixodia.SettingsStore
import kotlinx.coroutines.runBlocking
import org.junit.Assert.assertEquals
import org.junit.Assert.assertThrows
import org.junit.Test
import org.mockito.kotlin.mock
import org.mockito.kotlin.whenever

/**
 * Which credential a request presents.
 *
 * The GitHub token the phone signed in with is accepted by every engine
 * directly, so it goes first and no per-engine exchange stands between a
 * pick and a working terminal. The traded session is presented only when
 * discovery marked this engine as one that refused the GitHub token — or
 * when the phone never stored a GitHub token at all.
 */
class ClientTokenTest {

    private suspend fun settings(github: String = "", preferSession: Boolean = false): SettingsStore {
        val settings: SettingsStore = mock()
        whenever(settings.githubToken()).thenReturn(github)
        whenever(settings.preferEngineSession()).thenReturn(preferSession)
        return settings
    }

    private fun config(sessionToken: String = "sess-token") =
        ConnConfig("", "https://engine.example.test", "", "", "", "s", sessionToken = sessionToken)

    @Test
    fun `the github token is presented to every engine`() = runBlocking {
        val settings = settings(github = "gh-token")
        assertEquals("gh-token", ClientToken().get(config(), settings))
    }

    @Test
    fun `a traded session is presented when this engine needs it`() = runBlocking {
        val settings = settings(github = "gh-token", preferSession = true)
        assertEquals("sess-token", ClientToken().get(config(), settings))
    }

    @Test
    fun `without a github token the stored session is presented`() = runBlocking {
        val settings = settings(github = "")
        assertEquals("sess-token", ClientToken().get(config(), settings))
    }

    @Test
    fun `with neither credential there is nothing to present`() = runBlocking {
        val settings = settings(github = "")
        assertThrows(IllegalArgumentException::class.java) {
            runBlocking { ClientToken().get(config(sessionToken = ""), settings) }
        }
        Unit
    }
}
