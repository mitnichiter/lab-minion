package dev.labminion.admin.ui

import android.graphics.Bitmap
import android.graphics.BitmapFactory
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.ui.Modifier
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Button
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.produceState
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.unit.dp
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.lifecycle.repeatOnLifecycle
import dev.labminion.admin.core.AdminRepository
import dev.labminion.admin.core.DeviceRecord
import dev.labminion.admin.core.ScreenState
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.flow.catch
import kotlinx.coroutines.flow.collect
import kotlinx.coroutines.flow.conflate
import kotlinx.coroutines.withContext

private data class DecodedFrame(val bitmap: Bitmap? = null, val received: Long = 0, val error: String? = null)

@Composable
internal fun ScreenViewer(repository: AdminRepository, device: DeviceRecord, now: Long, onClose: () -> Unit) {
    var attempt by remember(device.deviceId) { mutableIntStateOf(0) }
    val lifecycle = LocalLifecycleOwner.current.lifecycle
    val source by produceState<ScreenState>(ScreenState.Connecting, device.deviceId, lifecycle, attempt) {
        lifecycle.repeatOnLifecycle(Lifecycle.State.STARTED) {
            value = ScreenState.Connecting
            try {
                repository.screen(device.deviceId).conflate().catch { error ->
                    if (error is CancellationException) throw error
                    emit(ScreenState.Error(error.message ?: "Screen stream failed"))
                }.collect { value = it }
            } finally {
                if (value is ScreenState.Frame || value is ScreenState.Connecting) {
                    value = ScreenState.Unavailable("Screen stream ended")
                }
            }
        }
    }
    val frame = source as? ScreenState.Frame
    val fresh = frame != null && now - frame.receivedAtMillis in 0..5_000
    val decoded by produceState(DecodedFrame(), frame, fresh) {
        if (!fresh || frame == null) {
            value = DecodedFrame()
        } else {
            value = withContext(Dispatchers.Default) {
                try {
                    val bounds = BitmapFactory.Options().apply { inJustDecodeBounds = true }
                    BitmapFactory.decodeByteArray(frame.jpeg, 0, frame.jpeg.size, bounds)
                    if (bounds.outWidth <= 0 || bounds.outHeight <= 0) DecodedFrame(error = "The agent sent an unreadable JPEG.") else {
                        var sample = 1
                        while (((bounds.outWidth.toLong() + sample - 1) / sample) * ((bounds.outHeight.toLong() + sample - 1) / sample) * 4 > 2 * 1024 * 1024) sample *= 2
                        val options = BitmapFactory.Options().apply { inSampleSize = sample; inPreferredConfig = Bitmap.Config.ARGB_8888 }
                        val bitmap = BitmapFactory.decodeByteArray(frame.jpeg, 0, frame.jpeg.size, options)
                        if (bitmap == null) DecodedFrame(error = "The agent sent an unreadable JPEG.") else DecodedFrame(bitmap, frame.receivedAtMillis)
                    }
                } catch (error: Exception) { DecodedFrame(error = error.message ?: "Could not decode screen frame") }
            }
        }
    }
    Column(androidx.compose.ui.Modifier.fillMaxSize().verticalScroll(rememberScrollState()).padding(20.dp), verticalArrangement = Arrangement.spacedBy(16.dp)) {
        LabCard {
            Text(device.name, style = MaterialTheme.typography.titleMedium)
            Caption("Read-only LAN viewer · up to 2 frames/second. Closing this page or backgrounding the app closes the stream.")
            when (val state = source) {
                is ScreenState.Connecting -> { CircularProgressIndicator(); Text("Requesting a screen session…") }
                is ScreenState.Unavailable -> Text("Screen unavailable: ${state.message}")
                is ScreenState.Error -> Text("Screen error: ${state.message}", color = MaterialTheme.colorScheme.error)
                is ScreenState.Frame -> {
                    if (!fresh) Text("Screen stale — no frame received within 5 seconds. The previous image is hidden.", color = MaterialTheme.colorScheme.error)
                    else {
                        Caption("Frame received ${((now - state.receivedAtMillis) / 1000).coerceAtLeast(0)}s ago")
                        val bitmap = decoded.bitmap
                        if (bitmap != null && decoded.received == state.receivedAtMillis) Image(bitmap.asImageBitmap(), "Read-only screen of ${device.name}", androidx.compose.ui.Modifier.fillMaxWidth().background(Color.Black), contentScale = ContentScale.FillWidth)
                        else if (decoded.error != null) Text(decoded.error!!, color = MaterialTheme.colorScheme.error)
                        else Text("Decoding received frame…")
                    }
                }
            }
            if (source is ScreenState.Error || source is ScreenState.Unavailable || (frame != null && !fresh)) OutlinedButton(onClick = { attempt++ }) { Text("Reconnect viewer") }
            Button(onClick = onClose) { Text("Close viewer") }
        }
    }
}
