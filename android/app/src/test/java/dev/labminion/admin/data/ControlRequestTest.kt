package dev.labminion.admin.data

import dev.labminion.admin.core.ControlGrant
import dev.labminion.admin.core.LanEndpoint
import java.time.Instant
import java.util.concurrent.TimeUnit
import kotlinx.coroutines.runBlocking
import kotlinx.serialization.json.*
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.MockWebServer
import okhttp3.tls.HandshakeCertificates
import okhttp3.tls.HeldCertificate
import org.junit.Assert.*
import org.junit.Test

class ControlRequestTest {
    private val device = "11111111-1111-4111-8111-111111111111"

    @Test fun authenticatedPinnedLanAndCloudBodiesUseIdenticalExplicitCommandIdentityAndPayload() = runBlocking {
        val command = ControlCommand.create(device, true, 45, "Pause €")
        val certificate = HeldCertificate.Builder().addSubjectAlternativeName("$device.labminion.local").build()
        val tls = HandshakeCertificates.Builder().heldCertificate(certificate).build()
        MockWebServer().use { server ->
            server.useHttps(tls.sslSocketFactory(), false)
            server.start()
            server.enqueue(MockResponse().setBody("""{"command_id":"${command.commandId}","status":"applied","expires_at":"2026-12-27T00:01:00Z"}"""))
            val endpoint = LanEndpoint(device, server.hostName, server.port)
            val grant = ControlGrant("scoped-session-lock-grant", Instant.now().plusSeconds(60).toString())
            val result = lanControlRequest(endpoint, certificate.certificatePem(), grant, command.commandId, command)
            assertEquals("applied", result.status)
            val request = checkNotNull(server.takeRequest(1, TimeUnit.SECONDS))
            assertEquals("POST", request.method)
            assertEquals("/v1/commands/lock", request.path)
            assertEquals("Bearer scoped-session-lock-grant", request.getHeader("Authorization"))
            val lanBody = wireJson.parseToJsonElement(request.body.readUtf8()).jsonObject
            val cloudBody = command.cloudPayload()
            assertEquals(setOf("command_id", "duration_secs", "message"), lanBody.keys)
            assertEquals(cloudBody["command_id"], lanBody["command_id"])
            assertEquals(cloudBody["duration_secs"], lanBody["duration_secs"])
            assertEquals(cloudBody["message"], lanBody["message"])
            assertEquals("lock", cloudBody["kind"]!!.jsonPrimitive.content)
            assertEquals(device, cloudBody["device_id"]!!.jsonPrimitive.content)
        }
    }

    @Test fun unlockHasNoLockPayloadAndReceiptLookupUsesSameScopedAuthentication() = runBlocking {
        val command = ControlCommand.create(device, false, 999, "ignored")
        val certificate = HeldCertificate.Builder().addSubjectAlternativeName("$device.labminion.local").build()
        val tls = HandshakeCertificates.Builder().heldCertificate(certificate).build()
        MockWebServer().use { server ->
            server.useHttps(tls.sslSocketFactory(), false)
            server.start()
            server.enqueue(MockResponse().setResponseCode(202).setBody("""{"command_id":"${command.commandId}","status":"queued","expires_at":"2026-12-27T00:01:00Z"}"""))
            server.enqueue(MockResponse().setBody("""{"command_id":"${command.commandId}","status":"failed","expires_at":"2026-12-27T00:01:00Z","error":"No interactive session"}"""))
            val endpoint = LanEndpoint(device, server.hostName, server.port)
            val grant = ControlGrant("scoped-grant", Instant.now().plusSeconds(60).toString())
            assertEquals("queued", lanControlRequest(endpoint, certificate.certificatePem(), grant, command.commandId, command).status)
            val actual = lanControlRequest(endpoint, certificate.certificatePem(), grant, command.commandId)
            assertEquals("failed", actual.status)
            assertEquals("No interactive session", actual.error)
            val unlock = checkNotNull(server.takeRequest(1, TimeUnit.SECONDS))
            assertEquals("/v1/commands/unlock", unlock.path)
            assertEquals(buildJsonObject { put("command_id", command.commandId) }, wireJson.parseToJsonElement(unlock.body.readUtf8()))
            val lookup = checkNotNull(server.takeRequest(1, TimeUnit.SECONDS))
            assertEquals("GET", lookup.method)
            assertEquals("/v1/commands/${command.commandId}", lookup.path)
            assertEquals("Bearer scoped-grant", lookup.getHeader("Authorization"))
        }
    }
}
