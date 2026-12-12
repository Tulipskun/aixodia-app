package com.tulipskun.aixodia.data.remote

import org.json.JSONObject

/**
 * What one engine's `/healthz` says about the machine it runs on.
 *
 * The endpoint is the same one the switcher probes and the gateway polls, so the
 * readings cost the phone nothing extra: they arrive in the reply that already
 * says whether the engine answers at all. Every field is optional because they
 * are read from the machine's own files — an engine on a host without `/proc`
 * reports nothing rather than inventing a number, and a card that has no reading
 * draws the console's em dash instead.
 */
data class Health(
    val cpuPercent: Double? = null,
    /**
     * The cores the CPU share is a share of — the engine's cgroup quota, or the
     * machine's own cores when nothing limits it. A percentage without its whole
     * is a number nobody can act on: 12 % of four cores is idle, 12 % of one is
     * not.
     */
    val cpuCores: Double? = null,
    val memoryPercent: Double? = null,
    val memoryUsedBytes: Long? = null,
    val memoryTotalBytes: Long? = null,
    val diskPercent: Double? = null,
    val diskUsedBytes: Long? = null,
    val diskTotalBytes: Long? = null,
    val uptimeSeconds: Double? = null,
) {
    /** Nothing worth drawing: the reply was an engine's, but its host said nothing. */
    val isEmpty: Boolean
        get() = cpuPercent == null && memoryPercent == null && diskPercent == null

    companion object {
        /**
         * Reads a `/healthz` body, or null when it is not an engine's answer.
         *
         * A dashboard host answers that path with 200 and a page as well, and a
         * wrong address must never look like a machine with no load, so the
         * engine's `ok` field is required here exactly as it is in the probe.
         */
        fun parse(json: String): Health? {
            val body = runCatching { JSONObject(json) }.getOrNull() ?: return null
            if (!body.has("ok")) return null
            // Engines before the flat fields nest the same readings under
            // "metrics", with used/total byte counts instead of percents.
            // Read those too, deriving the shares, so a not-yet-updated
            // engine still fills its card instead of drawing dashes.
            val metrics = body.optJSONObject("metrics")
            val memoryUsed = body.bytes("memory_used_bytes") ?: metrics?.bytes("memory_used")
            val memoryTotal = body.bytes("memory_total_bytes") ?: metrics?.bytes("memory_total")
            val diskUsed = body.bytes("disk_used_bytes") ?: metrics?.bytes("disk_used")
            val diskTotal = body.bytes("disk_total_bytes") ?: metrics?.bytes("disk_total")
            return Health(
                cpuPercent = body.percent("cpu_percent") ?: metrics?.percent("cpu_percent"),
                cpuCores = body.number("cpu_cores")?.takeIf { it > 0.0 }
                    ?: metrics?.number("cpu_cores")?.takeIf { it > 0.0 },
                memoryPercent = body.percent("memory_percent") ?: percentOf(memoryUsed, memoryTotal),
                memoryUsedBytes = memoryUsed,
                memoryTotalBytes = memoryTotal,
                diskPercent = body.percent("disk_percent") ?: percentOf(diskUsed, diskTotal),
                diskUsedBytes = diskUsed,
                diskTotalBytes = diskTotal,
                uptimeSeconds = body.number("uptime_seconds"),
            )
        }

        private fun percentOf(used: Long?, total: Long?): Double? {
            if (used == null || total == null || total <= 0L) return null
            return (used.toDouble() / total.toDouble() * 100.0).coerceIn(0.0, 100.0)
        }

        private fun JSONObject.number(name: String): Double? {
            if (!has(name) || isNull(name)) return null
            val value = optDouble(name, Double.NaN)
            return if (value.isNaN()) null else value
        }

        /** A percentage, clamped to the range a bar can draw. */
        private fun JSONObject.percent(name: String): Double? =
            number(name)?.coerceIn(0.0, 100.0)

        private fun JSONObject.bytes(name: String): Long? {
            if (!has(name) || isNull(name)) return null
            val value = optLong(name, -1L)
            return if (value < 0L) null else value
        }
    }
}
