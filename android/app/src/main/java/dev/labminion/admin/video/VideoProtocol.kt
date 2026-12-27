package dev.labminion.admin.video

import java.io.IOException
import java.util.UUID
import kotlinx.serialization.json.*
import okio.ByteString

/** One complete Annex-B access unit; keeps the immutable WebSocket packet without a payload copy. */
data class VideoPacket(
    val sequence: ULong,
    val presentationTimeUs: Long,
    val width: Int,
    val height: Int,
    val keyframe: Boolean,
    val bytes: ByteString,
    val payloadOffset: Int = VideoProtocol.HEADER_BYTES,
) {
    val payloadSize: Int get() = bytes.size - payloadOffset
}

data class VideoSession(val streamId: String, val ready: Boolean, val encoder: String?, val error: String?)
data class VideoHeartbeat(val streamId: String, val ready: Boolean, val captureActive: Boolean)

object VideoProtocol {
    const val HEADER_BYTES = 32
    const val MAX_PAYLOAD_BYTES = 2 * 1024 * 1024
    const val MAX_WIDTH = 1920
    const val MAX_HEIGHT = 1080
    const val MAX_FPS = 60

    fun heartbeat(text: String): VideoHeartbeat? {
        require(text.length <= 4096) { "Screen session status is too large." }
        val status = Json.parseToJsonElement(text).jsonObject
        if (status["type"]?.jsonPrimitive?.contentOrNull != "stream_heartbeat") return null
        val id = status["stream_id"]?.jsonPrimitive?.contentOrNull ?: throw IOException("Missing heartbeat stream identity.")
        require(UUID.fromString(id).toString() == id.lowercase()) { "Invalid heartbeat stream identity." }
        val ready = status["session_ready"]?.jsonPrimitive?.booleanOrNull ?: throw IOException("Invalid heartbeat readiness.")
        val active = status["capture_active"]?.jsonPrimitive?.booleanOrNull ?: throw IOException("Invalid heartbeat capture state.")
        return VideoHeartbeat(id, ready, active)
    }

    fun session(text: String, deviceId: String): VideoSession {
        require(text.length <= 4096) { "Screen session status is too large." }
        val status = Json.parseToJsonElement(text).jsonObject
        fun string(key: String) = status[key]?.jsonPrimitive?.contentOrNull
        fun number(key: String) = status[key]?.jsonPrimitive?.intOrNull
        require(string("type") == "session_status" && number("protocol_version") == 2 && string("device_id") == deviceId) { "Update the PC helper: an authenticated v2 screen session is required." }
        require(string("format") == "video/avc" && string("framing") == "annex-b" &&
            (number("max_width") ?: -1) in 2..MAX_WIDTH && (number("max_height") ?: -1) in 2..MAX_HEIGHT &&
            (number("max_fps") ?: -1) in 1..MAX_FPS && (number("bitrate_bps") ?: -1) in 1..6_000_000) { "Invalid H.264 screen session limits." }
        val streamId = string("stream_id") ?: throw IOException("Missing video stream identity.")
        require(UUID.fromString(streamId).toString() == streamId.lowercase()) { "Invalid video stream identity." }
        val ready = status["session_ready"]?.jsonPrimitive?.booleanOrNull ?: throw IOException("Missing screen readiness.")
        val error = string("error")
        require(error == null || error.length <= 512) { "Screen failure status is too large." }
        return VideoSession(streamId, ready, string("encoder_mode")?.take(80), error)
    }

    fun decode(bytes: ByteString): VideoPacket {
        require(bytes.size in (HEADER_BYTES + 1)..(HEADER_BYTES + MAX_PAYLOAD_BYTES)) { "Screen packet exceeds its bounded size." }
        require(bytes[0] == 76.toByte() && bytes[1] == 77.toByte() && bytes[2] == 86.toByte() && bytes[3] == 50.toByte() &&
            bytes[4] == 2.toByte() && (bytes[5].toInt() and 0xfe) == 0 && bytes[6] == 0.toByte() && bytes[7] == 0.toByte()) { "Invalid v2 screen packet header." }
        fun u16(at: Int) = ((bytes[at].toInt() and 255) shl 8) or (bytes[at + 1].toInt() and 255)
        fun u64(at: Int): ULong { var value = 0uL; repeat(8) { value = (value shl 8) or (bytes[at + it].toULong() and 255uL) }; return value }
        val size = u64(24) and 0xffffffffuL
        val width = u16(24)
        val height = u16(26)
        require(width in 2..MAX_WIDTH && height in 2..MAX_HEIGHT && width % 2 == 0 && height % 2 == 0 && width.toLong() * height <= 2_073_600) { "Invalid screen frame dimensions." }
        require(size == (bytes.size - HEADER_BYTES).toULong()) { "Screen payload length does not match its header." }
        val pts = u64(16)
        require(pts <= Long.MAX_VALUE.toULong()) { "Screen presentation timestamp is out of range." }
        val keyframe = bytes[5].toInt() == 1
        validateAnnexB(bytes, HEADER_BYTES, keyframe, width, height)
        return VideoPacket(u64(8), pts.toLong(), width, height, keyframe, bytes)
    }

    fun validateAnnexB(bytes: ByteString, offset: Int, keyframe: Boolean, width: Int, height: Int) {
        var at = offset
        var sps = false; var pps = false; var idr = false; var picture = false
        fun prefix(index: Int): Int = when {
            index + 3 < bytes.size && bytes[index] == 0.toByte() && bytes[index + 1] == 0.toByte() && bytes[index + 2] == 0.toByte() && bytes[index + 3] == 1.toByte() -> 4
            index + 2 < bytes.size && bytes[index] == 0.toByte() && bytes[index + 1] == 0.toByte() && bytes[index + 2] == 1.toByte() -> 3
            else -> 0
        }
        require(prefix(at) != 0) { "Screen payload must be Annex-B H.264." }
        while (at < bytes.size) {
            val length = prefix(at)
            require(length != 0 && at + length < bytes.size) { "Empty H.264 NAL unit." }
            val header = bytes[at + length].toInt() and 255
            val type = header and 31
            require(header and 128 == 0 && type in 1..23) { "Invalid H.264 NAL unit." }
            var next = at + length + 1
            while (next < bytes.size && prefix(next) == 0) next++
            when (type) {
                7 -> {
                    require(VideoSps.dimensions(bytes, at + length + 1, next) == (width to height)) { "H.264 SPS dimensions do not match the frame header." }
                    sps = true
                }
                8 -> pps = true
                5 -> { idr = true; picture = true }
                1 -> picture = true
            }
            at = next
        }
        require(picture && keyframe == idr && (!keyframe || (sps && pps))) { "A keyframe must contain SPS, PPS and IDR; dependent pictures cannot be marked keyframes." }
    }
}
