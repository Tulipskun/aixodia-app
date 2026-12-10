package com.tulipskun.aixodia.data.remote

import org.junit.Assert.assertEquals
import org.junit.Test

/**
 * What the phone's two local engine verbs report.
 *
 * Both are local now — there is no registry left to ask — so the lines say
 * exactly that scope: a delete forgets the engine on this phone, and a
 * rename is a caption this phone keeps. Nothing claims another phone, the
 * machine, or its address was touched.
 */
class EngineAdminTest {
    @Test
    fun a_deleted_engine_is_named_as_forgotten_on_this_phone() {
        assertEquals(
            "Deleted work-1 from this phone",
            EngineDeleteAnswer.Deleted("work-1").headline(),
        )
    }

    @Test
    fun a_delete_that_never_happened_says_cannot() {
        assertEquals(
            "Cannot delete: no such engine on this phone",
            EngineDeleteAnswer.Failed("no such engine on this phone").headline(),
        )
    }

    @Test
    fun a_name_is_reported_as_stored() {
        assertEquals(
            "Named Work bench",
            EngineRenameAnswer.Saved("m-8a7d1192", "Work bench").headline(),
        )
    }

    @Test
    fun clearing_a_name_says_so_rather_than_saying_nothing() {
        assertEquals(
            "Name cleared",
            EngineRenameAnswer.Saved("m-8a7d1192", "").headline(),
        )
    }

    @Test
    fun a_refused_name_carries_its_reason() {
        assertEquals(
            "Cannot rename: no engine named m-ghost on this phone",
            EngineRenameAnswer.Failed("no engine named m-ghost on this phone").headline(),
        )
    }
}
