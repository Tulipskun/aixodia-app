package com.tulipskun.aixodia.ui.nav

import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

/**
 * A tap landing while a swipe is still travelling used to go nowhere: the
 * page animation was guarded on the pager not scrolling, so the tap was
 * dropped, and the swipe settling then overwrote the tapped tab.
 */
class TabTapDuringSwipeTest {
    @Test
    fun a_plain_swipe_settling_syncs_the_tab() {
        assertTrue(shouldSyncSettledPage(scrolling = false, tapTarget = null))
    }

    @Test
    fun a_settle_while_a_tap_animation_is_in_flight_does_not_overwrite_it() {
        assertFalse(shouldSyncSettledPage(scrolling = false, tapTarget = 4))
    }

    @Test
    fun nothing_syncs_mid_scroll() {
        assertFalse(shouldSyncSettledPage(scrolling = true, tapTarget = null))
        assertFalse(shouldSyncSettledPage(scrolling = true, tapTarget = 0))
    }
}
