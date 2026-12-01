package com.tulipskun.aixodia.data.repo

import com.tulipskun.aixodia.data.local.SessionEntity
import com.tulipskun.aixodia.data.remote.SessionRow
import com.tulipskun.aixodia.data.remote.SessionUsageRow
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class SessionSyncTest {
    private fun local(
        id: String = "s1",
        title: String = "old title",
        model: String = "old-model",
        lastAt: Long = 1_000L,
    ) = SessionEntity(
        id = id,
        title = title,
        model = model,
        lastSnippet = "local preview",
        lastAt = lastAt,
        unread = 4,
    )

    @Test fun serverMetadataReplacesStaleLocalRowButKeepsUnreadAndPreview() {
        val merged = mergeSessionRows(
            listOf(local()),
            listOf(
                SessionRow(
                    id = "s1",
                    title = "new title",
                    model = "new-model",
                    provider = "new-provider",
                    updatedAt = 200,
                ),
            ),
            pending = emptySet(),
        ).single()

        assertEquals("new title", merged.title)
        assertEquals("new-model", merged.model)
        // Cached beside the model so the picker opens on the stored route
        // without waiting for a network read.
        assertEquals("new-provider", merged.provider)
        assertEquals(200_000L, merged.lastAt)
        assertEquals(4, merged.unread)
        assertEquals("local preview", merged.lastSnippet)
        assertTrue(merged.remote)
    }

    @Test fun queuedMessageKeepsItsChatAtTheTopUntilStored() {
        val merged = mergeSessionRows(
            listOf(local(lastAt = 900_000L)),
            listOf(SessionRow(id = "s1", title = "server", model = "m", updatedAt = 200)),
            pending = setOf("s1"),
        ).single()

        assertEquals(900_000L, merged.lastAt)
    }

    @Test fun anOldEngineWithoutProviderKeepsTheRouteThePhoneAlreadyKnew() {
        val merged = mergeSessionRows(
            listOf(local().copy(provider = "stored-provider")),
            listOf(SessionRow(id = "s1", title = "server", model = "m", updatedAt = 200)),
            pending = emptySet(),
        ).single()

        assertEquals("stored-provider", merged.provider)
        assertEquals("m", merged.model)
    }

    @Test fun blankServerTitleDoesNotEraseTheNameOnThePhone() {
        val merged = mergeSessionRows(
            listOf(local(title = "named here")),
            listOf(SessionRow(id = "s1", updatedAt = 200)),
            pending = emptySet(),
        ).single()

        assertEquals("named here", merged.title)
    }

    @Test fun engineUsageIsCachedAlongsideTheSessionMetadata() {
        val merged = mergeSessionRows(
            listOf(local()),
            listOf(
                SessionRow(
                    id = "s1",
                    title = "server",
                    updatedAt = 200,
                    usage = SessionUsageRow(
                        promptTokens = 40_000,
                        cacheRead = 30_000,
                        freshInput = 10_000,
                        outTokens = 900,
                        totalMs = 12_000,
                        lastTurnMs = 4_000,
                    ),
                ),
            ),
            pending = emptySet(),
        ).single()

        assertTrue(merged.usageKnown)
        assertEquals(40_000, merged.usagePromptTokens)
        assertEquals(30_000, merged.usageCacheRead)
        assertEquals(10_000, merged.usageFreshInput)
        assertEquals(900, merged.usageOutTokens)
        assertEquals(12_000L, merged.usageTotalMs)
        assertEquals(4_000L, merged.usageLastTurnMs)
    }
}
