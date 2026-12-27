package dev.labminion.admin.data

import java.io.IOException
import java.net.InetSocketAddress
import java.net.Proxy
import java.net.ProxySelector
import java.net.SocketAddress
import java.net.URI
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

    @Test fun canonicalDeviceIdentitySurvivesAddressChangesAndTriesAlternativeRoutes() {
        val endpoint = dev.labminion.admin.core.LanEndpoint("2d254afa-bffa-4e5b-90ce-344850b92805", "127.0.0.2", alternateHosts = listOf("127.0.0.1"))
        val cert = HeldCertificate.Builder().addSubjectAlternativeName(endpoint.tlsHost).build()
        withServer(cert) { server ->
            server.enqueue(MockResponse().setBody("pinned-canonical-device"))
            withClient(registeredCertificateClient(cert.certificatePem(), endpoint.copy(port = server.port))) { client ->
                val url = server.url("/v2/screen").newBuilder().host(endpoint.tlsHost).build()
                client.newCall(Request.Builder().url(url).build()).execute().use { response ->
                    assertEquals("pinned-canonical-device", response.body!!.string())
                }
                assertThrows(java.net.UnknownHostException::class.java) { client.dns.lookup("unregistered.example") }
            }
        }
    }

    @Test fun canonicalLanTlsIgnoresInheritedProxySelector() {
        val endpoint = dev.labminion.admin.core.LanEndpoint("2d254afa-bffa-4e5b-90ce-344850b92805", "127.0.0.1")
        val cert = HeldCertificate.Builder().addSubjectAlternativeName(endpoint.tlsHost).build()
        MockWebServer().use { proxy ->
            proxy.start()
            proxy.enqueue(MockResponse().setResponseCode(502))
            val selector = object : ProxySelector() {
                override fun select(uri: URI): List<Proxy> =
                    listOf(Proxy(Proxy.Type.HTTP, InetSocketAddress("127.0.0.1", proxy.port)))
                override fun connectFailed(uri: URI, address: SocketAddress, failure: IOException) {}
            }
            withServer(cert) { server ->
                server.enqueue(MockResponse().setBody("direct-pinned-device"))
                val client = registeredCertificateClient(cert.certificatePem(), endpoint.copy(port = server.port))
                    .newBuilder().proxySelector(selector).build()
                withClient(client) {
                    val url = server.url("/v2/screen").newBuilder().host(endpoint.tlsHost).build()
                    it.newCall(Request.Builder().url(url).build()).execute().use { response ->
                        assertEquals(200, response.code)
                        assertEquals("direct-pinned-device", response.body!!.string())
                    }
                }
                assertEquals(0, proxy.requestCount)
            }
        }
    }

    @Test fun legacyCertificateWithoutCanonicalSanRequiresPcUpdateRatherThanBypassingHostname() {
        val endpoint = dev.labminion.admin.core.LanEndpoint("2d254afa-bffa-4e5b-90ce-344850b92805", "127.0.0.1")
        val old = HeldCertificate.Builder().addSubjectAlternativeName("localhost").build()
        val error = assertThrows(IllegalArgumentException::class.java) { registeredCertificateClient(old.certificatePem(), endpoint) }
        assertTrue(error.message!!.contains("Update the PC agent"))
    }

    @Test fun localSubnetPreferenceDoesNotTreatVirtualAdapterOrIpv6AsTrusted() {
        val wifi = byteArrayOf(192.toByte(), 168.toByte(), 1, 10)
        assertEquals(24, matchingNetworkPrefix(byteArrayOf(192.toByte(), 168.toByte(), 1, 90), wifi, 24))
        assertEquals(0, matchingNetworkPrefix(byteArrayOf(100, 80, 1, 90), wifi, 24))
        assertEquals(0, matchingNetworkPrefix(ByteArray(16), wifi, 24))
        assertEquals(0, matchingNetworkPrefix(wifi, wifi, 0))
        val v6 = ByteArray(16).apply { this[0] = 0x20; this[1] = 1 }
        assertEquals(64, matchingNetworkPrefix(v6.copyOf().apply { this[15] = 9 }, v6, 64))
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
