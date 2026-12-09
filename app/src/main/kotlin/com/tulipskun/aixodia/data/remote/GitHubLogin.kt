package com.tulipskun.aixodia.data.remote

import android.util.Log
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.withContext
import okhttp3.MediaType.Companion.toMediaType
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.RequestBody.Companion.toRequestBody
import org.json.JSONObject
import java.util.concurrent.TimeUnit

/**
 * Signing in with GitHub, and finding the engine that uses the same account.
 *
 * The app never types a password. It asks GitHub for a short code, the user
 * approves it in a browser, and the app receives a GitHub access token. That
 * token has two jobs:
 *
 * 1. Find the engine. Every engine publishes its LAN address into a repository
 *    variable, and the app reads the variable with the signed-in token. So the
 *    app and the engine meet through the account they share, without either
 *    one needing a public address.
 * 2. Sign in to it. The token is sent once to `/auth/token`; the engine asks
 *    GitHub who it belongs to, checks that login against its owner file, and
 *    answers with its own cookie value. The GitHub token is used for these two
 *    calls and kept encrypted only so the next launch does not ask again.
 */
object GitHubLogin {
    private const val DEVICE_CODE = "https://github.com/login/device/code"
    private const val DEVICE_TOKEN = "https://github.com/login/oauth/access_token"
    private const val USER = "https://api.github.com/user"

    /** The public OAuth App the app signs in with. */
    const val CLIENT_ID = com.tulipskun.aixodia.BuildConfig.GITHUB_CLIENT_ID

    /** Reading a repository variable needs this much and no more. */
    private const val SCOPE = "repo"

    private val client: OkHttpClient by lazy {
        OkHttpClient.Builder()
            .dns(ReachableDns)
            .connectTimeout(15, TimeUnit.SECONDS)
            .readTimeout(30, TimeUnit.SECONDS)
            .build()
    }
    private val jsonType = "application/json".toMediaType()

    /** The code to show the user and the page to open. */
    data class DeviceCode(
        val deviceCode: String,
        val userCode: String,
        val verificationUrl: String,
        val interval: Int,
        val expiresIn: Int,
    ) {
        /** The GitHub page with the code already filled in. */
        val openUrl: String
            get() = "$verificationUrl?user_code=" +
                java.net.URLEncoder.encode(userCode, "UTF-8")
    }

    /** Where the engine is and who owns it. */
    data class Rendezvous(
        val base: String,
        val engine: String,
        val pair: String,
        val expires: Long,
    ) {
        /** The one-time link the engine published, or empty when it expired. */
        fun pairLink(nowSeconds: Long = System.currentTimeMillis() / 1000): String =
            if (pair.isBlank() || expires <= nowSeconds) "" else base.trimEnd('/') + pair
    }

    /** A refusal worth showing, with GitHub's or the engine's own code. */
    class Refused(val code: String, message: String) : Exception(message)

    /** Asks GitHub for a device code. */
    suspend fun requestCode(): DeviceCode = withContext(Dispatchers.IO) {
        val request = Request.Builder()
            .url(DEVICE_CODE)
            .header("Accept", "application/json")
            .post(
                ("client_id=" + java.net.URLEncoder.encode(CLIENT_ID, "UTF-8") +
                    "&scope=" + SCOPE).toRequestBody("application/x-www-form-urlencoded".toMediaType()),
            )
            .build()
        val (status, text) = client.newCall(request).execute().use { it.code to it.body?.string().orEmpty() }
        if (status !in 200..299) throw Refused("HTTP_$status", "GitHub is unavailable")
        val json = JSONObject(text)
        DeviceCode(
            deviceCode = json.getString("device_code"),
            userCode = json.getString("user_code"),
            verificationUrl = json.optString("verification_uri", "https://github.com/login/device"),
            interval = json.optInt("interval", 5),
            expiresIn = json.optInt("expires_in", 900),
        )
    }

    /**
     * Polls GitHub until the user approves, then returns the access token.
     *
     * GitHub's waiting answers are `authorization_pending` and `slow_down`;
     * everything else is either the token (`access_token`) or a refusal worth
     * showing.
     */
    suspend fun awaitToken(code: DeviceCode, giveUpSeconds: Int = 180): String {
        var waited = 0
        var interval = code.interval.coerceAtLeast(5)
        while (waited < giveUpSeconds) {
            delay(interval * 1000L)
            waited += interval
            val answer = poll(code.deviceCode)
            when {
                answer.accessToken.isNotBlank() -> return answer.accessToken
                answer.error == "slow_down" -> interval += 5
                answer.error == "authorization_pending" -> Unit
                answer.error == "expired_token" -> throw Refused("EXPIRED", "The code expired. Start again.")
                answer.error == "access_denied" -> throw Refused("DENIED", "The sign-in was denied.")
                answer.error.isNotBlank() -> throw Refused(answer.error, answer.errorDescription)
            }
        }
        throw Refused("TIMEOUT", "Still waiting for approval. Tap Sign in again.")
    }

    private data class Poll(val accessToken: String, val error: String, val errorDescription: String)

    private suspend fun poll(deviceCode: String): Poll = withContext(Dispatchers.IO) {
        val request = Request.Builder()
            .url(DEVICE_TOKEN)
            .header("Accept", "application/json")
            .post(
                ("client_id=" + java.net.URLEncoder.encode(CLIENT_ID, "UTF-8") +
                    "&device_code=" + java.net.URLEncoder.encode(deviceCode, "UTF-8") +
                    "&grant_type=urn:ietf:params:oauth:grant-type:device_code")
                    .toRequestBody("application/x-www-form-urlencoded".toMediaType()),
            )
            .build()
        val text = try {
            client.newCall(request).execute().use { it.body?.string().orEmpty() }
        } catch (network: java.io.IOException) {
            // A poll can be asked again; a dip in the network is not an answer.
            return@withContext Poll("", "authorization_pending", "")
        }
        val json = runCatching { JSONObject(text) }.getOrNull()
            ?: return@withContext Poll("", "unreadable", "Could not read GitHub's answer")
        Poll(
            accessToken = json.optString("access_token"),
            error = json.optString("error"),
            errorDescription = json.optString("error_description"),
        )
    }

    /** The login a GitHub token belongs to. */
    suspend fun whoAmI(token: String, api: String = "https://api.github.com"): String? =
        withContext(Dispatchers.IO) {
        val request = Request.Builder().url("${api.trimEnd('/')}/user")
            .header("Accept", "application/vnd.github+json")
            .header("Authorization", "Bearer $token")
            .get().build()
        try {
            client.newCall(request).execute().use {
                if (!it.isSuccessful) return@withContext null
                JSONObject(it.body?.string().orEmpty()).optString("login").ifBlank { null }
            }
        } catch (_: Exception) {
            null
        }
    }

    /**
     * Reads the engine's published address from the rendezvous repository.
     *
     * Null means "no announcement": either the repository has no variable yet
     * (an engine that has never run `aixodia pair`), or the token cannot see
     * it. The caller treats both the same — the user can still type an address.
     */
    suspend fun rendezvous(
        token: String,
        repo: String,
        api: String = "https://api.github.com",
    ): Rendezvous? =
        withContext(Dispatchers.IO) {
            val request = Request.Builder()
                .url("${api.trimEnd('/')}/repos/$repo/actions/variables/AIXODIA_RENDEZVOUS")
                .header("Accept", "application/vnd.github+json")
                .header("Authorization", "Bearer $token")
                .get().build()
            try {
                client.newCall(request).execute().use { response ->
                    if (!response.isSuccessful) return@withContext null
                    val body = JSONObject(response.body?.string().orEmpty())
                    val value = JSONObject(body.optString("value"))
                    val base = value.optString("base").trim().trimEnd('/')
                    if (base.isBlank()) return@withContext null
                    Rendezvous(
                        base = base,
                        engine = value.optString("engine"),
                        pair = value.optString("pair"),
                        expires = value.optLong("expires", 0L),
                    )
                }
            } catch (e: Exception) {
                Log.w("GitHubLogin", "rendezvous read failed: ${e.message}")
                null
            }
        }

    /**
     * Trades a GitHub token for this engine's session value, by asking the
     * engine itself. The GitHub token is what proves the caller; the answer is
     * the cookie the app keeps.
     */
    suspend fun engineSession(base: String, githubToken: String): Pair<String, String> =
        withContext(Dispatchers.IO) {
            val origin = base.trim().trimEnd('/')
            if (!origin.startsWith("http://") && !origin.startsWith("https://")) {
                throw Refused("NO_ADDRESS", "This engine has no address yet")
            }
            val request = Request.Builder()
                .url("$origin/auth/token")
                .header("Accept", "application/json")
                .post(JSONObject().put("token", githubToken).toString().toRequestBody(jsonType))
                .build()
            val (status, text) = client.newCall(request).execute().use { it.code to it.body?.string().orEmpty() }
            val json = runCatching { JSONObject(text) }.getOrNull()
            if (status !in 200..299) {
                val code = json?.optString("error").orEmpty().ifBlank { "HTTP_$status" }
                val message = json?.optString("detail").orEmpty()
                    .ifBlank { json?.optString("error").orEmpty() }
                    .ifBlank { "This engine refused the sign-in" }
                throw Refused(code, message)
            }
            val session = json?.optString("token").orEmpty()
            val login = json?.optString("login").orEmpty()
            if (session.isBlank()) throw Refused("NO_SESSION", "This engine sent no session")
            login to session
        }

    /**
     * The repository an engine publishes into: `aixodia-pair` under the account
     * that is signed in.
     *
     * There is no fixed owner. Every engine and every phone belongs to whoever
     * signed in, and the rendezvous happens inside that account's own private
     * repository — so a second person who installs this never reads, or writes
     * to, the first person's announcement.
     */
    fun rendezvousRepo(login: String): String = "${login.trim()}/aixodia-pair"

    /**
     * Finds the engine: asks who this token belongs to, then reads that
     * account's rendezvous. The login comes from GitHub, not from the phone, so
     * the address cannot be pointed at another person's repository.
     */
    suspend fun findEngine(token: String): Rendezvous {
        val login = whoAmI(token)?.trim().orEmpty()
        if (login.isBlank()) {
            throw Refused("NO_ACCOUNT", "GitHub did not say who this token belongs to")
        }
        return rendezvous(token, rendezvousRepo(login))
            ?: throw Refused(
                "NO_ENGINE",
                "No engine is published for $login yet. On the machine that runs " +
                    "it, run 'aixodia start', then try again.",
            )
    }
}
