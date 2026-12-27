package dev.labminion.admin.ui

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import dev.labminion.admin.core.AdminRepository
import dev.labminion.admin.core.CommandReceipt
import dev.labminion.admin.core.HistoryPoint
import dev.labminion.admin.core.WebsitePolicy
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.launch
import java.time.Instant

internal data class OperationState(val busy: Boolean = false, val message: String? = null, val error: Boolean = false)
internal data class HistoryState(val deviceId: String = "", val hours: Int = 1, val points: List<HistoryPoint> = emptyList(), val loading: Boolean = false, val error: String? = null)
internal data class PolicyState(val deviceId: String = "", val policy: WebsitePolicy? = null, val loading: Boolean = false, val loaded: Boolean = false, val error: String? = null)

internal class AdminUiModel(val repository: AdminRepository) : ViewModel() {
    private val _operation = MutableStateFlow(OperationState())
    val operation = _operation.asStateFlow()
    private val _history = MutableStateFlow(HistoryState())
    val history = _history.asStateFlow()
    private val _policy = MutableStateFlow(PolicyState())
    val policy = _policy.asStateFlow()
    private val _command = MutableStateFlow<CommandReceipt?>(null)
    val command = _command.asStateFlow()
    private val _commandDevice = MutableStateFlow<String?>(null)
    val commandDevice = _commandDevice.asStateFlow()
    private var historyJob: Job? = null
    private var policyJob: Job? = null
    private var commandJob: Job? = null
    private var connectedOnce = false

    fun connect() {
        if (connectedOnce) return
        connectedOnce = true
        viewModelScope.launch {
            try { repository.connect() }
            catch (cancelled: CancellationException) { throw cancelled }
            catch (error: Exception) { _operation.value = OperationState(message = error.message ?: "Unable to connect", error = true) }
        }
    }

    fun retry() = runAction("Connection refreshed") { repository.connect(); repository.refresh() }
    fun refresh() = runAction("Lab snapshot refreshed") { repository.refresh() }
    fun dismissMessage() { _operation.value = _operation.value.copy(message = null) }

    fun runAction(success: String, action: suspend () -> Unit) {
        if (_operation.value.busy) return
        _operation.value = OperationState(busy = true)
        viewModelScope.launch {
            try { action(); _operation.value = OperationState(message = success) }
            catch (cancelled: CancellationException) { _operation.value = OperationState(); throw cancelled }
            catch (error: Exception) { _operation.value = OperationState(message = error.message ?: "Request failed. Please retry.", error = true) }
        }
    }

    fun loadHistory(deviceId: String, hours: Int) {
        historyJob?.cancel()
        _history.value = HistoryState(deviceId, hours, loading = true)
        historyJob = viewModelScope.launch {
            try { _history.value = HistoryState(deviceId, hours, repository.history(deviceId, hours)) }
            catch (cancelled: CancellationException) { throw cancelled }
            catch (error: Exception) { _history.value = HistoryState(deviceId, hours, error = error.message ?: "History unavailable") }
        }
    }

    fun loadPolicy(deviceId: String) {
        policyJob?.cancel()
        _policy.value = PolicyState(deviceId, loading = true)
        policyJob = viewModelScope.launch {
            try { _policy.value = PolicyState(deviceId, repository.policy(deviceId), loaded = true) }
            catch (cancelled: CancellationException) { throw cancelled }
            catch (error: Exception) { _policy.value = PolicyState(deviceId, error = error.message ?: "Policy unavailable") }
        }
    }

    fun savePolicy(deviceId: String, policy: WebsitePolicy) = runAction("Desired policy saved to cloud. Check the device audit for application results.") {
        repository.savePolicy(deviceId, policy)
        _policy.value = PolicyState(deviceId, repository.policy(deviceId), loaded = true)
        repository.refresh()
    }

    fun sendCommand(deviceId: String, lock: Boolean, duration: Int) {
        runAction("Command receipt updated. Check its actual status below; queued does not mean applied.") {
            val receipt = repository.command(deviceId, lock, duration)
            _commandDevice.value = deviceId
            _command.value = receipt
            commandJob?.cancel()
            commandJob = viewModelScope.launch {
                try {
                    var current = receipt
                    while (current.status.lowercase() in setOf("queued", "pending", "delivered", "processing")) {
                        val expires = runCatching { Instant.parse(current.expiresAt).toEpochMilli() }.getOrNull()
                        if (expires != null && System.currentTimeMillis() > expires + 2_000) {
                            _command.value = repository.commandStatus(current.commandId)
                            break
                        }
                        delay(2_000)
                        current = repository.commandStatus(current.commandId)
                        _command.value = current
                    }
                } catch (cancelled: CancellationException) { throw cancelled }
                catch (error: Exception) { _operation.value = OperationState(message = "Command status unavailable: ${error.message ?: "network error"}. Refresh its status before assuming it applied.", error = true) }
            }
        }
    }

    fun refreshCommand() {
        val receipt = _command.value ?: return
        runAction("Command status refreshed") { _command.value = repository.commandStatus(receipt.commandId) }
    }

    override fun onCleared() {
        repository.stop()
        super.onCleared()
    }
}
