package dev.labminion.admin.ui

import android.view.Surface
import android.view.SurfaceHolder
import android.view.SurfaceView
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.dp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.repeatOnLifecycle
import dev.labminion.admin.core.AdminRepository
import dev.labminion.admin.core.DeviceRecord
import dev.labminion.admin.core.ScreenState
import dev.labminion.admin.video.SurfaceVideoDecoder
import dev.labminion.admin.video.VideoMetrics
import java.util.Locale
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.flow.collectLatest

@Composable
internal fun ScreenViewer(repository: AdminRepository, device: DeviceRecord, now: Long, onClose: () -> Unit) {
    var attempt by remember(device.deviceId) { mutableIntStateOf(0) }
    var surface by remember(device.deviceId) { mutableStateOf<Surface?>(null) }
    val lifecycle = LocalLifecycleOwner.current.lifecycle
    val source by produceState<ScreenState>(ScreenState.Connecting, repository, device.deviceId, device.retiredAt, lifecycle, surface, attempt) {
        val target = surface ?: run {
            value = ScreenState.Unavailable("Waiting for the screen viewing surface.")
            return@produceState
        }
        if (device.retiredAt != null) { value = ScreenState.Unavailable("This computer has been retired."); return@produceState }
        lifecycle.repeatOnLifecycle(Lifecycle.State.STARTED) {
            value = ScreenState.Connecting
            try {
                repository.screen(device.deviceId).collectLatest { state ->
                    value = state
                    if (state is ScreenState.Stream) SurfaceVideoDecoder().decode(state.video, target)
                }
            } catch (cancelled: CancellationException) { throw cancelled }
            catch (error: Exception) { value = ScreenState.Error(error.message ?: "H.264 screen decoding failed.") }
            finally {
                if (value is ScreenState.Stream || value is ScreenState.Connecting) value = ScreenState.Unavailable("Screen viewing stopped. Reopen or reconnect the viewer.")
            }
        }
    }
    val stream = (source as? ScreenState.Stream)?.video
    val metrics = if (stream != null) stream.metrics.collectAsStateWithLifecycle().value else VideoMetrics()
    val fresh = surface?.isValid == true && device.retiredAt == null && lifecycle.currentState.isAtLeast(Lifecycle.State.STARTED) &&
        stream != null && !metrics.stale && !metrics.closed && !metrics.waitingForKeyframe && metrics.lastRenderedNanos != 0L &&
        System.nanoTime() - metrics.lastLivenessNanos in 0..5_000_000_000L
    // The parent's clock ticks even if neither network nor codec delivers new callbacks.
    @Suppress("UNUSED_VARIABLE") val freshnessTick = now
    Column(Modifier.fillMaxSize().verticalScroll(rememberScrollState()).padding(20.dp), verticalArrangement = Arrangement.spacedBy(16.dp)) {
        LabCard {
            Text(device.name, style = MaterialTheme.typography.titleMedium)
            Caption("Read-only LAN H.264 · target up to 1080p / 60 fps, not guaranteed. Closing this page or backgrounding the app ends capture.")
            val ratio = if (metrics.width > 0 && metrics.height > 0) metrics.width.toFloat() / metrics.height else 16f / 9f
            Box(Modifier.fillMaxWidth().aspectRatio(ratio).background(Color.Black)) {
                AndroidView(
                    factory = { context -> SurfaceView(context).apply {
                        holder.addCallback(object : SurfaceHolder.Callback {
                            override fun surfaceCreated(holder: SurfaceHolder) { surface = holder.surface }
                            override fun surfaceChanged(holder: SurfaceHolder, format: Int, width: Int, height: Int) = Unit
                            override fun surfaceDestroyed(holder: SurfaceHolder) { surface = null }
                        })
                    } },
                    modifier = Modifier.fillMaxSize().semantics { contentDescription = "Read-only screen of ${device.name}" },
                )
                if (!fresh) Box(Modifier.fillMaxSize().background(Color.Black))
            }
            when (val state = source) {
                ScreenState.Connecting -> { CircularProgressIndicator(); Text("Requesting an authorized screen session…") }
                is ScreenState.Unavailable -> Text("Screen unavailable: ${state.message}")
                is ScreenState.Error -> Text("Screen error: ${state.message}", color = MaterialTheme.colorScheme.error)
                is ScreenState.Stream -> {
                    Caption(String.format(Locale.ROOT, "Receive %.1f fps · Render %.1f fps · %d × %d", metrics.receiveFps, metrics.renderFps, metrics.width, metrics.height))
                    metrics.encoder?.let { Caption("PC encoder: $it") }
                    Caption("Rendered ${metrics.renderedFrames} frames · discarded ${metrics.droppedFrames} queued/dependent frames")
                    when {
                        metrics.closed -> Text("Screen session ended. The previous image is hidden.")
                        metrics.waitingForKeyframe -> Text("Synchronizing video — requesting a fresh keyframe. Previous image hidden.")
                        !fresh -> Text("No recent rendered frame. The previous image is hidden.", color = MaterialTheme.colorScheme.error)
                        else -> Caption("Live, authorized read-only screen. No remote keyboard or mouse input.")
                    }
                }
            }
            if (source is ScreenState.Error || source is ScreenState.Unavailable || (stream != null && !fresh)) {
                OutlinedButton(onClick = { attempt++ }) { Text("Reconnect viewer") }
            }
            Button(onClick = onClose) { Text("Close viewer") }
        }
    }
}
