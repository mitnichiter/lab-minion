package dev.labminion.admin.video

import org.junit.Assert.*
import org.junit.Test

class VideoStreamTest {
    private var time = 1_000_000L
    private var requests = 0
    private fun stream() = VideoStream("test-stream", clock = { time }, keyframeRequest = { requests++ })
    private fun frame(sequence: Int, keyframe: Boolean = sequence == 0) = VideoProtocol.decode(TestVideoWire.packet(sequence.toULong(), keyframe))

    @Test fun ignoresInitialDependantsAndStartsOnlyAtSelfContainedKeyframe() {
        val source = stream()
        source.offer(frame(1, false)); source.offer(frame(2, false))
        assertNull(source.poll()); assertEquals(1, requests)
        source.offer(frame(3, true))
        assertEquals(3uL, source.poll()!!.packet.sequence)
    }

    @Test fun overflowDropsWholeGopRatherThanDecodingAfterAHiddenMissingPicture() {
        val source = stream()
        repeat(VideoStream.QUEUE_CAPACITY + 1) { source.offer(frame(it)) }
        assertNull(source.poll())
        source.offer(frame(5, false)); assertNull(source.poll())
        source.offer(frame(6, true))
        val restart = source.poll()!!
        assertEquals(6uL, restart.packet.sequence)
        assertTrue(restart.generation > 0)
        source.tick()
        assertEquals(6L, source.metrics.value.droppedFrames)
    }

    @Test fun gapDuplicateAndRegressingPtsInvalidateCurrentDecoderGeneration() {
        val source = stream()
        source.offer(frame(0)); val initial = source.poll()!!
        source.offer(frame(2, false)); assertNull(source.poll())
        assertTrue(source.generation > initial.generation)
        source.offer(frame(3, true)); val recovered = source.poll()!!
        source.offer(frame(3, true)); assertNull(source.poll())
        source.offer(VideoProtocol.decode(TestVideoWire.packet(4uL, false, pts = 1)))
        assertNull(source.poll()); assertTrue(source.generation > recovered.generation)
    }

    @Test fun queueAgeAndDecoderRestartRequestRateLimitedResynchronization() {
        val source = stream()
        source.offer(frame(0))
        time += VideoStream.MAX_QUEUE_AGE_NANOS + 1
        assertNull(source.poll()); assertEquals(1, requests)
        source.resync(); assertEquals(1, requests)
        time += VideoStream.REQUEST_INTERVAL_NANOS
        source.resync(); assertEquals(2, requests)
    }

    @Test fun reportsMeasuredReceiveAndRenderRatesThenHidesStaleOrClosedVideo() {
        val source = stream()
        repeat(60) { index ->
            source.offer(frame(index))
            val next = source.poll()!!
            if (index % 2 == 0) source.rendered(next.generation)
            time += 16_666_667
        }
        source.tick()
        assertEquals(60.0, source.metrics.value.receiveFps, 0.01)
        assertEquals(30.0, source.metrics.value.renderFps, 0.01)
        assertEquals(60L, source.metrics.value.receivedFrames)
        assertEquals(30L, source.metrics.value.renderedFrames)
        assertFalse(source.metrics.value.stale)
        time += VideoStream.STALE_NANOS + 1
        source.tick()
        assertTrue(source.metrics.value.stale)
        assertTrue(source.metrics.value.waitingForKeyframe)
        source.close()
        source.offer(frame(60, true)); source.rendered(source.generation)
        assertNull(source.poll()); assertTrue(source.metrics.value.closed)
        assertEquals(30L, source.metrics.value.renderedFrames)
    }

    @Test fun idleDesktopRemainsVisibleWithAuthenticatedHeartbeatsButNotWhenLivenessStops() {
        val source = stream()
        source.offer(frame(0)); source.rendered(source.poll()!!.generation)
        repeat(7) {
            time += 1_000_000_000L
            source.alive(); source.tick()
        }
        assertFalse(source.metrics.value.stale)
        assertFalse(source.metrics.value.waitingForKeyframe)
        assertEquals(0.0, source.metrics.value.receiveFps, 0.0)
        assertEquals(0.0, source.metrics.value.renderFps, 0.0)
        assertEquals(1L, source.metrics.value.renderedFrames)
        time += VideoStream.STALE_NANOS + 1
        source.tick()
        assertTrue(source.metrics.value.stale)
        assertTrue(source.metrics.value.waitingForKeyframe)
    }

    @Test fun resynchronizingNeverRevealsTheOldSurfaceBeforeANewGenerationActuallyRenders() {
        val source = stream()
        source.offer(frame(0))
        val initial = source.poll()!!
        source.rendered(initial.generation)
        assertFalse(source.metrics.value.stale)
        source.resync()
        assertTrue(source.metrics.value.stale)
        assertEquals(0L, source.metrics.value.lastRenderedNanos)
        source.offer(frame(1, true))
        val recovered = source.poll()!!
        source.alive(); source.tick()
        assertFalse(source.metrics.value.waitingForKeyframe)
        assertTrue(source.metrics.value.stale)
        source.rendered(initial.generation)
        assertTrue(source.metrics.value.stale)
        source.rendered(recovered.generation)
        assertFalse(source.metrics.value.stale)
    }

    @Test fun heartbeatCannotResurrectAFrameAfterItsLivenessExpired() {
        val source = stream()
        source.offer(frame(0)); source.rendered(source.poll()!!.generation)
        time += VideoStream.STALE_NANOS + 1
        source.tick()
        source.alive(); source.tick()
        assertTrue(source.metrics.value.stale)
        assertTrue(source.metrics.value.waitingForKeyframe)
    }

    @Test fun callbacksFromAnOldDecoderCannotMakeNewStreamLookFresh() {
        val source = stream()
        source.offer(frame(0)); val generation = source.poll()!!.generation
        source.resync()
        source.rendered(generation); source.tick()
        assertEquals(0L, source.metrics.value.renderedFrames)
        assertTrue(source.metrics.value.stale)
    }
}
