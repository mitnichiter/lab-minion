package dev.labminion.admin.data

import java.io.IOException
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.MockWebServer
import okhttp3.tls.HandshakeCertificates
import okhttp3.tls.HeldCertificate
import org.junit.Assert.*
import org.junit.Test

class LanSecurityTest {
    @Test fun cloudRegisteredCertificateAndMatchingHostnameAllowTls() {
        val cert = HeldCertificate.Builder().commonName("lab-pc").addSubjectAlternativeName("localhost").build()
        withServer(cert) { server ->
            server.enqueue(MockResponse().setBody("authorized-device"))
            withClient(registeredCertificateClient(cert.certificatePem())) { client ->
                client.newCall(Request.Builder().url(server.url("/health")).build()).execute().use {
                    assertEquals(200, it.code)
                    assertEquals("authorized-device", it.body!!.string())
                }
            }
        }
    }

    @Test fun registeredCertificateDoesNotBypassIpHostnameMismatch() {
        val cert = HeldCertificate.Builder().commonName("lab-pc").addSubjectAlternativeName("localhost").build()
        withServer(cert) { server ->
            withClient(registeredCertificateClient(cert.certificatePem())) { client ->
                val ipUrl = server.url("/health").newBuilder().host("127.0.0.1").build()
                assertThrows(IOException::class.java) { client.newCall(Request.Builder().url(ipUrl).build()).execute().close() }
            }
        }
    }

    @Test fun matchingHostnameWithDifferentCertificateIsRejected() {
        val registered = HeldCertificate.Builder().addSubjectAlternativeName("localhost").build()
        val impersonator = HeldCertificate.Builder().addSubjectAlternativeName("localhost").build()
        withServer(impersonator) { server ->
            withClient(registeredCertificateClient(registered.certificatePem())) { client ->
                assertThrows(IOException::class.java) { client.newCall(Request.Builder().url(server.url("/health")).build()).execute().close() }
            }
        }
    }

    @Test fun absentPublicCertificateAndPrivateKeyMaterialAreRejected() {
        assertThrows(IllegalArgumentException::class.java) { registeredCertificateClient("") }
        val cert = HeldCertificate.Builder().build()
        assertThrows(IllegalArgumentException::class.java) { registeredCertificateClient(cert.privateKeyPkcs8Pem()) }
    }

    private fun withServer(cert: HeldCertificate, action: (MockWebServer) -> Unit) {
        val tls = HandshakeCertificates.Builder().heldCertificate(cert).build()
        MockWebServer().use { server ->
            server.useHttps(tls.sslSocketFactory(), false)
            server.start()
            action(server)
        }
    }
    private fun withClient(client: OkHttpClient, action: (OkHttpClient) -> Unit) {
        try { action(client) } finally { client.connectionPool.evictAll(); client.dispatcher.executorService.shutdown() }
    }
}
