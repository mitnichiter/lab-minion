package dev.labminion.admin.data

import dev.labminion.admin.core.CommandReceipt
import kotlinx.coroutines.runBlocking
import kotlinx.serialization.json.*
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.MockWebServer
import org.junit.Assert.*
import org.junit.Test

class AdminCloudTest {
    @Test fun queuedCommandRemainsQueuedUntilStatusReportsActualResult() = runBlocking {
        MockWebServer().use { server ->
            server.enqueue(MockResponse().setBody("""{"command_id":"cmd-a","status":"queued","expires_at":"2026-12-26T10:01:00Z"}"""))
            server.enqueue(MockResponse().setBody("""{"command_id":"cmd-a","status":"failed","expires_at":"2026-12-26T10:01:00Z","error":"No interactive session"}"""))
            val client = boundedClient()
            try {
                val cloud = AdminCloud(server.url("/"), "public-api-key", client)
                val queued = wireJson.decodeFromJsonElement<CommandReceipt>(cloud.action("private-admin-token", "command", buildJsonObject {
                    put("device_id", "pc-a"); put("kind", "lock"); put("duration_secs", 60)
                }))
                assertEquals("queued", queued.status)
                val status = wireJson.decodeFromJsonElement<CommandReceipt>(cloud.action("private-admin-token", "command_status", buildJsonObject { put("command_id", queued.commandId) }))
                assertEquals("failed", status.status)
                assertEquals("No interactive session", status.error)
                val request = server.takeRequest()
                assertEquals("/functions/v1/admin-api", request.path)
                assertEquals("Bearer private-admin-token", request.getHeader("Authorization"))
                assertEquals("public-api-key", request.getHeader("apikey"))
            } finally { client.connectionPool.evictAll(); client.dispatcher.executorService.shutdown() }
        }
    }

    @Test fun expiredAdminAuthorizationIsNotTreatedAsAnEmptyLab() = runBlocking {
        MockWebServer().use { server ->
            server.enqueue(MockResponse().setResponseCode(401).setBody("""{"error":"revoked"}"""))
            val client = boundedClient()
            try {
                try {
                    AdminCloud(server.url("/"), "public", client).action("expired", "snapshot", buildJsonObject {})
                    fail("Expired authorization must fail")
                } catch (error: AuthorizationUnavailable) { assertTrue(error.message!!.contains("provisioned")) }
            } finally { client.connectionPool.evictAll(); client.dispatcher.executorService.shutdown() }
        }
    }

    @Test fun serverErrorDoesNotExposeProviderDetailsOrCredentials() = runBlocking {
        MockWebServer().use { server ->
            server.enqueue(MockResponse().setResponseCode(500).setBody("""{"error":"provider-secret-in-internal-error"}"""))
            val client = boundedClient()
            try {
                try {
                    AdminCloud(server.url("/"), "public", client).action("private-admin-token", "snapshot", buildJsonObject {})
                    fail("Server failure must fail")
                } catch (error: AdminApiException) {
                    assertEquals(500, error.status)
                    assertFalse(error.message!!.contains("provider-secret"))
                    assertFalse(error.message!!.contains("private-admin-token"))
                }
            } finally { client.connectionPool.evictAll(); client.dispatcher.executorService.shutdown() }
        }
    }

    @Test fun redirectsCannotForwardAdministratorTokenToAnotherHost() = runBlocking {
        MockWebServer().use { server ->
            server.enqueue(MockResponse().setResponseCode(307).addHeader("Location", "https://unexpected.invalid/steal"))
            val client = boundedClient()
            try {
                try {
                    AdminCloud(server.url("/"), "public", client).action("private-admin-token", "snapshot", buildJsonObject {})
                    fail("Redirect must not be followed")
                } catch (error: AdminApiException) { assertEquals(307, error.status) }
                assertEquals(1, server.requestCount)
            } finally { client.connectionPool.evictAll(); client.dispatcher.executorService.shutdown() }
        }
    }
}
