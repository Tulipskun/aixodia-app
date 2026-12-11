package com.tulipskun.aixodia

import org.junit.Assert.assertEquals
import org.junit.Test

class HapticsTest {

    @Test
    fun `every stored name reads back as itself`() {
        for (strength in HapticStrength.entries) {
            assertEquals(strength, HapticStrength.parse(strength.name))
        }
    }

    @Test
    fun `an absent or unrecognised value is the light default`() {
        assertEquals(HapticStrength.LIGHT, HapticStrength.parse(null))
        assertEquals(HapticStrength.LIGHT, HapticStrength.parse(""))
        assertEquals(HapticStrength.LIGHT, HapticStrength.parse("turbo"))
    }
}
