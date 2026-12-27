package com.uulan.app

import com.uulan.app.input.PictureLayout
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class PictureLayoutTest {
    @Test
    fun letterboxedFitAndMapping() {
        val layout = PictureLayout().apply {
            viewWidth = 1000
            viewHeight = 1000
            pictureWidth = 1920
            pictureHeight = 1080
        }
        val fitted = layout.fitted()
        assertEquals(0f, fitted.left, 0.5f)
        assertEquals(1000f, fitted.width, 0.5f)
        assertEquals(562.5f, fitted.height, 0.5f)
        assertEquals(218.75f, fitted.top, 0.5f)

        val (cx, cy) = layout.toRemote(500f, 500f)
        assertEquals(0.5f, cx, 0.01f)
        assertEquals(0.5f, cy, 0.01f)

        // Points outside letterbox clamp to 0..1
        val (topX, topY) = layout.toRemote(500f, 0f)
        assertEquals(0.5f, topX, 0.01f)
        assertEquals(0f, topY, 0.001f)

        val (u16x, u16y) = layout.toRemoteU16(1000f, 1000f)
        assertEquals(65535, u16x)
        assertEquals(65535, u16y)
    }

    @Test
    fun zoomClampsTo1x4xAndMapsPannedCenter() {
        val layout = PictureLayout().apply {
            viewWidth = 1920
            viewHeight = 1080
            pictureWidth = 1920
            pictureHeight = 1080
        }
        layout.zoom = 10f
        assertEquals(4f, layout.zoom, 0.001f)
        layout.zoom = 0.2f
        assertEquals(1f, layout.zoom, 0.001f)

        layout.zoomAt(2f, 0.75f, 0.25f)
        assertTrue(layout.movable())
        val (cx, cy) = layout.centre()
        assertEquals(0.75f, cx, 0.01f)
        assertEquals(0.25f, cy, 0.01f)

        val (rx, ry) = layout.toRemote(960f, 540f)
        assertEquals(0.75f, rx, 0.01f)
        assertEquals(0.25f, ry, 0.01f)
    }

    @Test
    fun coveredBottomBringsCursorIntoSight() {
        val layout = PictureLayout().apply {
            viewWidth = 1080
            viewHeight = 2000
            pictureWidth = 1920
            pictureHeight = 1080
            coveredBottom = 900f
        }
        assertTrue(layout.bringIntoSight(0.5f, 0.95f, 40f))
        val shown = layout.shown()
        val cursorViewY = shown.top + 0.95f * shown.height
        assertTrue(cursorViewY <= 2000f - 900f)

        layout.coveredBottom = 0f
        layout.clampPan()
        assertFalse(layout.movable())
        assertEquals(0f, layout.panY, 0.5f)
    }

    @Test
    fun coveredRightShiftsPictureLeftWithoutShrinking() {
        val layout = PictureLayout().apply {
            viewWidth = 2670
            viewHeight = 1200
            pictureWidth = 2560
            pictureHeight = 1440
        }
        val centered = layout.fitted()
        assertEquals(267.5f, centered.left, 1f)
        assertEquals(2133.3f, centered.width, 1f)
        assertEquals(1200f, centered.height, 0.5f)

        // Sidebar takes 500px on the right -> shifts left into black margin (2670 - 500 - 2133.33 = 36.67)
        layout.coveredRight = 500f
        val shifted500 = layout.fitted()
        assertEquals(36.67f, shifted500.left, 1f)
        assertEquals(centered.width, shifted500.width, 0.5f)
        assertEquals(centered.height, shifted500.height, 0.5f)

        // Sidebar takes 600px (> total black margin) -> clamps cleanly to left edge (x=0), size unchanged
        layout.coveredRight = 600f
        val shifted600 = layout.fitted()
        assertEquals(0f, shifted600.left, 0.5f)
        assertEquals(centered.width, shifted600.width, 0.5f)
        assertEquals(centered.height, shifted600.height, 0.5f)
    }

    private fun phone(width: Int, height: Int) = PictureLayout().apply {
        viewWidth = width
        viewHeight = height
        pictureWidth = 1920
        pictureHeight = 1080
    }

    @Test
    fun uprightPhoneCanBeFilled() {
        val layout = phone(1080, 2400)
        // 1080 wide is 607.5 high: 3.95x fills it, less than the usual 4x.
        assertEquals(3.95f, layout.fillZoom(), 0.01f)
        assertEquals(4f, layout.maxZoom(), 0.001f)
        layout.zoomAt(layout.fillZoom(), 0.5f, 0.5f)
        assertEquals(2400f, layout.shown().height, 1f)
        // An ultra-wide screen takes more than 4x.
        layout.takePicture(3440, 1440)
        assertEquals(5.31f, layout.maxZoom(), 0.01f)
    }

    @Test
    fun turningThePhoneKeepsSizeAndPlace() {
        val layout = phone(1080, 2400)
        // (At 3x the picture is not yet as high as the phone: in the middle that way.)
        layout.zoomAt(3f, 0.6f, 0.5f)
        val before = layout.shown().width
        layout.resize(2400, 1080)
        assertEquals(before, layout.shown().width, 1f)
        val (cx, cy) = layout.centre()
        assertEquals(0.6f, cx, 0.02f)
        assertEquals(0.5f, cy, 0.02f)

        // The whole picture stays the whole picture.
        val whole = phone(1080, 2400)
        whole.resize(2400, 1080)
        assertEquals(1f, whole.zoom, 0.001f)
    }

    @Test
    fun sharperStreamKeepsTheZoomAndAnotherDisplayDoesNot() {
        val layout = phone(1080, 2400)
        layout.zoomAt(2f, 0.7f, 0.5f)
        val before = layout.shown()
        layout.takePicture(3840, 2160)
        assertEquals(before.left, layout.shown().left, 1f)
        assertEquals(2f, layout.zoom, 0.001f)
        layout.takePicture(1080, 1920)
        assertEquals(1f, layout.zoom, 0.001f)
    }

    @Test
    fun pictureFollowsThePointerOnlyWhenItMust() {
        val layout = phone(1920, 1080)
        layout.zoomAt(2f, 0.5f, 0.5f)
        assertFalse(layout.bringIntoSight(0.5f, 0.5f, 100f))
        assertTrue(layout.bringIntoSight(0.8f, 0.5f, 100f))
        val s = layout.shown()
        assertEquals(1820f, s.left + 0.8f * s.width, 1f)
        // Not past the picture's edge.
        layout.bringIntoSight(1f, 0.5f, 100f)
        assertEquals(1920f, layout.shown().let { it.left + it.width }, 1f)
    }
}
