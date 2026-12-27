package dev.labminion.admin.video

import android.graphics.Bitmap
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.view.PixelCopy
import android.view.SurfaceHolder
import android.view.SurfaceView
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.ui.Modifier
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.viewinterop.AndroidView
import androidx.test.platform.app.InstrumentationRegistry
import java.io.ByteArrayOutputStream
import java.nio.ByteBuffer
import java.util.concurrent.atomic.AtomicBoolean
import kotlinx.coroutines.*
import okio.ByteString
import okio.ByteString.Companion.toByteString
import org.junit.Assert.*
import org.junit.Rule
import org.junit.Test

/** Hosted emulator/device only. Fixture is silent generated testsrc, never a captured private desktop. */
class VideoSurfaceSmokeTest {
    @get:Rule val compose = createComposeRule()

    @Test fun decodesGeneratedAvcToRealSurfaceAndReleasesCodecOnCloseAndCancellation() = runBlocking {
        val ready = CompletableDeferred<SurfaceView>()
        compose.setContent {
            AndroidView(factory = { context -> SurfaceView(context).apply {
                holder.addCallback(object : SurfaceHolder.Callback {
                    override fun surfaceCreated(holder: SurfaceHolder) { ready.complete(this@apply) }
                    override fun surfaceChanged(holder: SurfaceHolder, format: Int, width: Int, height: Int) = Unit
                    override fun surfaceDestroyed(holder: SurfaceHolder) = Unit
                })
            } }, modifier = Modifier.fillMaxSize())
        }
        val view = withTimeout(5_000) { ready.await() }
        val units = accessUnits(loadFixture())
        assertTrue("Fixture needs multiple access units", units.size >= 30)
        val decoder = SurfaceVideoDecoder()
        repeat(2) { iteration ->
            val requested = AtomicBoolean(false)
            val source = VideoStream("synthetic-$iteration", keyframeRequest = { requested.set(true) })
            val decoding = launch { decoder.decode(source, view.holder.surface) }
            val feeding = launch(Dispatchers.Default) {
                var frame = 0
                var sequence = 0L
                while (isActive) {
                    if (requested.getAndSet(false)) frame = 0
                    val unit = units[frame]
                    source.offer(VideoProtocol.decode(wire(unit, sequence++)))
                    frame = (frame + 1) % units.size
                    delay(17)
                }
            }
            try {
                withTimeout(8_000) { while (source.metrics.value.renderedFrames < 3) { source.tick(); delay(20) } }
                assertTrue("MediaCodec must report actual Surface renders", source.metrics.value.renderedFrames >= 3)
                val pixels = Bitmap.createBitmap(view.width, view.height, Bitmap.Config.ARGB_8888)
                try {
                    val deadline = SystemClock.elapsedRealtime() + 2_000
                    var copyResult: Int
                    do {
                        val copied = CompletableDeferred<Int>()
                        compose.runOnIdle { PixelCopy.request(view, pixels, { copied.complete(it) }, Handler(Looper.getMainLooper())) }
                        val remaining = (deadline - SystemClock.elapsedRealtime()).coerceAtLeast(1)
                        copyResult = withTimeout(remaining) { copied.await() }
                        if (copyResult != PixelCopy.ERROR_SOURCE_NO_DATA && copyResult != PixelCopy.ERROR_TIMEOUT) break
                        if (SystemClock.elapsedRealtime() >= deadline) break
                        delay(16)
                    } while (true)
                    assertEquals("The decoded Surface must contain pixels", PixelCopy.SUCCESS, copyResult)
                    val colors = mutableSetOf<Int>()
                    for (y in 1..8) for (x in 1..8) colors.add(pixels.getPixel(x * (pixels.width - 1) / 9, y * (pixels.height - 1) / 9))
                    assertTrue("Generated color pattern must render, not black/placeholder output", colors.size >= 4)
                } finally { pixels.recycle() }
                feeding.cancelAndJoin()
                if (iteration == 0) {
                    source.close()
                    withTimeout(2_000) { decoding.join() }
                } else withTimeout(2_000) { decoding.cancelAndJoin() }
                assertFalse("Codec worker must stop after close/cancellation", decoder.isRunning)
            } finally {
                feeding.cancelAndJoin(); source.close(); decoding.cancelAndJoin()
            }
        }
    }

    private fun loadFixture(): ByteString {
        InstrumentationRegistry.getInstrumentation().context.assets.open("generated-h264.h264").use { input ->
            val output = ByteArrayOutputStream()
            val chunk = ByteArray(8192)
            while (true) {
                val count = input.read(chunk)
                if (count < 0) break
                require(output.size() + count <= 4 * 1024 * 1024) { "Synthetic fixture exceeds its test budget." }
                output.write(chunk, 0, count)
            }
            return output.toByteArray().toByteString()
        }
    }

    private fun accessUnits(bytes: ByteString): List<ByteString> {
        val starts = mutableListOf<Int>()
        var at = 0
        while (at < bytes.size - 4) {
            val prefix = prefix(bytes, at)
            if (prefix != 0) {
                if (bytes[at + prefix].toInt() and 31 == 9) starts.add(at)
                at += prefix
            } else at++
        }
        require(starts.firstOrNull() == 0 && starts.size in 30..120) { "Generate H.264 with AUD and repeated SPS/PPS (aud=1:repeat-headers=1:keyint=60)." }
        return starts.indices.map { index -> bytes.substring(starts[index], starts.getOrNull(index + 1) ?: bytes.size) }
    }

    private fun wire(unit: ByteString, sequence: Long): ByteString {
        var keyframe = false
        var at = 0
        while (at < unit.size - 4) {
            val prefix = prefix(unit, at)
            if (prefix != 0) { if (unit[at + prefix].toInt() and 31 == 5) keyframe = true; at += prefix } else at++
        }
        return ByteBuffer.allocate(32 + unit.size).apply {
            put(byteArrayOf(76, 77, 86, 50, 2, if (keyframe) 1 else 0, 0, 0))
            putLong(sequence); putLong(sequence * 16_667); putShort(320.toShort()); putShort(180.toShort()); putInt(unit.size); put(unit.asByteBuffer())
        }.array().toByteString()
    }

    private fun prefix(bytes: ByteString, at: Int): Int = when {
        at + 4 < bytes.size && bytes[at] == 0.toByte() && bytes[at + 1] == 0.toByte() && bytes[at + 2] == 0.toByte() && bytes[at + 3] == 1.toByte() -> 4
        at + 3 < bytes.size && bytes[at] == 0.toByte() && bytes[at + 1] == 0.toByte() && bytes[at + 2] == 1.toByte() -> 3
        else -> 0
    }
}
