package com.tulipskun.aixodia.ui.display

import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class AixodiaSwitchTest {
    @Test
    fun `a drag released past halfway commits on`() {
        assertTrue(switchCommitTarget(0.51f))
        assertTrue(switchCommitTarget(1f))
    }

    @Test
    fun `a drag released at or before halfway commits off`() {
        assertFalse(switchCommitTarget(0.5f))
        assertFalse(switchCommitTarget(0.49f))
        assertFalse(switchCommitTarget(0f))
    }
}
