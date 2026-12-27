package dev.labminion.admin.video

import java.nio.ByteBuffer
import okio.ByteString.Companion.toByteString
import org.junit.Assert.*
import org.junit.Test

class VideoProtocolTest {
    @Test fun readsUnsignedSequenceAndCroppedSpsWithoutCopyingWirePacket() {
        val bytes = TestVideoWire.packet(ULong.MAX_VALUE, pts = 42, width = 1920, height = 1080)
        val packet = VideoProtocol.decode(bytes)
        assertSame(bytes, packet.bytes)
        assertEquals(ULong.MAX_VALUE, packet.sequence)
        assertEquals(42L, packet.presentationTimeUs)
        assertEquals(1920, packet.width); assertEquals(1080, packet.height)
        assertTrue(packet.keyframe)
    }

    @Test fun rejectsTruncationFlagsReservedBytesLengthsAndOutOfBudgetDimensions() {
        val good = TestVideoWire.packet().toByteArray()
        val variants = listOf(
            good.copyOf(31),
            good.copyOf().apply { this[0] = 0 },
            good.copyOf().apply { this[4] = 1 },
            good.copyOf().apply { this[5] = 3 },
            good.copyOf().apply { this[6] = 1 },
            good.copyOf().apply { this[31] = 0 },
            good.copyOf().apply { ByteBuffer.wrap(this).putShort(24, 1922.toShort()) },
            good.copyOf().apply { ByteBuffer.wrap(this).putShort(26, 1082.toShort()) },
            good.copyOf().apply { ByteBuffer.wrap(this).putShort(24, 319.toShort()) },
            good.copyOf().apply { ByteBuffer.wrap(this).putLong(16, -1) },
            ByteArray(VideoProtocol.MAX_PAYLOAD_BYTES + VideoProtocol.HEADER_BYTES + 1),
        )
        variants.forEach { bytes -> assertThrows(IllegalArgumentException::class.java) { VideoProtocol.decode(bytes.toByteString()) } }
    }

    @Test fun rejectsAvccAndAnIdrWithoutItsParameterSets() {
        val idrOnly = TestVideoWire.packet(keyframe = false).toByteArray().apply { this[5] = 1; this[36] = 0x65 }
        assertThrows(IllegalArgumentException::class.java) { VideoProtocol.decode(idrOnly.toByteString()) }
        val avcc = TestVideoWire.packet(keyframe = false).toByteArray().apply { this[35] = 2 }
        assertThrows(IllegalArgumentException::class.java) { VideoProtocol.decode(avcc.toByteString()) }
        val hiddenIdr = TestVideoWire.packet().toByteArray().apply { this[5] = 0 }
        assertThrows(IllegalArgumentException::class.java) { VideoProtocol.decode(hiddenIdr.toByteString()) }
    }

    @Test fun rejectsSpsAllocationLargerThanHeaderAndTruncatedSps() {
        val disguised = TestVideoWire.packet(width = 1920, height = 1080).toByteArray().apply {
            ByteBuffer.wrap(this).putShort(24, 320.toShort()).putShort(26, 180.toShort())
        }
        assertThrows(IllegalArgumentException::class.java) { VideoProtocol.decode(disguised.toByteString()) }
        val truncated = TestVideoWire.packet().toByteArray().copyOf(39).apply { ByteBuffer.wrap(this).putInt(28, size - 32) }
        assertThrows(IllegalArgumentException::class.java) { VideoProtocol.decode(truncated.toByteString()) }
    }

    @Test fun bindsSessionToDeviceProtocolAndBoundedAvcFormat() {
        val session = VideoProtocol.session(TestVideoWire.status(), TestVideoWire.DEVICE)
        assertTrue(session.ready)
        listOf(
            TestVideoWire.status().replace("video/avc", "image/jpeg"),
            TestVideoWire.status().replace("\"protocol_version\":2", "\"protocol_version\":1"),
            TestVideoWire.status().replace("\"max_fps\":60", "\"max_fps\":61"),
            TestVideoWire.status().replace("\"max_width\":1920", "\"max_width\":0"),
        ).forEach { status -> assertThrows(IllegalArgumentException::class.java) { VideoProtocol.session(status, TestVideoWire.DEVICE) } }
        assertThrows(IllegalArgumentException::class.java) { VideoProtocol.session(TestVideoWire.status(), "another-device") }
    }

    @Test fun parsesOnlyBoundedHeartbeatsWithExplicitReadinessAndCaptureState() {
        assertNull(VideoProtocol.heartbeat(TestVideoWire.status()))
        assertEquals(VideoHeartbeat("abc397d1-f385-4643-8acb-34d45a1a4b71", true, false),
            VideoProtocol.heartbeat(TestVideoWire.heartbeat(active = false)))
        listOf(
            TestVideoWire.heartbeat(stream = "not-a-stream"),
            TestVideoWire.heartbeat().replace("\"session_ready\":true", "\"session_ready\":\"unknown\""),
            TestVideoWire.heartbeat().replace(",\"capture_active\":true", ""),
            " ".repeat(4097),
        ).forEach { status -> assertThrows(Exception::class.java) { VideoProtocol.heartbeat(status) } }
    }
}
