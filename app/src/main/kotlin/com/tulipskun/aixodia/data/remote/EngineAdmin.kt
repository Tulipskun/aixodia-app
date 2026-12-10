package com.tulipskun.aixodia.data.remote

/**
 * What forgetting an engine on this phone came to.
 *
 * There is no registry row to delete any more: the list is this phone's
 * mirror of the rendezvous announcement, and the announcement belongs to
 * the machines. A delete therefore forgets locally — the row leaves this
 * phone's catalog and stays gone across catalog refreshes — while the
 * machine itself keeps running, keeps publishing, and stays reachable
 * from every other phone. Nothing here claims an address was taken down.
 */
sealed interface EngineDeleteAnswer {
    /** The engine is forgotten on this phone. */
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
