package com.tulipskun.aixodia.data.remote

import com.tulipskun.aixodia.SettingsStore

/**
 * Supplies the engine credential for a request: the shared session token
 * the account's engines publish in the rendezvous announcement.
 *
 * That token — not the phone's GitHub token — is what an engine accepts,
 * so the GitHub credential never leaves the phone toward a machine, and
 * its eight-hour expiry can no longer lock the phone out of its own
 * engines. The blank case is an announcement that has not carried a
 * token yet (engines not yet updated), and the sign-in gate not having
 * been passed.
 */
class ClientToken {
    suspend fun get(settings: SettingsStore): String {
        val fixed = fixedValue
        if (fixed != null) return fixed
        val session = runCatching { settings.sessionToken() }.getOrNull().orEmpty()
        require(session.isNotBlank()) { "Sign in to AIxodia to continue" }
        return session
    }

    fun reset() = Unit

    companion object {
        val shared: ClientToken = ClientToken()
        val passThrough: ClientToken = ClientToken()
        fun fixed(value: String): ClientToken = ClientToken().also { it.fixedValue = value }
    }

    private var fixedValue: String? = null
}
