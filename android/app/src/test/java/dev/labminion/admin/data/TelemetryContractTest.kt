package dev.labminion.admin.data

import dev.labminion.admin.core.ControlGrant
import dev.labminion.admin.core.HistoryPoint
import dev.labminion.admin.core.LabSnapshot
import dev.labminion.admin.core.TelemetrySample
import kotlinx.serialization.json.decodeFromJsonElement
import org.junit.Assert.*
import org.junit.Test

class TelemetryContractTest {
    private fun sample(sequence: Long, at: String = "2026-12-26T10:00:00Z", boot: String = "boot-a") = TelemetrySample(
        deviceId = "pc-a", bootId = boot, sequence = sequence, observedAt = at, uptimeSecs = 100,
        cpuPercent = null, memoryUsedBytes = 1024, memoryTotalBytes = 4096,
    )

    @Test fun missingSampleAndReceiveTimeRemainUnavailableRatherThanFresh() {
        val snapshot = wireJson.decodeFromString<LabSnapshot>("""{
          "lab_id":"lab-a","lab_name":"Lab","server_received_at":"2026-12-26T10:00:00Z",
          "devices":[{"device_id":"pc-a","name":"PC A","enrolled_at":"2026-01-01T00:00:00Z",
          "latest":null,"received_at":null,"tls_certificate_pem":null}]
        }""")
        assertNull(snapshot.devices.single().latest)
        assertNull(snapshot.devices.single().receivedAt)
        assertNull(snapshot.devices.single().tlsCertificatePem)
    }

    @Test fun nullCpuIsNotAZeroPercentMeasurementInCurrentOrHistorySamples() {
        val current = wireJson.decodeFromString<TelemetrySample>("""{
          "device_id":"pc-a","boot_id":"boot-a","sequence":1,"observed_at":"2026-12-26T10:00:00Z",
          "uptime_secs":10,"cpu_percent":null,"memory_used_bytes":1024,"memory_total_bytes":4096,
          "networks":[{"interface":"Ethernet","received_bytes_per_sec":null,"transmitted_bytes_per_sec":2.5}]
        }""")
        assertNull(current.cpuPercent)
        assertNull(current.networks.single().receivedBytesPerSec)
        assertEquals(2.5, current.networks.single().transmittedBytesPerSec!!, 0.0)
        val history = wireJson.decodeFromString<HistoryPoint>("""{"at":"2026-12-26T10:00:00Z","cpu_percent":null,"cpu_peak_percent":null,"memory_used_bytes":1024,"memory_total_bytes":4096}""")
        assertNull(history.cpuPercent)
        assertNull(history.cpuPeakPercent)
    }

    @Test fun duplicatesLateSequencesAndPreviousBootsCannotReplaceLiveMetrics() {
        val order = SampleOrder()
        assertTrue(order.accept(sample(10)))
        assertFalse(order.accept(sample(10)))
        assertFalse(order.accept(sample(9, "2026-12-26T10:00:01Z")))
        assertFalse(order.accept(sample(11, "2026-12-26T09:59:59Z")))
        assertTrue(order.accept(sample(1, "2026-12-26T10:00:02Z", "boot-b")))
        assertFalse(order.accept(sample(12, "2026-12-26T10:00:03Z", "boot-a")))
        assertTrue(order.accept(sample(2, "2026-12-26T10:00:04Z", "boot-b")))
    }

    @Test fun cloudSnapshotCannotDowngradeLastKnownSampleOrRefreshItsTimestamp() {
        val newest = sample(20)
        assertFalse(sampleCanReplace(newest, sample(19)))
        assertFalse(sampleCanReplace(newest, newest))
        assertTrue(sampleCanReplace(newest, sample(21, "2026-12-26T10:00:01Z")))
    }

    @Test fun offlinePermissionIsOnlyValidWithinOriginalFifteenMinuteLease() {
        val issued = instantMillis("2026-12-26T10:00:00Z")!!
        val cached = CachedGrant(ControlGrant("opaque-scoped-token", "2026-12-26T10:15:00Z"), issued)
        assertTrue(validCachedGrant(cached, issued + 1))
        assertTrue(validCachedGrant(cached, issued + 899_999))
        assertFalse(validCachedGrant(cached, issued + 900_000))
        assertFalse(validCachedGrant(cached, issued - 1))
        assertFalse(validCachedGrant(cached.copy(grant = cached.grant.copy(expiresAt = "2026-12-26T10:15:01Z")), issued + 1))
        assertFalse(validCachedGrant(cached.copy(grant = cached.grant.copy(expiresAt = "invalid")), issued + 1))
    }
}
