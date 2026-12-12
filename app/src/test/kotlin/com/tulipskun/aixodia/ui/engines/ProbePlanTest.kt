package com.tulipskun.aixodia.ui.engines

import com.tulipskun.aixodia.readings.EngineReadings
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

/**
 * The schedule a card's word comes from.
 *
 * The two cases that produced the wrong light: an engine the registry called up
 * must still be asked (so a death is noticed within one tick), and an engine the
 * registry called down must be asked too (so a machine that started later is not
 * stuck looking dead).
 */
class ProbePlanTest {
    @Test
    fun an_engine_that_answered_is_asked_every_tick() {
        val plan = ProbePlan(retryTicks = 5)
        for (tick in 0..4) assertTrue(plan.due("a", online = true, tick = tick))
    }

    @Test
    fun an_engine_that_did_not_answer_is_asked_again_only_after_the_wait() {
        val plan = ProbePlan(retryTicks = 5)
        assertTrue("the first question is always asked", plan.due("a", online = null, tick = 0))
        for (tick in 1..4) assertFalse("no timeout every tick", plan.due("a", online = false, tick = tick))
        assertTrue("then it is asked again", plan.due("a", online = false, tick = 5))
    }

    @Test
    fun an_engine_the_registry_calls_down_is_still_asked() {
        // The bug this exists for: the old loop skipped `!engine.online`, so a
        // machine that started after the list was fetched was never asked and
        // stayed dark until someone pulled to refresh.
        val plan = ProbePlan()
        assertTrue(plan.due("b", online = false, tick = 0))
    }

    @Test
    fun a_recovered_engine_goes_back_to_every_tick_immediately() {
        val plan = ProbePlan(retryTicks = 5)
        assertTrue(plan.due("a", online = null, tick = 0))
        assertFalse(plan.due("a", online = false, tick = 1))
        assertTrue(plan.due("a", online = true, tick = 2))
        assertTrue("still up, still every tick", plan.due("a", online = true, tick = 3))
    }

    @Test
    fun the_schedule_does_not_grow_with_engines_that_have_left() {
        val plan = ProbePlan()
        plan.due("a", online = null, tick = 0)
        plan.due("b", online = null, tick = 0)
        plan.forget(listOf("b"))
        // "b" keeps its own history, "a" starts over if it ever comes back.
        assertFalse(plan.due("b", online = false, tick = 1))
        assertTrue(plan.due("a", online = null, tick = 1))
    }

    @Test
    fun the_card_word_is_damped_against_one_missed_sample() {
        // Never sampled: the registry lease is the word, as before.
        assertTrue(cardOnline(live = null, everProbedOk = false, misses = 0, leaseOnline = true))
        assertFalse(cardOnline(live = null, everProbedOk = false, misses = 0, leaseOnline = false))
        // Answered before, one slow sample: still up — the blink this exists
        // to hide.
        assertTrue(cardOnline(live = false, everProbedOk = true, misses = 1, leaseOnline = true))
        assertTrue(cardOnline(live = false, everProbedOk = true, misses = 2, leaseOnline = true))
        // Three in a row is a death, not a hiccup.
        assertFalse(cardOnline(live = false, everProbedOk = true, misses = OFFLINE_MISSES, leaseOnline = true))
        // A fresh answer resets the count wherever it lands.
        assertTrue(cardOnline(live = true, everProbedOk = true, misses = 0, leaseOnline = false))
    }

    @Test
    fun a_card_with_persisted_readings_starts_from_its_last_word() {
        // Cold start: nothing probed this session and the lease says down
        // (it was not the active engine at the last catalog write), but
        // readings persisted from earlier sessions say it answered before.
        val persisted = EngineReadings(cpu = listOf(12.0))
        assertTrue(
            cardOnline(
                live = null,
                everProbedOk = everProbedOk(probedThisSession = false, persisted = persisted),
                misses = 0,
                leaseOnline = false,
            ),
        )
        // No readings and no probe yet: there is no earlier answer to
        // start from, so the lease word stands as it did.
        assertFalse(everProbedOk(probedThisSession = false, persisted = EngineReadings()))
        assertFalse(everProbedOk(probedThisSession = false, persisted = null))
        assertTrue(everProbedOk(probedThisSession = true, persisted = null))
    }
}
