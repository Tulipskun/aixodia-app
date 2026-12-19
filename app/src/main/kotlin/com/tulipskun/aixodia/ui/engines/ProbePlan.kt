package com.tulipskun.aixodia.ui.engines

import com.tulipskun.aixodia.readings.EngineReadings

/**
 * Which cards to ask this tick.
 *
 * A card's word — online or offline — is what the phone last measured, not what
 * the registry said when the list was fetched. The lease in the registry is up
 * to a minute old the moment it is read and does not move afterwards, so a
 * machine that died a second after the fetch was drawn as up for as long as the
 * screen stayed open, and a machine that started afterwards was drawn as down
 * and, worse, never asked: the old loop skipped everything the registry called
 * offline. That is the whole of "sometimes offline but shows online, and the
 * other way round": two sources of truth, one of them frozen.
 *
 * So everything is asked, on a schedule that keeps a live engine's numbers fresh
 * (every tick) and does not spend a dead engine's timeout on every tick. The
 * arithmetic lives here, away from Compose, because it is the kind a thumb
 * triggers and a wrong answer is a lying light.
 */
internal class ProbePlan(
    /** Ticks to wait before asking an engine that did not answer again. */
    private val retryTicks: Int = 2,
) {
    private val askedAt = mutableMapOf<String, Int>()

    /** True when this engine is due to be asked on [tick]. */
    fun due(id: String, online: Boolean?, tick: Int): Boolean {
        // A card that is up is asked every tick: its readings are the graph, and
        // a graph with a hole between samples is a line drawn across a death.
        if (online == true) {
            askedAt[id] = tick
            return true
        }
        val last = askedAt[id]
        if (last == null || tick - last >= retryTicks) {
            askedAt[id] = tick
            return true
        }
        return false
    }

    /** Engines that have left the list are not asked again, and not remembered. */
    fun forget(known: Collection<String>) {
        askedAt.keys.retainAll(known.toSet())
    }
}

/** Consecutive missed samples after which a card is drawn offline. */
internal const val OFFLINE_MISSES = 2

/**
 * The word a card draws, damped against a single missed sample.
 *
 * A tunnel hiccup — a slow DNS answer, a loaded machine answering late —
 * used to flip a healthy card to offline for one sample and straight back,
 * which reads as the machine dying and reviving every few seconds. The
 * last measured word stands until the misses pile up to [OFFLINE_MISSES] in
 * a row; a recovery resets the count at the next answer, so a machine that
 * really died is drawn down within a few samples and one that merely
 * blinked never leaves the green.
 */
/**
 * Whether an engine has ever answered, counting previous sessions.
 *
 * On a cold start nothing has been probed yet this session, so the card
 * word falls back to the catalog lease — which only the engine that was
 * active at the last catalog write carries as up. Every other engine
 * therefore drew offline on every app open until its first probe landed,
 * though it had answered all along. Persisted readings are that earlier
 * answer, kept on disk precisely so a reopened app does not start over;
 * a card with samples starts from them, and this session's misses still
 * take it down within [OFFLINE_MISSES] samples if it really has died.
 */
internal fun everProbedOk(probedThisSession: Boolean, persisted: EngineReadings?): Boolean =
    probedThisSession || persisted?.let { readings ->
        readings.cpu.isNotEmpty() || readings.ram.isNotEmpty() || readings.disk.isNotEmpty()
    } == true

internal fun cardOnline(
    live: Boolean?,
    everProbedOk: Boolean,
    misses: Int,
    leaseOnline: Boolean,
): Boolean = when {
    misses >= OFFLINE_MISSES -> false
    live == true -> true
    live == false -> everProbedOk
    else -> leaseOnline
}
