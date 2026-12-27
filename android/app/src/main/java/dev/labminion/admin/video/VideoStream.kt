package dev.labminion.admin.video

import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow

/** Counters are actual packets accepted from the wire and frames reported rendered by MediaCodec. */
data class VideoMetrics(
    val receiveFps: Double = 0.0,
    val renderFps: Double = 0.0,
    val receivedFrames: Long = 0,
    val renderedFrames: Long = 0,
    val droppedFrames: Long = 0,
    val lastReceivedNanos: Long = 0,
    val lastRenderedNanos: Long = 0,
    val lastLivenessNanos: Long = 0,
    val width: Int = 0,
    val height: Int = 0,
    val stale: Boolean = true,
    val waitingForKeyframe: Boolean = true,
    val closed: Boolean = false,
    val encoder: String? = null,
)

data class QueuedVideo(val packet: VideoPacket, val generation: Long, val receivedNanos: Long)

/** No conflation of encoded pictures: a lost dependent frame invalidates the whole GOP. */
class VideoStream(
    val streamId: String,
    encoder: String? = null,
    private val clock: () -> Long = System::nanoTime,
    private val keyframeRequest: () -> Unit,
) : AutoCloseable {
    private val queue = ArrayDeque<QueuedVideo>(QUEUE_CAPACITY)
    private val mutableMetrics = MutableStateFlow(VideoMetrics(encoder = encoder))
    val metrics: StateFlow<VideoMetrics> = mutableMetrics
    private var state = mutableMetrics.value
    private var epoch = 0L
    val generation: Long @Synchronized get() = epoch
    private var lastSequence: ULong? = null
    private var lastPts: Long? = null
    private var lastWidth = 0
    private var lastHeight = 0
    private var lastRequest: Long? = null
    private var intervalStart = clock()
    private var intervalReceived = 0L
    private var intervalRendered = 0L
    private var totalReceived = 0L
    private var totalRendered = 0L
    private var dropped = 0L

    @Synchronized fun offer(packet: VideoPacket) {
        if (state.closed) return
        val now = clock()
        totalReceived++; intervalReceived++
        state = state.copy(lastReceivedNanos = now, lastLivenessNanos = now, width = packet.width, height = packet.height)
        val previous = lastSequence
        if (previous != null && (packet.sequence <= previous || packet.presentationTimeUs <= checkNotNull(lastPts))) {
            loseGop(now); dropped++; publish(now); return
        }
        val gap = previous != null && packet.sequence != previous + 1uL
        val resized = lastWidth != 0 && (lastWidth != packet.width || lastHeight != packet.height)
        lastSequence = packet.sequence; lastPts = packet.presentationTimeUs
        lastWidth = packet.width; lastHeight = packet.height
        if (gap || resized || queue.size >= QUEUE_CAPACITY || queue.firstOrNull()?.let { now - it.receivedNanos > MAX_QUEUE_AGE_NANOS } == true) loseGop(now)
        if (state.waitingForKeyframe && !packet.keyframe) {
            dropped++; request(now); publish(now); return
        }
        if (state.waitingForKeyframe) state = state.copy(waitingForKeyframe = false)
        queue.addLast(QueuedVideo(packet, epoch, now))
        publish(now)
    }

    @Synchronized fun poll(): QueuedVideo? {
        if (state.closed) return null
        val now = clock()
        if (queue.firstOrNull()?.let { now - it.receivedNanos > MAX_QUEUE_AGE_NANOS } == true) loseGop(now)
        return queue.removeFirstOrNull()
    }

    @Synchronized fun resync() { if (!state.closed) { loseGop(clock()); publish(clock(), true) } }

    /** Authenticated heartbeat of this exact stream; not a received or rendered video frame. */
    @Synchronized fun alive() {
        if (!state.closed) state = state.copy(lastLivenessNanos = clock())
    }

    @Synchronized internal fun updateEncoder(encoder: String?) {
        if (!state.closed && encoder != null && encoder != state.encoder) {
            state = state.copy(encoder = encoder)
            publish(clock(), true)
        }
    }

    @Synchronized fun tick() {
        if (state.closed) return
        val now = clock()
        if (state.lastLivenessNanos == 0L || now - state.lastLivenessNanos > STALE_NANOS) {
            if (!state.waitingForKeyframe) loseGop(now)
            request(now)
        }
        if (state.waitingForKeyframe) request(now)
        publish(now, true)
    }

    @Synchronized fun rendered(generation: Long) {
        if (state.closed || generation != epoch) return
        totalRendered++; intervalRendered++
        state = state.copy(lastRenderedNanos = clock())
        if (mutableMetrics.value.stale || mutableMetrics.value.waitingForKeyframe) publish(clock(), true)
    }

    private fun loseGop(now: Long) {
        dropped += queue.size
        queue.clear(); epoch++
        state = state.copy(waitingForKeyframe = true, lastRenderedNanos = 0)
        request(now)
        publish(now, true)
    }

    private fun request(now: Long) {
        if (lastRequest == null || now - checkNotNull(lastRequest) >= REQUEST_INTERVAL_NANOS) {
            lastRequest = now
            keyframeRequest()
        }
    }

    private fun publish(now: Long, force: Boolean = false) {
        val elapsed = now - intervalStart
        if (elapsed >= 1_000_000_000L) {
            state = state.copy(receiveFps = intervalReceived * 1_000_000_000.0 / elapsed, renderFps = intervalRendered * 1_000_000_000.0 / elapsed)
            intervalReceived = 0; intervalRendered = 0; intervalStart = now
        } else if (!force) return
        state = state.copy(receivedFrames = totalReceived, renderedFrames = totalRendered, droppedFrames = dropped,
            stale = state.lastRenderedNanos == 0L || state.lastLivenessNanos == 0L || now - state.lastLivenessNanos > STALE_NANOS)
        mutableMetrics.value = state
    }

    @Synchronized override fun close() {
        if (state.closed) return
        queue.clear(); epoch++
        state = state.copy(closed = true, stale = true, waitingForKeyframe = true, receiveFps = 0.0, renderFps = 0.0)
        mutableMetrics.value = state
    }

    companion object {
        const val QUEUE_CAPACITY = 4
        const val MAX_QUEUE_AGE_NANOS = 150_000_000L
        const val STALE_NANOS = 5_000_000_000L
        const val REQUEST_INTERVAL_NANOS = 1_000_000_000L
    }
}
