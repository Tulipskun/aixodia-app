package com.tulipskun.aixodia.update

import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.content.pm.PackageInstaller
import android.os.Build
import com.tulipskun.aixodia.BuildConfig
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import okhttp3.OkHttpClient
import okhttp3.Request
import org.json.JSONObject
import java.io.File

/**
 * In-app updater: checks the latest AIxodia GitHub Release,
 * downloads the APK and fires an install intent. Install goes OVER the
 * existing install (same applicationId + same stable signature +
 * higher versionCode), so Room history and settings survive —
 * never uninstalls, never clears data.
 *
 * The repo is public, so no Authorization header is sent at all. The
 * GitHub OAuth credential is used only for the Engine sign-in exchange and
 * is never attached to public GitHub release requests.
 */
object UpdateManager {
    const val REPO = "Tulipskun/aixodia-app"
    private const val VERSION_ASSET = "AIxodia-version.json"
    private val client = OkHttpClient.Builder().dns(com.tulipskun.aixodia.data.remote.ReachableDns).build()

    data class Update(
        val tag: String,
        val apkUrl: String,
        val size: Long = 0,
        val versionName: String = "",
    ) {
        /** What the update row calls this build: the version name when known. */
        val label: String get() = versionName.ifBlank { tag }
    }

    /**
     * What a check found.
     *
     * Three answers, not two. A check that could not be made — GitHub
     * rate-limiting this address, no network, a release whose asset is still
     * uploading — must not be reported as "up to date", because that is a
     * statement about the published build and this one is only a statement
     * about the asking.
     */
    sealed interface Check {
        /** A newer build is published. */
        data class Needed(val update: Update) : Check

        /** The published build is not newer than this one. */
        data object Fresh : Check

        /** The question could not be asked, or the answer could not be read. */
        data class Failed(val reason: String) : Check
    }

    /**
     * Returns an Update when the published build is newer than this one.
     *
     * The release tag is the rolling `latest`, so it carries no version. The
     * release script publishes [VERSION_ASSET] beside the APK; its versionCode
     * is the same value burned into the APK, which makes the comparison exact.
     * A latest release without that asset is incomplete, not an update.
     */
    suspend fun check(): Check = withContext(Dispatchers.IO) {
        val release = runCatching {
            getJson("https://api.github.com/repos/$REPO/releases/latest")
        }.getOrElse { return@withContext Check.Failed(it.message ?: "no answer from GitHub") }
        val tag = release.optString("tag_name").trim()
        if (tag.isEmpty()) return@withContext Check.Failed("the release has no tag")
        val assets = release.optJSONArray("assets")
            ?: return@withContext Check.Failed("the release has no assets")

        var apkUrl = ""
        var apkSize = 0L
        var metadataUrl = ""
        for (i in 0 until assets.length()) {
            val a = assets.getJSONObject(i)
            val name = a.optString("name")
            when {
                name == VERSION_ASSET -> metadataUrl = a.optString("browser_download_url")
                name.endsWith(".apk") -> {
                    apkUrl = a.optString("browser_download_url")
                    apkSize = a.optLong("size")
                }
            }
        }
        if (apkUrl.isEmpty() || metadataUrl.isEmpty()) {
            return@withContext Check.Failed("the release is missing its APK or version file")
        }

        val meta = runCatching { getJson(metadataUrl) }.getOrElse {
            return@withContext Check.Failed(it.message ?: "the version file could not be read")
        }
        val remoteCode = meta.optLong("versionCode", -1L)
        if (!rollingNeedsUpdate(remoteCode, BuildConfig.VERSION_CODE)) {
            return@withContext Check.Fresh
        }
        Check.Needed(
            Update(
                tag = tag,
                apkUrl = apkUrl,
                size = apkSize,
                versionName = meta.optString("versionName").trim(),
            ),
        )
    }

    /**
     * One JSON document, or an error that says why there is not one.
     *
     * It throws rather than answering null, because a caller that cannot tell
     * "nothing" from "nothing said" reports the wrong thing to the person
     * waiting — which is how a rate-limited check came out as "up to date".
     */
    private fun getJson(url: String): JSONObject {
        val req = Request.Builder()
            .url(url)
            .header("Accept", "application/vnd.github+json")
            .get().build()
        client.newCall(req).execute().use { r ->
            if (!r.isSuccessful) throw IllegalStateException("GitHub said HTTP ${r.code}")
            val body = r.body?.string() ?: throw IllegalStateException("GitHub said nothing")
            return JSONObject(body)
        }
    }

    /**
     * What the update row says next, and the build to install if there is one.
     *
     * One place for the wording, so the two screens that offer an update cannot
     * drift — and so a check that failed is never dressed up as "up to date".
     */
    internal fun announce(check: Check): Pair<String, Update?> = when (check) {
        is Check.Needed -> "Found ${check.update.label}, downloading…" to check.update
        Check.Fresh -> "Up to date (v${BuildConfig.VERSION_NAME})" to null
        is Check.Failed -> "Could not check: ${check.reason}" to null
    }

    /** Downloads the APK to private storage and returns the file. */
    suspend fun download(ctx: Context, update: Update, onProgress: (Int) -> Unit = {}): File =
        withContext(Dispatchers.IO) {
            val dir = File(ctx.filesDir, "updates").apply { mkdirs() }
            val out = File(dir, "AIxodia-${update.tag}.apk")
            val req = Request.Builder()
                .url(update.apkUrl)
                .header("Accept", "application/octet-stream")
                .get().build()
            client.newCall(req).execute().use { r ->
                if (!r.isSuccessful) throw IllegalStateException("download failed: HTTP ${r.code}")
                val body = r.body!!
                val total = body.contentLength()
                body.byteStream().use { input ->
                    out.outputStream().use { output ->
                        val buf = ByteArray(64 * 1024)
                        var done = 0L
                        while (true) {
                            val n = input.read(buf)
                            if (n < 0) break
                            output.write(buf, 0, n)
                            done += n
                            if (total > 0) onProgress(((done * 100) / total).toInt())
                        }
                    }
                }
            }
            out
        }

    /** Fires the package installer for [apk]. Update installs over existing data. */
    fun install(ctx: Context, apk: File) {
        val installer = ctx.packageManager.packageInstaller
        val params = PackageInstaller.SessionParams(PackageInstaller.SessionParams.MODE_FULL_INSTALL).apply {
            setAppPackageName(ctx.packageName)
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                setRequireUserAction(PackageInstaller.SessionParams.USER_ACTION_NOT_REQUIRED)
            }
        }
        val sessionId = installer.createSession(params)
        try {
            installer.openSession(sessionId).use { session ->
                session.openWrite("base.apk", 0, apk.length()).use { out ->
                    apk.inputStream().use { input -> input.copyTo(out) }
                    session.fsync(out)
                }
                val flags = PendingIntent.FLAG_UPDATE_CURRENT or
                    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) PendingIntent.FLAG_MUTABLE else 0
                val pending = PendingIntent.getBroadcast(
                    ctx,
                    sessionId,
                    Intent(ctx, UpdateInstallReceiver::class.java),
                    flags,
                )
                session.commit(pending.intentSender)
            }
        } catch (e: Exception) {
            installer.abandonSession(sessionId)
            throw e
        }
    }

    /** A rolling release is newer only when its metadata versionCode is higher. */
    internal fun rollingNeedsUpdate(remoteCode: Long, currentCode: Int): Boolean =
        remoteCode > 0 && remoteCode > currentCode.toLong()

    /**
     * An update is offered whenever the app is running.
     *
     * This used to require a signed-in user, on the reasoning that replacing the
     * APK is a privileged action. Sign-in now happens in Cloudflare Access in
     * front of the engine, not inside the app, so gating the updater on it would
     * block updates for an app that is working perfectly well. The update itself
     * is a signed release fetched from the public repository.
     */
    internal fun canUpdate(signedIn: Boolean): Boolean = true
}
