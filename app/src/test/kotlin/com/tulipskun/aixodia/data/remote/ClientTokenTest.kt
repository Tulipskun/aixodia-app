package com.tulipskun.aixodia.data.remote

import com.tulipskun.aixodia.SettingsStore
import kotlinx.coroutines.runBlocking
import org.junit.Assert.assertEquals
import org.junit.Assert.assertThrows
import org.junit.Test
import org.mockito.kotlin.mock
import org.mockito.kotlin.whenever

/**
 * Which credential a request presents: the GitHub token this phone signed
 * in with, accepted directly by every engine the account owns. There is no
 * second, per-engine credential any more — when no GitHub token is stored
 * there is nothing to present, and that is the sign-in gate not yet passed.
 */
class ClientTokenTest {

    private suspend fun settings(github: String = ""): SettingsStore {
        val settings: SettingsStore = mock()
        whenever(settings.githubToken()).thenReturn(github)
        return settings
    }

    @Test
    fun `the github token is presented to every engine`() = runBlocking {
        assertEquals("gh-token", ClientToken().get(settings(github = "gh-token")))
    }

    @Test
    fun `with no github token there is nothing to present`() = runBlocking {
        assertThrows(IllegalArgumentException::class.java) {
            runBlocking { ClientToken().get(settings(github = "")) }
        }
        Unit
    }
}
