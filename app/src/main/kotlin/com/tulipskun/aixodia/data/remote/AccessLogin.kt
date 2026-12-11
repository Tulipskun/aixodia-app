package com.tulipskun.aixodia.data.remote

import com.tulipskun.aixodia.SettingsStore

/**
 * Supplies the engine credential for a request: the GitHub token this phone
 * signed in with.
 *
 * Every engine the account owns accepts that same token directly — it
 * verifies it against GitHub once and then accepts it like a session — so
 * there is no per-engine exchange and no second credential to store,
 * expire, or pick between. The blank case is the sign-in gate not having
 * been passed.
 */
class ClientToken {
    suspend fun get(settings: SettingsStore): String {
        val fixed = fixedValue
        if (fixed != null) return fixed
        val github = runCatching { settings.githubToken() }.getOrNull().orEmpty()
        require(github.isNotBlank()) { "Sign in to AIxodia to continue" }
        return github
    }

    fun reset() = Unit

    companion object {
        val shared: ClientToken = ClientToken()
        val passThrough: ClientToken = ClientToken()
        fun fixed(value: String): ClientToken = ClientToken().also { it.fixedValue = value }
    }

    private var fixedValue: String? = null
}
