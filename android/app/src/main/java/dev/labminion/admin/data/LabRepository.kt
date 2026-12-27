package dev.labminion.admin.data

import android.content.Context
import dev.labminion.admin.core.*
import java.io.IOException
import java.time.Instant
import kotlinx.coroutines.*
import kotlinx.coroutines.flow.*
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.serialization.decodeFromString
import kotlinx.serialization.json.*
import okhttp3.HttpUrl.Companion.toHttpUrl

class LabRepository(context: Context) : AdminRepository {
    private val app = context.applicationContext
    private val storage = AdminStorage(app)
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private val foreground = MutableStateFlow(false)
    private val _snapshot = MutableStateFlow<LabSnapshot?>(null)
    private val _connection = MutableStateFlow<ConnectionState>(ConnectionState.Connecting)
    override val snapshot: StateFlow<LabSnapshot?> = _snapshot.asStateFlow()
    override val connection: StateFlow<ConnectionState> = _connection.asStateFlow()
    private val discovery = LanDiscovery(app) { id -> _snapshot.value?.devices?.any { it.deviceId == id && it.retiredAt == null } == true }
    override val lan: StateFlow<Map<String, LanEndpoint>> = discovery.endpoints
    private val initializeMutex = Mutex()
    private val refreshMutex = Mutex()
    private val grantMutex = Mutex()
    @Volatile private var cloud: AdminCloud? = null
    @Volatile private var identity: AdminIdentity? = null
    @Volatile private var authorizationRejected = false
    private var cacheLoaded = false
    private var polling: Job? = null
    private val sessions = LanSessions(foreground, snapshot, lan, discovery.errors, ::grant)
    private val controls = ControlTransport(
        scope,
        sendLan = { command -> lanCommand(command.deviceId, command.commandId, command) },
        sendCloud = { command -> wireJson.decodeFromJsonElement(api("command", command.cloudPayload())) },
        readLan = { deviceId, commandId -> lanCommand(deviceId, commandId) },
        readCloud = { commandId -> wireJson.decodeFromJsonElement(api("command_status", buildJsonObject { put("command_id", commandId) })) },
    )

    override suspend fun connect() = refresh()

    @Synchronized
    override fun start() {
        if (foreground.value) return
        foreground.value = true
        discovery.start()
        polling = scope.launch {
            while (isActive) {
                refresh()
                delay(5_000)
            }
        }
    }

    @Synchronized
    override fun stop() {
        foreground.value = false
        polling?.cancel()
        polling = null
        discovery.stop()
        // Foreground teardown stops discovery/viewing, not the already admitted, bounded cloud persistence.
        // Authorization rejection or device retirement explicitly cancels those deliveries instead.
    }

    private suspend fun initialize() = initializeMutex.withLock {
        if (cloud != null && identity?.token != null) return@withLock
        if (!cacheLoaded) {
            _snapshot.value = storage.snapshot()
            cacheLoaded = true
            if (_snapshot.value != null) _connection.value = ConnectionState.Offline("Showing last-known data until the lab service responds.")
        }
        val credentials = identity ?: storage.identity().also { identity = it }
        val config = app.assets.open("admin.json").bufferedReader().use { reader ->
            val text = reader.readText()
            require(text.length <= 16 * 1024) { "Administrator provisioning is invalid." }
            wireJson.decodeFromString<ProvisioningConfig>(text)
        }
        val base = config.baseUrl.trimEnd('/').toHttpUrl()
        require(base.isHttps && base.username.isEmpty() && base.password.isEmpty() && base.query == null && base.fragment == null) {
            "Administrator provisioning requires a secure service address."
        }
        require(config.bootstrapCode.matches(Regex("[A-Za-z0-9_-]{43}")) && config.publicKey.isNotBlank()) {
            "Administrator provisioning is invalid. Request a newly provisioned APK."
        }
        val api = cloud ?: AdminCloud(base, config.publicKey).also { cloud = it }
        if (credentials.token == null) {
            val response = api.bootstrap(buildJsonObject {
                put("code", config.bootstrapCode); put("instance_id", credentials.instanceId); put("recovery_secret", credentials.recoverySecret)
            })
            val token = response.requiredString("admin_token")
            require(token.matches(Regex("[A-Za-z0-9_-]{43}"))) { "The lab service returned invalid authorization." }
            val issued = credentials.copy(token = token, clientId = response.requiredString("client_id"), labId = response.requiredString("lab_id"))
            storage.saveIdentity(issued)
            identity = issued
        }
        if (_snapshot.value?.labId != identity?.labId) _snapshot.value = null
    }

    override suspend fun refresh() = withContext(Dispatchers.IO) {
        refreshMutex.withLock {
            try {
                initialize()
                val response = api("snapshot")
                val next = wireJson.decodeFromJsonElement<LabSnapshot>(response)
                require(next.labId == identity?.labId && next.devices.size <= 256 && next.audit.size <= 100 && instantMillis(next.serverReceivedAt) != null) {
                    "The lab service returned invalid lab data."
                }
                val previous = _snapshot.value
                if (previous == null || (instantMillis(next.serverReceivedAt)!! >= (instantMillis(previous.serverReceivedAt) ?: 0))) {
                    val merged = next.copy(devices = next.devices.map { incoming ->
                        val old = previous?.devices?.find { it.deviceId == incoming.deviceId }
                        val record = if (incoming.retiredAt == null && old?.retiredAt != null) incoming.copy(retiredAt = old.retiredAt) else incoming
                        val oldSample = old?.latest
                        val sample = incoming.latest
                        if (oldSample != null && sample != null && !sampleCanReplace(oldSample, sample)) {
                            record.copy(latest = oldSample, receivedAt = old.receivedAt)
                        } else record
                    })
                    _snapshot.value = merged
                    merged.devices.filter { it.retiredAt != null }.forEach { storage.clearGrants(it.deviceId) }
                    try { storage.saveSnapshot(merged) } catch (_: IOException) { /* Live data remains valid when the disk cache is full. */ }
                    discovery.prune()
                }
                _connection.value = ConnectionState.Connected
            } catch (cancelled: CancellationException) { throw cancelled }
            catch (_: AuthorizationUnavailable) {
                storage.clearGrants()
                _connection.value = ConnectionState.Error("Authorization unavailable. Request a newly provisioned administrator APK.")
            } catch (error: Exception) {
                val message = safeError(error)
                _connection.value = if (_snapshot.value == null) ConnectionState.Error(message)
                    else ConnectionState.Offline("$message Showing last-known data; it is not a live reading.")
            }
        }
    }

    private suspend fun api(action: String, payload: JsonObject = buildJsonObject {}): JsonObject = withContext(Dispatchers.IO) {
        if (authorizationRejected) throw AuthorizationUnavailable()
        if (identity?.token == null || cloud == null) initialize()
        val token = identity?.token ?: throw AuthorizationUnavailable()
        try { checkNotNull(cloud).action(token, action, payload) }
        catch (error: AuthorizationUnavailable) {
            authorizationRejected = true
            storage.clearGrants()
            _connection.value = ConnectionState.Error(error.message.orEmpty())
            sessions.closeAll()
            controls.cancelAll()
            throw error
        }
    }

    private fun activeDevice(deviceId: String): DeviceRecord = _snapshot.value?.devices?.find { it.deviceId == deviceId && it.retiredAt == null }
        ?: throw IllegalArgumentException("Select an active, registered computer first.")

    override suspend fun history(deviceId: String, hours: Int): List<HistoryPoint> {
        require(hours in listOf(1, 6, 24)) { "Choose a 1, 6, or 24 hour history window." }
        val response = api("history", buildJsonObject { put("device_id", deviceId); put("range_hours", hours) })
        return wireJson.decodeFromJsonElement<List<HistoryPoint>>(response["points"] ?: throw IOException("History is unavailable."))
            .also { require(it.size <= 1440) { "History exceeds the service limit." } }.sortedBy { instantMillis(it.at) ?: 0 }
    }

    override suspend fun grant(deviceId: String, scopes: List<String>): ControlGrant = withContext(Dispatchers.IO) {
        grantMutex.withLock {
            if (authorizationRejected) throw AuthorizationUnavailable()
            activeDevice(deviceId)
            val requested = scopes.distinct().sorted()
            require(requested.isNotEmpty() && requested.all { it in ALLOWED_SCOPES }) { "Unsupported LAN permission." }
            val key = "$deviceId|${requested.joinToString(",")}"
            val now = System.currentTimeMillis()
            storage.grant(key)?.takeIf { validCachedGrant(it, now) }?.let { return@withLock it.grant }
            val result = wireJson.decodeFromJsonElement<ControlGrant>(api("grant", buildJsonObject {
                put("device_id", deviceId); put("scopes", JsonArray(requested.map(::JsonPrimitive))); put("ttl_secs", 900)
            }))
            // The response may arrive after issuance; allow no more than 900 seconds from its server expiry.
            val expiry = instantMillis(result.expiresAt) ?: throw IOException("The lab service returned an invalid LAN permission.")
            val issuedAt = minOf(now, expiry - 900_000)
            val cached = CachedGrant(result, issuedAt)
            require(validCachedGrant(cached, System.currentTimeMillis())) { "The LAN permission has expired. Check the phone clock and retry." }
            storage.saveGrant(key, cached)
            result
        }
    }

    override suspend fun command(deviceId: String, lock: Boolean, durationSecs: Int, message: String): CommandReceipt {
        activeDevice(deviceId)
        return controls.dispatch(ControlCommand.create(deviceId, lock, durationSecs, message))
    }

    override suspend fun commandStatus(commandId: String): CommandReceipt = controls.status(commandId)

    private suspend fun lanCommand(deviceId: String, commandId: String, command: ControlCommand? = null): CommandReceipt {
        val device = activeDevice(deviceId)
        val endpoint = lan.value[deviceId] ?: throw IOException("This PC is not reachable on the LAN.")
        val certificate = device.tlsCertificatePem ?: throw IOException("This PC has not registered its TLS certificate.")
        val access = grant(deviceId, listOf("session:lock"))
        activeDevice(deviceId)
        if (authorizationRejected) throw AuthorizationUnavailable()
        return lanControlRequest(endpoint, certificate, access, commandId, command)
    }

    override suspend fun policy(deviceId: String): WebsitePolicy? {
        val value = api("policy_get", buildJsonObject { put("device_id", deviceId) })["policy"]
        return if (value == null || value == JsonNull) null else wireJson.decodeFromJsonElement(value)
    }

    override suspend fun savePolicy(deviceId: String, policy: WebsitePolicy) {
        activeDevice(deviceId)
        mutate("policy_set", buildJsonObject { put("device_id", deviceId); put("policy", wireJson.encodeToJsonElement(policy)) }, "saved")
    }

    override suspend fun retire(deviceId: String) = withContext(Dispatchers.IO) {
        activeDevice(deviceId)
        val result = api("retire", buildJsonObject { put("device_id", deviceId) })
        result.requireTrue("retired")
        storage.clearGrants(deviceId)
        sessions.closeAll()
        controls.cancelAll()
        refreshMutex.withLock {
            val retired = _snapshot.value?.let { current -> current.copy(devices = current.devices.map {
                if (it.deviceId == deviceId) it.copy(retiredAt = Instant.now().toString()) else it
            }) }
            _snapshot.value = retired
            if (retired != null) try { storage.saveSnapshot(retired) } catch (_: IOException) { /* Server retirement is confirmed even if local caching fails. */ }
            discovery.prune()
        }
        refresh()
    }

    override suspend fun acknowledgeAlert(alertId: String) = mutate("acknowledge_alert", buildJsonObject { put("alert_id", alertId) }, "acknowledged")
    override suspend fun createFault(deviceId: String, summary: String) {
        activeDevice(deviceId)
        require(summary.isNotBlank()) { "Describe the fault." }
        mutate("create_fault", buildJsonObject { put("device_id", deviceId); put("summary", summary) }, idField = "fault_id")
    }
    override suspend fun resolveFault(faultId: String, notes: String) = mutate("resolve_fault", buildJsonObject { put("fault_id", faultId); put("notes", notes) }, "resolved")
    override suspend fun scheduleMaintenance(deviceId: String, summary: String, dueAt: String) {
        activeDevice(deviceId)
        require(summary.isNotBlank() && instantMillis(dueAt) != null) { "Provide a description and a valid due date." }
        mutate("schedule_maintenance", buildJsonObject { put("device_id", deviceId); put("summary", summary); put("due_at", dueAt) }, idField = "maintenance_id")
    }
    override suspend fun completeMaintenance(maintenanceId: String) = mutate("complete_maintenance", buildJsonObject { put("maintenance_id", maintenanceId) }, "completed")

    private suspend fun mutate(action: String, payload: JsonObject, success: String? = null, idField: String? = null) {
        val result = api(action, payload)
        if (success != null) result.requireTrue(success)
        if (idField != null) result.requiredString(idField)
        refresh()
    }

    override fun telemetry(deviceId: String): Flow<TelemetrySample> = sessions.telemetry(deviceId)
    override fun screen(deviceId: String): Flow<ScreenState> = sessions.screen(deviceId)
    override fun setManualAddress(deviceId: String, host: String, port: Int) {
        activeDevice(deviceId)
        require(port in 1..65535 && host.isNotBlank() && host.length <= 253 && host.none { it.isWhitespace() || it in "/?#@" }) {
            "Enter only a hostname or IP address, and a port between 1 and 65535."
        }
        val normalized = host.removePrefix("[").removeSuffix("]")
        val parsed = okhttp3.HttpUrl.Builder().scheme("https").host(normalized).port(port).build()
        discovery.setManual(LanEndpoint(deviceId, parsed.host, port))
    }

    private companion object {
        val ALLOWED_SCOPES = setOf("telemetry:read", "screen:view", "session:lock", "policy:write", "audit:read")
    }
}

internal fun JsonObject.requiredString(key: String): String = this[key]?.jsonPrimitive?.contentOrNull?.takeIf { it.isNotBlank() }
    ?: throw IOException("The lab service returned an invalid response.")
internal fun JsonObject.requireTrue(key: String) { if (this[key]?.jsonPrimitive?.booleanOrNull != true) throw IOException("The lab service did not confirm the operation.") }
internal fun sampleCanReplace(previous: TelemetrySample, next: TelemetrySample): Boolean = SampleOrder().run { accept(previous); accept(next) }
internal fun safeError(error: Exception): String = when (error) {
    is AdminApiException, is AuthorizationUnavailable -> error.message.orEmpty()
    is javax.net.ssl.SSLException -> "Secure connection failed. The registered certificate and hostname must match this PC."
    is java.io.FileNotFoundException -> "Administrator provisioning is missing. Request a newly provisioned APK."
    is IOException -> "Cannot reach the lab service. Check your connection and retry."
    is kotlinx.serialization.SerializationException -> "The lab service returned data this app cannot read."
    else -> "Administrator setup or data is invalid. Check the phone clock, or request a newly provisioned APK."
}
