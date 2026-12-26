package dev.labminion.admin.core

import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.StateFlow

interface AdminRepository {
    val snapshot: StateFlow<LabSnapshot?>
    val connection: StateFlow<ConnectionState>
    val lan: StateFlow<Map<String, LanEndpoint>>
    suspend fun connect()
    fun start()
    fun stop()
    suspend fun refresh()
    suspend fun history(deviceId: String, hours: Int): List<HistoryPoint>
    suspend fun grant(deviceId: String, scopes: List<String>): ControlGrant
    suspend fun command(deviceId: String, lock: Boolean, durationSecs: Int = 60, message: String = "Interaction paused by lab administrator"): CommandReceipt
    suspend fun commandStatus(commandId: String): CommandReceipt
    suspend fun policy(deviceId: String): WebsitePolicy?
    suspend fun savePolicy(deviceId: String, policy: WebsitePolicy)
    suspend fun retire(deviceId: String)
    suspend fun acknowledgeAlert(alertId: String)
    suspend fun createFault(deviceId: String, summary: String)
    suspend fun resolveFault(faultId: String, notes: String)
    suspend fun scheduleMaintenance(deviceId: String, summary: String, dueAt: String)
    suspend fun completeMaintenance(maintenanceId: String)
    fun telemetry(deviceId: String): Flow<TelemetrySample>
    fun screen(deviceId: String): Flow<ScreenState>
    fun setManualAddress(deviceId: String, host: String, port: Int = 48443)
}
