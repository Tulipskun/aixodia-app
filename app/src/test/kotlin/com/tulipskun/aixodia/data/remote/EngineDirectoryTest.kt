package com.tulipskun.aixodia.data.remote

import com.tulipskun.aixodia.ConnConfig
import com.tulipskun.aixodia.SettingsStore
import kotlinx.coroutines.runBlocking
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test
import org.mockito.kotlin.any
import org.mockito.kotlin.eq
import org.mockito.kotlin.isNull
import org.mockito.kotlin.mock
import org.mockito.kotlin.never
import org.mockito.kotlin.verify
import org.mockito.kotlin.whenever

/**
 * The switcher's two decisions: what to show, and what to write when the user
 * picks. A list that cannot be refreshed must not empty the screen, and a pick
 * must never be written as half a switch.
 */
class EngineDirectoryTest {

    private val body = """
        {"engines":[
          {"id":"m-8a7d1192","name":"Primary Engine",
           "url":"https://engine.example.test/m-8a7d1192","online":true,"version":"v1.177"},
          {"id":"work-1","name":"Work","url":"https://engine.example.test/work-1"}
        ]}
    """.trimIndent()

    private suspend fun settings(json: String = body, activeId: String = "", daemon: String = "https://engine.example.test"): SettingsStore {
        val settings: SettingsStore = mock()
        whenever(settings.engineSnapshot()).thenReturn(SettingsStore.EngineSnapshot(json, activeId, 1_700_000_000))
        whenever(settings.isConfigured()).thenReturn(false)
        whenever(settings.current()).thenReturn(
            ConnConfig("", daemon, "", "", "", "s", sessionToken = "A"),
        )
        whenever(settings.githubToken()).thenReturn("")
        whenever(settings.currentEngineId()).thenReturn(activeId)
        return settings
    }

    @Test
    fun `what to show is what was stored, with the pick honoured`() = runBlocking {
        val directory = EngineDirectory(settings(activeId = "work-1"))
        val snapshot = directory.snapshot()
        assertEquals(listOf("m-8a7d1192", "work-1"), snapshot.engines.map { it.id })
        assertEquals("work-1", snapshot.active?.id)
        assertEquals(1_700_000_000L, snapshot.fetchedAt)
    }

    @Test
    fun `a pick writes the engine and the address it names together`() = runBlocking {
        val settings = settings()
        val picked = EngineDirectory(settings).select("work-1")
        assertEquals("work-1", picked?.id)
        verify(settings).selectEngine("work-1", "https://engine.example.test/work-1")
    }

    @Test
    fun `a pick trades that engine's session and saves address pick and session together`() = runBlocking {
        // The room is keyed by (address, token): writing the picked address
        // beside the previous engine's token would dial the new machine with
        // a credential it refuses. The pick therefore exchanges first and
        // lands through the one write that carries all three.
        val settings = settings()
        whenever(settings.githubToken()).thenReturn("gh-token")
        val exchangedFor = mutableListOf<String>()
        val directory = EngineDirectory(
            settings,
            engineSession = { base, _ ->
                exchangedFor += base
                GitHubLogin.Session("me", "tok-work-1", 1_800_000_000L)
            },
        )
        val picked = directory.select("work-1")
        assertEquals("work-1", picked?.id)
        assertEquals(listOf("https://engine.example.test/work-1"), exchangedFor)
        verify(settings).saveEngineSession(
            any(),
            eq(GitHubLogin.Rendezvous("https://engine.example.test/work-1", "Work")),
            eq(GitHubLogin.Session("me", "tok-work-1", 1_800_000_000L)),
            eq("gh-token"),
            isNull(),
        )
        verify(settings, never()).selectEngine(any(), any())
    }

    @Test
    fun `a refused exchange still writes the pick instead of staying on the old engine`() = runBlocking {
        val settings = settings()
        whenever(settings.githubToken()).thenReturn("gh-token")
        val directory = EngineDirectory(
            settings,
            engineSession = { _, _ -> throw GitHubLogin.Refused("HTTP_403", "not this account's engine") },
        )
        val picked = directory.select("work-1")
        verify(settings).selectEngine("work-1", "https://engine.example.test/work-1")
        verify(settings, never()).saveEngineSession(any(), any(), any(), any(), any())
        assertEquals("work-1", picked?.id)
    }

    @Test
    fun `a name the list does not have changes nothing`() = runBlocking {
        val settings = settings()
        assertNull(EngineDirectory(settings).select("gone"))
        verify(settings, never()).selectEngine(any(), any())
    }

    @Test
    fun `deleting an engine forgets it locally and writes nothing anywhere else`() = runBlocking {
        // The list is this phone's mirror of the rendezvous announcement:
        // there is no registry row to delete. The machine keeps publishing;
        // this phone forgets, and the forgetting is what must stick.
        val settings = settings()
        val answer = EngineDirectory(settings).delete("work-1")
        verify(settings).removeEngine("work-1")
        verify(settings, never()).selectEngine(any(), any())
        verify(settings, never()).saveEngineSession(any(), any(), any(), any(), any())
        assertEquals(EngineDeleteAnswer.Deleted("work-1"), answer)
    }

    @Test
    fun `deleting the active engine moves to the next remaining engine`() = runBlocking {
        val settings = settings(activeId = "m-8a7d1192")
        whenever(settings.githubToken()).thenReturn("gh-token")
        val directory = EngineDirectory(
            settings,
            engineSession = { base, _ -> GitHubLogin.Session("me", "tok-$base", 1_800_000_000L) },
        )
        val answer = directory.delete("m-8a7d1192")
        verify(settings).removeEngine("m-8a7d1192")
        verify(settings).saveEngineSession(
            any(),
            eq(GitHubLogin.Rendezvous("https://engine.example.test/work-1", "Work")),
            any(),
            eq("gh-token"),
            isNull(),
        )
        assertEquals(EngineDeleteAnswer.Deleted("m-8a7d1192"), answer)
    }

    @Test
    fun `deleting an engine that is not listed changes nothing`() = runBlocking {
        val settings = settings()
        val answer = EngineDirectory(settings).delete("gone")
        verify(settings, never()).removeEngine(any())
        assertEquals(EngineDeleteAnswer.Failed("no such engine on this phone"), answer)
    }

    @Test
    fun `renaming writes the caption locally`() = runBlocking {
        val settings = settings()
        val answer = EngineDirectory(settings).rename("work-1", "  Bench  ")
        verify(settings).setEngineAlias("work-1", "Bench")
        assertEquals(EngineRenameAnswer.Saved("work-1", "Bench"), answer)
    }

    @Test
    fun `renaming an engine that is not listed changes nothing`() = runBlocking {
        val settings = settings()
        val answer = EngineDirectory(settings).rename("gone", "Bench")
        verify(settings, never()).setEngineAlias(any(), any())
        assertEquals("Cannot rename: no engine named gone on this phone", answer.headline())
    }

    @Test
    fun `refresh shows the stored list without asking the network`() = runBlocking {
        val settings = settings(daemon = "https://127.0.0.1:1")
        val snapshot = EngineDirectory(settings).refresh()
        assertEquals(2, snapshot.engines.size)
        assertEquals(listOf("m-8a7d1192", "work-1"), snapshot.engines.map { it.id })
    }
}
