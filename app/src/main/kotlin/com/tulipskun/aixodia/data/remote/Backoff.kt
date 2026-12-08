package com.tulipskun.aixodia.data.remote

import kotlin.math.roundToLong

/**
 * A retry wait spread by up to ±20%, from [draw] in `0..1` — 0 the short end,
 * 0.5 the wait itself, 1 the long end.
 *
 * Every phone that lost the same tunnel runs the same curve, so a backoff
 * alone has the whole room redial on the same second: whoever comes back is
 * met by everyone at once, and the next drop is synchronised again. The
 * spread is only ever on the wait, never on the curve itself, so it cannot
 * compound into the growth. A draw is handed in rather than taken here
 * because a test has to be able to name both ends of the range.
 */
internal fun jitteredBackoff(millis: Long, draw: Double): Long {
    val spread = 1.0 + 0.2 * (draw * 2.0 - 1.0)
    return (millis * spread).roundToLong().coerceAtLeast(1L)
}
