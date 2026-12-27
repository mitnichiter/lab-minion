package dev.labminion.admin.data

import dev.labminion.admin.core.TelemetrySample
import java.io.ByteArrayInputStream
import java.security.KeyStore
import java.security.cert.CertificateException
import java.security.cert.CertificateFactory
import java.security.cert.X509Certificate
import java.time.Instant
import java.util.concurrent.TimeUnit
import javax.net.ssl.SSLContext
import javax.net.ssl.TrustManagerFactory
import javax.net.ssl.X509TrustManager
import okhttp3.OkHttpClient

internal fun registeredCertificateClient(pem: String, endpoint: dev.labminion.admin.core.LanEndpoint? = null): OkHttpClient {
    require(pem.length in 1..16 * 1024 && !pem.contains("PRIVATE KEY")) { "A registered public TLS certificate is required." }
    val factory = CertificateFactory.getInstance("X.509")
    val certificates = factory.generateCertificates(ByteArrayInputStream(pem.toByteArray(Charsets.US_ASCII)))
    require(certificates.size == 1) { "Exactly one registered public TLS certificate is required." }
    val registered = certificates.single() as X509Certificate
    if (endpoint != null) {
        require(registered.subjectAlternativeNames.orEmpty().any { it.size >= 2 && it[0] == 2 && (it[1] as? String)?.equals(endpoint.tlsHost, ignoreCase = true) == true }) {
            "Update the PC agent: its registered TLS certificate needs the stable ${endpoint.tlsHost} hostname."
        }
    }
    val store = KeyStore.getInstance(KeyStore.getDefaultType()).apply { load(null); setCertificateEntry("registered-device", registered) }
    val managers = TrustManagerFactory.getInstance(TrustManagerFactory.getDefaultAlgorithm()).apply { init(store) }
    val delegate = managers.trustManagers.filterIsInstance<X509TrustManager>().single()
    val trust = object : X509TrustManager {
        override fun getAcceptedIssuers(): Array<X509Certificate> = delegate.acceptedIssuers
        override fun checkClientTrusted(chain: Array<X509Certificate>, authType: String) = throw CertificateException("Client certificates are not accepted")
        override fun checkServerTrusted(chain: Array<X509Certificate>, authType: String) {
            if (chain.isEmpty() || !chain[0].encoded.contentEquals(registered.encoded)) {
                throw CertificateException("The device TLS certificate does not match its registered certificate")
            }
            chain[0].checkValidity()
            delegate.checkServerTrusted(chain, authType)
        }
    }
    val tls = SSLContext.getInstance("TLS").apply { init(null, arrayOf(trust), null) }
    val builder = boundedClient().newBuilder().proxy(java.net.Proxy.NO_PROXY).sslSocketFactory(tls.socketFactory, trust)
        .retryOnConnectionFailure(true).pingInterval(5, TimeUnit.SECONDS).readTimeout(12, TimeUnit.SECONDS)
    if (endpoint != null) {
        builder.followRedirects(false).followSslRedirects(false).dns(object : okhttp3.Dns {
            override fun lookup(hostname: String): List<java.net.InetAddress> {
                if (!hostname.equals(endpoint.tlsHost, ignoreCase = true)) throw java.net.UnknownHostException("Unregistered LAN TLS hostname")
                return endpoint.addresses().flatMap { host ->
                    try { java.net.InetAddress.getAllByName(host).toList() } catch (_: java.net.UnknownHostException) { emptyList() }
                }.distinct().take(8).ifEmpty { throw java.net.UnknownHostException("No reachable address was discovered for this PC") }
            }
        })
    }
    // OkHttp's default hostname verifier is deliberately retained on every LAN route.
    return builder.build()
}

internal fun instantMillis(value: String): Long? = try { Instant.parse(value).toEpochMilli() } catch (_: java.time.format.DateTimeParseException) { null }

internal fun validCachedGrant(cached: CachedGrant, now: Long): Boolean {
    val expires = instantMillis(cached.grant.expiresAt) ?: return false
    return now >= cached.issuedAtMillis && now < expires && now - cached.issuedAtMillis < 900_000 && expires - cached.issuedAtMillis <= 900_000
}

/** A late upload or a previous boot cannot replace a newer sample on the same selected PC. */
internal class SampleOrder {
    private var latest: TelemetrySample? = null
    private val seenBoots = LinkedHashSet<String>()
    @Synchronized
    fun accept(sample: TelemetrySample): Boolean {
        val at = instantMillis(sample.observedAt) ?: return false
        val previous = latest
        if (sample.schemaVersion != 1 || sample.deviceId.isBlank() || sample.bootId.isBlank() ||
            sample.sequence < 0 || sample.uptimeSecs < 0 || sample.memoryUsedBytes < 0 || sample.memoryTotalBytes < sample.memoryUsedBytes ||
            sample.cpuPercent?.let { !it.isFinite() || it !in 0.0..100.0 } == true ||
            sample.disks.size > 64 || sample.networks.size > 64 || sample.processes.size > 30) return false
        if (previous != null) {
            if (sample.deviceId != previous.deviceId) return false
            val previousAt = instantMillis(previous.observedAt) ?: return false
            if (sample.bootId == previous.bootId) {
                if (sample.sequence <= previous.sequence || at < previousAt) return false
            } else if (sample.bootId in seenBoots || at <= previousAt) return false
        }
        seenBoots.add(sample.bootId)
        if (seenBoots.size > 16) seenBoots.remove(seenBoots.first())
        latest = sample
        return true
    }
}
