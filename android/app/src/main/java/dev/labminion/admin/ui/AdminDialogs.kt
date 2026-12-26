@file:OptIn(androidx.compose.material3.ExperimentalMaterial3Api::class)

package dev.labminion.admin.ui

import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.unit.dp
import androidx.compose.ui.window.DialogProperties
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import dev.labminion.admin.core.LabSnapshot
import dev.labminion.admin.core.WebsitePolicy
import java.time.Instant
import java.util.Locale
import java.util.UUID

@Composable
internal fun AdminDialogs(dialog: AdminDialog, snapshot: LabSnapshot, model: AdminUiModel, onDismiss: () -> Unit) {
    val operation by model.operation.collectAsStateWithLifecycle()
    val busy = operation.busy
    val repo = model.repository
    when (dialog) {
        is AdminDialog.Pause -> {
            var duration by rememberSaveable(dialog.deviceId) { mutableIntStateOf(60) }
            val name = snapshot.devices.firstOrNull { it.deviceId == dialog.deviceId }?.name ?: "this computer"
            AlertDialog(onDismissRequest = { if (!busy) onDismiss() }, title = { Text("Pause input on $name?") },
                text = { Column(verticalArrangement = Arrangement.spacedBy(12.dp)) {
                    Text("This sends a real cloud command to pause keyboard and mouse interaction. The pause is bounded and automatically expires on the computer. Delivery may fail or expire before the agent receives it.")
                    Row(Modifier.horizontalScroll(rememberScrollState()), horizontalArrangement = Arrangement.spacedBy(8.dp)) { listOf(30, 60, 120, 300).forEach { seconds -> FilterChip(duration == seconds, { duration = seconds }, { Text("${seconds}s") }) } }
                    Caption("No input is paused until you confirm.")
                } },
                confirmButton = { Button({ model.sendCommand(dialog.deviceId, true, duration); onDismiss() }, enabled = !busy) { Text("Pause for ${duration}s") } },
                dismissButton = { TextButton(onDismiss, enabled = !busy) { Text("Cancel") } })
        }
        is AdminDialog.Release -> ConfirmationDialog("Release paused input?", "Send a real release command to this computer. The cloud receipt will report queued, applied, failed or expired status; the app does not assume success.", "Send release", busy, onDismiss) { model.sendCommand(dialog.deviceId, false, 60); onDismiss() }
        is AdminDialog.Retire -> {
            val name = snapshot.devices.firstOrNull { it.deviceId == dialog.deviceId }?.name ?: "this computer"
            ConfirmationDialog("Retire $name?", "This revokes future monitoring, control grants and queued commands for this enrollment. Existing history and audit records remain. It does NOT uninstall the Windows agent. Re-enrollment is required to manage it again.", "Retire computer", busy, onDismiss, destructive = true) {
                model.runAction("Computer retired. The Windows agent was not uninstalled.") { repo.retire(dialog.deviceId); repo.refresh() }; onDismiss()
            }
        }
        is AdminDialog.Policy -> PolicyDialog(dialog.deviceId, snapshot, model, onDismiss)
        is AdminDialog.Form -> RecordForm(dialog, snapshot, model, onDismiss)
        is AdminDialog.CompleteMaintenance -> ConfirmationDialog("Complete maintenance?", "Mark this scheduled task completed in the lab record. Only confirm after the work has actually been done.", "Mark completed", busy, onDismiss) { model.runAction("Maintenance completed") { repo.completeMaintenance(dialog.id); repo.refresh() }; onDismiss() }
    }
}

@Composable
private fun ConfirmationDialog(title: String, message: String, label: String, busy: Boolean, dismiss: () -> Unit, destructive: Boolean = false, confirm: () -> Unit) {
    AlertDialog(onDismissRequest = { if (!busy) dismiss() }, title = { Text(title) }, text = { Text(message) },
        confirmButton = { Button(confirm, enabled = !busy, colors = if (destructive) ButtonDefaults.buttonColors(containerColor = MaterialTheme.colorScheme.error) else ButtonDefaults.buttonColors()) { Text(label) } },
        dismissButton = { TextButton(dismiss, enabled = !busy) { Text("Cancel") } })
}

@Composable
private fun RecordForm(form: AdminDialog.Form, snapshot: LabSnapshot, model: AdminUiModel, dismiss: () -> Unit) {
    val operation by model.operation.collectAsStateWithLifecycle()
    var deviceId by rememberSaveable(form) { mutableStateOf(form.deviceId ?: snapshot.devices.firstOrNull { it.retiredAt == null }?.deviceId.orEmpty()) }
    var text by rememberSaveable(form) { mutableStateOf("") }
    var extra by rememberSaveable(form) { mutableStateOf(if (form.kind == FormKind.Address) "48443" else "") }
    val title = when (form.kind) { FormKind.Fault -> "Report fault"; FormKind.Maintenance -> "Schedule maintenance"; FormKind.Resolve -> "Record repair & resolve"; FormKind.Address -> "Manual LAN address" }
    val valid = deviceId.isNotEmpty() && text.isNotBlank() && when (form.kind) {
        FormKind.Maintenance -> runCatching { Instant.parse(extra.trim()) }.isSuccess
        FormKind.Address -> extra.toIntOrNull()?.let { it in 1..65535 } == true && text.none { it.isWhitespace() || it == '/' || it == '?' || it == '#' || it == '@' } && !text.contains("://")
        else -> true
    }
    AlertDialog(onDismissRequest = { if (!operation.busy) dismiss() }, title = { Text(title) }, properties = DialogProperties(usePlatformDefaultWidth = true),
        text = { Column(Modifier.verticalScroll(rememberScrollState()), verticalArrangement = Arrangement.spacedBy(12.dp)) {
            if (form.deviceId == null) {
                Caption("Computer")
                Row(Modifier.horizontalScroll(rememberScrollState()), horizontalArrangement = Arrangement.spacedBy(8.dp)) { snapshot.devices.filter { it.retiredAt == null }.forEach { device -> FilterChip(device.deviceId == deviceId, { deviceId = device.deviceId }, { Text(device.name) }) } }
            } else Caption(snapshot.devices.firstOrNull { it.deviceId == deviceId }?.name ?: deviceId)
            OutlinedTextField(text, { text = it.take(if (form.kind == FormKind.Address) 253 else 2000) }, Modifier.fillMaxWidth(), label = { Text(when (form.kind) { FormKind.Resolve -> "Repair notes"; FormKind.Address -> "Hostname or IP · no protocol"; else -> "Summary" }) }, minLines = if (form.kind == FormKind.Address) 1 else 3, singleLine = form.kind == FormKind.Address)
            if (form.kind == FormKind.Maintenance) {
                OutlinedTextField(extra, { extra = it.take(40) }, Modifier.fillMaxWidth(), label = { Text("Due at · RFC 3339") }, placeholder = { Text("2026-12-30T09:00:00+05:30") }, singleLine = true)
                Caption("Include your UTC offset, or use Z for UTC. This records a maintenance task; it does not run work on the computer.")
                if (extra.isNotBlank() && runCatching { Instant.parse(extra.trim()) }.isFailure) Text("Enter a complete date, time and UTC offset.", color = MaterialTheme.colorScheme.error)
            }
            if (form.kind == FormKind.Address) {
                OutlinedTextField(extra, { extra = it.filter(Char::isDigit).take(5) }, Modifier.fillMaxWidth(), label = { Text("Port") }, keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Number), singleLine = true)
                Caption("Use a hostname covered by the registered TLS certificate. IP addresses require a matching IP certificate SAN. This does not bypass certificate or hostname verification.")
            }
            if (form.kind == FormKind.Resolve) Caption("Saving creates a repair record linked to this fault and resolves the fault atomically.")
        } },
        confirmButton = { Button(onClick = {
            val summary = text.trim()
            model.runAction(when (form.kind) { FormKind.Address -> "Manual LAN address saved for this phone"; FormKind.Resolve -> "Repair recorded and fault resolved"; FormKind.Maintenance -> "Maintenance scheduled"; else -> "Fault reported" }) {
                when (form.kind) {
                    FormKind.Fault -> model.repository.createFault(deviceId, summary)
                    FormKind.Maintenance -> model.repository.scheduleMaintenance(deviceId, summary, Instant.parse(extra.trim()).toString())
                    FormKind.Resolve -> model.repository.resolveFault(requireNotNull(form.recordId), summary)
                    FormKind.Address -> model.repository.setManualAddress(deviceId, summary, extra.toInt())
                }
                if (form.kind != FormKind.Address) model.repository.refresh()
            }
            dismiss()
        }, enabled = valid && !operation.busy) { Text("Save") } },
        dismissButton = { TextButton(dismiss, enabled = !operation.busy) { Text("Cancel") } })
}

@Composable
private fun PolicyDialog(deviceId: String, snapshot: LabSnapshot, model: AdminUiModel, dismiss: () -> Unit) {
    val state by model.policy.collectAsStateWithLifecycle()
    val operation by model.operation.collectAsStateWithLifecycle()
    var blocked by rememberSaveable(deviceId) { mutableStateOf("") }
    var allowed by rememberSaveable(deviceId) { mutableStateOf("") }
    var loadedIdentity by remember(deviceId) { mutableStateOf<String?>(null) }
    var validation by remember(deviceId) { mutableStateOf<String?>(null) }
    LaunchedEffect(state) {
        if (state.deviceId == deviceId && state.loaded) {
            val identity = "${state.policy?.policyId}:${state.policy?.version}"
            if (loadedIdentity != identity) {
                blocked = state.policy?.blockedUrls?.joinToString("\n").orEmpty()
                allowed = state.policy?.allowedUrls?.joinToString("\n").orEmpty()
                loadedIdentity = identity
            }
        }
    }
    AlertDialog(onDismissRequest = { if (!operation.busy) dismiss() }, title = { Text("Managed website policy") },
        text = { Column(Modifier.verticalScroll(rememberScrollState()), verticalArrangement = Arrangement.spacedBy(12.dp)) {
            Caption("Desired cloud policy is not proof of application. This applies only to supported managed browsers on the Windows agent, not every app or all network traffic.")
            if (state.deviceId != deviceId || state.loading) LinearProgressIndicator(Modifier.fillMaxWidth())
            else if (state.error != null) {
                Text(state.error!!, color = MaterialTheme.colorScheme.error)
                TextButton({ model.loadPolicy(deviceId) }) { Text("Retry policy") }
            } else if (state.loaded) {
                Text(if (state.policy == null) "No desired policy saved" else "Desired version ${state.policy!!.version}")
                Caption("One filter per line. Supported: * for all sites; example.com including subdomains; .example.com for exact host; HTTP(S) host/path prefixes. No ports, credentials, query strings, fragments or partial wildcards. Paths are case-sensitive. Allow rules override matching block rules.")
                OutlinedTextField(blocked, { blocked = it.take(65_536); validation = null }, Modifier.fillMaxWidth(), label = { Text("Blocked filters") }, minLines = 3)
                OutlinedTextField(allowed, { allowed = it.take(65_536); validation = null }, Modifier.fillMaxWidth(), label = { Text("Allowed exceptions") }, minLines = 2)
                Caption("Save empty lists to clear the desired policy. Agent application still needs to be confirmed in audit.")
                validation?.let { Text(it, color = MaterialTheme.colorScheme.error) }
                HorizontalDivider()
                SectionTitle("Device policy audit")
                val events = snapshot.audit.filter { it.deviceId == deviceId && (it.action.contains("policy", true) || it.action.contains("website", true)) }
                if (events.isEmpty()) Caption("No policy application result in the latest audit snapshot. Application is unconfirmed.")
                events.take(8).forEach { event ->
                    Text("${event.action} · ${event.outcome}", style = MaterialTheme.typography.bodySmall)
                    Caption("${formatTime(event.occurredAt)} · ${event.details}")
                }
            }
        } },
        confirmButton = { Button({
            try {
                val block = parseFilters(blocked)
                val allow = parseFilters(allowed)
                require(block.toSet().intersect(allow.toSet()).isEmpty()) { "Identical filters cannot appear in both lists." }
                require((blocked.toByteArray().size + allowed.toByteArray().size) <= 48_000) { "Policy is too large for a single request. Reduce the filters." }
                val current = state.policy
                require((current?.version ?: 0) < 9_007_199_254_740_991) { "Policy version limit reached." }
                model.savePolicy(deviceId, WebsitePolicy(current?.policyId ?: UUID.randomUUID().toString(), (current?.version ?: 0) + 1, block, allow))
                dismiss()
            } catch (error: IllegalArgumentException) { validation = error.message ?: "Invalid website filters" }
        }, enabled = !operation.busy && state.deviceId == deviceId && state.loaded && !state.loading) { Text("Save desired policy") } },
        dismissButton = { TextButton(dismiss, enabled = !operation.busy) { Text("Close") } })
}

private fun parseFilters(text: String): List<String> {
    val rules = text.lineSequence().map(String::trim).filter(String::isNotEmpty).map { rule ->
        require(rule.length <= 2048 && rule.none { it.isWhitespace() || it.isISOControl() }) { "A filter must be at most 2048 characters, without whitespace." }
        if (rule == "*") return@map rule
        require(rule.none { it in "@#?\\" }) { "Credentials, query strings, fragments and backslashes are unsupported." }
        val scheme = if (rule.contains("://")) rule.substringBefore("://").lowercase(Locale.ROOT) else null
        require(scheme == null || scheme == "http" || scheme == "https") { "Only HTTP(S) schemes are supported." }
        val rest = if (scheme == null) rule else rule.substringAfter("://")
        val authority = rest.substringBefore('/')
        val exact = authority.startsWith('.')
        val host = authority.removePrefix(".").lowercase(Locale.ROOT)
        require(host.length in 1..253 && host.all { it in 'a'..'z' || it in '0'..'9' || it == '-' || it == '.' } && host.split('.').all { it.length in 1..63 && !it.startsWith('-') && !it.endsWith('-') }) { "Use a DNS host or IPv4 address, with no port or host wildcard." }
        val path = if (rest.contains('/')) "/${rest.substringAfter('/')}" else ""
        require(!path.contains('*')) { "Paths are literal prefixes; path wildcards are unsupported." }
        "${scheme?.let { "$it://" }.orEmpty()}${if (exact) "." else ""}$host$path"
    }.toList()
    require(rules.size <= 1000) { "Each list supports at most 1000 filters." }
    require(rules.toSet().size == rules.size) { "Remove duplicate filters." }
    return rules
}
