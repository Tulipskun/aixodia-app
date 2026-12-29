package com.tulipskun.aixodia.local

import android.content.Context
import android.net.ConnectivityManager
import android.system.Os
import java.io.BufferedInputStream
import java.io.File
import java.io.IOException
import java.io.InputStream
import java.net.HttpURLConnection
import java.net.URL
import java.nio.file.Files
import java.nio.file.LinkOption
import java.nio.file.attribute.FileTime
import java.time.Instant
import java.security.SecureRandom
import java.util.TimeZone
import java.util.concurrent.CancellationException
import java.util.zip.GZIPInputStream

/**
 * Downloads (or reads the bundled asset) and extracts the Debian
 * rootfs tarball, preserving what the tarball contract carries:
 * exact permission modes including setuid/setgid/sticky bits
 * (1777 /tmp, 700 /root, 600 /etc/shadow), mtimes (apt decides
 * pkgcache validity by mtime; the tarball orders lists -> dpkg
 * status -> pkgcache last and extraction must not flatten that),
 * symlinks and hardlinks, and ustar prefix / GNU longname / pax
 * path forms. Directory modes and mtimes are applied in a deferred
 * deepest-first pass after all children are extracted, so a
 * read-only directory in the tar cannot block its own contents.
 *
 * Extraction goes to a staging sibling directory and is swapped
 * into place only on success, so a failed or cancelled install
 * never leaves a half-extracted rootfs that [LocalRuntime.isInstalled]
 * would mistake for a finished one.
 *
 * After extraction, per-device identity is injected: a generated
 * machine-id when the baked one is "uninitialized", resolv.conf
 * from the device's current DNS servers when obtainable (the baked
 * public-DNS fallback is kept otherwise), and the device timezone.
 * Hostname stays the baked "aixodia"; changing it is a settings-UI
 * decision, not an installer one. DNS/timezone can go stale after
 * install (network or zone changes); [refreshIdentity] exists so a
 * future caller can re-run injection at local-terminal start.
 */
object RootfsInstaller {
    const val ASSET_NAME_TGZ = "debian13-arm64.tgz"
    const val ASSET_NAME = "debian13-arm64.tar.gz"
    const val ASSET_NAME_TAR = "debian13-arm64.tar"
    const val DEFAULT_DOWNLOAD_URL = "https://github.com/Tulipskun/aixodia-app/releases/download/rootfs-debian13/debian13-arm64.tgz"

    /**
     * Rootfs generation. Version 1 was the pre-packaging tarball
     * (debootstrap tree, no passwd/_apt, empty dpkg status) that
     * early installs extracted with the old tar reader, which
     * could create garbage-named files at the root. Those installs
     * satisfy [LocalRuntime.isInstalled] forever, so without a
     * generation check the packaged rootfs never replaces them
     * and the garbage listing persists across app updates.
     * The marker lives beside the rootfs, not inside it, so the
     * guest never sees it in `ls /`.
     */
    const val ROOTFS_VERSION = 2

    internal fun versionMarker(dest: File): File =
        File(dest.absoluteFile.parentFile, dest.name + ".version")

    internal fun installedVersion(dest: File): Int =
        runCatching { versionMarker(dest).readText().trim().toInt() }.getOrDefault(1)

    /** True when an installed rootfs predates the packaged generation. */
    fun needsMigration(context: Context): Boolean {
        val dest = LocalRuntime.rootfsDir(context)
        return LocalRuntime.isInstalled(context) && installedVersion(dest) < ROOTFS_VERSION
    }

    private fun openBundledAsset(context: Context): Pair<String, InputStream>? {
        for (name in listOf(ASSET_NAME_TGZ, ASSET_NAME, ASSET_NAME_TAR)) {
            val stream = runCatching { context.assets.open(name) }.getOrNull()
            if (stream != null) return name to stream
        }
        return null
    }

    fun hasBundledAsset(context: Context): Boolean =
        openBundledAsset(context)?.let { (_, stream) ->
            runCatching { stream.close() }
            true
        } ?: false

    fun extractFromAssets(
        context: Context,
        isCancelled: () -> Boolean = { false },
        onProgress: (String) -> Unit,
    ): Result<Int> = runCatching {
        val dest = LocalRuntime.rootfsDir(context)
        val (name, raw) = openBundledAsset(context)
            ?: error("Bundled rootfs asset not found ($ASSET_NAME_TGZ, $ASSET_NAME or $ASSET_NAME_TAR)")
        val count = installAtomically(dest, isCancelled) { staging ->
            raw.use {
                val buffered = BufferedInputStream(it, 64 * 1024)
                val input = if (name.endsWith(".gz") || name.endsWith(".tgz")) {
                    GZIPInputStream(buffered)
                } else {
                    buffered
                }
                val extracted = input.use { stream ->
                    extractTar(stream, staging, onProgress, isCancelled = isCancelled)
                }
                injectIdentity(context, staging, onProgress)
                extracted
            }
        }
        onProgress("Extracted $count entries.")
        count
    }

    fun downloadAndExtract(
        context: Context,
        url: String = DEFAULT_DOWNLOAD_URL,
        isCancelled: () -> Boolean = { false },
        onProgress: (String) -> Unit,
    ): Result<Int> = runCatching {
        val tempFile = File.createTempFile("debian13-rootfs-", ".tgz", context.cacheDir)
        try {
            onProgress("Downloading rootfs from $url...")
            val conn = (URL(url).openConnection() as HttpURLConnection).apply {
                instanceFollowRedirects = true
                connectTimeout = 30_000
                readTimeout = 60_000
                requestMethod = "GET"
            }
            try {
                conn.connect()
                val code = conn.responseCode
                if (code !in 200..299) error("HTTP $code while downloading rootfs")
                val total = conn.contentLengthLong
                var downloaded = 0L
                var lastPct = -1
                conn.inputStream.use { input ->
                    tempFile.outputStream().use { output ->
                        val buf = ByteArray(64 * 1024)
                        while (true) {
                            if (isCancelled()) throw CancellationException("rootfs download cancelled")
                            val n = input.read(buf)
                            if (n == -1) break
                            if (n == 0) continue
                            output.write(buf, 0, n)
                            downloaded += n
                            if (total > 0) {
                                val pct = ((downloaded * 100L) / total).toInt().coerceIn(0, 100)
                                if (pct != lastPct && (pct % 5 == 0 || pct == 100)) {
                                    lastPct = pct
                                    onProgress("Downloading rootfs: $pct% (${downloaded / (1024 * 1024)}/${total / (1024 * 1024)} MiB)")
                                }
                            }
                        }
                    }
                }
                if (total > 0 && downloaded != total) {
                    error("rootfs download truncated: $downloaded of $total bytes")
                }
            } finally {
                conn.disconnect()
            }
            onProgress("Extracting rootfs...")
            val dest = LocalRuntime.rootfsDir(context)
            val count = installAtomically(dest, isCancelled) { staging ->
                val extracted = tempFile.inputStream().buffered().use { raw ->
                    GZIPInputStream(raw).use { gz ->
                        extractTar(gz, staging, onProgress, isCancelled = isCancelled)
                    }
                }
                injectIdentity(context, staging, onProgress)
                extracted
            }
            onProgress("Extracted $count entries.")
            count
        } finally {
            tempFile.delete()
        }
    }

    /**
     * Re-run per-device identity injection against the installed
     * rootfs (DNS servers and timezone change after install).
     * Machine-id is only generated when still uninitialized, so
     * this never rotates an established identity.
     */
    fun refreshIdentity(context: Context, onProgress: (String) -> Unit = {}): Result<Unit> =
        runCatching {
            val dest = LocalRuntime.rootfsDir(context)
            check(LocalRuntime.isInstalled(context)) { "rootfs is not installed" }
            injectIdentity(context, dest, onProgress)
        }

    // --- atomic install -------------------------------------------------

    /**
     * Extract into `<dest>.installing`, then swap it into [dest],
     * keeping the previous tree as `<dest>.old` until the swap has
     * succeeded. On any failure the staging tree is removed and the
     * previous rootfs (if any) is left untouched.
     */
    internal fun installAtomically(
        dest: File,
        isCancelled: () -> Boolean = { false },
        extract: (staging: File) -> Int,
    ): Int {
        val parent = dest.absoluteFile.parentFile
            ?: error("rootfs destination has no parent: $dest")
        parent.mkdirs()
        val staging = File(parent, dest.name + ".installing")
        val backup = File(parent, dest.name + ".old")
        deleteTree(staging)
        staging.mkdirs()
        try {
            val count = extract(staging)
            if (isCancelled()) throw CancellationException("rootfs install cancelled")
            deleteTree(backup)
            var movedOld = false
            if (dest.exists()) {
                if (!dest.renameTo(backup)) error("could not move existing rootfs aside: $dest")
                movedOld = true
            }
            if (!staging.renameTo(dest)) {
                if (movedOld) backup.renameTo(dest)
                error("could not move extracted rootfs into place: $dest")
            }
            if (movedOld) {
                // Migration/reinstall: keep the user's own files.
                // Only root/ and home/ carry over — everything else
                // is the old generation being replaced, garbage
                // names included.
                for (name in listOf("root", "home")) {
                    val src = File(backup, name)
                    if (src.isDirectory && !Files.isSymbolicLink(src.toPath())) {
                        copyTreePreserving(src, File(dest, name))
                    }
                }
            }
            versionMarker(dest).writeText(ROOTFS_VERSION.toString())
            deleteTree(backup)
            return count
        } catch (t: Throwable) {
            deleteTree(staging)
            throw t
        }
    }

    /** Copy [src] over [dst] without following symlinks. */
    internal fun copyTreePreserving(src: File, dst: File) {
        if (Files.isSymbolicLink(src.toPath())) {
            dst.parentFile?.mkdirs()
            if (dst.exists() || Files.isSymbolicLink(dst.toPath())) deleteTree(dst)
            Files.createSymbolicLink(dst.toPath(), Files.readSymbolicLink(src.toPath()))
            return
        }
        if (src.isDirectory) {
            dst.mkdirs()
            src.listFiles()?.forEach { copyTreePreserving(it, File(dst, it.name)) }
            return
        }
        dst.parentFile?.mkdirs()
        src.inputStream().use { input ->
            dst.outputStream().use { output -> input.copyTo(output) }
        }
        runCatching { Os.chmod(dst.absolutePath, 0b110_100_100) }
    }

    /** Recursive delete that never follows symlinks. */
    internal fun deleteTree(file: File) {
        if (!file.exists() && !Files.isSymbolicLink(file.toPath())) return
        if (file.isDirectory && !Files.isSymbolicLink(file.toPath())) {
            file.listFiles()?.forEach { deleteTree(it) }
        }
        file.delete()
    }

    // --- per-device identity ---------------------------------------------

    private fun injectIdentity(context: Context, dest: File, onProgress: (String) -> Unit) {
        runCatching { injectMachineId(dest) }
            .onFailure { onProgress("Warning: machine-id not generated: ${it.message}") }
        runCatching { injectResolvConf(context, dest) }
            .onFailure { onProgress("Warning: resolv.conf not updated: ${it.message}") }
        runCatching { injectTimezone(dest) }
            .onFailure { onProgress("Warning: timezone not updated: ${it.message}") }
    }

    private fun injectMachineId(dest: File) {
        val file = File(dest, "etc/machine-id")
        val existing = if (file.isFile) file.readText() else null
        if (!machineIdNeedsGeneration(existing)) return
        val bytes = ByteArray(16).also { SecureRandom().nextBytes(it) }
        file.parentFile?.mkdirs()
        // The baked file may be mode 444; make it writable first.
        if (file.exists()) runCatching { Os.chmod(file.absolutePath, 0b110_100_100) }
        file.writeText(formatMachineId(bytes))
        runCatching { Os.chmod(file.absolutePath, 0b100_100_100) } // 444, systemd convention
    }

    private fun injectResolvConf(context: Context, dest: File) {
        val cm = context.getSystemService(ConnectivityManager::class.java) ?: return
        val network = cm.activeNetwork ?: return
        val props = cm.getLinkProperties(network) ?: return
        val servers = props.dnsServers.mapNotNull { it.hostAddress }
        val content = resolvConfContent(servers, props.domains) ?: return
        val file = File(dest, "etc/resolv.conf")
        file.parentFile?.mkdirs()
        if (Files.isSymbolicLink(file.toPath())) file.delete()
        file.writeText(content)
        runCatching { Os.chmod(file.absolutePath, 0b110_100_100) } // 644
    }

    private fun injectTimezone(dest: File) {
        val zoneId = TimeZone.getDefault().id
        if (!isSafeZoneId(zoneId)) return
        val zoneFile = File(dest, "usr/share/zoneinfo/$zoneId")
        if (!zoneFile.isFile) return // keep baked UTC rather than point at nothing
        val tzFile = File(dest, "etc/timezone")
        tzFile.parentFile?.mkdirs()
        tzFile.writeText(zoneId + "\n")
        val localtime = File(dest, "etc/localtime")
        if (localtime.exists() || Files.isSymbolicLink(localtime.toPath())) localtime.delete()
        // Relative link resolves identically on host and in the guest.
        Os.symlink("../usr/share/zoneinfo/$zoneId", localtime.absolutePath)
    }

    internal fun machineIdNeedsGeneration(existing: String?): Boolean {
        val value = existing?.trim() ?: return true
        if (value.isEmpty() || value == "uninitialized") return true
        return !(value.length == 32 && value.all { it in '0'..'9' || it in 'a'..'f' })
    }

    internal fun formatMachineId(bytes: ByteArray): String {
        require(bytes.size == 16) { "machine-id needs 16 bytes" }
        return bytes.joinToString("") { "%02x".format(it) } + "\n"
    }

    /**
     * resolv.conf body, or null when no usable DNS server is known
     * (caller keeps the baked fallback). glibc reads at most 3
     * nameservers; search domains are token-sanitized.
     */
    internal fun resolvConfContent(servers: List<String>, domains: String?): String? {
        val usable = servers
            .map { it.trim().substringBefore('%') } // strip IPv6 zone id; guest cannot use it
            .filter { it.isNotEmpty() && it.all { c -> c.isLetterOrDigit() || c in ".:-" } }
            .distinct()
            .take(3)
        if (usable.isEmpty()) return null
        val sb = StringBuilder()
        sb.append("# Generated by aixodia from the device resolver; do not edit.\n")
        val search = domains?.split(Regex("\\s+"))
            ?.map { it.trim().trimEnd('.') }
            ?.filter { it.isNotEmpty() && it.all { c -> c.isLetterOrDigit() || c in ".-" } }
            .orEmpty()
        if (search.isNotEmpty()) sb.append("search ").append(search.joinToString(" ")).append('\n')
        usable.forEach { sb.append("nameserver ").append(it).append('\n') }
        return sb.toString()
    }

    internal fun isSafeZoneId(zoneId: String): Boolean =
        zoneId.isNotEmpty() &&
            !zoneId.startsWith("/") &&
            zoneId.split('/').none { it == ".." || it.isEmpty() } &&
            zoneId.all { it.isLetterOrDigit() || it in "/_+-." }

    // --- tar extraction ----------------------------------------------------

    /** Filesystem operations the tar engine needs; faked in unit tests. */
    internal interface TarFsOps {
        fun chmod(file: File, mode: Int)
        fun utimens(file: File, mtimeSec: Long, mtimeNanos: Int, noFollow: Boolean)
        fun symlink(target: String, file: File)
        fun link(src: File, dst: File)
    }

    internal object AndroidTarFsOps : TarFsOps {
        override fun chmod(file: File, mode: Int) {
            Os.chmod(file.absolutePath, mode)
        }

        override fun utimens(file: File, mtimeSec: Long, mtimeNanos: Int, noFollow: Boolean) {
            // android.system.Os has no utimensat (checked against the
            // android-35 SDK), so mtime goes through NIO.2, which is
            // API 26+ like minSdk. Precision: nanoseconds are passed
            // through; the underlying filesystem may truncate to its
            // own granularity (ext4/f2fs app data keeps ns). The
            // File.setLastModified fallback is millisecond precision.
            val time = FileTime.from(Instant.ofEpochSecond(mtimeSec, mtimeNanos.toLong()))
            if (noFollow) {
                // Symlink mtime only: never follow the link and rewrite
                // the target's mtime. Best-effort -- some Android
                // filesystem providers reject NOFOLLOW attribute sets,
                // and symlink mtimes are not load-bearing for apt.
                runCatching {
                    Files.setAttribute(
                        file.toPath(),
                        "basic:lastModifiedTime",
                        time,
                        LinkOption.NOFOLLOW_LINKS,
                    )
                }
                return
            }
            val set = runCatching {
                Files.setLastModifiedTime(file.toPath(), time)
            }.isSuccess
            if (!set && !file.setLastModified(mtimeSec * 1000 + mtimeNanos / 1_000_000)) {
                throw IOException("could not set mtime on ${file.path}")
            }
        }

        override fun symlink(target: String, file: File) {
            Os.symlink(target, file.absolutePath)
        }

        override fun link(src: File, dst: File) {
            Os.link(src.absolutePath, dst.absolutePath)
        }
    }

    internal data class DeferredDir(val file: File, val mode: Int, val mtimeSec: Long, val mtimeNanos: Int)

    /** Deepest first, so applying a parent's mode/mtime never blocks a child's. */
    internal fun deferredDirOrder(dirs: Collection<DeferredDir>): List<DeferredDir> =
        dirs.sortedWith(
            compareByDescending<DeferredDir> { it.file.path.count { c -> c == File.separatorChar } }
                .thenBy { it.file.path },
        )

    /**
     * Extract a tar stream into [dest]. Returns the number of
     * entries materialized (dirs, files, symlinks, hardlinks).
     * Device/fifo nodes are skipped by contract (the runtime
     * synthesizes /dev); anything else unknown, truncated, corrupt
     * or escaping [dest] is an error, never a silent drop.
     */
    internal fun extractTar(
        input: InputStream,
        dest: File,
        onProgress: (String) -> Unit,
        ops: TarFsOps = AndroidTarFsOps,
        isCancelled: () -> Boolean = { false },
    ): Int {
        dest.mkdirs()
        val destCanonical = dest.canonicalFile
        val header = ByteArray(512)
        val copyBuf = ByteArray(32 * 1024)
        var count = 0
        val deferredDirs = LinkedHashMap<String, DeferredDir>()

        var pendingLongName: String? = null
        var lastProgressCount = 0
        var pendingLongLink: String? = null
        var pendingPax: Map<String, String>? = null

        while (true) {
            if (isCancelled()) throw CancellationException("rootfs extraction cancelled")
            val read = readFully(input, header)
            if (read == 0) break // clean EOF at a block boundary
            if (read < 512) throw IOException("truncated tar header ($read of 512 bytes)")
            if (header.all { it == 0.toByte() }) break // end-of-archive blocks

            val entry = TarFormat.parseHeader(header)
            val dataSize = pendingPax?.get("size")?.toLongOrNull() ?: entry.size
            require(dataSize >= 0) { "negative tar entry size for ${entry.name}" }

            when (entry.type) {
                'x', 'g' -> { // pax extended / global header
                    val data = readEntryData(input, dataSize, copyBuf, entry.name)
                    if (entry.type == 'x') pendingPax = TarFormat.parsePax(data)
                    continue
                }
                'L' -> { // GNU longname for the next entry
                    pendingLongName = TarFormat.decodeLongName(
                        readEntryData(input, dataSize, copyBuf, entry.name),
                    )
                    continue
                }
                'K' -> { // GNU longlink for the next entry
                    pendingLongLink = TarFormat.decodeLongName(
                        readEntryData(input, dataSize, copyBuf, entry.name),
                    )
                    continue
                }
            }

            val pax = pendingPax
            val rawName = pax?.get("path") ?: pendingLongName ?: entry.fullName
            val rawLink = pax?.get("linkpath") ?: pendingLongLink ?: entry.linkName
            val (mtimeSec, mtimeNanos) = pax?.get("mtime")
                ?.let { TarFormat.parsePaxMtime(it) }
                ?: (entry.mtimeSec to 0)
            pendingLongName = null
            pendingLongLink = null
            pendingPax = null

            // A "./" root directory entry (older tarballs) names the
            // destination itself; there is nothing to materialize.
            if ((rawName == "./" || rawName == "." || rawName == "./.") && entry.type == '5') {
                skipEntryData(input, dataSize, copyBuf, rawName)
                continue
            }
            val clean = TarFormat.cleanPath(rawName)
                ?: throw IOException("unsafe tar entry path: $rawName")
            val outFile = File(dest, clean)

            when (entry.type) {
                '5' -> { // directory: create permissive now, exact mode/mtime deferred
                    skipEntryData(input, dataSize, copyBuf, clean)
                    ensureParentDirs(dest, destCanonical, clean, ops)
                    if (Files.isSymbolicLink(outFile.toPath())) outFile.delete()
                    if (outFile.exists() && !outFile.isDirectory) outFile.delete()
                    outFile.mkdirs()
                    check(outFile.isDirectory) { "could not create directory $clean" }
                    ops.chmod(outFile, 0b111_101_101) // 755 until the deferred pass
                    deferredDirs[clean] = DeferredDir(
                        outFile,
                        TarFormat.sanitizeMode(entry.mode, isDir = true),
                        mtimeSec,
                        mtimeNanos,
                    )
                    count++
                }
                '0', '\u0000', '7' -> { // regular / contiguous file
                    ensureParentDirs(dest, destCanonical, clean, ops)
                    deleteExisting(outFile, clean)
                    outFile.outputStream().use { out ->
                        copyEntryData(input, dataSize, copyBuf, clean, out)
                    }
                    ops.chmod(outFile, TarFormat.sanitizeMode(entry.mode, isDir = false))
                    ops.utimens(outFile, mtimeSec, mtimeNanos, noFollow = false)
                    count++
                }
                '1' -> { // hardlink; target must already be extracted
                    skipEntryData(input, dataSize, copyBuf, clean)
                    val linkClean = TarFormat.cleanPath(rawLink)
                        ?: throw IOException("unsafe hardlink target for $clean: $rawLink")
                    val srcFile = File(dest, linkClean)
                    if (!srcFile.isFile || Files.isSymbolicLink(srcFile.toPath())) {
                        throw IOException("hardlink $clean target $linkClean not extracted yet")
                    }
                    ensureParentDirs(dest, destCanonical, clean, ops)
                    deleteExisting(outFile, clean)
                    val linked = runCatching { ops.link(srcFile, outFile) }.isSuccess
                    if (!linked) {
                        // Some Android filesystems/SELinux policies refuse
                        // hardlinks in app data; a copy keeps the rootfs
                        // usable, with the entry's own mode/mtime applied.
                        srcFile.copyTo(outFile, overwrite = false)
                        ops.chmod(outFile, TarFormat.sanitizeMode(entry.mode, isDir = false))
                        ops.utimens(outFile, mtimeSec, mtimeNanos, noFollow = false)
                    }
                    // On a real hardlink, mode/mtime are the target inode's
                    // already; touching them would rewrite the target.
                    count++
                }
                '2' -> { // symlink; target is guest-absolute or relative, kept verbatim
                    skipEntryData(input, dataSize, copyBuf, clean)
                    if (rawLink.isEmpty()) throw IOException("symlink $clean has no target")
                    ensureParentDirs(dest, destCanonical, clean, ops)
                    deleteExisting(outFile, clean)
                    ops.symlink(rawLink, outFile)
                    ops.utimens(outFile, mtimeSec, mtimeNanos, noFollow = true)
                    count++
                }
                '3', '4', '6' -> {
                    // Char/block device and fifo: skipped by contract,
                    // the runtime synthesizes /dev for the guest.
                    skipEntryData(input, dataSize, copyBuf, clean)
                }
                else -> throw IOException(
                    "unsupported tar entry type '${entry.type}' for $clean",
                )
            }
            if (count >= lastProgressCount + 400) {
                lastProgressCount = count
                onProgress("Extracted $count entries...")
            }
        }

        if (pendingLongName != null || pendingLongLink != null || pendingPax != null) {
            throw IOException("tar archive ends after a longname/pax header with no entry")
        }

        // Deferred directory pass, deepest first: exact modes
        // (1777 /tmp, 700 /root, read-only dirs) and mtimes, now
        // that no more children need to be written through them.
        for (dir in deferredDirOrder(deferredDirs.values)) {
            ops.chmod(dir.file, dir.mode)
            ops.utimens(dir.file, dir.mtimeSec, dir.mtimeNanos, noFollow = false)
        }
        return count
    }

    /**
     * Create [clean]'s parent directories under [dest], refusing to
     * write through a symlink that resolves outside [dest] (a
     * corrupt or hostile tarball must not escape the rootfs), while
     * allowing in-rootfs symlinked dirs such as usrmerge links.
     */
    private fun ensureParentDirs(dest: File, destCanonical: File, clean: String, ops: TarFsOps) {
        val parts = clean.split('/').dropLast(1)
        var current = dest
        for (part in parts) {
            current = File(current, part)
            if (Files.isSymbolicLink(current.toPath()) || current.exists()) {
                val canonical = current.canonicalFile
                if (canonical != destCanonical &&
                    !canonical.path.startsWith(destCanonical.path + File.separator)
                ) {
                    throw IOException("tar entry $clean escapes rootfs through $part")
                }
                check(current.isDirectory) { "tar entry $clean parent $part is not a directory" }
            } else {
                current.mkdir()
                check(current.isDirectory) { "could not create directory for $clean" }
                ops.chmod(current, 0b111_101_101) // 755; explicit tar dirs get exact mode later
            }
        }
    }

    private fun deleteExisting(file: File, clean: String) {
        if (!file.exists() && !Files.isSymbolicLink(file.toPath())) return
        if (file.isDirectory && !Files.isSymbolicLink(file.toPath())) {
            if (!file.delete()) throw IOException("tar entry $clean replaces a non-empty directory")
        } else if (!file.delete()) {
            throw IOException("could not replace existing $clean")
        }
    }

    private fun readEntryData(
        input: InputStream,
        size: Long,
        buf: ByteArray,
        label: String,
    ): ByteArray {
        require(size <= 16L * 1024 * 1024) { "tar metadata entry too large for $label: $size" }
        val data = ByteArray(size.toInt())
        var offset = 0
        while (offset < data.size) {
            val n = input.read(data, offset, data.size - offset)
            if (n == -1) throw IOException("truncated tar entry data for $label")
            offset += n
        }
        skipPadding(input, size, buf, label)
        return data
    }

    private fun copyEntryData(
        input: InputStream,
        size: Long,
        buf: ByteArray,
        label: String,
        out: java.io.OutputStream,
    ) {
        var remaining = size
        while (remaining > 0) {
            val n = input.read(buf, 0, minOf(remaining, buf.size.toLong()).toInt())
            if (n == -1) throw IOException("truncated tar entry data for $label")
            if (n == 0) continue
            out.write(buf, 0, n)
            remaining -= n
        }
        skipPadding(input, size, buf, label)
    }

    private fun skipEntryData(input: InputStream, size: Long, buf: ByteArray, label: String) {
        skipExact(input, size, buf, label)
        skipPadding(input, size, buf, label)
    }

    private fun skipPadding(input: InputStream, size: Long, buf: ByteArray, label: String) {
        val pad = (512 - (size % 512)) % 512
        if (pad > 0) skipExact(input, pad, buf, label)
    }

    private fun skipExact(input: InputStream, count: Long, buf: ByteArray, label: String) {
        var remaining = count
        while (remaining > 0) {
            val n = input.read(buf, 0, minOf(remaining, buf.size.toLong()).toInt())
            if (n == -1) throw IOException("truncated tar entry data for $label")
            if (n == 0) continue
            remaining -= n
        }
    }

    private fun readFully(input: InputStream, buf: ByteArray): Int {
        var total = 0
        while (total < buf.size) {
            val n = input.read(buf, total, buf.size - total)
            if (n == -1) break
            if (n == 0) continue
            total += n
        }
        return total
    }
}

/** Pure tar header parsing, separated so unit tests need no Android. */
internal object TarFormat {
    data class Header(
        val name: String,
        val prefix: String,
        val mode: Int,
        val size: Long,
        val mtimeSec: Long,
        val type: Char,
        val linkName: String,
    ) {
        val fullName: String get() = if (prefix.isNotEmpty()) "$prefix/$name" else name
    }

    fun parseHeader(header: ByteArray): Header {
        require(header.size == 512) { "tar header must be 512 bytes" }
        verifyChecksum(header)
        val magic = cstr(header, 257, 6)
        val isUstar = magic == "ustar"
        return Header(
            name = cstr(header, 0, 100),
            // Prefix is only defined for ustar; a v7 header has
            // unrelated bytes there and must not invent a path.
            prefix = if (isUstar) cstr(header, 345, 155) else "",
            mode = parseNumeric(header, 100, 8).toInt(),
            size = parseNumeric(header, 124, 12),
            mtimeSec = parseNumeric(header, 136, 12),
            type = header[156].toInt().toChar(),
            linkName = cstr(header, 157, 100),
        )
    }

    private fun verifyChecksum(header: ByteArray) {
        val storedText = cstr(header, 148, 8).trim()
        val stored = storedText.toLongOrNull(8)
            ?: throw IOException("tar header has no valid checksum")
        var unsigned = 0L
        var signed = 0L
        for (i in header.indices) {
            val b = if (i in 148 until 156) 0x20 else header[i].toInt() and 0xFF
            unsigned += b
            signed += if (i in 148 until 156) 0x20 else header[i].toInt()
        }
        if (stored != unsigned && stored != signed) {
            throw IOException("tar header checksum mismatch (stored $stored, computed $unsigned)")
        }
    }

    /** Octal field, or GNU base-256 when the high bit of byte 0 is set. */
    fun parseNumeric(header: ByteArray, offset: Int, length: Int): Long {
        if (header[offset].toInt() and 0x80 != 0) {
            var value = (header[offset].toInt() and 0x7F).toLong()
            for (i in offset + 1 until offset + length) {
                value = (value shl 8) or (header[i].toLong() and 0xFF)
            }
            return value
        }
        val text = cstr(header, offset, length).trim()
        if (text.isEmpty()) return 0
        return text.toLongOrNull(8)
            ?: throw IOException("invalid octal tar field: '$text'")
    }

    /**
     * Normalize a tar path to a rootfs-relative one, or null when
     * unsafe: absolute paths, `..` components and empty results are
     * rejected; leading `./` segments (the builder's form) are
     * stripped. A trailing slash on directories is dropped.
     */
    fun cleanPath(raw: String): String? {
        if (raw.isEmpty() || raw.contains('\u0000')) return null
        var path = raw
        while (path.startsWith("./")) path = path.substring(2)
        if (path.startsWith("/")) return null
        path = path.trimEnd('/')
        if (path.isEmpty() || path == ".") return null
        val parts = path.split('/').filter { it != "." }
        if (parts.isEmpty() || parts.any { it.isEmpty() || it == ".." }) return null
        return parts.joinToString("/")
    }

    /** Exact tar mode masked to permission + special bits, with sane defaults for mode 0. */
    fun sanitizeMode(mode: Int, isDir: Boolean): Int {
        val masked = mode and 0b111_111_111_111 // 0o7777: setuid/setgid/sticky + rwxrwxrwx
        if (masked != 0) return masked
        return if (isDir) 0b111_101_101 else 0b110_100_100 // 755 / 644
    }

    fun decodeLongName(data: ByteArray): String =
        String(data, Charsets.UTF_8).trimEnd('\u0000')

    /** Parse pax records ("<len> <key>=<value>\n"); malformed records are an error. */
    fun parsePax(data: ByteArray): Map<String, String> {
        val result = LinkedHashMap<String, String>()
        var offset = 0
        while (offset < data.size) {
            val space = data.indexOf(' '.code.toByte(), offset)
            if (space == -1) throw IOException("malformed pax record at $offset")
            val length = String(data, offset, space - offset, Charsets.US_ASCII).toIntOrNull()
                ?: throw IOException("malformed pax record length at $offset")
            if (length <= 0 || offset + length > data.size) {
                throw IOException("pax record length $length out of bounds")
            }
            val record = String(data, space + 1, offset + length - space - 1, Charsets.UTF_8)
                .trimEnd('\n')
            val eq = record.indexOf('=')
            if (eq > 0) result[record.substring(0, eq)] = record.substring(eq + 1)
            offset += length
        }
        return result
    }

    /** Pax mtime "seconds[.fraction]" to (sec, nanos). */
    fun parsePaxMtime(value: String): Pair<Long, Int> {
        val dot = value.indexOf('.')
        if (dot == -1) {
            return (value.toLongOrNull() ?: throw IOException("invalid pax mtime: $value")) to 0
        }
        val sec = value.substring(0, dot).toLongOrNull()
            ?: throw IOException("invalid pax mtime: $value")
        val fraction = value.substring(dot + 1).padEnd(9, '0').take(9)
        val nanos = fraction.toIntOrNull()
            ?: throw IOException("invalid pax mtime: $value")
        return sec to nanos
    }

    private fun cstr(b: ByteArray, off: Int, len: Int): String {
        var end = off
        val max = off + len
        while (end < max && b[end] != 0.toByte()) end++
        return String(b, off, end - off, Charsets.UTF_8)
    }

    private fun ByteArray.indexOf(byte: Byte, from: Int): Int {
        for (i in from until size) if (this[i] == byte) return i
        return -1
    }
}
