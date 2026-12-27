package dev.labminion.admin.data

import dev.labminion.admin.core.*
import dev.labminion.admin.video.TestVideoWire
import dev.labminion.admin.video.VideoStream
import java.time.Instant
import kotlinx.coroutines.*
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.collect
import kotlinx.coroutines.flow.first
import okhttp3.Response
import okhttp3.WebSocket
import okhttp3.WebSocketListener
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.MockWebServer
import okhttp3.tls.HandshakeCertificates
import okhttp3.tls.HeldCertificate
import org.junit.Assert.*
import org.junit.Test

class LanVideoLifecycleTest {
    @Test fun deniedTlsWebSocketUpgradeReportsHttpStatusRatherThanCertificateOrHelperFailure() = runBlocking {
        val endpoint = LanEndpoint(TestVideoWire.DEVICE, "127.0.0.1")
        val cert = HeldCertificate.Builder().addSubjectAlternativeName(endpoint.tlsHost).build()
        MockWebServer().use { server ->
            server.useHttps(HandshakeCertificates.Builder().heldCertificate(cert).build().sslSocketFactory(), false)
            server.enqueue(MockResponse().setResponseCode(403).setBody("private-response-body"))
            server.start()
            val snapshot = MutableStateFlow<LabSnapshot?>(LabSnapshot("lab", "Lab", Instant.now().toString(), devices = listOf(
                DeviceRecord(TestVideoWire.DEVICE, "PC", Instant.now().toString(), tlsCertificatePem = cert.certificatePem()),
            )))
            val sessions = LanSessions(
                MutableStateFlow(true), snapshot,
                MutableStateFlow(mapOf(TestVideoWire.DEVICE to endpoint.copy(port = server.port))),
                MutableStateFlow(null),
            ) { _, _ -> ControlGrant("private-screen-grant", Instant.now().plusSeconds(30).toString()) }
            try {
                val failure = withTimeout(5_000) {
                    sessions.screen(TestVideoWire.DEVICE).first { it is ScreenState.Error }
                } as ScreenState.Error
                assertTrue(failure.message.contains("HTTP 403"))
                assertTrue(failure.message.contains("denied"))
                assertFalse(failure.message.contains("certificate", ignoreCase = true))
                assertFalse(failure.message.contains("helper", ignoreCase = true))
                assertFalse(failure.message.contains("private-response-body"))
                assertFalse(failure.message.contains("private-screen-grant"))
            } finally {
                sessions.closeAll()
            }
        }
    }

    @Test fun backgroundCancelsAuthorizedCaptureAndRetiresItsBufferedPictures() = lifecycleCase { foreground, _, _ -> foreground.value = false }
    @Test fun deviceRetirementCancelsAuthorizedCaptureAndRetiresItsBufferedPictures() = lifecycleCase { _, snapshot, _ ->
        snapshot.value = snapshot.value!!.let { state -> state.copy(devices = state.devices.map { it.copy(retiredAt = Instant.now().toString()) }) }
    }
    @Test fun grantExpiryCancelsCaptureWithoutWaitingForNewCloudSnapshot() = lifecycleCase(expiryMillis = 600) { _, _, _ -> Unit }
    @Test fun viewerCollectionCancellationClosesSocketAndEncodedQueue() = lifecycleCase { _, _, collection -> collection.cancel() }
    @Test fun inactiveStartupHeartbeatPreservesTheAuthorizedStreamUntilTheProducerOpens() = startupHeartbeatCase(true)
    @Test fun notYetReadyStartupHeartbeatDoesNotTurnTheFirstPictureIntoBinaryBeforeReady() = startupHeartbeatCase(false)

    @Test fun sameIdentityStatusPreservesDecoderGenerationAndActiveCaptureLossHidesVideoImmediately() = lifecycleCase(
        inspect = { stream, socket ->
            val first = awaitPacket(stream)
            stream.rendered(first.generation)
            assertFalse(stream.metrics.value.stale)
            socket.send(TestVideoWire.heartbeat())
            socket.send(TestVideoWire.status().dropLast(1) + ",\"encoder_mode\":\"hardware-media-foundation\"}")
            socket.send(TestVideoWire.packet(1uL, false))
            val next = awaitPacket(stream)
            assertEquals(1uL, next.packet.sequence)
            assertEquals(first.generation, next.generation)
            assertFalse(stream.metrics.value.closed)
            assertEquals("hardware-media-foundation", stream.metrics.value.encoder)
            socket.send(TestVideoWire.heartbeat(active = false))
            withTimeout(2_000) { while (!stream.metrics.value.closed) delay(5) }
            assertTrue(stream.metrics.value.stale)
            assertNull(stream.poll())
        },
    ) { foreground, _, _ -> foreground.value = false }

    @Test fun heartbeatForAnotherStreamClosesTheAuthorizedPicturesRatherThanExtendingTheirLiveness() = lifecycleCase(
        inspect = { stream, socket ->
            val first = awaitPacket(stream)
            stream.rendered(first.generation)
            socket.send(TestVideoWire.heartbeat(stream = "4a0097be-a490-4ed1-ab47-a83701aa1b31"))
        },
    ) { _, _, _ -> Unit }

    @Test fun peerDisconnectClosesTheStreamAndRetiresItsBufferedPictures() = lifecycleCase(
        inspect = { _, socket -> socket.close(1000, null); Unit },
    ) { _, _, _ -> Unit }

    private fun startupHeartbeatCase(ready: Boolean) = lifecycleCase(
        initialHeartbeatReady = ready,
        inspect = { stream, _ ->
            val first = awaitPacket(stream)
            assertEquals(0uL, first.packet.sequence)
            stream.rendered(first.generation)
            assertFalse(stream.metrics.value.closed)
            assertFalse(stream.metrics.value.stale)
        },
    ) { foreground, _, _ -> foreground.value = false }

    private suspend fun awaitPacket(stream: VideoStream) = withTimeout(2_000) {
        var next = stream.poll()
        while (next == null) { delay(5); next = stream.poll() }
        checkNotNull(next)
    }

    private fun lifecycleCase(
        expiryMillis: Long = 30_000,
        initialHeartbeatReady: Boolean? = null,
        inspect: suspend (VideoStream, WebSocket) -> Unit = { _, _ -> },
        stop: (MutableStateFlow<Boolean>, MutableStateFlow<LabSnapshot?>, Job) -> Unit,
    ) = runBlocking {
        val endpoint = LanEndpoint(TestVideoWire.DEVICE, "127.0.0.1")
        val cert = HeldCertificate.Builder().addSubjectAlternativeName(endpoint.tlsHost).build()
        MockWebServer().use { server ->
            server.useHttps(HandshakeCertificates.Builder().heldCertificate(cert).build().sslSocketFactory(), false)
            val disconnected = CompletableDeferred<Unit>()
            val peer = CompletableDeferred<WebSocket>()
            server.enqueue(MockResponse().withWebSocketUpgrade(object : WebSocketListener() {
                override fun onOpen(webSocket: WebSocket, response: Response) {
                    webSocket.send(TestVideoWire.status())
                    if (initialHeartbeatReady != null) webSocket.send(TestVideoWire.heartbeat(ready = initialHeartbeatReady, active = false))
                    webSocket.send(TestVideoWire.packet())
                    peer.complete(webSocket)
                }
                override fun onFailure(webSocket: WebSocket, t: Throwable, response: Response?) { disconnected.complete(Unit) }
                override fun onClosing(webSocket: WebSocket, code: Int, reason: String) { disconnected.complete(Unit); webSocket.close(code, null) }
                override fun onClosed(webSocket: WebSocket, code: Int, reason: String) { disconnected.complete(Unit) }
            }))
            server.start()
            val foreground = MutableStateFlow(true)
            val snapshot = MutableStateFlow<LabSnapshot?>(LabSnapshot("lab", "Lab", Instant.now().toString(), devices = listOf(
                DeviceRecord(TestVideoWire.DEVICE, "PC", Instant.now().toString(), tlsCertificatePem = cert.certificatePem()),
            )))
            val sessions = LanSessions(foreground, snapshot, MutableStateFlow(mapOf(TestVideoWire.DEVICE to endpoint.copy(port = server.port))), MutableStateFlow(null)) { _, scopes ->
                assertEquals(listOf("screen:view"), scopes)
                ControlGrant("scoped-screen-grant", Instant.now().plusMillis(expiryMillis).toString())
            }
            val ready = CompletableDeferred<VideoStream>()
            val collection = launch {
                sessions.screen(TestVideoWire.DEVICE).collect { state ->
                    if (state is ScreenState.Stream) ready.complete(state.video)
                    if (state is ScreenState.Error && !ready.isCompleted) ready.completeExceptionally(AssertionError(state.message))
                }
            }
            try {
                val stream = withTimeout(5_000) { ready.await() }
                inspect(stream, withTimeout(2_000) { peer.await() })
                stop(foreground, snapshot, collection)
                withTimeout(5_000) { disconnected.await() }
                withTimeout(2_000) { while (!stream.metrics.value.closed) delay(5) }
                assertNull(stream.poll())
                assertTrue(stream.metrics.value.stale)
            } finally {
                collection.cancelAndJoin(); sessions.closeAll()
            }
        }
    }
}
