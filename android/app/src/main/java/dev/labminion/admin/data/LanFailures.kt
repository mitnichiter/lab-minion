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

internal enum class LanFailureCategory(val description: String) {
    PERMISSION_REQUIRED("The PC rejected the screen-view permission. Check the selected computer, device clocks and your screen-view permission."),
    ACCESS_DENIED("The PC denied screen viewing. Check your lab access and whether this computer was retired."),
    ENDPOINT_UNAVAILABLE("This screen endpoint was not found. Check the LAN address and update an older PC agent."),
    VIEWER_LIMIT("The PC's screen viewer limit has been reached. Close another viewer before reconnecting."),
    HTTP_REJECTED("The PC rejected the screen connection. Check the PC agent and try reconnecting."),
    NAME_RESOLUTION("The PC's LAN name could not be resolved. Check its hostname or enter its IP address in Settings."),
    UNREACHABLE("The PC's LAN service could not be reached. Check the address, port, same-network connection and Windows firewall."),
    TIMEOUT("The LAN screen connection timed out. Check the PC's network connection and Windows firewall."),
    TLS_IDENTITY("The PC's TLS identity could not be verified against its registered certificate and hostname. Check that this is the registered PC."),
    TLS_HANDSHAKE("The PC's TLS handshake or certificate validation failed. Check its registered certificate and update the PC agent if needed."),
    PROTOCOL("The PC's screen connection ended with an incomplete or invalid WebSocket exchange. Reconnect and update an older PC agent."),
    DISCONNECTED("The LAN screen connection disconnected. Check the network and reopen the viewer to reconnect."),
}

internal class LanWebSocketFailure(
    val category: LanFailureCategory,
    val httpStatus: Int?,
) : IOException(if (httpStatus == null) category.description else "HTTP $httpStatus: ${category.description}")

internal fun classifyLanWebSocketFailure(error: Throwable, httpStatus: Int? = null): LanWebSocketFailure {
    val status = httpStatus?.takeIf { it in 100..599 && it != 101 }
    val category = when (status) {
        401 -> LanFailureCategory.PERMISSION_REQUIRED
        403 -> LanFailureCategory.ACCESS_DENIED
        404 -> LanFailureCategory.ENDPOINT_UNAVAILABLE
        429 -> LanFailureCategory.VIEWER_LIMIT
        null -> transportFailureCategory(error)
        else -> LanFailureCategory.HTTP_REJECTED
    }
    // Never retain the original exception: its messages or causes can contain credentials and URLs.
    return LanWebSocketFailure(category, status)
}

private fun transportFailureCategory(error: Throwable): LanFailureCategory {
    var cause: Throwable? = error
    var category = LanFailureCategory.DISCONNECTED
    repeat(16) {
        val current = cause ?: return category
        if (current is SSLPeerUnverifiedException) return LanFailureCategory.TLS_IDENTITY
        if (category == LanFailureCategory.DISCONNECTED) {
            category = when (current) {
                is UnknownHostException -> LanFailureCategory.NAME_RESOLUTION
                is ConnectException, is NoRouteToHostException -> LanFailureCategory.UNREACHABLE
                is SocketTimeoutException -> LanFailureCategory.TIMEOUT
                is SSLHandshakeException, is CertificateException -> LanFailureCategory.TLS_HANDSHAKE
                is ProtocolException, is EOFException -> LanFailureCategory.PROTOCOL
                else -> LanFailureCategory.DISCONNECTED
            }
        }
        cause = current.cause
    }
    return category
}
