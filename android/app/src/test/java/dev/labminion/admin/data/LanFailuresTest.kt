package dev.labminion.admin.data

import java.io.EOFException
import java.io.IOException
import java.net.ConnectException
import java.net.NoRouteToHostException
import java.net.ProtocolException
import java.net.SocketTimeoutException
import java.net.UnknownHostException
import java.security.cert.CertificateException
import javax.net.ssl.SSLHandshakeException
import javax.net.ssl.SSLPeerUnverifiedException
import org.junit.Assert.*
import org.junit.Test

class LanFailuresTest {
    @Test fun handshakeRejectionsExplainPermissionRetirementEndpointAndViewerLimit() {
        val cases = listOf(
            Triple(401, LanFailureCategory.PERMISSION_REQUIRED, "permission"),
            Triple(403, LanFailureCategory.ACCESS_DENIED, "retired"),
            Triple(404, LanFailureCategory.ENDPOINT_UNAVAILABLE, "older PC agent"),
            Triple(429, LanFailureCategory.VIEWER_LIMIT, "viewer limit"),
            Triple(502, LanFailureCategory.HTTP_REJECTED, "rejected"),
        )
        for ((status, category, explanation) in cases) {
            val failure = classifyLanWebSocketFailure(ProtocolException("Expected HTTP 101"), status)
            assertEquals(category, failure.category)
            assertEquals(status, failure.httpStatus)
            assertTrue(failure.message!!.contains("HTTP $status"))
            assertTrue(failure.message!!.contains(explanation))
        }
    }

    @Test fun transportFailuresExplainTheirActualCategoryEvenThroughNestedCauses() {
        val cases = listOf(
            Triple(UnknownHostException(), LanFailureCategory.NAME_RESOLUTION, "could not be resolved"),
            Triple(ConnectException(), LanFailureCategory.UNREACHABLE, "could not be reached"),
            Triple(NoRouteToHostException(), LanFailureCategory.UNREACHABLE, "could not be reached"),
            Triple(SocketTimeoutException(), LanFailureCategory.TIMEOUT, "timed out"),
            Triple(SSLPeerUnverifiedException("untrusted detail"), LanFailureCategory.TLS_IDENTITY, "TLS identity"),
            Triple(SSLHandshakeException("untrusted detail"), LanFailureCategory.TLS_HANDSHAKE, "TLS handshake"),
            Triple(CertificateException(), LanFailureCategory.TLS_HANDSHAKE, "certificate validation"),
            Triple(ProtocolException(), LanFailureCategory.PROTOCOL, "WebSocket exchange"),
            Triple(EOFException(), LanFailureCategory.PROTOCOL, "incomplete"),
            Triple(IOException(), LanFailureCategory.DISCONNECTED, "disconnected"),
        )
        for ((cause, category, explanation) in cases) {
            val failure = classifyLanWebSocketFailure(IOException("wrapper", IOException("wrapper", cause)))
            assertEquals(category, failure.category)
            assertNull(failure.httpStatus)
            assertTrue(failure.message!!.contains(explanation))
        }
    }

    @Test fun nestedPeerIdentityFailureIsNotMisreportedAsGenericTlsHandshake() {
        val handshake = SSLHandshakeException("handshake").apply {
            initCause(SSLPeerUnverifiedException("hostname detail"))
        }
        assertEquals(LanFailureCategory.TLS_IDENTITY, classifyLanWebSocketFailure(handshake).category)
    }

    @Test fun handshakeStatusTakesPrecedenceOverGenericWebSocketProtocolFailure() {
        val failure = classifyLanWebSocketFailure(IOException("wrapper", EOFException()), 403)
        assertEquals(LanFailureCategory.ACCESS_DENIED, failure.category)
        assertEquals(403, failure.httpStatus)
    }

    @Test fun exceptionsHeadersTokensUrlsAndResponseTextNeverEscapeIntoDisplayedFailures() {
        val secret = "private-token-123"
        val untrusted = "Authorization: Bearer $secret https://user:password@pc.invalid/v2/screen?token=$secret response-body-secret " + "x".repeat(10_000)
        val errors = listOf(
            IOException(untrusted),
            UnknownHostException(untrusted),
            ConnectException(untrusted),
            SSLPeerUnverifiedException(untrusted),
            IOException(untrusted, SSLHandshakeException(untrusted).apply { initCause(CertificateException(untrusted)) }),
            ProtocolException(untrusted),
        )
        for (error in errors) {
            for (status in listOf(null, 401, 403, 404, 429, 500)) {
                val failure = classifyLanWebSocketFailure(error, status)
                val displayed = failure.message!!
                assertTrue(displayed.length < 256)
                for (sensitive in listOf(secret, "Authorization", "Bearer", "password", "pc.invalid", "response-body-secret")) {
                    assertFalse(displayed.contains(sensitive))
                    assertFalse(failure.toString().contains(sensitive))
                }
                assertNull(failure.cause)
            }
        }
    }

    @Test fun cyclicCauseChainsAreBoundedAndStillProduceSafeReconnectAdvice() {
        val first = IOException("secret-one")
        val second = IOException("secret-two")
        first.initCause(second)
        second.initCause(first)
        val failure = classifyLanWebSocketFailure(first)
        assertEquals(LanFailureCategory.DISCONNECTED, failure.category)
        assertTrue(failure.message!!.contains("reconnect"))
        assertFalse(failure.message!!.contains("secret"))
    }

    @Test fun successfulUpgradeAndInvalidStatusValuesDoNotMasqueradeAsHttpRejections() {
        for (status in listOf(101, -1, Int.MAX_VALUE)) {
            val failure = classifyLanWebSocketFailure(SocketTimeoutException(), status)
            assertEquals(LanFailureCategory.TIMEOUT, failure.category)
            assertFalse(failure.message!!.contains("HTTP"))
        }
    }
}
