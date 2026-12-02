package com.tulipskun.aixodia.ui.screen

import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

/** The decision that decides whether a reopened screen starts with a picture. */
class VideoFrameDecisionTest {
    private val surface = VideoSurface(onFirstFrame = {})

    @Test
    fun aFreshDecoderNeedsAKeyframe() {
        // Every new link starts with no picture. A predicted frame is dropped
        // rather than decoded into garbage — and asking for a keyframe is what
        // keeps the drop from lasting until the encoder's own clock.
        assertTrue(surface.needsKeyframe(awaiting = true, keyframe = false))
    }

    @Test
    fun aKeyframeIsAlwaysUsable() {
        assertFalse(surface.needsKeyframe(awaiting = true, keyframe = true))
        assertFalse(surface.needsKeyframe(awaiting = false, keyframe = false))
        assertFalse(surface.needsKeyframe(awaiting = false, keyframe = true))
    }
}
