package com.tulipskun.aixodia.data.remote

import com.tulipskun.aixodia.EngineCatalog
import com.tulipskun.aixodia.SettingsStore
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.launch

/**
 * The one question the transport asks before it dials: may this engine be
 * reached directly?
 *
 * Off by default, and off is not a degraded mode. Every channel already has a
 * WebSocket that carries it, and the direct path is an optimisation that only
 * pays on a network that lets a hole through. Turning it off is what a reader
 * wants when the engine is behind a carrier-grade NAT that never answers: the
 * dial then no longer sits out its timeout in front of a socket that works.
 *
 * The answer is per engine as well as per phone. Two machines rarely share a
 * network — the one on the desk next to the router punches through, the one at
 * the office does not — so a phone-wide setting alone forces a compromise on
 * the engine that disagrees. An engine with an exception of its own uses it;
 * every other engine follows the phone-wide switch, including engines the
 * reader has never opened.
 *
 * The values are kept here rather than read per dial because [RoomClient] dials
 * from a WebSocket thread with no suspending context; this class collects the
 * two flows once, at start-up, and the transport reads a field.
 */
class P2pPolicy(settings: SettingsStore, scope: CoroutineScope) {
    @Volatile
    private var direct: Boolean = false

    @Volatile
    private var overrides: Map<String, Boolean> = emptyMap()

    init {
        scope.launch { settings.p2pDirectFlow.collect { direct = it } }
        scope.launch { settings.p2pOverridesFlow.collect { overrides = it } }
    }

    /**
     * Whether [url] may be dialed directly. The engine is the id in the address's
     * path (see [EngineCatalog.engineIdOf]); an address that names no engine —
     * a bare host — has nothing to hold an exception against and follows the
     * phone-wide switch.
     */
    operator fun invoke(url: String): Boolean {
        val id = EngineCatalog.engineIdOf(url)
        if (id.isEmpty()) return direct
        return overrides[id] ?: direct
    }
}
