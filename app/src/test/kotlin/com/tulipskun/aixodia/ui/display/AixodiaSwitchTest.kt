package com.tulipskun.aixodia.ui.display

import org.junit.Assert.assertFalse
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class AixodiaSwitchTest {
    @Test
    fun `a drag released past halfway commits on`() {
        assertTrue(switchCommitTarget(0.51f))
        assertTrue(switchCommitTarget(1f))
    }

    @Test
    fun `the thumb slides to the opposite edge on toggle`() {
        assertEquals(1f, switchSlideTarget(true), 0f)
        assertEquals(0f, switchSlideTarget(false), 0f)
    }

    @Test
    fun `the slide is long enough to see`() {
        // Material spatial motion for a switch thumb: visible travel,
        // neither a snap nor a crawl.
        assertTrue(SwitchSlideMillis in 200..300)
    }

    @Test
    fun `a drag released at or before halfway commits off`() {
        assertFalse(switchCommitTarget(0.5f))
        assertFalse(switchCommitTarget(0.49f))
        assertFalse(switchCommitTarget(0f))
    }
}
