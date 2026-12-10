package com.tulipskun.aixodia.ui.display

/**
 * Which parts a token line shows, and in what order — a list of [TokenField]
 * because providers differ: Anthropic reports no reasoning count at all, and a
 * zero there would read as a measurement rather than as "this provider does not
 * say".
 *
 * The fields are read in settings, which stores the spec a reader typed; the
 * footer that drew them belonged to the chat screen and went with it.
 */
enum class TokenField(val aliases: List<String>) {
    /** `in: cacheRead`, with `/cacheWrite` only when the provider reports writes */
    Input(listOf("in", "input")),

    /** `out: output`, with `/reasoning` only when the provider reports thinking */
    Output(listOf("out", "output")),

    /** `32t/s` */
    Rate(listOf("rate", "tps", "t/s")),

    /** the model name on its own */
    Model(listOf("model")),

    /** the elapsed time and the wall clock, together */
    Time(listOf("time", "clock")),
    ;

    companion object {
        /**
         * What a token line shows unless a reader says otherwise: which model
         * answered, how fast it wrote, how long the turn took and when it
         * landed. The token pairs are opt-in.
         */
        val DEFAULT: List<TokenField> = listOf(Model, Rate, Time)

        /**
         * Every spelling a reader might type resolves: the enum name, the short
         * form the footer shows (`in`, `out`, `t/s`), and the word the field is
         * called. The names are tried first so a typo cannot collide with an
         * alias, and an unusable spec falls back to the default rather than
         * blanking the line.
         */
        fun parse(spec: String): List<TokenField> =
            spec.split(',', ' ', '|', '\n')
                .map { it.trim() }
                .filter { it.isNotEmpty() }
                .mapNotNull { token ->
                    entries.firstOrNull { it.name.equals(token, ignoreCase = true) }
                        ?: entries.firstOrNull { entry -> entry.aliases.any { it.equals(token, ignoreCase = true) } }
                }
                .distinct()
                .ifEmpty { DEFAULT }

        /** A spec stores field names, never display text. */
        fun render(fields: List<TokenField>): String =
            fields.joinToString(",") { it.name }
    }
}
