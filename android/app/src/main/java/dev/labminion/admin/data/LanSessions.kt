package dev.labminion.admin.data

import android.graphics.BitmapFactory
import dev.labminion.admin.core.*
import java.io.IOException
import java.util.Collections
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicLong
import kotlinx.coroutines.*
import kotlinx.coroutines.channels.BufferOverflow
import kotlinx.coroutines.channels.awaitClose
import kotlinx.coroutines.flow.*
import kotlinx.serialization.json.*
import okhttp3.HttpUrl
import okhttp3.Request
import okhttp3.Response
import okhttp3.WebSocket
import okhttp3.WebSocketListener
import okio.ByteString

@OptIn(ExperimentalCoroutinesApi::class)
internal class LanSessions(
    private val foreground: StateFlow<Boolean>,
    private val snapshot: StateFlow<LabSnapshot?>,
    private val endpoints: StateFlow<Map<String, LanEndpoint>>,
    private val discoveryError: StateFlow<String?>,
    private val grant: suspend (String, List<String>) -> ControlGrant,
) {
    private val sockets = Collections.synchronizedSet(mutableSetOf<WebSocket>())
    private val authorizationEpoch = MutableStateFlow(0L)
    private data class Target(val active: Boolean, val endpoint: LanEndpoint?, val certificate: String?, val registered: Boolean, val epoch: Long, val discoveryError: String?)

    fun closeAll() {
        synchronized(sockets) { sockets.forEach { it.cancel() }; sockets.clear() }
        authorizationEpoch.value++
    }

    private fun target(deviceId: String): Flow<Target> = combine(foreground, snapshot, endpoints, authorizationEpoch, discoveryError) { active, state, addresses, epoch, discoveryIssue ->
        val device = state?.devices?.find { it.deviceId == deviceId && it.retiredAt == null }
        Target(active, addresses[deviceId], device?.tlsCertificatePem, device != null, epoch, if (addresses[deviceId] == null) discoveryIssue else null)
    }.distinctUntilChanged()

    fun telemetry(deviceId: String): Flow<TelemetrySample> = channelFlow {
        val order = SampleOrder()
        target(deviceId).collectLatest { target ->
            if (!target.active || !target.registered || target.certificate.isNullOrBlank() || target.endpoint == null) return@collectLatest
            while (currentCoroutineContext().isActive && foreground.value) {
                try {
                    val access = grant(deviceId, listOf("telemetry:read"))
                    telemetrySocket(target, access, deviceId).collect { sample ->
                        val cloudSample = snapshot.value?.devices?.find { it.deviceId == deviceId }?.latest
                        if ((cloudSample == null || sampleCanReplace(cloudSample, sample)) && order.accept(sample)) send(sample)
                    }
                } catch (cancelled: CancellationException) { throw cancelled }
                catch (_: IOException) { /* Cloud samples remain separately labelled; never emit them as live LAN telemetry. */ }
                catch (_: IllegalArgumentException) { return@collectLatest }
                catch (_: java.security.GeneralSecurityException) { return@collectLatest }
                delay(3_000)
            }
        }
    }.flowOn(Dispatchers.IO)

    private fun telemetrySocket(target: Target, access: ControlGrant, deviceId: String): Flow<TelemetrySample> = callbackFlow {
        val client = registeredCertificateClient(checkNotNull(target.certificate))
        val socket = client.newWebSocket(request(checkNotNull(target.endpoint), "/v1/telemetry/stream", access), object : WebSocketListener() {
            override fun onMessage(webSocket: WebSocket, text: String) {
                if (!foreground.value || text.toByteArray().size > 128 * 1024) { webSocket.cancel(); return }
                try {
                    val sample = wireJson.decodeFromString<TelemetrySample>(text)
                    if (sample.deviceId != deviceId) { close(IOException("The LAN device identity does not match this computer.")); webSocket.cancel(); return }
                    trySend(sample)
                } catch (_: kotlinx.serialization.SerializationException) { close(IOException("The PC sent invalid telemetry.")); webSocket.cancel() }
                catch (_: IllegalArgumentException) { close(IOException("The PC sent invalid telemetry.")); webSocket.cancel() }
            }
            override fun onMessage(webSocket: WebSocket, bytes: ByteString) { close(IOException("Unexpected binary telemetry.")); webSocket.cancel() }
            override fun onFailure(webSocket: WebSocket, t: Throwable, response: Response?) { response?.close(); close(IOException("LAN telemetry disconnected.", t)) }
            override fun onClosed(webSocket: WebSocket, code: Int, reason: String) { close() }
            override fun onClosing(webSocket: WebSocket, code: Int, reason: String) { webSocket.close(code, null); close() }
        })
        sockets.add(socket)
        val expiry = launch { delayUntilExpiry(access); socket.cancel(); close() }
        awaitClose {
            expiry.cancel(); socket.cancel(); sockets.remove(socket)
            client.connectionPool.evictAll(); client.dispatcher.executorService.shutdown()
        }
    }.buffer(1, BufferOverflow.DROP_OLDEST)

    fun screen(deviceId: String): Flow<ScreenState> = channelFlow {
        target(deviceId).collectLatest { target ->
            when {
                !target.active -> send(ScreenState.Unavailable("Screen viewing stops while this app is in the background."))
                !target.registered -> send(ScreenState.Unavailable("This computer is not active in this lab."))
                target.certificate.isNullOrBlank() -> send(ScreenState.Unavailable("LAN viewing is unavailable until this PC registers its public TLS certificate."))
                target.endpoint == null -> send(ScreenState.Unavailable(target.discoveryError ?: "PC not found on this LAN. Enter its hostname or IP address in Settings."))
                else -> {
                    send(ScreenState.Connecting)
                    try {
                        val access = grant(deviceId, listOf("screen:view"))
                        screenSocket(target, access).collect { send(it) }
                        send(ScreenState.Unavailable("Screen session ended. Close and reopen the viewer to reconnect."))
                    } catch (cancelled: CancellationException) { throw cancelled }
                    catch (error: Exception) {
                        val message = if (error is IOException && error !is AdminApiException && error !is AuthorizationUnavailable) {
                            error.message ?: "LAN screen viewing is unavailable."
                        } else safeError(error)
                        send(ScreenState.Error(message))
                    }
                }
            }
        }
    }.buffer(1, BufferOverflow.DROP_OLDEST).flowOn(Dispatchers.IO)

    private fun screenSocket(target: Target, access: ControlGrant): Flow<ScreenState> = callbackFlow {
        val client = registeredCertificateClient(checkNotNull(target.certificate))
        val ready = AtomicBoolean(false)
        var hasFormat = false
        val lastFrameAt = AtomicLong(0L)
        val socket = client.newWebSocket(request(checkNotNull(target.endpoint), "/v1/screen", access), object : WebSocketListener() {
            override fun onMessage(webSocket: WebSocket, text: String) {
                if (!foreground.value) { webSocket.cancel(); return }
                if (text.length > 4096) { close(IOException("Invalid screen session message.")); webSocket.cancel(); return }
                try {
                    val session = wireJson.parseToJsonElement(text).jsonObject
                    if (session["type"]?.jsonPrimitive?.content != "session") throw IOException("Invalid screen session message.")
                    session["format"]?.let { hasFormat = it.jsonPrimitive.content == "image/jpeg" }
                    ready.set(session["session_ready"]?.jsonPrimitive?.booleanOrNull == true && hasFormat)
                    lastFrameAt.set(System.currentTimeMillis())
                    trySend(if (ready.get()) ScreenState.Connecting else ScreenState.Unavailable("The interactive Windows session is unavailable or its monitoring notice has not been acknowledged."))
                } catch (_: Exception) { ready.set(false); close(IOException("The PC sent an invalid screen session.")); webSocket.cancel() }
            }
            override fun onMessage(webSocket: WebSocket, bytes: ByteString) {
                if (!foreground.value || !ready.get() || !hasFormat) return
                if (bytes.size > MAX_FRAME_BYTES || bytes.size < 4 || bytes[0] != 0xff.toByte() || bytes[1] != 0xd8.toByte()) {
                    ready.set(false); close(IOException("The screen frame exceeds the 2 MiB safety limit or is not JPEG.")); webSocket.cancel(); return
                }
                val jpeg = bytes.toByteArray()
                val bounds = BitmapFactory.Options().apply { inJustDecodeBounds = true }
                BitmapFactory.decodeByteArray(jpeg, 0, jpeg.size, bounds)
                if (bounds.outWidth <= 0 || bounds.outHeight <= 0 || bounds.outWidth > 1280 || bounds.outWidth.toLong() * bounds.outHeight > 8_000_000) {
                    ready.set(false); close(IOException("The PC sent an invalid screen frame.")); webSocket.cancel(); return
                }
                val receivedAt = System.currentTimeMillis()
                lastFrameAt.set(receivedAt)
                trySend(ScreenState.Frame(jpeg, receivedAt))
            }
            override fun onFailure(webSocket: WebSocket, t: Throwable, response: Response?) {
                ready.set(false); response?.close(); close(IOException("Screen viewing disconnected. Check the registered TLS certificate and hostname.", t))
            }
            override fun onClosing(webSocket: WebSocket, code: Int, reason: String) { ready.set(false); webSocket.close(code, null); close() }
            override fun onClosed(webSocket: WebSocket, code: Int, reason: String) { ready.set(false); close() }
        })
        sockets.add(socket)
        val expiry = launch { delayUntilExpiry(access); ready.set(false); socket.cancel(); close() }
        val stale = launch {
            while (isActive) {
                delay(1_000)
                if (ready.get() && System.currentTimeMillis() - lastFrameAt.get() > 5_000) {
                    trySend(ScreenState.Unavailable("No recent screen frame. Waiting for the Windows session."))
                }
            }
        }
        awaitClose {
            ready.set(false); expiry.cancel(); stale.cancel(); socket.cancel(); sockets.remove(socket)
            client.connectionPool.evictAll(); client.dispatcher.executorService.shutdown()
        }
    }.buffer(1, BufferOverflow.DROP_OLDEST)

    private suspend fun delayUntilExpiry(access: ControlGrant) {
        val remaining = (instantMillis(access.expiresAt) ?: 0) - System.currentTimeMillis()
        delay(remaining.coerceIn(0, 900_000))
    }

    private fun request(endpoint: LanEndpoint, path: String, access: ControlGrant): Request {
        val url = HttpUrl.Builder().scheme("https").host(endpoint.host).port(endpoint.port).encodedPath(path).build()
        return Request.Builder().url(url).header("Authorization", "Bearer ${access.token}").build()
    }

    private companion object { const val MAX_FRAME_BYTES = 2 * 1024 * 1024 }
}
