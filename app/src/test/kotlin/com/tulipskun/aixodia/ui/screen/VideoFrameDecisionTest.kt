package com.tulipskun.aixodia.ui.screen

import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/** The decision that decides whether a reopened screen starts with a picture. */
class VideoFrameDecisionTest {
    private val surface = VideoSurface(onPictureChanged = {})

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

    @Test
    fun aColdDecoderTakesItsParameterSetsFromTheIdr() {
        val sps = byteArrayOf(0, 0, 0, 1, 0x67, 0x42)
        val pps = byteArrayOf(0, 0, 1, 0x68, 0x0e)
        val idr = byteArrayOf(0, 0, 1, 0x65, 0x11)
        val (codecSps, codecPps) = checkNotNull(VideoSurface.parameterSets(sps + pps + idr))
        assertArrayEquals(sps, codecSps)
        assertArrayEquals(byteArrayOf(0) + pps, codecPps)

        val delta = byteArrayOf(0, 0, 1, 0x41, 0x11)
        assertNull(VideoSurface.parameterSets(sps + pps + delta))
        assertNull(VideoSurface.parameterSets(sps + idr))
    }
}
