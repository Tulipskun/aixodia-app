package com.tulipskun.aixodia.data.remote

/**
 * What deleting an engine came to.
 *
 * A delete takes the engine's entry out of the published rendezvous and
 * then takes it out of this phone's catalog. Both halves must land: if
 * the entry cannot be taken out of the announcement, the answer is
 * [Failed], nothing was removed, and the reason is shown. A machine
 * that is still running publishes itself again at its next start, so it
 * may return to the announcement later; a destroyed one never does, and
 * its deletion is permanent. Nothing is hidden locally instead.
 */
sealed interface EngineDeleteAnswer {
    /** The engine is unpublished and removed from this phone's catalog. */
    data class Deleted(val id: String) : EngineDeleteAnswer

    /** Nothing was forgotten, and why. */
    data class Failed(val reason: String) : EngineDeleteAnswer

    /** One line under the tiles. */
    fun headline(): String = when (this) {
        is Deleted -> "Deleted $id from this phone"
        is Failed -> "Cannot delete: $reason"
    }
}

/**
 * What giving an engine a name on this phone came to.
 *
 * The alias is a caption this phone keeps for itself — the rendezvous
 * carries addresses, not names a person chose — so a rename writes the
 * stored catalog and nothing else.
 */
sealed interface EngineRenameAnswer {
    /** The caption as stored. */
    data class Saved(val id: String, val alias: String) : EngineRenameAnswer

    /** Nothing was renamed, and why. */
    data class Failed(val reason: String) : EngineRenameAnswer

    fun headline(): String = when (this) {
        is Saved -> if (alias.isBlank()) "Name cleared" else "Named $alias"
        is Failed -> "Cannot rename: $reason"
    }
}
