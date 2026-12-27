package com.uulan.app

import com.uulan.app.input.PictureRequest
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class PictureRequestTest {
    /** What a host with a 4K screen sends for a request (host-core stream.rs). */
    private fun stream(request: Pair<Int, Int>): Int {
        val s = minOf(1f, request.first / 3840f, request.second / 2160f)
        return (3840 * s).toInt()
    }

    @Test
    fun aZoomedUprightPhoneAsksForMore() {
        val whole = PictureRequest.size(1080, 2400, 1f, 3840, 2160)
        assertEquals(1080 to 2400, whole)
        assertEquals(1080, stream(whole))
        assertEquals(2160, stream(PictureRequest.size(1080, 2400, 2f, 3840, 2160)))
        // Never more than the host's screen, whatever is asked.
        assertEquals(3840, stream(PictureRequest.size(1080, 2400, 8f, 3840, 2160)))
    }

    @Test
    fun noMoreThanThePhoneDecodesInTime() {
        val upTo1440 = { w: Int, h: Int -> w <= 2560 && h <= 1440 }
        val request = PictureRequest.size(1080, 2400, 4f, 3840, 2160, upTo1440)
        assertTrue("${stream(request)}", stream(request) in 2300..2560)
        // The view itself is always asked for, as it was before zooms counted.
        assertEquals(2400 to 1080, PictureRequest.size(2400, 1080, 3f, 3840, 2160) { _, _ -> false })
    }

    @Test
    fun fitsTheMessageAndWaitsForAView() {
        assertEquals(0 to 0, PictureRequest.size(0, 0, 2f))
        val (w, h) = PictureRequest.size(3000, 12000, 8f)
        assertTrue(w <= 65535 && h <= 65535)
    }
}
