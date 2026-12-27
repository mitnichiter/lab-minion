package dev.labminion.admin.video

import java.nio.ByteBuffer
import okio.ByteString
import okio.ByteString.Companion.toByteString

internal object TestVideoWire {
    const val DEVICE = "2d254afa-bffa-4e5b-90ce-344850b92805"
    fun status(ready: Boolean = true, stream: String = "abc397d1-f385-4643-8acb-34d45a1a4b71") =
        """{"type":"session_status","protocol_version":2,"device_id":"$DEVICE","session_ready":$ready,"format":"video/avc","framing":"annex-b","max_width":1920,"max_height":1080,"max_fps":60,"bitrate_bps":6000000,"stream_id":"$stream"}"""

    fun heartbeat(ready: Boolean = true, active: Boolean = true, stream: String = "abc397d1-f385-4643-8acb-34d45a1a4b71") =
        """{"type":"stream_heartbeat","stream_id":"$stream","session_ready":$ready,"capture_active":$active}"""

    fun packet(sequence: ULong = 0uL, keyframe: Boolean = true, width: Int = 320, height: Int = 180, pts: Long = sequence.toLong() * 16_667): ByteString {
        val prefix = byteArrayOf(0, 0, 0, 1)
        val payload = if (keyframe) prefix + byteArrayOf(0x67) + sps(width, height) + prefix + byteArrayOf(0x68, 0xce.toByte(), 0x3c, 0x80.toByte()) + prefix + byteArrayOf(0x65, 0xb8.toByte())
            else prefix + byteArrayOf(0x41, 0xe0.toByte())
        val buffer = ByteBuffer.allocate(VideoProtocol.HEADER_BYTES + payload.size)
        buffer.put(byteArrayOf(76, 77, 86, 50, 2, if (keyframe) 1 else 0, 0, 0))
        buffer.putLong(sequence.toLong()); buffer.putLong(pts); buffer.putShort(width.toShort()); buffer.putShort(height.toShort()); buffer.putInt(payload.size); buffer.put(payload)
        return buffer.array().toByteString()
    }

    private fun sps(width: Int, height: Int): ByteArray {
        val bits = StringBuilder()
        fun fixed(value: Int, count: Int) { bits.append(value.toString(2).padStart(count, '0')) }
        fun ue(value: Int) { val code = (value + 1).toString(2); bits.append("0".repeat(code.length - 1)); bits.append(code) }
        fixed(66, 8); fixed(0, 8); fixed(31, 8)
        ue(0); ue(0); ue(0); ue(0); ue(1); fixed(0, 1)
        val columns = (width + 15) / 16; val rows = (height + 15) / 16
        ue(columns - 1); ue(rows - 1); fixed(1, 1); fixed(1, 1)
        fixed(1, 1); ue(0); ue((columns * 16 - width) / 2); ue(0); ue((rows * 16 - height) / 2)
        fixed(1, 1)
        while (bits.length % 8 != 0) bits.append('0')
        return ByteArray(bits.length / 8) { bits.substring(it * 8, it * 8 + 8).toInt(2).toByte() }
    }
}
