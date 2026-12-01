package com.tulipskun.aixodia.ui.display

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

/**
 * The reminder is the engine talking, not the assistant: the reader is shown
 * the same list the model was given, split into its two sections, with each
 * item's status kept and the markers taken off.
 */
class GoalsNoteTest {

    private val reminder = """
        <system-remind>
        This chat's goals and plans, with the status of each. Keep them in mind; call goal_* or plan_* when one changes. Nothing is removed from this list: completed and dropped items keep their place.

        Goals:
        - [g1] open · ship the release
        - [g2] done · fix the installer
        - [g3] dropped · rewrite the web console

        Plans:
        - [p1] open · write tests
        </system-remind>
    """.trimIndent()

    @Test
    fun the_markers_are_taken_off() {
        val text = noteText(reminder)
        assertEquals(false, text.contains(REMINDER_OPEN))
        assertEquals(false, text.contains(REMINDER_CLOSE))
        assertEquals(true, text.startsWith("This chat's goals and plans"))
    }

    @Test
    fun every_item_is_kept_with_its_status() {
        val note = parseReminder(reminder) ?: error("the reminder should parse")
        assertEquals(
            listOf(
                ReminderItem("g1", "open", "ship the release"),
                ReminderItem("g2", "done", "fix the installer"),
                ReminderItem("g3", "dropped", "rewrite the web console"),
            ),
            note.goals,
        )
        assertEquals(listOf(ReminderItem("p1", "open", "write tests")), note.plans)
    }

    @Test
    fun the_sentence_written_for_the_model_is_kept_as_the_intro() {
        val note = parseReminder(reminder) ?: error("the reminder should parse")
        assertEquals(true, note.intro.startsWith("This chat's goals and plans"))
        assertEquals(true, note.intro.endsWith("keep their place."))
    }

    @Test
    fun a_reminder_with_no_list_is_drawn_as_plain_text() {
        assertNull(parseReminder("<system-remind>\nNo goals yet.\n</system-remind>"))
        assertNull(parseReminder("   \n "))
    }
}
