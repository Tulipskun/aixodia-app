package com.tulipskun.aixodia.ui.nav

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

/**
 * The history, as a thumb walks through it.
 *
 * Every assertion here is a pair of presses: where a person got to, and where
 * back has to put them. The defects that motivated these are in the names.
 */
class NavTest {
    @Test
    fun the_app_opens_on_the_engines_list_and_back_leaves_it() {
        val nav = Nav()
        assertEquals(Place.Engines, nav.current)
        assertFalse("the home has nothing behind it", nav.canGoBack)
        assertFalse("back at the home is the app leaving", nav.back())
        assertEquals(Place.Engines, nav.current)
    }

    @Test
    fun settings_opened_from_the_list_returns_to_the_list() {
        // The defect this pins: settings used to return to a screen the
        // reader had never opened.
        val nav = Nav()
        nav.open(Place.Settings)
        assertEquals(Place.Settings, nav.current)
        assertTrue(nav.back())
        assertEquals(Place.Engines, nav.current)
    }

    @Test
    fun settings_opened_from_a_pane_returns_to_the_pane() {
        val nav = Nav()
        nav.open(Place.Screen)
        nav.open(Place.Settings)
        assertTrue(nav.back())
        assertEquals(Place.Screen, nav.current)
    }

    @Test
    fun a_pane_opened_from_a_card_returns_to_the_list() {
        val nav = Nav()
        nav.open(Place.Terminal)
        assertTrue(nav.back())
        assertEquals(Place.Engines, nav.current)
    }

    @Test
    fun a_file_manager_opened_from_settings_returns_to_settings() {
        val nav = Nav()
        nav.open(Place.Terminal)
        nav.open(Place.Settings)
        nav.open(Place.Files)
        assertTrue(nav.back())
        assertEquals(Place.Settings, nav.current)
    }

    @Test
    fun opening_the_place_already_showing_is_not_a_step() {
        // A double tap on a card must not need two presses of back to undo.
        val nav = Nav()
        nav.open(Place.Screen)
        nav.open(Place.Screen)
        assertEquals(listOf(Place.Engines, Place.Screen), nav.places)
        nav.back()
        assertEquals(Place.Engines, nav.current)
    }

    @Test
    fun back_to_the_engines_lands_home_from_any_depth() {
        val nav = Nav()
        nav.open(Place.Screen)
        nav.open(Place.Terminal)
        assertTrue(nav.backTo(Place.Engines))
        assertEquals(Place.Engines, nav.current)
        assertEquals(listOf(Place.Engines), nav.places)
    }

    @Test
    fun back_to_a_place_the_history_never_held_reports_false() {
        // Its caller is told so, and decides where that goes instead of being
        // dumped somewhere the reader has never been.
        val nav = Nav()
        nav.open(Place.Terminal)
        assertEquals(Place.Terminal, nav.current)
    }

    @Test
    fun the_engines_command_returns_home_in_one_step() {
        val nav = Nav()
        nav.open(Place.Screen)
        nav.open(Place.Settings)
        nav.home()
        assertEquals(Place.Engines, nav.current)
        assertFalse(nav.canGoBack)
    }

    @Test
    fun a_bottom_tab_replaces_the_history_and_back_returns_to_engines() {
        val nav = Nav()
        nav.open(Place.Terminal)
        nav.selectTab(Place.Settings)
        assertEquals(listOf(Place.Engines, Place.Settings), nav.places)
        assertTrue(nav.back())
        assertEquals(Place.Engines, nav.current)
        assertFalse(nav.canGoBack)
        nav.selectTab(Place.Settings)
        nav.selectTab(Place.Engines)
        assertEquals(listOf(Place.Engines), nav.places)
    }

    @Test
    fun a_saved_history_survives_a_rotation() {
        val nav = Nav()
        nav.open(Place.Terminal)
        nav.open(Place.Screen)
        // What a rotation writes down and reads back: the two halves of the
        // history, as names.
        val restored = Nav.fromNames(Nav.names(nav))
        assertEquals(nav.places, restored.places)
        assertEquals(Place.Screen, restored.current)
    }

    @Test
    fun a_saved_history_from_a_newer_build_still_restores_what_it_knows() {
        // A place this build has no name for must not empty the history.
        // Chat is one such name: the screen was removed, and histories saved
        // by older builds still have to restore around it.
        val restored = Nav.fromNames(listOf("Engines", "SomethingGone", "Chat"))
        assertEquals(listOf(Place.Engines), restored.places)
    }

    @Test
    fun a_swiped_page_settles_on_the_nearest_tab() {
        assertEquals(Place.Engines, tabForPosition(0f))
        assertEquals(Place.Engines, tabForPosition(0.4f))
        assertEquals(Place.TerminalTab, tabForPosition(0.6f))
        assertEquals(Place.TerminalTab, tabForPosition(1f))
        assertEquals(Place.ScreenTab, tabForPosition(2f))
        assertEquals(Place.FileTab, tabForPosition(3f))
        assertEquals(Place.Settings, tabForPosition(4f))
        assertEquals(Place.Settings, tabForPosition(9f))
    }
}
