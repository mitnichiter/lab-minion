package dev.labminion.admin.ui

import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import dev.labminion.admin.core.HistoryPoint
import java.time.Instant
import java.time.ZoneId
import java.time.format.DateTimeFormatter
import java.util.Locale
import kotlin.math.cos
import kotlin.math.sin

internal val Periwinkle = Color(0xFFEDF0FF)
internal val Accent = Color(0xFF6688FF)
internal val Ink = Color(0xFF171923)
internal val Muted = Color(0xFF5D6478)
internal val LabColors = lightColorScheme(primary = Color(0xFF3E5DCB), onPrimary = Color.White, primaryContainer = Color(0xFFDEE5FF), onPrimaryContainer = Color(0xFF23377C), background = Periwinkle, onBackground = Ink, surface = Color.White, onSurface = Ink, surfaceVariant = Color(0xFFE7EBFA), onSurfaceVariant = Muted, error = Color(0xFFB3261E))

@Composable
internal fun LabCard(modifier: Modifier = Modifier, content: @Composable ColumnScope.() -> Unit) {
    Card(modifier.fillMaxWidth(), shape = RoundedCornerShape(24.dp), colors = CardDefaults.cardColors(containerColor = Color.White)) {
        Column(Modifier.padding(20.dp), verticalArrangement = Arrangement.spacedBy(12.dp), content = content)
    }
}

@Composable
internal fun SectionTitle(title: String) { Text(title, style = MaterialTheme.typography.titleMedium, fontWeight = FontWeight.SemiBold) }

@Composable
internal fun Caption(text: String, modifier: Modifier = Modifier) { Text(text, modifier, style = MaterialTheme.typography.bodySmall, color = Muted) }

@Composable
internal fun MetricValue(label: String, value: String, modifier: Modifier = Modifier) {
    Column(modifier, verticalArrangement = Arrangement.spacedBy(8.dp)) {
        Caption(label)
        Text(value, style = MaterialTheme.typography.headlineSmall, fontWeight = FontWeight.Medium)
    }
}

@Composable
internal fun ReportingRing(reporting: Int, total: Int) {
    val fraction = if (total == 0) 0f else (reporting.toFloat() / total).coerceIn(0f, 1f)
    Box(Modifier.fillMaxWidth().height(300.dp).semantics { contentDescription = "$reporting of $total active computers reporting in the last 45 seconds" }, contentAlignment = Alignment.Center) {
        Canvas(Modifier.size(280.dp)) {
            val stroke = 18.dp.toPx()
            val inset = 24.dp.toPx()
            val diameter = size.minDimension - inset * 2
            drawArc(Color.White, -90f, 360f, false, topLeft = Offset(inset, inset), size = androidx.compose.ui.geometry.Size(diameter, diameter), style = Stroke(stroke, cap = StrokeCap.Round))
            if (fraction > 0) drawArc(Accent, -90f, 360f * fraction, false, topLeft = Offset(inset, inset), size = androidx.compose.ui.geometry.Size(diameter, diameter), style = Stroke(stroke, cap = StrokeCap.Round))
            val radius = size.minDimension / 2 - 5.dp.toPx()
            repeat(40) { index ->
                val radians = Math.toRadians(index * 9.0 - 90.0)
                drawCircle(if (index < (fraction * 40).toInt()) Accent else Color.White, 2.dp.toPx(), Offset(center.x + cos(radians).toFloat() * radius, center.y + sin(radians).toFloat() * radius))
            }
        }
        Column(horizontalAlignment = Alignment.CenterHorizontally, verticalArrangement = Arrangement.spacedBy(8.dp)) {
            Text(if (total == 0) "—" else "${(fraction * 100).toInt()}%", fontSize = 44.sp, fontWeight = FontWeight.Medium)
            Text("Computers reporting", style = MaterialTheme.typography.bodyMedium)
            Text("$reporting of $total active", color = Muted, style = MaterialTheme.typography.bodySmall)
        }
    }
}

internal data class PlotPoint(val time: Long, val value: Float?)

@Composable
internal fun HistoryChart(points: List<HistoryPoint>, memory: Boolean, hours: Int) {
    val series = remember(points, memory) {
        points.mapNotNull { point ->
            val time = epoch(point.at) ?: return@mapNotNull null
            val raw = if (memory) if (point.memoryTotalBytes > 0) point.memoryUsedBytes.toDouble() / point.memoryTotalBytes * 100 else null else point.cpuPercent
            PlotPoint(time, raw?.takeIf { it.isFinite() }?.toFloat()?.coerceIn(0f, 100f))
        }.sortedBy { it.time }
    }
    val peaks = remember(points, memory) {
        if (memory) emptyList() else points.mapNotNull { point ->
            val time = epoch(point.at) ?: return@mapNotNull null
            PlotPoint(time, point.cpuPeakPercent?.takeIf { it.isFinite() }?.toFloat()?.coerceIn(0f, 100f))
        }.sortedBy { it.time }
    }
    val start = series.lastOrNull()?.time?.minus(hours * 3_600_000L) ?: 0L
    val end = series.lastOrNull()?.time ?: 1L
    val gap = remember(series) {
        val steps = series.zipWithNext { a, b -> b.time - a.time }.filter { it > 0 }.sorted()
        (steps.getOrNull(steps.size / 2) ?: 60_000L).coerceAtLeast(60_000L) * 3
    }
    val label = if (memory) "RAM utilization history" else "CPU utilization history; blue average, purple peak"
    Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
        Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceBetween) { Caption("100%"); Caption(if (memory) "RAM" else "CPU · average / peak") }
        Box(Modifier.fillMaxWidth().height(144.dp).background(Color(0xFFFAFBFF), RoundedCornerShape(12.dp))) {
            Canvas(Modifier.fillMaxSize().semantics { contentDescription = label }) {
                repeat(5) { line ->
                    val y = size.height * line / 4
                    drawLine(Color(0xFFE9ECF5), Offset(0f, y), Offset(size.width, y), 1.dp.toPx())
                }
                fun plot(values: List<PlotPoint>, color: Color) {
                    val path = Path()
                    var previous: PlotPoint? = null
                    for (point in values) {
                        val value = point.value
                        if (value == null || point.time < start || point.time > end) { previous = null; continue }
                        val x = ((point.time - start).toDouble() / (end - start).coerceAtLeast(1) * size.width).toFloat()
                        val y = size.height * (1 - value / 100)
                        if (previous == null || point.time - previous.time > gap) path.moveTo(x, y) else path.lineTo(x, y)
                        drawCircle(color, 1.5.dp.toPx(), Offset(x, y))
                        previous = point
                    }
                    drawPath(path, color, style = Stroke(1.5.dp.toPx(), cap = StrokeCap.Round))
                }
                plot(peaks, Color(0xFFAAA0D9))
                plot(series, Accent)
            }
            if (series.none { it.value != null }) Text("No measurements in this range", Modifier.align(Alignment.Center).padding(12.dp), style = MaterialTheme.typography.bodySmall, color = Muted)
        }
        Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceBetween) { Caption("−${hours}h · 0%"); Caption(series.lastOrNull()?.let { formatTime(Instant.ofEpochMilli(it.time).toString()) } ?: "No data") }
        Caption("Missing samples are gaps, not zero usage.")
    }
}

internal fun epoch(value: String?): Long? = value?.let { runCatching { Instant.parse(it).toEpochMilli() }.getOrNull() }
internal fun recent(value: String?, now: Long, limit: Long = 45_000): Boolean = epoch(value)?.let { now - it in 0..limit } ?: false
internal fun percent(value: Double?): String = value?.takeIf { it.isFinite() }?.let { String.format(Locale.US, "%.1f%%", it) } ?: "Unavailable"
internal fun bytes(value: Long): String {
    if (value < 0) return "Unavailable"
    val units = arrayOf("B", "KiB", "MiB", "GiB", "TiB")
    var amount = value.toDouble()
    var index = 0
    while (amount >= 1024 && index < units.lastIndex) { amount /= 1024; index++ }
    return String.format(Locale.US, if (index == 0) "%.0f %s" else "%.1f %s", amount, units[index])
}
internal fun rate(value: Double?): String = value?.takeIf { it.isFinite() && it >= 0 }?.let { "${bytes(it.toLong())}/s" } ?: "Unavailable"
internal fun formatTime(value: String?): String = value?.let { runCatching { DateTimeFormatter.ofPattern("d MMM, HH:mm:ss").withZone(ZoneId.systemDefault()).format(Instant.parse(it)) }.getOrElse { value } } ?: "Never received"
internal fun age(value: String?, now: Long): String {
    val instant = epoch(value) ?: return "No received timestamp"
    val seconds = ((now - instant) / 1000).coerceAtLeast(0)
    return when { seconds < 60 -> "${seconds}s ago"; seconds < 3600 -> "${seconds / 60}m ago"; else -> "${seconds / 3600}h ago" }
}
