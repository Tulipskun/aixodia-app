package com.tulipskun.aixodia.data.remote

import com.tulipskun.aixodia.ConnConfig
import com.tulipskun.aixodia.SettingsStore
import kotlinx.coroutines.runBlocking
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test
import org.mockito.kotlin.any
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
            ConnConfig("", daemon, "", "", "", "s"),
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
        verify(settings).selectEngine("work-1", "https://engine.example.test/work-1")
        // No session is traded for the pick: the phone presents its GitHub
        // token to every engine directly, so there is nothing per-engine to
        // write, and asking an engine for a session here would be work
        // nobody reads.
        assertEquals("work-1", picked?.id)
    }

    @Test
    fun `a name the list does not have changes nothing`() = runBlocking {
        val settings = settings()
        assertNull(EngineDirectory(settings).select("gone"))
        verify(settings, never()).selectEngine(any(), any())
    }

    @Test
    fun `deleting an engine unpublishes it and then forgets it locally`() = runBlocking {
        // The entry leaves the published rendezvous first, so a machine
        // that is gone for good stops being announced to every phone; the
        // local forget follows and is what must stick on this one.
        val settings = settings()
        whenever(settings.githubToken()).thenReturn("tok")
        var unpublished: String? = null
        val directory = EngineDirectory(settings, unpublish = { _, base -> unpublished = base; true })
        val answer = directory.delete("work-1")
        assertEquals("https://engine.example.test/work-1", unpublished)
        verify(settings).removeEngine("work-1")
        verify(settings, never()).selectEngine(any(), any())
        assertEquals(EngineDeleteAnswer.Deleted("work-1"), answer)
    }

    @Test
    fun `deleting the active engine moves to the next remaining engine`() = runBlocking {
        val settings = settings(activeId = "m-8a7d1192")
        whenever(settings.githubToken()).thenReturn("tok")
        val directory = EngineDirectory(settings, unpublish = { _, _ -> true })
        val answer = directory.delete("m-8a7d1192")
        verify(settings).removeEngine("m-8a7d1192")
        verify(settings).selectEngine("work-1", "https://engine.example.test/work-1")
        assertEquals(EngineDeleteAnswer.Deleted("m-8a7d1192"), answer)
    }

    @Test
    fun `a delete that cannot unpublish fails and forgets nothing`() = runBlocking {
        // No half-done delete: if the entry cannot come out of the
        // published rendezvous, the card stays and the user is told why,
        // instead of a delete that only looks done on this phone.
        val settings = settings()
        whenever(settings.githubToken()).thenReturn("tok")
        val directory = EngineDirectory(
            settings,
            unpublish = { _, _ -> throw GitHubLogin.Refused("HTTP_403", "GitHub could not forget that engine (HTTP 403).") },
        )
        val answer = directory.delete("work-1")
        verify(settings, never()).removeEngine(any())
        assertEquals(
            "Cannot delete: GitHub could not forget that engine (HTTP 403).",
            answer.headline(),
        )
    }

    @Test
    fun `a delete without a sign-in fails before anything is touched`() = runBlocking {
        val settings = settings()
        var called = false
        val directory = EngineDirectory(settings, unpublish = { _, _ -> called = true; true })
        val answer = directory.delete("work-1")
        assertEquals(false, called)
        verify(settings, never()).removeEngine(any())
        assertEquals(
            EngineDeleteAnswer.Failed("sign in with GitHub before deleting an engine"),
            answer,
        )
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
