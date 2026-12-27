package dev.labminion.admin.video

import android.media.MediaCodec
import android.media.MediaFormat
import android.os.Build
import android.os.Handler
import android.os.HandlerThread
import android.view.Surface
import java.io.IOException
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.atomic.AtomicBoolean
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.delay
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.withContext

/** Codec work and buffer copies run off the UI thread; no decoded Bitmap ever crosses Compose. */
class SurfaceVideoDecoder {
    private val active = AtomicBoolean(false)
    val isRunning: Boolean get() = active.get()

    suspend fun decode(stream: VideoStream, surface: Surface) = withContext(Dispatchers.Default) {
        check(active.compareAndSet(false, true)) { "Decoder is already running." }
        val renderThread = HandlerThread("lab-video-render").apply { start() }
        var codec: MediaCodec? = null
        var configuredGeneration = -1L
        var width = 0
        var height = 0
        var pending: QueuedVideo? = null
        val inFlight = ArrayDeque<Long>(8)
        val rendering = ConcurrentHashMap<Long, Long>()
        val info = MediaCodec.BufferInfo()
        fun releaseCodec() {
            val previous = codec
            codec = null
            if (previous != null) try { previous.stop() } finally { previous.release() }
            inFlight.clear()
            rendering.clear()
        }
        try {
            while (!stream.metrics.value.closed) {
                currentCoroutineContext().ensureActive()
                if (!surface.isValid) throw IOException("The screen viewing surface is no longer available.")
                if (codec != null && configuredGeneration != stream.generation) {
                    codec?.flush()
                    configuredGeneration = stream.generation
                    inFlight.clear(); rendering.clear(); pending = null
                }
                if (pending == null && inFlight.size < 8) pending = stream.poll()
                val next = pending
                if (next != null && next.generation == stream.generation) {
                    val packet = next.packet
                    if (codec == null || width != packet.width || height != packet.height) {
                        require(packet.keyframe) { "A decoder must start from a self-contained keyframe." }
                        releaseCodec()
                        width = packet.width; height = packet.height; configuredGeneration = next.generation
                        val format = MediaFormat.createVideoFormat(MediaFormat.MIMETYPE_VIDEO_AVC, width, height).apply {
                            setInteger(MediaFormat.KEY_MAX_INPUT_SIZE, VideoProtocol.MAX_PAYLOAD_BYTES)
                            setInteger(MediaFormat.KEY_PRIORITY, 0)
                            setInteger(MediaFormat.KEY_FRAME_RATE, VideoProtocol.MAX_FPS)
                            setInteger(MediaFormat.KEY_OPERATING_RATE, VideoProtocol.MAX_FPS)
                            if (Build.VERSION.SDK_INT >= 30) setInteger(MediaFormat.KEY_LOW_LATENCY, 1)
                        }
                        val created = MediaCodec.createDecoderByType(MediaFormat.MIMETYPE_VIDEO_AVC)
                        codec = created
                        created.setOnFrameRenderedListener({ _, pts, _ ->
                            rendering.remove(pts)?.let { stream.rendered(it) }
                        }, Handler(renderThread.looper))
                        created.configure(format, surface, null, 0)
                        created.start()
                    }
                    val current = checkNotNull(codec)
                    val inputIndex = current.dequeueInputBuffer(0)
                    if (inputIndex >= 0) {
                        val input = checkNotNull(current.getInputBuffer(inputIndex))
                        if (input.capacity() < packet.payloadSize) throw IOException("The Android H.264 decoder cannot accept this bounded frame.")
                        input.clear()
                        val encoded = packet.bytes.asByteBuffer()
                        encoded.position(packet.payloadOffset)
                        input.put(encoded)
                        current.queueInputBuffer(inputIndex, 0, packet.payloadSize, packet.presentationTimeUs, 0)
                        inFlight.addLast(next.receivedNanos)
                        pending = null
                    }
                } else if (next != null) pending = null
                val current = codec
                if (current != null) {
                    var drained = 0
                    while (drained++ < 8) {
                        val outputIndex = current.dequeueOutputBuffer(info, 0)
                        if (outputIndex >= 0) {
                            if (info.flags and MediaCodec.BUFFER_FLAG_CODEC_CONFIG != 0) {
                                current.releaseOutputBuffer(outputIndex, false)
                                continue
                            }
                            val fresh = configuredGeneration == stream.generation &&
                                inFlight.firstOrNull()?.let { System.nanoTime() - it <= VideoStream.MAX_QUEUE_AGE_NANOS } == true
                            if (inFlight.isNotEmpty()) inFlight.removeFirst()
                            if (fresh) {
                                if (rendering.size >= 8) rendering.keys.minOrNull()?.let { rendering.remove(it) }
                                rendering[info.presentationTimeUs] = configuredGeneration
                                current.releaseOutputBuffer(outputIndex, System.nanoTime())
                            } else current.releaseOutputBuffer(outputIndex, false)
                            if (!fresh) { stream.resync(); break }
                        } else if (outputIndex == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED) {
                            val actual = current.outputFormat
                            val codedWidth = actual.getInteger(MediaFormat.KEY_WIDTH)
                            val codedHeight = actual.getInteger(MediaFormat.KEY_HEIGHT)
                            fun crop(key: String, fallback: Int) = if (actual.containsKey(key)) actual.getInteger(key) else fallback
                            val left = crop("crop-left", 0)
                            val top = crop("crop-top", 0)
                            val right = crop("crop-right", codedWidth - 1)
                            val bottom = crop("crop-bottom", codedHeight - 1)
                            require(codedWidth in 2..VideoProtocol.MAX_WIDTH &&
                                codedHeight in 2..((VideoProtocol.MAX_HEIGHT + 15) / 16 * 16) &&
                                left in 0 until codedWidth && right in left until codedWidth &&
                                top in 0 until codedHeight && bottom in top until codedHeight &&
                                right - left + 1 == width && bottom - top + 1 == height) { "Decoder output does not match the bounded screen dimensions." }
                        } else break
                    }
                    if (inFlight.firstOrNull()?.let { System.nanoTime() - it > VideoStream.MAX_QUEUE_AGE_NANOS } == true) stream.resync()
                }
                delay(2)
            }
        } finally {
            try { releaseCodec() } finally {
                renderThread.quitSafely()
                renderThread.join(1_000)
                active.set(false)
            }
        }
    }
}
