package dev.labminion.admin.data

import dev.labminion.admin.core.*
import dev.labminion.admin.video.VideoProtocol
import dev.labminion.admin.video.VideoStream
import java.io.IOException
import java.util.Collections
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
        val client = registeredCertificateClient(checkNotNull(target.certificate), checkNotNull(target.endpoint))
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
                        screenSocket(target, access, deviceId).collect { send(it) }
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

    private fun screenSocket(target: Target, access: ControlGrant, deviceId: String): Flow<ScreenState> = callbackFlow {
        val client = registeredCertificateClient(checkNotNull(target.certificate), checkNotNull(target.endpoint))
        val lock = Any()
        var video: VideoStream? = null
        var captureStarted = false
        val socket = client.newWebSocket(request(checkNotNull(target.endpoint), "/v2/screen", access), object : WebSocketListener() {
            override fun onMessage(webSocket: WebSocket, text: String) {
                if (!foreground.value) { webSocket.cancel(); return }
                try {
                    val heartbeat = VideoProtocol.heartbeat(text)
                    if (heartbeat != null) {
                        synchronized(lock) {
                            val current = video
                            if (current != null) {
                                require(current.streamId == heartbeat.streamId) { "Heartbeat identity does not match the authorized screen stream." }
                                if (heartbeat.ready && heartbeat.captureActive) {
                                    captureStarted = true
                                    current.alive()
                                } else if (captureStarted) {
                                    current.close(); video = null
                                    trySend(ScreenState.Unavailable("The Windows screen helper is not actively capturing. Check its signed-in session and monitoring notice."))
                                }
                            }
                        }
                        return
                    }
                    val session = VideoProtocol.session(text, deviceId)
                    synchronized(lock) {
                        if (!session.ready) {
                            video?.close(); video = null
                            trySend(ScreenState.Unavailable(session.error ?: "The Windows helper is not ready. Sign in to Windows and acknowledge its monitoring notice."))
                        } else if (video?.streamId != session.streamId) {
                            video?.close()
                            val next = VideoStream(session.streamId, session.encoder, keyframeRequest = {
                                if (!webSocket.send("{\"type\":\"request_keyframe\"}")) webSocket.cancel()
                            })
                            video = next
                            captureStarted = false
                            trySend(ScreenState.Stream(next))
                            next.alive()
                        } else {
                            video?.updateEncoder(session.encoder)
                        }
                    }
                } catch (error: Exception) {
                    synchronized(lock) { video?.close(); video = null }
                    close(IOException(error.message ?: "The PC sent an invalid v2 screen session.", error)); webSocket.cancel()
                }
            }
            override fun onMessage(webSocket: WebSocket, bytes: ByteString) {
                if (!foreground.value) { webSocket.cancel(); return }
                try {
                    synchronized(lock) {
                        val stream = video ?: throw IOException("Video arrived before an authorized ready session.")
                        stream.offer(VideoProtocol.decode(bytes))
                        captureStarted = true
                    }
                } catch (error: Exception) {
                    synchronized(lock) { video?.close(); video = null }
                    close(IOException(error.message ?: "The PC sent an invalid H.264 screen packet.", error)); webSocket.cancel()
                }
            }
            override fun onFailure(webSocket: WebSocket, t: Throwable, response: Response?) {
                synchronized(lock) { video?.close(); video = null }
                response?.close(); close(IOException("Screen viewing disconnected. Check the PC helper, registered TLS certificate and hostname.", t))
            }
            override fun onClosing(webSocket: WebSocket, code: Int, reason: String) {
                synchronized(lock) { video?.close(); video = null }
                webSocket.close(code, null); close()
            }
            override fun onClosed(webSocket: WebSocket, code: Int, reason: String) {
                synchronized(lock) { video?.close(); video = null }; close()
            }
        })
        sockets.add(socket)
        val expiry = launch {
            delayUntilExpiry(access)
            synchronized(lock) { video?.close(); video = null }
            socket.cancel(); close()
        }
        val stale = launch { while (isActive) { delay(1_000); synchronized(lock) { video?.tick() } } }
        awaitClose {
            synchronized(lock) { video?.close(); video = null }
            expiry.cancel(); stale.cancel(); socket.cancel(); sockets.remove(socket)
            client.connectionPool.evictAll(); client.dispatcher.executorService.shutdown()
        }
    }.buffer(1, BufferOverflow.DROP_OLDEST)

    private suspend fun delayUntilExpiry(access: ControlGrant) {
        val remaining = (instantMillis(access.expiresAt) ?: 0) - System.currentTimeMillis()
        delay(remaining.coerceIn(0, 900_000))
    }

    private fun request(endpoint: LanEndpoint, path: String, access: ControlGrant): Request {
        val url = HttpUrl.Builder().scheme("https").host(endpoint.tlsHost).port(endpoint.port).encodedPath(path).build()
        return Request.Builder().url(url).header("Authorization", "Bearer ${access.token}").build()
    }

}
