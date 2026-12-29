package com.tulipskun.aixodia.local

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder
import java.io.ByteArrayInputStream
import java.io.ByteArrayOutputStream
import java.io.File
import java.io.IOException
import java.nio.file.Files

class RootfsInstallerTest {

    @get:Rule
    val tmp = TemporaryFolder()

    // --- fake fs ops: record mode/mtime, do real symlink/link ---------

    private class FakeOps : RootfsInstaller.TarFsOps {
        data class Chmod(val path: String, val mode: Int)
        data class Utime(val path: String, val sec: Long, val nanos: Int, val noFollow: Boolean)

        val chmods = mutableListOf<Chmod>()
        val utimes = mutableListOf<Utime>()
        val events = mutableListOf<String>()
        var failLink = false

        override fun chmod(file: File, mode: Int) {
            chmods += Chmod(file.name, mode)
            events += "chmod ${file.name} ${mode.toString(8)}"
        }

        override fun utimens(file: File, mtimeSec: Long, mtimeNanos: Int, noFollow: Boolean) {
            utimes += Utime(file.name, mtimeSec, mtimeNanos, noFollow)
            events += "utime ${file.name} $mtimeSec.$mtimeNanos noFollow=$noFollow"
        }

        override fun symlink(target: String, file: File) {
            Files.createSymbolicLink(file.toPath(), File(target).toPath())
            events += "symlink ${file.name} -> $target"
        }

        override fun link(src: File, dst: File) {
            if (failLink) throw IOException("link refused")
            Files.createLink(dst.toPath(), src.toPath())
            events += "link ${dst.name} -> ${src.name}"
        }

        fun chmodOf(name: String): Int? = chmods.lastOrNull { it.path == name }?.mode
        fun utimeOf(name: String): Utime? = utimes.lastOrNull { it.path == name }
    }

    // --- tar builder -----------------------------------------------------

    private class TarBuilder {
        private val out = ByteArrayOutputStream()

        fun entry(
            name: String,
            type: Char = '0',
            mode: Int = 0b110_100_100, // 644
            mtime: Long = 1_700_000_000,
            data: ByteArray = ByteArray(0),
            linkName: String = "",
            prefix: String = "",
            corruptChecksum: Boolean = false,
            declaredSize: Long = data.size.toLong(),
        ): TarBuilder {
            val header = ByteArray(512)
            put(header, 0, 100, name)
            putOctal(header, 100, 8, mode.toLong())
            putOctal(header, 108, 8, 0)
            putOctal(header, 116, 8, 0)
            putOctal(header, 124, 12, declaredSize)
            putOctal(header, 136, 12, mtime)
            header[156] = type.code.toByte()
            put(header, 157, 100, linkName)
            put(header, 257, 6, "ustar")
            header[263] = '0'.code.toByte()
            header[264] = '0'.code.toByte()
            put(header, 345, 155, prefix)
            // checksum: field treated as spaces
            for (i in 148 until 156) header[i] = ' '.code.toByte()
            var sum = 0
            for (b in header) sum += b.toInt() and 0xFF
            if (corruptChecksum) sum += 1
            putOctal(header, 148, 8, sum.toLong())
            out.write(header)
            out.write(data)
            val pad = (512 - (data.size % 512)) % 512
            out.write(ByteArray(pad))
            return this
        }

        fun pax(records: Map<String, String>): TarBuilder {
            val body = ByteArrayOutputStream()
            for ((k, v) in records) {
                var len = k.length + v.length + 3 // space, =, newline + digits
                while (len.toString().length + k.length + v.length + 3 != len) {
                    len = len.toString().length + k.length + v.length + 3
                }
                body.write("$len $k=$v\n".toByteArray(Charsets.UTF_8))
            }
            return entry("pax_header", type = 'x', data = body.toByteArray())
        }

        fun gnuLongName(name: String): TarBuilder =
            entry("././@LongLink", type = 'L', data = name.toByteArray(Charsets.UTF_8) + byteArrayOf(0))

        fun build(endBlocks: Boolean = true): ByteArray {
            if (endBlocks) out.write(ByteArray(1024))
            return out.toByteArray()
        }

        private fun put(header: ByteArray, off: Int, len: Int, value: String) {
            val bytes = value.toByteArray(Charsets.UTF_8)
            bytes.copyInto(header, off, 0, minOf(bytes.size, len))
        }

        private fun putOctal(header: ByteArray, off: Int, len: Int, value: Long) {
            val text = value.toString(8).padStart(len - 1, '0')
            put(header, off, len, text)
            header[off + len - 1] = 0
        }
    }

    private fun extract(
        tar: ByteArray,
        ops: FakeOps = FakeOps(),
        dest: File = tmp.newFolder(),
    ): Pair<Int, File> {
        val count = RootfsInstaller.extractTar(
            ByteArrayInputStream(tar),
            dest,
            onProgress = {},
            ops = ops,
        )
        return count to dest
    }

    private fun expectIOException(block: () -> Unit): IOException {
        try {
            block()
        } catch (e: IOException) {
            return e
        }
        fail("expected IOException")
        throw AssertionError("unreachable")
    }

    // --- modes and mtimes --------------------------------------------------

    @Test
    fun `file modes including setuid and shadow 600 are applied exactly`() {
        val ops = FakeOps()
        val tar = TarBuilder()
            .entry("etc/shadow", mode = 0b110_000_000, data = "root:*:1::::::\n".toByteArray()) // 600
            .entry("usr/bin/su", mode = 0b100_111_101_101, data = byteArrayOf(1, 2, 3)) // 4755
            .entry("usr/bin/plain", mode = 0b111_101_101, data = byteArrayOf(4)) // 755
            .build()
        val (count, dest) = extract(tar, ops)
        assertEquals(3, count)
        assertEquals(0b110_000_000, ops.chmodOf("shadow"))
        assertEquals(0b100_111_101_101, ops.chmodOf("su"))
        assertEquals(0b111_101_101, ops.chmodOf("plain"))
        assertEquals("root:*:1::::::\n", File(dest, "etc/shadow").readText())
    }

    @Test
    fun `mtimes are preserved so apt cache ordering survives`() {
        val ops = FakeOps()
        val tar = TarBuilder()
            .entry("var/lib/apt/lists/pkg_Packages", mtime = 1_700_000_100, data = byteArrayOf(1))
            .entry("var/lib/dpkg/status", mtime = 1_700_000_200, data = byteArrayOf(2))
            .entry("var/cache/apt/pkgcache.bin", mtime = 1_700_000_300, data = byteArrayOf(3))
            .build()
        extract(tar, ops)
        assertEquals(1_700_000_100L, ops.utimeOf("pkg_Packages")?.sec)
        assertEquals(1_700_000_200L, ops.utimeOf("status")?.sec)
        assertEquals(1_700_000_300L, ops.utimeOf("pkgcache.bin")?.sec)
        assertFalse(ops.utimeOf("pkgcache.bin")!!.noFollow)
    }

    @Test
    fun `directory modes are deferred until after children are written`() {
        val ops = FakeOps()
        val tar = TarBuilder()
            .entry("tmp", type = '5', mode = 0b001_111_111_111, mtime = 1_700_000_500) // 1777
            .entry("root", type = '5', mode = 0b111_000_000, mtime = 1_700_000_600) // 700
            .entry("readonly", type = '5', mode = 0b101_101_101, mtime = 1_700_000_700) // 555
            .entry("readonly/inner.txt", data = "x".toByteArray())
            .entry("root/.profile", data = "y".toByteArray())
            .build()
        val (_, dest) = extract(tar, ops)
        assertEquals(0b001_111_111_111, ops.chmodOf("tmp"))
        assertEquals(0b111_000_000, ops.chmodOf("root"))
        assertEquals(0b101_101_101, ops.chmodOf("readonly"))
        assertEquals(1_700_000_500L, ops.utimeOf("tmp")?.sec)
        assertEquals("x", File(dest, "readonly/inner.txt").readText())
        // The exact dir chmod must come after the file inside it exists:
        // it is in the deferred pass at the very end of extraction.
        val dirChmodIndex = ops.events.indexOfLast { it == "chmod readonly 555" }
        val fileUtimeIndex = ops.events.indexOfLast { it.startsWith("utime inner.txt") }
        assertTrue(dirChmodIndex > fileUtimeIndex)
    }

    @Test
    fun `deferred dirs apply deepest first`() {
        val dirs = listOf(
            RootfsInstaller.DeferredDir(File("/r/var"), 0b111_101_101, 1, 0),
            RootfsInstaller.DeferredDir(File("/r/var/cache/apt"), 0b111_101_101, 1, 0),
            RootfsInstaller.DeferredDir(File("/r/var/cache"), 0b111_101_101, 1, 0),
            RootfsInstaller.DeferredDir(File("/r/tmp"), 0b001_111_111_111, 1, 0),
        )
        val ordered = RootfsInstaller.deferredDirOrder(dirs).map { it.file.path }
        assertEquals(listOf("/r/var/cache/apt", "/r/var/cache", "/r/tmp", "/r/var"), ordered)
    }

    @Test
    fun `mode zero falls back to 644 and 755`() {
        assertEquals(0b110_100_100, TarFormat.sanitizeMode(0, isDir = false))
        assertEquals(0b111_101_101, TarFormat.sanitizeMode(0, isDir = true))
        // File-type bits in the mode field are masked off.
        assertEquals(0b110_100_100, TarFormat.sanitizeMode(0b100_000_110_100_100, isDir = false))
    }

    // --- path forms ----------------------------------------------------------

    @Test
    fun `ustar prefix joins long paths`() {
        val prefix = "usr/share/doc/" + "a".repeat(60)
        val tar = TarBuilder()
            .entry("README", prefix = prefix, data = "hi".toByteArray())
            .build()
        val (_, dest) = extract(tar)
        assertEquals("hi", File(dest, "$prefix/README").readText())
    }

    @Test
    fun `gnu longname and pax path override the header name`() {
        val longName = "usr/share/" + "b".repeat(120) + "/file.txt"
        val tar = TarBuilder()
            .gnuLongName(longName)
            .entry("truncated", data = "gnu".toByteArray())
            .pax(mapOf("path" to "etc/pax-named.conf", "mtime" to "1700000999.123456789"))
            .entry("whatever", data = "pax".toByteArray())
            .build()
        val ops = FakeOps()
        val (_, dest) = extract(tar, ops)
        assertEquals("gnu", File(dest, longName).readText())
        assertEquals("pax", File(dest, "etc/pax-named.conf").readText())
        val utime = ops.utimeOf("pax-named.conf")!!
        assertEquals(1_700_000_999L, utime.sec)
        assertEquals(123_456_789, utime.nanos)
    }

    @Test
    fun `leading dot-slash is stripped and traversal is rejected`() {
        assertEquals("usr/bin/sh", TarFormat.cleanPath("./usr/bin/sh"))
        assertEquals("usr/bin/sh", TarFormat.cleanPath("usr/./bin/sh"))
        assertEquals("tmp", TarFormat.cleanPath("./tmp/"))
        assertNull(TarFormat.cleanPath("../escape"))
        assertNull(TarFormat.cleanPath("usr/../../escape"))
        assertNull(TarFormat.cleanPath("/etc/passwd"))
        assertNull(TarFormat.cleanPath(""))
        assertNull(TarFormat.cleanPath("./"))
        val tar = TarBuilder().entry("../evil", data = byteArrayOf(1)).build()
        expectIOException { extract(tar) }
    }

    @Test
    fun `root directory entry from older tarballs is skipped`() {
        val tar = TarBuilder()
            .entry("./", type = '5', mode = 0b111_101_101)
            .entry("./etc/hostname", data = "aixodia\n".toByteArray())
            .build()
        val (count, dest) = extract(tar)
        assertEquals(1, count)
        assertEquals("aixodia\n", File(dest, "etc/hostname").readText())
    }

    @Test
    fun `writing through a symlink that escapes the rootfs is rejected`() {
        val dest = tmp.newFolder()
        val outside = tmp.newFolder()
        val tar = TarBuilder()
            .entry("escape", type = '2', linkName = outside.absolutePath)
            .entry("escape/pwned", data = byteArrayOf(1))
            .build()
        expectIOException { extract(tar, dest = dest) }
        assertFalse(File(outside, "pwned").exists())
    }

    @Test
    fun `writing through an in-rootfs symlinked dir is allowed`() {
        val tar = TarBuilder()
            .entry("usr/bin/sh", data = "dash".toByteArray())
            .entry("bin", type = '2', linkName = "usr/bin")
            .entry("bin/extra", data = "x".toByteArray())
            .build()
        val (_, dest) = extract(tar)
        assertEquals("x", File(dest, "usr/bin/extra").readText())
    }

    // --- links ---------------------------------------------------------------

    @Test
    fun `symlink target is verbatim and its mtime uses nofollow`() {
        val ops = FakeOps()
        val tar = TarBuilder()
            .entry("etc/localtime", type = '2', linkName = "/usr/share/zoneinfo/UTC", mtime = 1_700_000_111)
            .build()
        val (_, dest) = extract(tar, ops)
        assertEquals(
            "/usr/share/zoneinfo/UTC",
            Files.readSymbolicLink(File(dest, "etc/localtime").toPath()).toString(),
        )
        val utime = ops.utimeOf("localtime")!!
        assertEquals(1_700_000_111L, utime.sec)
        assertTrue(utime.noFollow)
    }

    @Test
    fun `hardlink shares the earlier file and missing target is an error`() {
        val tar = TarBuilder()
            .entry("usr/bin/orig", data = "same".toByteArray())
            .entry("usr/bin/alias", type = '1', linkName = "usr/bin/orig")
            .build()
        val (_, dest) = extract(tar)
        assertEquals("same", File(dest, "usr/bin/alias").readText())
        assertTrue(
            Files.isSameFile(
                File(dest, "usr/bin/orig").toPath(),
                File(dest, "usr/bin/alias").toPath(),
            ),
        )

        val bad = TarBuilder()
            .entry("usr/bin/alias", type = '1', linkName = "usr/bin/not-there")
            .build()
        expectIOException { extract(bad) }
    }

    @Test
    fun `hardlink falls back to a copy with mode and mtime when link is refused`() {
        val ops = FakeOps().apply { failLink = true }
        val tar = TarBuilder()
            .entry("usr/bin/orig", mode = 0b111_101_101, data = "same".toByteArray())
            .entry(
                "usr/bin/alias", type = '1', linkName = "usr/bin/orig",
                mode = 0b111_101_101, mtime = 1_700_000_222,
            )
            .build()
        val (_, dest) = extract(tar, ops)
        assertEquals("same", File(dest, "usr/bin/alias").readText())
        assertEquals(0b111_101_101, ops.chmodOf("alias"))
        assertEquals(1_700_000_222L, ops.utimeOf("alias")?.sec)
    }

    // --- corruption is loud ----------------------------------------------------

    @Test
    fun `device nodes are skipped but unknown types and corruption throw`() {
        val withDevice = TarBuilder()
            .entry("dev/null", type = '3')
            .entry("etc/hostname", data = "aixodia\n".toByteArray())
            .build()
        val (count, dest) = extract(withDevice)
        assertEquals(1, count)
        assertFalse(File(dest, "dev/null").exists())

        val unknown = TarBuilder().entry("weird", type = 'S', data = byteArrayOf(1)).build()
        expectIOException { extract(unknown) }

        val badChecksum = TarBuilder()
            .entry("etc/hostname", data = byteArrayOf(1), corruptChecksum = true)
            .build()
        expectIOException { extract(badChecksum) }

        val truncated = TarBuilder()
            .entry("big", data = ByteArray(100), declaredSize = 5000)
            .build(endBlocks = false)
        expectIOException { extract(truncated) }
    }

    @Test
    fun `header parsing reads octal fields and ustar prefix`() {
        val tar = TarBuilder()
            .entry(
                "sh", prefix = "usr/bin", mode = 0b111_101_101,
                mtime = 1_700_000_000, data = ByteArray(10),
            )
            .build()
        val header = TarFormat.parseHeader(tar.copyOfRange(0, 512))
        assertEquals("usr/bin/sh", header.fullName)
        assertEquals(0b111_101_101, header.mode)
        assertEquals(10L, header.size)
        assertEquals(1_700_000_000L, header.mtimeSec)
        assertEquals('0', header.type)
    }

    // --- identity logic --------------------------------------------------------

    @Test
    fun `machine-id is generated only when uninitialized or invalid`() {
        assertTrue(RootfsInstaller.machineIdNeedsGeneration(null))
        assertTrue(RootfsInstaller.machineIdNeedsGeneration(""))
        assertTrue(RootfsInstaller.machineIdNeedsGeneration("uninitialized\n"))
        assertTrue(RootfsInstaller.machineIdNeedsGeneration("not-hex"))
        assertFalse(
            RootfsInstaller.machineIdNeedsGeneration("0123456789abcdef0123456789abcdef\n"),
        )
        val formatted = RootfsInstaller.formatMachineId(ByteArray(16) { it.toByte() })
        assertEquals("000102030405060708090a0b0c0d0e0f\n", formatted)
        assertFalse(RootfsInstaller.machineIdNeedsGeneration(formatted))
    }

    @Test
    fun `resolv conf caps nameservers at three and sanitizes input`() {
        val content = RootfsInstaller.resolvConfContent(
            listOf("192.168.1.1", "2001:db8::1%wlan0", "8.8.8.8", "1.1.1.1", "192.168.1.1"),
            "home.lan  example.com.",
        )!!
        assertTrue(content.contains("search home.lan example.com\n"))
        assertTrue(content.contains("nameserver 192.168.1.1\n"))
        assertTrue(content.contains("nameserver 2001:db8::1\n"))
        assertTrue(content.contains("nameserver 8.8.8.8\n"))
        assertFalse(content.contains("1.1.1.1"))
        assertNull(RootfsInstaller.resolvConfContent(emptyList(), null))
        assertNull(RootfsInstaller.resolvConfContent(listOf("bad;rm -rf"), null))
    }

    @Test
    fun `zone ids are validated before touching the rootfs`() {
        assertTrue(RootfsInstaller.isSafeZoneId("Asia/Bangkok"))
        assertTrue(RootfsInstaller.isSafeZoneId("UTC"))
        assertTrue(RootfsInstaller.isSafeZoneId("America/Port-au-Prince"))
        assertFalse(RootfsInstaller.isSafeZoneId("../../etc/passwd"))
        assertFalse(RootfsInstaller.isSafeZoneId("/etc/passwd"))
        assertFalse(RootfsInstaller.isSafeZoneId(""))
    }

    // --- atomic install ----------------------------------------------------------

    @Test
    fun `failed install leaves the previous rootfs untouched`() {
        val parent = tmp.newFolder()
        val dest = File(parent, "debian13-arm64").apply { mkdirs() }
        File(dest, "marker").writeText("old")
        try {
            RootfsInstaller.installAtomically(dest) { staging ->
                File(staging, "partial").writeText("half")
                throw IOException("boom")
            }
            fail("expected IOException")
        } catch (e: IOException) {
            assertEquals("boom", e.message)
        }
        assertEquals("old", File(dest, "marker").readText())
        assertFalse(File(parent, "debian13-arm64.installing").exists())
        assertFalse(File(parent, "debian13-arm64.old").exists())
    }

    @Test
    fun `successful install swaps the staging tree into place`() {
        val parent = tmp.newFolder()
        val dest = File(parent, "debian13-arm64").apply { mkdirs() }
        File(dest, "marker").writeText("old")
        val count = RootfsInstaller.installAtomically(dest) { staging ->
            File(staging, "usr/bin").mkdirs()
            File(staging, "usr/bin/sh").writeText("dash")
            42
        }
        assertEquals(42, count)
        assertEquals("dash", File(dest, "usr/bin/sh").readText())
        assertFalse(File(dest, "marker").exists())
        assertFalse(File(parent, "debian13-arm64.installing").exists())
        assertFalse(File(parent, "debian13-arm64.old").exists())
    }

    @Test
    fun `legacy rootfs without version marker migrates keeping root and home only`() {
        // Device bug: a pre-packaging rootfs (debootstrap tree plus
        // garbage-named files from the old tar reader) satisfied
        // isInstalled forever, so `ls /` kept showing garbage
        // across app updates. No marker = generation 1 = migrate.
        val parent = tmp.newFolder()
        val dest = File(parent, "debian13-arm64").apply { mkdirs() }
        File(dest, "debootstrap").mkdirs()
        File(dest, "garbage\uFFFDname").writeText("junk")
        File(dest, "root").mkdirs()
        File(dest, "root/notes.txt").writeText("keep me")
        File(dest, "home/user").mkdirs()
        File(dest, "home/user/data").writeText("keep too")
        assertEquals(1, RootfsInstaller.installedVersion(dest))

        RootfsInstaller.installAtomically(dest) { staging ->
            for (d in listOf("bin", "etc", "home", "proc", "root", "usr", "var")) {
                File(staging, d).mkdirs()
            }
            7
        }

        assertEquals(
            setOf("bin", "etc", "home", "proc", "root", "usr", "var"),
            dest.listFiles()!!.map { it.name }.toSet(),
        )
        assertEquals("keep me", File(dest, "root/notes.txt").readText())
        assertEquals("keep too", File(dest, "home/user/data").readText())
        assertEquals(
            RootfsInstaller.ROOTFS_VERSION,
            RootfsInstaller.installedVersion(dest),
        )
    }
}
