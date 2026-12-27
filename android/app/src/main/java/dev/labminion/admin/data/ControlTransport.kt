package dev.labminion.admin.data

import dev.labminion.admin.core.CommandReceipt
import dev.labminion.admin.core.ControlGrant
import dev.labminion.admin.core.LanEndpoint
import java.io.IOException
import java.util.UUID
import java.util.concurrent.TimeUnit
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.*
import kotlinx.coroutines.sync.Semaphore
import kotlinx.serialization.json.*
import okhttp3.HttpUrl
import okhttp3.MediaType.Companion.toMediaType
import okhttp3.Request
import okhttp3.RequestBody.Companion.toRequestBody

internal data class ControlCommand(
    val commandId: String,
    val deviceId: String,
    val lock: Boolean,
    val durationSecs: Int,
    val message: String,
) {
    fun lanPayload(): JsonObject = buildJsonObject {
        put("command_id", commandId)
        if (lock) { put("duration_secs", durationSecs); put("message", message) }
    }
    fun cloudPayload(): JsonObject = buildJsonObject {
        put("command_id", commandId); put("device_id", deviceId); put("kind", if (lock) "lock" else "unlock")
        if (lock) { put("duration_secs", durationSecs); put("message", message) }
    }

    companion object {
        fun create(deviceId: String, lock: Boolean, durationSecs: Int, message: String): ControlCommand {
            if (lock) {
                require(durationSecs in 1..300) { "Choose a pause between 1 and 300 seconds." }
                require(validLockMessage(message)) { "Use a nonblank message of at most 500 characters / 1024 UTF-8 bytes, without control characters." }
            }
            return ControlCommand(UUID.randomUUID().toString(), deviceId, lock, if (lock) durationSecs else 0, if (lock) message else "")
        }
    }
}

private fun validLockMessage(message: String): Boolean {
    var offset = 0
    var characters = 0
    var bytes = 0
    var nonblank = false
    while (offset < message.length) {
        val code = Character.codePointAt(message, offset)
        if (Character.isISOControl(code) || code in 0xD800..0xDFFF) return false
        if (++characters > 500) return false
        bytes += when { code <= 0x7F -> 1; code <= 0x7FF -> 2; code <= 0xFFFF -> 3; else -> 4 }
        if (bytes > 1024) return false
        if (!Character.isWhitespace(code) && !Character.isSpaceChar(code)) nonblank = true
        offset += Character.charCount(code)
    }
    return nonblank
}

/** Terminal execution evidence wins over a queue timeout, which says nothing about LAN execution. */
internal fun mergeControlReceipts(lan: CommandReceipt?, cloud: CommandReceipt?): CommandReceipt? = when {
    cloud?.status == "applied" -> cloud
    lan?.status == "applied" -> lan
    cloud?.status == "failed" -> cloud
    lan?.status == "failed" -> lan
    cloud?.status == "expired" -> cloud
    lan?.status == "expired" -> lan
    else -> cloud ?: lan
}

/** Owns only phone delivery state, never the PC execution/replay ledger. */
internal class ControlTransport(
    private val scope: CoroutineScope,
    private val sendLan: suspend (ControlCommand) -> CommandReceipt,
    private val sendCloud: suspend (ControlCommand) -> CommandReceipt,
    private val readLan: suspend (String, String) -> CommandReceipt,
    private val readCloud: suspend (String) -> CommandReceipt,
    private val lanTimeoutMillis: Long = 3_000,
    private val cloudTimeoutMillis: Long = 4_000,
) {
    private data class Tracked(val deviceId: String, var lan: CommandReceipt? = null, var cloud: CommandReceipt? = null, var pending: Boolean = true)
    private val lock = Any()
    private val receipts = LinkedHashMap<String, Tracked>()
    private val jobs = mutableSetOf<Job>()
    private val slots = Semaphore(4)

    fun cancelAll() { synchronized(lock) { jobs.toList() }.forEach { it.cancel() } }

    suspend fun dispatch(command: ControlCommand): CommandReceipt {
        if (!slots.tryAcquire()) throw IOException("Other commands are still being delivered. Wait for their acknowledgement.")
        val acknowledged = CompletableDeferred<CommandReceipt>()
        synchronized(lock) {
            while (receipts.size >= 128) receipts.remove(receipts.entries.first { !it.value.pending }.key)
            receipts[command.commandId] = Tracked(command.deviceId)
        }
        // A successful LAN response returns immediately; the bounded cloud retry still persists this SAME UUID.
        val delivery = scope.launch(start = CoroutineStart.LAZY) {
            try {
                supervisorScope {
                    launch {
                        bounded(lanTimeoutMillis) { validated(sendLan(command), command.commandId) }.getOrNull()?.let {
                            remember(command.commandId, it, true)
                            cached(command.commandId)?.takeIf(::executionTerminal)?.let { receipt -> acknowledged.complete(receipt) }
                        }
                    }
                    launch {
                        cloudDelivery(command)?.let {
                            remember(command.commandId, it, false)
                            cached(command.commandId)?.takeIf(::executionTerminal)?.let { receipt -> acknowledged.complete(receipt) }
                        }
                    }
                }
            } finally {
                if (!acknowledged.isCompleted) {
                    val receipt = cached(command.commandId)
                    if (receipt != null) acknowledged.complete(receipt)
                    else acknowledged.completeExceptionally(IOException(
                        "Neither LAN nor cloud acknowledged command ${command.commandId}. Its result is unknown; check its status before issuing another action."))
                }
            }
        }
        synchronized(lock) { jobs.add(delivery) }
        delivery.invokeOnCompletion {
            synchronized(lock) { jobs.remove(delivery); receipts[command.commandId]?.pending = false }
            slots.release()
            if (!acknowledged.isCompleted) acknowledged.completeExceptionally(IOException("Command delivery was cancelled before acknowledgement; its result is unknown."))
        }
        delivery.start()
        return try { acknowledged.await() }
        catch (cancelled: CancellationException) { delivery.cancel(); throw cancelled }
    }

    suspend fun status(commandId: String): CommandReceipt {
        require(runCatching { UUID.fromString(commandId).toString() == commandId }.getOrDefault(false)) { "Invalid command identity." }
        val known = synchronized(lock) { receipts[commandId]?.let { it.copy() } }
        cached(commandId)?.takeIf(::executionTerminal)?.let { return it }
        return supervisorScope {
            val replies = Channel<Pair<Boolean, CommandReceipt?>>(2)
            val local = launch {
                replies.send(true to if (known == null) null else bounded(lanTimeoutMillis) { validated(readLan(known.deviceId, commandId), commandId) }.getOrNull())
            }
            val remote = launch {
                replies.send(false to bounded(cloudTimeoutMillis) { validated(readCloud(commandId), commandId) }.getOrNull())
            }
            var observed: CommandReceipt? = null
            try {
                repeat(2) {
                    val (isLan, receipt) = replies.receive()
                    if (receipt != null) {
                        if (known != null) {
                            remember(commandId, receipt, isLan)
                            observed = cached(commandId)
                        } else observed = mergeControlReceipts(if (isLan) receipt else observed, if (isLan) observed else receipt)
                        if (observed?.let(::executionTerminal) == true) return@supervisorScope observed
                    }
                }
                observed ?: cached(commandId)
            } finally { local.cancel(); remote.cancel(); replies.cancel() }
        } ?: throw IOException("No command status acknowledgement is available. The command result is unknown.")
    }

    private suspend fun cloudDelivery(command: ControlCommand): CommandReceipt? {
        repeat(2) { attempt ->
            val result = bounded(cloudTimeoutMillis) { validated(sendCloud(command), command.commandId) }
            result.getOrNull()?.let { return it }
            val error = result.exceptionOrNull()
            if (error is AuthorizationUnavailable || error is AdminApiException && error.status < 500) return null
            if (attempt == 0) delay(150)
        }
        return null
    }

    private suspend fun bounded(timeout: Long, operation: suspend () -> CommandReceipt): Result<CommandReceipt> = try {
        val value = withTimeoutOrNull(timeout) { operation() }
        if (value == null) Result.failure(IOException("Command acknowledgement timed out.")) else Result.success(value)
    } catch (cancelled: CancellationException) { throw cancelled }
    catch (error: Exception) { Result.failure(error) }

    private fun remember(commandId: String, receipt: CommandReceipt, isLan: Boolean) {
        val value = validated(receipt, commandId)
        synchronized(lock) {
            val tracked = receipts[commandId] ?: return
            if (isLan) tracked.lan = tracked.lan?.takeIf(::executionTerminal) ?: mergeControlReceipts(tracked.lan, value)
            else tracked.cloud = tracked.cloud?.takeIf(::executionTerminal) ?: mergeControlReceipts(tracked.cloud, value)
        }
    }

    private fun cached(commandId: String): CommandReceipt? = synchronized(lock) {
        receipts[commandId]?.let { mergeControlReceipts(it.lan, it.cloud) }
    }
}

private fun validated(receipt: CommandReceipt, commandId: String): CommandReceipt {
    if (receipt.commandId != commandId || receipt.status !in setOf("queued", "applied", "failed", "expired") ||
        instantMillis(receipt.expiresAt) == null || (receipt.error?.length ?: 0) > 2000) {
        throw IOException("The command acknowledgement has an invalid identity or state.")
    }
    return receipt
}

private fun executionTerminal(receipt: CommandReceipt): Boolean = receipt.status == "applied" || receipt.status == "failed"

internal suspend fun lanControlRequest(
    endpoint: LanEndpoint,
    certificate: String,
    access: ControlGrant,
    commandId: String,
    command: ControlCommand? = null,
): CommandReceipt {
    val expires = instantMillis(access.expiresAt) ?: throw IOException("Invalid LAN permission expiry.")
    if (expires <= System.currentTimeMillis()) throw IOException("The LAN permission has expired.")
    val client = registeredCertificateClient(certificate, endpoint).newBuilder()
        .callTimeout(minOf(2_500L, expires - System.currentTimeMillis()).coerceAtLeast(1), TimeUnit.MILLISECONDS).build()
    try {
        val path = if (command == null) "/v1/commands/$commandId" else if (command.lock) "/v1/commands/lock" else "/v1/commands/unlock"
        val url = HttpUrl.Builder().scheme("https").host(endpoint.tlsHost).port(endpoint.port).encodedPath(path).build()
        val request = Request.Builder().url(url).header("Authorization", "Bearer ${access.token}").header("Accept", "application/json")
            .apply { if (command != null) post(command.lanPayload().toString().toRequestBody("application/json; charset=utf-8".toMediaType())) }.build()
        client.newCall(request).awaitResponse().use { response ->
            if (!response.isSuccessful) throw AdminApiException(response.code)
            val source = response.body?.source() ?: throw IOException("The PC returned no command acknowledgement.")
            if (source.request(8193) && source.buffer.size > 8192) throw IOException("The command acknowledgement exceeds the safety limit.")
            return validated(wireJson.decodeFromString<CommandReceipt>(source.readUtf8()), commandId)
        }
    } finally { client.connectionPool.evictAll(); client.dispatcher.executorService.shutdown() }
}
