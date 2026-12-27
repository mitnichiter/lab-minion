package dev.labminion.admin.core

import kotlinx.serialization.SerialName
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.buildJsonObject

@Serializable
data class Capabilities(
    @SerialName("screen_capture") val screenCapture: Boolean = false,
    @SerialName("input_lock") val inputLock: Boolean = false,
    val temperatures: Boolean = false,
    @SerialName("website_policy") val websitePolicy: Boolean = false,
)
@Serializable
data class DiskMetric(val mount: String, @SerialName("total_bytes") val totalBytes: Long, @SerialName("available_bytes") val availableBytes: Long)
@Serializable
data class NetworkMetric(@SerialName("interface") val interfaceName: String, @SerialName("received_bytes_per_sec") val receivedBytesPerSec: Double? = null, @SerialName("transmitted_bytes_per_sec") val transmittedBytesPerSec: Double? = null)
@Serializable
data class ProcessMetric(val pid: Long, val name: String, @SerialName("cpu_percent") val cpuPercent: Double, @SerialName("memory_bytes") val memoryBytes: Long)
@Serializable
data class TelemetrySample(
    @SerialName("schema_version") val schemaVersion: Int = 1,
    @SerialName("device_id") val deviceId: String,
    @SerialName("boot_id") val bootId: String,
    val sequence: Long,
    @SerialName("observed_at") val observedAt: String,
    @SerialName("uptime_secs") val uptimeSecs: Long,
    @SerialName("cpu_percent") val cpuPercent: Double? = null,
    @SerialName("memory_used_bytes") val memoryUsedBytes: Long,
    @SerialName("memory_total_bytes") val memoryTotalBytes: Long,
    val disks: List<DiskMetric> = emptyList(),
    val networks: List<NetworkMetric> = emptyList(),
    val processes: List<ProcessMetric> = emptyList(),
    val capabilities: Capabilities = Capabilities(),
)
@Serializable
data class DeviceRecord(
    @SerialName("device_id") val deviceId: String,
    val name: String,
    @SerialName("enrolled_at") val enrolledAt: String,
    @SerialName("last_seen_at") val lastSeenAt: String? = null,
    @SerialName("retired_at") val retiredAt: String? = null,
    val latest: TelemetrySample? = null,
    @SerialName("received_at") val receivedAt: String? = null,
    @SerialName("tls_certificate_pem") val tlsCertificatePem: String? = null,
)
@Serializable
data class AlertRecord(@SerialName("alert_id") val alertId: String, @SerialName("device_id") val deviceId: String, val kind: String, @SerialName("opened_at") val openedAt: String, @SerialName("resolved_at") val resolvedAt: String? = null, @SerialName("acknowledged_at") val acknowledgedAt: String? = null)
@Serializable
data class FaultRecord(@SerialName("fault_id") val faultId: String, @SerialName("device_id") val deviceId: String, val summary: String, val status: String, @SerialName("created_at") val createdAt: String)
@Serializable
data class RepairRecord(@SerialName("repair_id") val repairId: String, @SerialName("fault_id") val faultId: String, @SerialName("device_id") val deviceId: String, val notes: String, @SerialName("performed_at") val performedAt: String)
@Serializable
data class MaintenanceRecord(@SerialName("maintenance_id") val maintenanceId: String, @SerialName("device_id") val deviceId: String, val summary: String, @SerialName("due_at") val dueAt: String, @SerialName("completed_at") val completedAt: String? = null)
@Serializable
data class AuditRecord(@SerialName("event_id") val eventId: String, @SerialName("device_id") val deviceId: String, val actor: String, val action: String, @SerialName("occurred_at") val occurredAt: String, val outcome: String, val details: JsonObject = buildJsonObject {})
@Serializable
data class LabSnapshot(
    @SerialName("lab_id") val labId: String,
    @SerialName("lab_name") val labName: String,
    @SerialName("server_received_at") val serverReceivedAt: String,
    val devices: List<DeviceRecord> = emptyList(),
    val alerts: List<AlertRecord> = emptyList(),
    val faults: List<FaultRecord> = emptyList(),
    val repairs: List<RepairRecord> = emptyList(),
    val maintenance: List<MaintenanceRecord> = emptyList(),
    val audit: List<AuditRecord> = emptyList(),
)
@Serializable
data class HistoryPoint(val at: String, @SerialName("cpu_percent") val cpuPercent: Double? = null, @SerialName("cpu_peak_percent") val cpuPeakPercent: Double? = null, @SerialName("memory_used_bytes") val memoryUsedBytes: Long, @SerialName("memory_total_bytes") val memoryTotalBytes: Long)
@Serializable
data class WebsitePolicy(@SerialName("policy_id") val policyId: String, val version: Long, @SerialName("blocked_urls") val blockedUrls: List<String>, @SerialName("allowed_urls") val allowedUrls: List<String> = emptyList())
@Serializable
data class CommandReceipt(@SerialName("command_id") val commandId: String, val status: String, @SerialName("expires_at") val expiresAt: String, val error: String? = null)
@Serializable
data class ControlGrant(val token: String, @SerialName("expires_at") val expiresAt: String)
@Serializable
data class ProvisioningConfig(@SerialName("base_url") val baseUrl: String, @SerialName("public_key") val publicKey: String, @SerialName("bootstrap_code") val bootstrapCode: String)

sealed interface ConnectionState {
    data object Connecting : ConnectionState
    data object Connected : ConnectionState
    data class Error(val message: String) : ConnectionState
    data class Offline(val message: String) : ConnectionState
}
/** host and alternateHosts are routes only; TLS identity never comes from an NSD advertisement. */
data class LanEndpoint(val deviceId: String, val host: String, val port: Int = 48443, val alternateHosts: List<String> = emptyList()) {
    val tlsHost: String get() = "${java.util.UUID.fromString(deviceId)}.labminion.local"
    fun addresses(): List<String> = (listOf(host) + alternateHosts).distinct().take(8)
}
sealed interface ScreenState {
    data object Connecting : ScreenState
    data class Unavailable(val message: String) : ScreenState
    data class Stream(val video: dev.labminion.admin.video.VideoStream) : ScreenState
    data class Error(val message: String) : ScreenState
}
