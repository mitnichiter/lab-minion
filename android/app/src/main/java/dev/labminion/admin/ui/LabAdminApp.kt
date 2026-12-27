@file:OptIn(androidx.compose.material3.ExperimentalMaterial3Api::class)

package dev.labminion.admin.ui

import android.content.Intent
import android.net.Uri
import android.provider.Settings
import androidx.activity.compose.BackHandler
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material.icons.automirrored.filled.KeyboardArrowRight
import androidx.compose.material.icons.filled.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleEventObserver
import androidx.lifecycle.ViewModel
import androidx.lifecycle.ViewModelProvider
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.repeatOnLifecycle
import androidx.lifecycle.viewmodel.compose.viewModel
import dev.labminion.admin.core.*
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.catch
import kotlinx.coroutines.flow.collect

@Composable
fun LabAdminApp(repository: AdminRepository) {
    val model: AdminUiModel = viewModel(factory = remember(repository) {
        object : ViewModelProvider.Factory {
            @Suppress("UNCHECKED_CAST")
            override fun <T : ViewModel> create(modelClass: Class<T>): T = AdminUiModel(repository) as T
        }
    })
    val repo = model.repository
    val lifecycle = LocalLifecycleOwner.current.lifecycle
    val snapshot by repo.snapshot.collectAsStateWithLifecycle()
    val connection by repo.connection.collectAsStateWithLifecycle()
    val operation by model.operation.collectAsStateWithLifecycle()
    var tab by rememberSaveable { mutableStateOf("Overview") }
    var selectedId by rememberSaveable { mutableStateOf<String?>(null) }
    var screenOpen by rememberSaveable { mutableStateOf(false) }
    var dialog by remember { mutableStateOf<AdminDialog?>(null) }
    val now by produceState(System.currentTimeMillis(), lifecycle) {
        lifecycle.repeatOnLifecycle(Lifecycle.State.STARTED) {
            while (true) { value = System.currentTimeMillis(); delay(1_000) }
        }
    }
    LaunchedEffect(model) { model.connect() }
    DisposableEffect(repo, lifecycle) {
        val observer = LifecycleEventObserver { _, event ->
            when (event) {
                Lifecycle.Event.ON_START -> repo.start()
                Lifecycle.Event.ON_STOP -> { screenOpen = false; repo.stop() }
                else -> Unit
            }
        }
        lifecycle.addObserver(observer)
        if (lifecycle.currentState.isAtLeast(Lifecycle.State.STARTED)) repo.start()
        onDispose { lifecycle.removeObserver(observer); repo.stop() }
    }
    val device = snapshot?.devices?.firstOrNull { it.deviceId == selectedId }
    BackHandler(selectedId != null || screenOpen) {
        if (screenOpen) screenOpen = false else selectedId = null
    }
    MaterialTheme(colorScheme = LabColors) {
        Scaffold(containerColor = Periwinkle, contentWindowInsets = WindowInsets.safeDrawing,
            bottomBar = {
                if (snapshot != null && !screenOpen) FloatingNavigation(tab) { tab = it; selectedId = null }
            }
        ) { insets ->
            Column(Modifier.fillMaxSize().padding(insets).imePadding()) {
                if (snapshot == null) {
                    AuthorizationPage(connection, operation, model::retry)
                } else {
                    val current = snapshot!!
                    Row(Modifier.fillMaxWidth().padding(horizontal = 20.dp, vertical = 8.dp), verticalAlignment = Alignment.CenterVertically) {
                        if (selectedId != null) IconButton(onClick = { if (screenOpen) screenOpen = false else selectedId = null }) { Icon(Icons.AutoMirrored.Filled.ArrowBack, "Back") }
                        Column(Modifier.weight(1f)) {
                            Text(if (screenOpen) "Screen viewer" else device?.name ?: if (tab == "Overview") current.labName else tab, style = MaterialTheme.typography.titleLarge, fontWeight = FontWeight.SemiBold)
                            Caption(if (device != null) "LabMinion · ${device.deviceId.take(8)}" else "LabMinion · ${formatTime(current.serverReceivedAt)}")
                        }
                        IconButton(onClick = model::refresh, enabled = !operation.busy) { Icon(Icons.Default.Refresh, "Refresh lab snapshot") }
                    }
                    if (connection !is ConnectionState.Connected) {
                        MessageBanner(when (val state = connection) {
                            is ConnectionState.Error -> "Cloud error: ${state.message}"
                            is ConnectionState.Offline -> "Offline: ${state.message}. Cached readings are not live."
                            else -> "Connecting to cloud… Cached readings are not live."
                        }, error = connection !is ConnectionState.Connecting)
                    }
                    if (operation.busy) LinearProgressIndicator(Modifier.fillMaxWidth())
                    operation.message?.let { message -> MessageBanner(message, operation.error, model::dismissMessage) }
                    when {
                        selectedId != null && device == null -> EmptyPanel("Computer no longer available", "Refresh the lab snapshot or go back to Devices.")
                        device != null && screenOpen -> ScreenViewer(repo, device, now) { screenOpen = false }
                        device != null -> DeviceDetail(model, device, current, connection, now, onScreen = { screenOpen = true }, onDialog = { dialog = it })
                        tab == "Overview" -> Overview(current, connection, now, onDevices = { tab = "Devices" }, onAlerts = { tab = "Alerts" }, onSelect = { selectedId = it })
                        tab == "Devices" -> DevicesPage(current, connection, now) { selectedId = it }
                        tab == "Alerts" -> AlertsPage(current, operation.busy, onSelect = { selectedId = it }, onAcknowledge = { id -> model.runAction("Alert acknowledged") { repo.acknowledgeAlert(id); repo.refresh() } }, onFault = { dialog = AdminDialog.Form(FormKind.Fault, it) })
                        else -> WorkPage(current, operation.busy, onSelect = { selectedId = it }, onDialog = { dialog = it })
                    }
                }
            }
        }
        val currentSnapshot = snapshot
        if (currentSnapshot != null) dialog?.let { active ->
            AdminDialogs(active, currentSnapshot, model, onDismiss = { dialog = null })
        }
    }
}

@Composable
private fun FloatingNavigation(selected: String, onSelect: (String) -> Unit) {
    val destinations = listOf("Overview" to Icons.Default.Home, "Devices" to Icons.Default.Computer, "Alerts" to Icons.Default.Notifications, "More" to Icons.Default.GridView)
    Surface(Modifier.navigationBarsPadding().padding(horizontal = 20.dp, vertical = 8.dp).fillMaxWidth(), shape = RoundedCornerShape(40.dp), color = Color(0xFF18191E), shadowElevation = 8.dp) {
        Row(Modifier.padding(horizontal = 8.dp, vertical = 6.dp)) {
            destinations.forEach { (label, icon) ->
                val active = selected == label
                Column(Modifier.weight(1f).clickable(onClick = { onSelect(label) }).padding(vertical = 10.dp), horizontalAlignment = Alignment.CenterHorizontally, verticalArrangement = Arrangement.spacedBy(4.dp)) {
                    Icon(icon, null, tint = if (active) Color(0xFF91A8FF) else Color(0xFFB6BAC7), modifier = Modifier.size(23.dp))
                    Text(label, color = if (active) Color(0xFFAAC0FF) else Color(0xFFE0E2EA), style = MaterialTheme.typography.labelSmall)
                }
            }
        }
    }
}

@Composable
private fun AuthorizationPage(connection: ConnectionState, operation: OperationState, retry: () -> Unit) {
    Column(Modifier.fillMaxSize().padding(24.dp), verticalArrangement = Arrangement.Center, horizontalAlignment = Alignment.CenterHorizontally) {
        Icon(Icons.Default.AdminPanelSettings, null, Modifier.size(64.dp), tint = Accent)
        Spacer(Modifier.height(24.dp))
        Text("LabMinion Admin", style = MaterialTheme.typography.headlineMedium)
        Spacer(Modifier.height(16.dp))
        val error = when (connection) { is ConnectionState.Error -> connection.message; is ConnectionState.Offline -> connection.message; else -> operation.message }
        if (error == null) {
            CircularProgressIndicator(Modifier.size(32.dp))
            Spacer(Modifier.height(16.dp))
            Text("Connecting this authorized phone to your lab…")
        } else {
            Text("Authorization or connection unavailable", style = MaterialTheme.typography.titleMedium)
            Spacer(Modifier.height(12.dp))
            Text(error, color = MaterialTheme.colorScheme.error)
            Spacer(Modifier.height(12.dp))
            Caption("First setup requires internet and a provisioned APK. If authorization was consumed or revoked, obtain a newly provisioned APK from the lab administrator. No account sign-in is required.")
            Spacer(Modifier.height(24.dp))
            Button(onClick = retry, enabled = !operation.busy) { Text(if (operation.busy) "Retrying…" else "Retry") }
        }
    }
}

@Composable
internal fun MessageBanner(message: String, error: Boolean = false, dismiss: (() -> Unit)? = null) {
    Surface(color = if (error) Color(0xFFFFE8E5) else Color(0xFFDFE6FF), modifier = Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 4.dp), shape = RoundedCornerShape(12.dp)) {
        Row(Modifier.padding(start = 12.dp, top = 8.dp, bottom = 8.dp, end = 4.dp), verticalAlignment = Alignment.CenterVertically) {
            Text(message, Modifier.weight(1f), style = MaterialTheme.typography.bodySmall, color = if (error) Color(0xFF7F211B) else Color(0xFF293B75))
            if (dismiss != null) IconButton(onClick = dismiss) { Icon(Icons.Default.Close, "Dismiss message", Modifier.size(18.dp)) }
        }
    }
}

@Composable
internal fun EmptyPanel(title: String, text: String) {
    LabCard(Modifier.padding(horizontal = 20.dp)) { SectionTitle(title); Caption(text) }
}

@Composable
private fun Overview(snapshot: LabSnapshot, connection: ConnectionState, now: Long, onDevices: () -> Unit, onAlerts: () -> Unit, onSelect: (String) -> Unit) {
    val active = remember(snapshot.devices) { snapshot.devices.filter { it.retiredAt == null } }
    val fresh = remember(active, connection, now / 1000) { if (connection is ConnectionState.Connected) active.filter { it.latest != null && recent(it.receivedAt, now) } else emptyList() }
    val attention = remember(snapshot.alerts) {
        snapshot.alerts.filter { it.resolvedAt == null }.map { it.deviceId }.toSet().size
    }
    val cpu = remember(fresh) { fresh.mapNotNull { it.latest?.cpuPercent?.takeIf(Double::isFinite) }.takeIf { it.isNotEmpty() }?.average() }
    val memory = remember(fresh) {
        val samples = fresh.mapNotNull { it.latest }.filter { it.memoryTotalBytes > 0 }
        samples.takeIf { it.isNotEmpty() }?.let { values -> values.sumOf { it.memoryUsedBytes.toDouble() } / values.sumOf { it.memoryTotalBytes.toDouble() } * 100 }
    }
    LazyColumn(contentPadding = PaddingValues(start = 20.dp, end = 20.dp, bottom = 16.dp), verticalArrangement = Arrangement.spacedBy(16.dp)) {
        item { ReportingRing(fresh.size, active.size) }
        item { Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(12.dp)) {
            Card(Modifier.weight(1f).clickable(onClick = onDevices), shape = RoundedCornerShape(24.dp), colors = CardDefaults.cardColors(containerColor = Color.White)) { Column(Modifier.padding(20.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) { Icon(Icons.Default.Sensors, null, tint = Accent); MetricValue("Reporting", "${fresh.size} / ${active.size}") } }
            Card(Modifier.weight(1f).clickable(onClick = onAlerts), shape = RoundedCornerShape(24.dp), colors = CardDefaults.cardColors(containerColor = Color.White)) { Column(Modifier.padding(20.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) { Icon(Icons.Default.WarningAmber, null, tint = Accent); MetricValue("Needs attention", attention.toString()) } }
        } }
        item { LabCard { SectionTitle("Resource usage"); Row(Modifier.fillMaxWidth()) { MetricValue("Mean CPU", percent(cpu), Modifier.weight(1f)); MetricValue("RAM · weighted", percent(memory), Modifier.weight(1f)) }; Caption("From ${fresh.size} computers with cloud readings received within 45 seconds. This is reporting availability, not a hardware health score.") } }
        if (active.isEmpty()) item { LabCard { SectionTitle("No active computers"); Caption("Enrolled computers will appear here when the Windows agent reports to this lab.") } }
        else {
            item { SectionTitle("Computers") }
            items(active.take(5), key = { it.deviceId }) { device -> DeviceCard(device, connection, now) { onSelect(device.deviceId) } }
            item { TextButton(onClick = onDevices, modifier = Modifier.fillMaxWidth()) { Text("View all computers"); Icon(Icons.AutoMirrored.Filled.KeyboardArrowRight, null) } }
        }
    }
}

@Composable
private fun DevicesPage(snapshot: LabSnapshot, connection: ConnectionState, now: Long, onSelect: (String) -> Unit) {
    var search by rememberSaveable { mutableStateOf("") }
    var retired by rememberSaveable { mutableStateOf(false) }
    val devices = remember(snapshot.devices, search, retired) { snapshot.devices.filter { (it.retiredAt != null) == retired && (it.name.contains(search, true) || it.deviceId.contains(search, true)) } }
    LazyColumn(contentPadding = PaddingValues(20.dp), verticalArrangement = Arrangement.spacedBy(12.dp)) {
        item { OutlinedTextField(search, { search = it }, Modifier.fillMaxWidth(), label = { Text("Search computers") }, leadingIcon = { Icon(Icons.Default.Search, null) }, singleLine = true, shape = RoundedCornerShape(20.dp)) }
        item { Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) { FilterChip(!retired, { retired = false }, { Text("Active") }); FilterChip(retired, { retired = true }, { Text("Retired") }) } }
        if (devices.isEmpty()) item { LabCard { SectionTitle("No matching computers"); Caption(if (retired) "Retired computers remain available for history and audit." else "Try another name or device ID.") } }
        items(devices, key = { it.deviceId }) { device -> DeviceCard(device, connection, now) { onSelect(device.deviceId) } }
    }
}

@Composable
private fun DeviceCard(device: DeviceRecord, connection: ConnectionState, now: Long, onClick: () -> Unit) {
    Card(onClick = onClick, modifier = Modifier.fillMaxWidth(), shape = RoundedCornerShape(24.dp), colors = CardDefaults.cardColors(containerColor = Color.White)) {
        Column(Modifier.padding(20.dp), verticalArrangement = Arrangement.spacedBy(12.dp)) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                Box(Modifier.size(44.dp).background(Periwinkle, CircleShape), contentAlignment = Alignment.Center) { Icon(Icons.Default.Computer, null, tint = Accent) }
                Column(Modifier.weight(1f).padding(horizontal = 12.dp)) { Text(device.name, fontWeight = FontWeight.SemiBold); Caption(if (device.retiredAt != null) "RETIRED · ${formatTime(device.retiredAt)}" else if (connection is ConnectionState.Connected && recent(device.receivedAt, now)) "CLOUD · ${age(device.receivedAt, now)}" else "STALE · ${age(device.receivedAt, now)}") }
                Icon(Icons.AutoMirrored.Filled.KeyboardArrowRight, "View computer", tint = Muted)
            }
            Row(horizontalArrangement = Arrangement.spacedBy(24.dp)) { Caption("CPU ${percent(device.latest?.cpuPercent)}"); Caption("RAM ${device.latest?.let { "${bytes(it.memoryUsedBytes)} / ${bytes(it.memoryTotalBytes)}" } ?: "Unavailable"}") }
        }
    }
}

private data class LiveTelemetry(val sample: TelemetrySample? = null, val received: Long? = null, val error: String? = null)

@Composable
private fun DeviceDetail(model: AdminUiModel, device: DeviceRecord, snapshot: LabSnapshot, connection: ConnectionState, now: Long, onScreen: () -> Unit, onDialog: (AdminDialog) -> Unit) {
    val lifecycle = LocalLifecycleOwner.current.lifecycle
    val live by produceState(LiveTelemetry(), device.deviceId, device.retiredAt, lifecycle) {
        if (device.retiredAt != null) return@produceState
        lifecycle.repeatOnLifecycle(Lifecycle.State.STARTED) {
            value = LiveTelemetry()
            try {
                model.repository.telemetry(device.deviceId).catch { error -> if (error is CancellationException) throw error; value = LiveTelemetry(error = error.message ?: "LAN telemetry unavailable") }.collect { value = LiveTelemetry(it, System.currentTimeMillis()) }
            } finally { value = LiveTelemetry(error = value.error) }
        }
    }
    val lanFresh = live.received?.let { now - it in 0..15_000 } == true
    val sample = if (lanFresh) live.sample else device.latest
    val source = if (lanFresh) "LAN" else if (connection is ConnectionState.Connected && recent(device.receivedAt, now)) "CLOUD" else "STALE"
    var hours by rememberSaveable(device.deviceId) { mutableIntStateOf(1) }
    var memory by rememberSaveable(device.deviceId) { mutableStateOf(false) }
    val history by model.history.collectAsStateWithLifecycle()
    val operation by model.operation.collectAsStateWithLifecycle()
    val command by model.command.collectAsStateWithLifecycle()
    val commandDevice by model.commandDevice.collectAsStateWithLifecycle()
    val endpoints by model.repository.lan.collectAsStateWithLifecycle()
    LaunchedEffect(device.deviceId, hours) { model.loadHistory(device.deviceId, hours) }
    LazyColumn(contentPadding = PaddingValues(20.dp), verticalArrangement = Arrangement.spacedBy(16.dp)) {
        item { LabCard {
            Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceBetween) { SectionTitle("$source readings"); Caption(if (lanFresh) "${((now - (live.received ?: now)) / 1000).coerceAtLeast(0)}s ago" else age(device.receivedAt, now)) }
            Caption("Observed ${formatTime(sample?.observedAt)} · Cloud received ${formatTime(device.receivedAt)}")
            live.error?.let { Caption(it) }
            if (device.retiredAt != null) Caption("Retired ${formatTime(device.retiredAt)}. Monitoring and new commands are disabled; history is retained.")
            if (sample == null) Caption("No telemetry received for this computer.") else {
                Row(Modifier.fillMaxWidth()) { MetricValue("CPU", percent(sample.cpuPercent), Modifier.weight(1f)); MetricValue("RAM", if (sample.memoryTotalBytes > 0) percent(sample.memoryUsedBytes.toDouble() / sample.memoryTotalBytes * 100) else "Unavailable", Modifier.weight(1f)) }
                Caption("${bytes(sample.memoryUsedBytes)} of ${bytes(sample.memoryTotalBytes)} RAM · uptime ${sample.uptimeSecs / 3600}h ${(sample.uptimeSecs / 60) % 60}m")
            }
        } }
        item { LabCard {
            SectionTitle("Resource history")
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) { FilterChip(!memory, { memory = false }, { Text("CPU") }); FilterChip(memory, { memory = true }, { Text("RAM") }) }
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) { listOf(1, 6, 24).forEach { range -> FilterChip(hours == range, { hours = range }, { Text("${range}h") }) } }
            when {
                history.deviceId != device.deviceId || history.hours != hours || history.loading -> LinearProgressIndicator(Modifier.fillMaxWidth())
                history.error != null -> { Text(history.error!!, color = MaterialTheme.colorScheme.error); TextButton(onClick = { model.loadHistory(device.deviceId, hours) }) { Text("Retry history") } }
                else -> HistoryChart(history.points, memory, hours)
            }
        } }
        if (device.retiredAt == null) item { LabCard {
            SectionTitle("Computer controls")
            Caption("Controls send real requests. Nothing is executed just by opening this page.")
            Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                OutlinedButton(onClick = onScreen, modifier = Modifier.weight(1f), enabled = sample?.capabilities?.screenCapture == true) { Text("View screen") }
                OutlinedButton(onClick = { onDialog(AdminDialog.Pause(device.deviceId)) }, modifier = Modifier.weight(1f), enabled = !operation.busy && sample?.capabilities?.inputLock == true) { Text("Pause input") }
            }
            Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                TextButton(onClick = { onDialog(AdminDialog.Release(device.deviceId)) }, modifier = Modifier.weight(1f), enabled = !operation.busy && sample?.capabilities?.inputLock == true) { Text("Release input") }
                TextButton(onClick = { model.loadPolicy(device.deviceId); onDialog(AdminDialog.Policy(device.deviceId)) }, modifier = Modifier.weight(1f), enabled = !operation.busy) { Text("Website policy") }
            }
            if (sample?.capabilities?.screenCapture != true) Caption("Screen helper is not ready. Sign in to Windows and acknowledge the monitoring notice.")
            if (sample?.capabilities?.inputLock != true) Caption("Input helper is not ready. Check the signed-in Windows session and its monitoring notice.")
            if (command != null && commandDevice == device.deviceId) {
                HorizontalDivider()
                Text("Command: ${command!!.status}", fontWeight = FontWeight.Medium)
                Caption("Expires ${formatTime(command!!.expiresAt)} · ${command!!.commandId.take(8)}")
                command!!.error?.let { Text(it, color = MaterialTheme.colorScheme.error) }
                TextButton(model::refreshCommand, enabled = !operation.busy) { Text("Refresh command status") }
            }
        } }
        item { LabCard {
            SectionTitle("Disk volumes")
            if (sample?.disks.isNullOrEmpty()) Caption("No disk measurements reported.")
            sample?.disks?.forEach { disk ->
                Text(disk.mount, fontWeight = FontWeight.Medium)
                Caption("${bytes(disk.availableBytes)} free of ${bytes(disk.totalBytes)}")
                if (disk.totalBytes > 0) LinearProgressIndicator(progress = { (1 - disk.availableBytes.toDouble() / disk.totalBytes).toFloat().coerceIn(0f, 1f) }, modifier = Modifier.fillMaxWidth(), color = Accent, trackColor = Periwinkle)
            }
        } }
        item { LabCard {
            SectionTitle("Network rates")
            if (sample?.networks.isNullOrEmpty()) Caption("No network rates reported. A new agent sample may be required to calculate rates.")
            sample?.networks?.forEach { network -> Text(network.interfaceName, fontWeight = FontWeight.Medium); Caption("↓ ${rate(network.receivedBytesPerSec)}    ↑ ${rate(network.transmittedBytesPerSec)}") }
        } }
        item { SectionTitle("Reported processes") }
        if (sample?.processes.isNullOrEmpty()) item { LabCard { Caption("No process measurements reported.") } }
        items(sample?.processes.orEmpty(), key = { "${it.pid}:${it.name}" }) { process -> LabCard { Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceBetween) { Text(process.name, Modifier.weight(1f), fontWeight = FontWeight.Medium); Text(percent(process.cpuPercent)) }; Caption("PID ${process.pid} · ${bytes(process.memoryBytes)} RAM") } }
        item { LabCard {
            SectionTitle("Connection & records")
            Caption(endpoints[device.deviceId]?.let { "Discovered LAN address: ${it.host}:${it.port}" } ?: "No LAN address discovered.")
            Caption(if (device.tlsCertificatePem == null) "No registered TLS certificate. Update the Windows agent before using LAN features; certificate checks cannot be bypassed." else "LAN connections are pinned to the device's registered TLS certificate and verify its hostname.")
            Caption("Enrolled ${formatTime(device.enrolledAt)} · Last seen ${formatTime(device.lastSeenAt)}")
            if (device.retiredAt == null) {
                TextButton(onClick = { onDialog(AdminDialog.Form(FormKind.Address, device.deviceId)) }) { Text("Set manual LAN address") }
                TextButton(onClick = { onDialog(AdminDialog.Form(FormKind.Fault, device.deviceId)) }, enabled = !operation.busy) { Text("Report a fault") }
                TextButton(onClick = { onDialog(AdminDialog.Form(FormKind.Maintenance, device.deviceId)) }, enabled = !operation.busy) { Text("Schedule maintenance") }
                TextButton(onClick = { onDialog(AdminDialog.Retire(device.deviceId)) }, enabled = !operation.busy, colors = ButtonDefaults.textButtonColors(contentColor = MaterialTheme.colorScheme.error)) { Text("Retire computer") }
            }
        } }
        item { SectionTitle("Device audit") }
        val events = snapshot.audit.filter { it.deviceId == device.deviceId }
        if (events.isEmpty()) item { LabCard { Caption("No audit events in the latest snapshot.") } }
        items(events, key = { it.eventId }) { AuditCard(it, null) }
    }
}

@Composable
private fun AlertsPage(snapshot: LabSnapshot, busy: Boolean, onSelect: (String) -> Unit, onAcknowledge: (String) -> Unit, onFault: (String) -> Unit) {
    var includeResolved by rememberSaveable { mutableStateOf(false) }
    val devices = remember(snapshot.devices) { snapshot.devices.associateBy { it.deviceId } }
    val alerts = remember(snapshot.alerts, includeResolved) { snapshot.alerts.filter { includeResolved || it.resolvedAt == null } }
    LazyColumn(contentPadding = PaddingValues(20.dp), verticalArrangement = Arrangement.spacedBy(16.dp)) {
        item { Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.SpaceBetween) { Text("Include resolved"); Switch(includeResolved, { includeResolved = it }) } }
        if (alerts.isEmpty()) item { LabCard { SectionTitle("No ${if (includeResolved) "recorded" else "open"} alerts"); Caption("Alerts reported by your lab will appear here.") } }
        items(alerts, key = { it.alertId }) { alert -> LabCard {
            SectionTitle(alert.kind.replace('_', ' '))
            TextButton({ onSelect(alert.deviceId) }, contentPadding = PaddingValues(0.dp)) { Text(devices[alert.deviceId]?.name ?: alert.deviceId) }
            Caption("Opened ${formatTime(alert.openedAt)}")
            if (alert.resolvedAt != null) Caption("Resolved ${formatTime(alert.resolvedAt)}")
            if (alert.acknowledgedAt != null) Caption("Acknowledged ${formatTime(alert.acknowledgedAt)}")
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                if (alert.acknowledgedAt == null) OutlinedButton({ onAcknowledge(alert.alertId) }, enabled = !busy) { Text("Acknowledge") }
                if (devices[alert.deviceId]?.retiredAt == null) TextButton({ onFault(alert.deviceId) }, enabled = !busy) { Text("Report fault") }
            }
        } }
    }
}

@Composable
private fun WorkPage(snapshot: LabSnapshot, busy: Boolean, onSelect: (String) -> Unit, onDialog: (AdminDialog) -> Unit) {
    var section by rememberSaveable { mutableStateOf("Work") }
    val context = LocalContext.current
    val devices = remember(snapshot.devices) { snapshot.devices.associateBy { it.deviceId } }
    LazyColumn(contentPadding = PaddingValues(20.dp), verticalArrangement = Arrangement.spacedBy(16.dp)) {
        item { Row(Modifier.horizontalScroll(rememberScrollState()), horizontalArrangement = Arrangement.spacedBy(8.dp)) { listOf("Work", "Repairs", "Audit", "Connection").forEach { label -> FilterChip(section == label, { section = label }, { Text(label) }) } } }
        when (section) {
            "Work" -> {
                item { LabCard { SectionTitle("Lab work desk"); Caption("Faults, repairs and maintenance are stored in the lab's real cloud records."); Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) { Button({ onDialog(AdminDialog.Form(FormKind.Fault)) }, enabled = !busy && snapshot.devices.any { it.retiredAt == null }) { Text("Report fault") }; OutlinedButton({ onDialog(AdminDialog.Form(FormKind.Maintenance)) }, enabled = !busy && snapshot.devices.any { it.retiredAt == null }) { Text("Schedule") } } } }
                item { SectionTitle("Open faults") }
                val faults = snapshot.faults.filter { !it.status.equals("resolved", true) }
                if (faults.isEmpty()) item { LabCard { Caption("No open faults.") } }
                items(faults, key = { it.faultId }) { fault -> LabCard { Text(fault.summary, fontWeight = FontWeight.Medium); TextButton({ onSelect(fault.deviceId) }, contentPadding = PaddingValues(0.dp)) { Text(devices[fault.deviceId]?.name ?: fault.deviceId) }; Caption("${fault.status} · ${formatTime(fault.createdAt)}"); OutlinedButton({ onDialog(AdminDialog.Form(FormKind.Resolve, fault.deviceId, fault.faultId)) }, enabled = !busy) { Text("Record repair & resolve") } } }
                item { SectionTitle("Maintenance") }
                if (snapshot.maintenance.isEmpty()) item { LabCard { Caption("No scheduled maintenance.") } }
                items(snapshot.maintenance, key = { it.maintenanceId }) { work -> LabCard { Text(work.summary, fontWeight = FontWeight.Medium); TextButton({ onSelect(work.deviceId) }, contentPadding = PaddingValues(0.dp)) { Text(devices[work.deviceId]?.name ?: work.deviceId) }; Caption("Due ${formatTime(work.dueAt)}"); if (work.completedAt == null) OutlinedButton({ onDialog(AdminDialog.CompleteMaintenance(work.maintenanceId)) }, enabled = !busy) { Text("Mark completed") } else Caption("Completed ${formatTime(work.completedAt)}") } }
            }
            "Repairs" -> {
                item { SectionTitle("Repair history") }
                if (snapshot.repairs.isEmpty()) item { LabCard { Caption("No repairs recorded.") } }
                items(snapshot.repairs, key = { it.repairId }) { repair -> LabCard { Text(repair.notes); TextButton({ onSelect(repair.deviceId) }, contentPadding = PaddingValues(0.dp)) { Text(devices[repair.deviceId]?.name ?: repair.deviceId) }; Caption("Performed ${formatTime(repair.performedAt)} · fault ${repair.faultId.take(8)}") } }
            }
            "Audit" -> {
                item { SectionTitle("Latest ${snapshot.audit.size} audit events"); Caption("The cloud snapshot includes up to the last 100 events. An audit outcome is shown as recorded, not inferred.") }
                if (snapshot.audit.isEmpty()) item { LabCard { Caption("No audit events available.") } }
                items(snapshot.audit, key = { it.eventId }) { event -> AuditCard(event, devices[event.deviceId]?.name) }
            }
            else -> {
                item { LabCard {
                    SectionTitle("LAN discovery")
                    Caption("Connect this phone and the computers to the same Wi-Fi or network. Android discovers LabMinion services while the app is in the foreground. If multicast discovery is blocked, open a computer and set its manual LAN address.")
                    Caption("LAN access uses short-lived cloud grants and a registered TLS certificate. A missing certificate or hostname mismatch requires fixing the Windows agent certificate, not disabling security.")
                    SectionTitle("Freshness & privacy")
                    Caption("Cloud readings report received time. After 45 seconds they are marked stale. LAN telemetry is current for 15 seconds. A screen frame older than 5 seconds is hidden. Cloud polling and discovery stop when the app is backgrounded; the screen viewer never starts automatically.")
                    Caption("Android's system settings show the actual permissions for this installation. This app does not use your phone's camera, microphone or photos.")
                    OutlinedButton(onClick = { context.startActivity(Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS, Uri.parse("package:${context.packageName}"))) }) { Text("Open Android app settings") }
                } }
            }
        }
    }
}

@Composable
internal fun AuditCard(event: AuditRecord, name: String?) {
    LabCard { Text(event.action.replace('_', ' '), fontWeight = FontWeight.Medium); Text("Outcome: ${event.outcome}", style = MaterialTheme.typography.bodyMedium); Caption("${name ?: event.deviceId} · ${formatTime(event.occurredAt)}"); Caption("Actor: ${event.actor}") }
}

internal enum class FormKind { Fault, Maintenance, Resolve, Address }
internal sealed interface AdminDialog {
    data class Pause(val deviceId: String) : AdminDialog
    data class Release(val deviceId: String) : AdminDialog
    data class Retire(val deviceId: String) : AdminDialog
    data class Policy(val deviceId: String) : AdminDialog
    data class Form(val kind: FormKind, val deviceId: String? = null, val recordId: String? = null) : AdminDialog
    data class CompleteMaintenance(val id: String) : AdminDialog
}
