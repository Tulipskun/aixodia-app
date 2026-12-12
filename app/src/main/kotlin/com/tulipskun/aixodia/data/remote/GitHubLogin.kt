package com.tulipskun.aixodia.data.remote

import java.io.IOException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull
import okhttp3.HttpUrl.Companion.toHttpUrlOrNull
import okhttp3.MediaType.Companion.toMediaType
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.RequestBody.Companion.toRequestBody
import org.json.JSONArray
import org.json.JSONObject
import java.util.concurrent.TimeUnit

/**
 * Signing in with GitHub, and finding the engine that uses the same account.
 *
 * The app never types a password. It asks GitHub for a short code, the user
 * approves it in a browser, and the app receives a GitHub access token. That
 * token is kept so the app can find the engine again when its address changes:
 *
 * 1. Find the engine. Every engine publishes its LAN address into a repository
 *    variable, and the app reads the variable with the signed-in token. So the
 *    app and the engine meet through the account they share, without either
 *    one needing a public address.
 * 2. Sign in to it. The token is sent once to `/auth/token`; the engine asks
 *    GitHub who it belongs to, checks that login against its owner file, and
 *    answers with a session token and its expiry.
 */
object GitHubLogin {
    private const val DEVICE_CODE = "https://github.com/login/device/code"
    private const val DEVICE_TOKEN = "https://github.com/login/oauth/access_token"
    private const val API = "https://api.github.com"

    /** The public OAuth App the app signs in with. */
    const val CLIENT_ID = com.tulipskun.aixodia.BuildConfig.GITHUB_CLIENT_ID

    /**
     * The classic `repo` scope, deliberately. Expiring tokens are
     * already enabled on this app (its tokens die after eight hours,
     * which is how the refresh token below gets issued at all), and a
     * sign-in requesting `offline_access` instead came back unable to
     * read the rendezvous variable: GitHub answered 404 on that
     * endpoint, whose documentation requires the `repo` scope for
     * tokens of this kind or the fine-grained Variables (read)
     * permission this registration does not hold. Keep `repo` so the
     * announcement stays readable, and keep the refresh token the
     * response already carries so the eight-hour expiry renews itself.
     */
    private const val SCOPE = "repo"

    private val client: OkHttpClient by lazy {
        OkHttpClient.Builder()
            .dns(ReachableDns)
            .connectTimeout(15, TimeUnit.SECONDS)
            .readTimeout(30, TimeUnit.SECONDS)
            .callTimeout(30, TimeUnit.SECONDS)
            .build()
    }

    /** The code to show the user and the page to open. */
    data class DeviceCode(
        val deviceCode: String,
        val userCode: String,
        val verificationUrl: String,
        val interval: Int,
        val expiresIn: Int,
    )

    /** Where the engine is, and the name the machine calls itself. The app dials
     * it and proves itself; it never needs the one-time pairing link, because the
     * exchange is the door for a client that holds a GitHub token. */
    data class Rendezvous(val base: String, val engine: String = "")

    /**
     * One announcement read whole: every engine's address, and the one
     * session token the account's engines share. The token is what the
     * app presents to an engine — never the GitHub token, which only
     * ever talks to GitHub (to read this announcement, and to renew
     * itself). Blank until an updated engine has published one.
     */
    data class Published(
        val engines: List<Rendezvous>,
        val sessionToken: String = "",
        val httpStatus: Int = 0,
        val variablePresent: Boolean = false,
    )

    /** A refusal worth showing, with GitHub's or the engine's own code. */
    class Refused(val code: String, message: String) : Exception(message) {
        val githubTokenRejected: Boolean get() = code == "GITHUB_TOKEN_REJECTED"
    }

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
        val json = runCatching { JSONObject(text) }.getOrNull()
        val error = json?.optString("error").orEmpty()
        if (error.isNotBlank()) {
            throw Refused(error, json?.optString("error_description").orEmpty().ifBlank { error })
        }
        if (status !in 200..299) throw Refused("HTTP_$status", "GitHub could not issue a code (HTTP $status).")
        val deviceCode = json?.optString("device_code").orEmpty()
        val userCode = json?.optString("user_code").orEmpty()
        val verificationUrl = json?.optString("verification_uri").orEmpty()
        val expiresIn = json?.optInt("expires_in") ?: 0
        if (deviceCode.isBlank() || userCode.isBlank() || verificationUrl.isBlank() || expiresIn <= 0) {
            throw Refused("NO_CODE", "GitHub did not return a usable sign-in code.")
        }
        DeviceCode(
            deviceCode = deviceCode,
            userCode = userCode,
            verificationUrl = verificationUrl,
            interval = json?.optInt("interval", 5) ?: 5,
            expiresIn = expiresIn,
        )
    }

    /**
     * What a successful authorization (or a refresh) hands back: the
     * access token, the refresh token that replaces it when it expires
     * after eight hours, and how long the access token lives. The
     * refresh fields are blank/zero only for a token that never expires.
     */
    data class Grant(
        val accessToken: String,
        val refreshToken: String = "",
        val expiresInSeconds: Int = 0,
    )

    /**
     * Polls GitHub until the user approves, then returns the grant.
     *
     * GitHub's waiting answers are `authorization_pending` and `slow_down`;
     * everything else is either the token (`access_token`) or a refusal worth
     * showing.
     */
    suspend fun awaitToken(code: DeviceCode): Grant =
        withTimeoutOrNull(code.expiresIn * 1000L) {
            var interval = code.interval.coerceAtLeast(5).toLong()
            var answer: Poll
            do {
                delay(interval * 1000L)
                answer = poll(code.deviceCode)
                if (answer.accessToken.isBlank()) {
                    when (answer.error) {
                        "slow_down" -> interval += 5
                        "authorization_pending" -> Unit
                        "expired_token" -> return@withTimeoutOrNull null
                        "access_denied" -> throw Refused("DENIED", "GitHub sign-in was denied.")
                        else -> throw Refused(
                            answer.error,
                            answer.errorDescription.ifBlank { "Could not read GitHub's answer." },
                        )
                    }
                }
            } while (answer.accessToken.isBlank())
            Grant(answer.accessToken, answer.refreshToken, answer.expiresIn)
        } ?: throw Refused("EXPIRED", "The GitHub code expired. Sign in again to get a new one.")

    /**
     * Exchanges a refresh token for a fresh grant at the same token
     * endpoint the device flow polls. GitHub rotates the refresh token
     * on every exchange, so the grant carries the replacement (and
     * falls back to the presented one only if the answer omits it).
     * Null when the exchange is refused or cannot be asked — the caller
     * keeps whatever it already holds and surfaces the expiry instead
     * of pretending a renewal happened.
     */
    suspend fun refreshToken(
        refreshToken: String,
        tokenEndpoint: String = DEVICE_TOKEN,
    ): Grant? = withContext(Dispatchers.IO) {
        if (refreshToken.isBlank()) return@withContext null
        try {
            val body = "client_id=" + java.net.URLEncoder.encode(CLIENT_ID, "UTF-8") +
                "&grant_type=refresh_token" +
                "&refresh_token=" + java.net.URLEncoder.encode(refreshToken, "UTF-8")
            val request = Request.Builder()
                .url(tokenEndpoint)
                .header("Accept", "application/json")
                .post(body.toRequestBody("application/x-www-form-urlencoded".toMediaType()))
                .build()
            client.newCall(request).execute().use { response ->
                val json = runCatching { JSONObject(response.body?.string().orEmpty()) }.getOrNull()
                    ?: return@withContext null
                val access = json.optString("access_token")
                if (access.isBlank()) return@withContext null
                Grant(
                    accessToken = access,
                    refreshToken = json.optString("refresh_token").ifBlank { refreshToken },
                    expiresInSeconds = json.optInt("expires_in"),
                )
            }
        } catch (cancelled: kotlinx.coroutines.CancellationException) {
            throw cancelled
        } catch (e: Exception) {
            null
        }
    }

    private data class Poll(
        val accessToken: String,
        val error: String,
        val errorDescription: String,
        val refreshToken: String = "",
        val expiresIn: Int = 0,
    )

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
        } catch (_: IOException) {
            // A poll can be asked again; a dip in the network is not an answer.
            return@withContext Poll("", "authorization_pending", "")
        }
        val json = runCatching { JSONObject(text) }.getOrNull()
            ?: return@withContext Poll("", "unreadable", "Could not read GitHub's answer")
        Poll(
            accessToken = json.optString("access_token"),
            error = json.optString("error"),
            errorDescription = json.optString("error_description"),
            refreshToken = json.optString("refresh_token"),
            expiresIn = json.optInt("expires_in"),
        )
    }

    /** The login a GitHub token belongs to. */
    private suspend fun whoAmI(token: String, api: String): String =
        withContext(Dispatchers.IO) {
        val request = Request.Builder().url("${api.trimEnd('/')}/user")
            .header("Accept", "application/vnd.github+json")
            .header("Authorization", "Bearer $token")
            .get().build()
            client.newCall(request).execute().use { response ->
                checkGitHub(response.code)
                val body = runCatching { JSONObject(response.body?.string().orEmpty()) }.getOrNull()
                val login = (body?.opt("login") as? String).orEmpty().trim()
                login.ifBlank { throw Refused("NO_ACCOUNT", "GitHub did not identify the signed-in account.") }
            }
        }

    /**
     * Reads every engine's published address. A 404 means GitHub has no
     * announcement visible to this account. The value is one list holding
     * each machine's own entry, so several engines under one account all
     * appear; a value in the legacy single-pointer shape still parses as a
     * one-engine list while older engines finish upgrading.
     */
    suspend fun rendezvous(
        token: String,
        repo: String,
        api: String = API,
    ): List<Rendezvous> = announcement(token, repo, api).engines

    /** The whole announcement: engine addresses plus the shared session token. */
    suspend fun announcement(
        token: String,
        repo: String,
        api: String = API,
    ): Published =
        withContext(Dispatchers.IO) {
            val request = Request.Builder()
                .url("${api.trimEnd('/')}/repos/$repo/actions/variables/AIXODIA_RENDEZVOUS")
                .header("Accept", "application/vnd.github+json")
                .header("Authorization", "Bearer $token")
                .get().build()
            client.newCall(request).execute().use { response ->
                if (response.code == 404) {
                    return@withContext Published(emptyList(), httpStatus = response.code)
                }
                checkGitHub(response.code)
                val pointer = runCatching {
                    val body = JSONObject(response.body?.string().orEmpty())
                    JSONObject(body.getString("value"))
                }.getOrNull() ?: return@withContext Published(emptyList(), httpStatus = response.code)
                val sessionToken = pointer.optString("session_token").trim()
                val entries = pointer.optJSONArray("engines")
                val engines = if (entries != null) {
                    (0 until entries.length()).mapNotNull { index ->
                        val item = entries.optJSONObject(index) ?: return@mapNotNull null
                        val base = (item.opt("base") as? String)?.let(::engineBase) ?: return@mapNotNull null
                        Rendezvous(base, (item.opt("engine") as? String).orEmpty().trim())
                    }
                } else {
                    val base = (pointer.opt("base") as? String)?.let(::engineBase)
                        ?: return@withContext Published(
                            emptyList(),
                            sessionToken,
                            httpStatus = response.code,
                            variablePresent = true,
                        )
                    listOf(Rendezvous(base, (pointer.opt("engine") as? String).orEmpty().trim()))
                }
                Published(
                    engines,
                    sessionToken,
                    httpStatus = response.code,
                    variablePresent = true,
                )
            }
        }

    private fun checkGitHub(status: Int) {
        if (status == 401) throw Refused("GITHUB_TOKEN_REJECTED", "GitHub sign-in has expired. Sign in again.")
        if (status !in 200..299) throw Refused("HTTP_$status", "GitHub could not read the account or repo (HTTP $status).")
    }

    private fun engineBase(raw: String): String? {
        val url = raw.trim().toHttpUrlOrNull() ?: return null
        if (url.query != null || url.fragment != null || url.username.isNotEmpty() || url.password.isNotEmpty()) {
            return null
        }
        return url.toString().trimEnd('/')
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
     * Finds the engines: asks who this token belongs to, then reads that
     * account's rendezvous. The login comes from GitHub, not from the phone, so
     * the address cannot be pointed at another person's repository.
     */
    /**
     * The announcement for this token's account without the NO_ENGINE
     * refusal: discovery reports an empty read itself (with the HTTP
     * status that produced it) instead of having the failure thrown
     * past the point where it could be shown.
     */
    suspend fun announcementForToken(token: String, api: String = API): Published {
        val login = whoAmI(token, api)
        return announcement(token, rendezvousRepo(login), api)
    }

    suspend fun findEngines(token: String, api: String = API): Published {
        val login = whoAmI(token, api)
        val published = announcement(token, rendezvousRepo(login), api)
        if (published.engines.isEmpty()) {
            throw Refused(
                "NO_ENGINE",
                "No engine is published for $login yet. On the machine that runs " +
                    "it, run 'aixodia start', then try again.",
            )
        }
        return published
    }

    /**
     * Takes one engine's entry out of the published rendezvous, keeping
     * every other engine's entry exactly as read.
     *
     * Deleting an engine on the phone used to forget it only locally, so a
     * machine that is gone for good (destroyed, recreated under a new
     * instance id) stayed in the variable forever: its own publish is a
     * read-modify-write that keeps everyone else's entries, and nobody
     * remained to remove it. A machine that is still running simply
     * publishes itself again at its next start or address change; the
     * local forget on the phone that deleted it still applies either way.
     *
     * True when the entry is gone afterwards — including when it already
     * was. A refusal or a network failure is thrown to the caller, which
     * must not report the engine deleted unless this succeeded.
     */
    suspend fun unpublishEngine(token: String, base: String, api: String = API): Boolean =
        withContext(Dispatchers.IO) {
            val target = engineBase(base) ?: return@withContext false
            val repo = rendezvousRepo(whoAmI(token, api))
            val current = announcement(token, repo, api)
            val remaining = current.engines.filter { it.base != target }.sortedBy { it.engine }
            if (remaining.size == current.engines.size) return@withContext true
            val array = JSONArray()
            for (entry in remaining) {
                array.put(JSONObject().put("base", entry.base).put("engine", entry.engine))
            }
            val value = JSONObject().put("engines", array)
            // The shared credential is the fleet's, not this entry's:
            // deleting one engine must not take it away from the rest.
            if (current.sessionToken.isNotBlank()) {
                value.put("session_token", current.sessionToken)
            }
            val request = Request.Builder()
                .url("${api.trimEnd('/')}/repos/$repo/actions/variables/AIXODIA_RENDEZVOUS")
                .header("Accept", "application/vnd.github+json")
                .header("Authorization", "Bearer $token")
                .patch(JSONObject().put("value", value.toString()).toString().toRequestBody("application/json".toMediaType()))
                .build()
            client.newCall(request).execute().use { response ->
                if (response.code !in 200..299) {
                    throw Refused(
                        "HTTP_${response.code}",
                        "GitHub could not forget that engine (HTTP ${response.code}).",
                    )
                }
                true
            }
        }
}
