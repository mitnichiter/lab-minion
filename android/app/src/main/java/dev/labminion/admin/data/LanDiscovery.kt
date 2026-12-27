package dev.labminion.admin.data

import android.content.Context
import android.net.nsd.NsdManager
import android.net.nsd.NsdServiceInfo
import android.os.Handler
import android.os.Looper
import dev.labminion.admin.core.LanEndpoint
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow

@Suppress("DEPRECATION")
internal class LanDiscovery(context: Context, private val registered: (String) -> Boolean) {
    private val manager = context.getSystemService(Context.NSD_SERVICE) as NsdManager
    private val handler = Handler(Looper.getMainLooper())
    private val connectivity = context.getSystemService(Context.CONNECTIVITY_SERVICE) as android.net.ConnectivityManager
    private val _endpoints = MutableStateFlow<Map<String, LanEndpoint>>(emptyMap())
    val endpoints: StateFlow<Map<String, LanEndpoint>> = _endpoints
    private val _errors = MutableStateFlow<String?>(null)
    val errors: StateFlow<String?> = _errors
    @Volatile var error: String? = null
        private set(value) { field = value; _errors.value = value }
    private var listener: NsdManager.DiscoveryListener? = null
    private val discovered = LinkedHashMap<String, LanEndpoint>()
    private val manual = LinkedHashMap<String, LanEndpoint>()
    private val pending = ArrayDeque<NsdServiceInfo>()
    private var resolving = false
    private var generation = 0
    private var resolutionTicket = 0L
    private var resolvingName: String? = null
    private var activeResolver: NsdManager.ResolveListener? = null

    fun start() = handler.post {
        if (listener != null) return@post
        error = null
        val current = ++generation
        val discovery = object : NsdManager.DiscoveryListener {
            override fun onDiscoveryStarted(type: String) = Unit
            override fun onDiscoveryStopped(type: String) = Unit
            override fun onStartDiscoveryFailed(type: String, code: Int) {
                if (current != generation) return
                error = "LAN discovery is unavailable (Android NSD $code). Enter the PC address manually."
                stop()
            }
            override fun onStopDiscoveryFailed(type: String, code: Int) = Unit
            override fun onServiceFound(info: NsdServiceInfo) {
                handler.post {
                    if (current != generation || listener == null || !info.serviceType.startsWith("_lab-minion._tcp") ||
                        pending.size >= 32 || discovered.size >= 256) return@post
                    if (pending.none { it.serviceName == info.serviceName }) pending.addLast(info)
                    resolveNext(current)
                }
            }
            override fun onServiceLost(info: NsdServiceInfo) {
                handler.post {
                    if (current == generation) {
                        pending.removeAll { it.serviceName == info.serviceName }
                        discovered.remove(info.serviceName)
                        if (resolvingName == info.serviceName) resolvingName = null
                        publish()
                    }
                }
            }
        }
        listener = discovery
        try { manager.discoverServices("_lab-minion._tcp.", NsdManager.PROTOCOL_DNS_SD, discovery) }
        catch (_: SecurityException) { error = "Android denied LAN discovery. Check local-network permissions or enter the PC address manually."; stop() }
        catch (_: IllegalArgumentException) { error = "LAN discovery is unavailable. Enter the PC address manually."; stop() }
    }

    fun stop() = handler.post {
        generation++
        val old = listener
        resolutionTicket++
        cancelResolution()
        listener = null
        pending.clear()
        resolving = false
        discovered.clear()
        publish()
        if (old != null) try { manager.stopServiceDiscovery(old) } catch (_: IllegalArgumentException) { /* Already stopped by Android. */ }
    }

    fun setManual(endpoint: LanEndpoint) = handler.post {
        manual[endpoint.deviceId] = endpoint
        publish()
    }

    fun prune() = handler.post {
        manual.entries.removeAll { !registered(it.key) }
        discovered.entries.removeAll { !registered(it.value.deviceId) }
        publish()
    }

    private fun publish() {
        _endpoints.value = discovered.values.filter { registered(it.deviceId) }.groupBy { it.deviceId }.mapValues { (_, routes) ->
            val first = routes.first()
            val hosts = routes.filter { it.port == first.port }.flatMap { it.addresses() }.distinct().take(8)
            first.copy(host = hosts.first(), alternateHosts = hosts.drop(1))
        } + manual.filterKeys { registered(it) }
    }

    private fun resolveNext(current: Int) {
        if (resolving || pending.isEmpty() || current != generation || listener == null) return
        val info = pending.removeFirst()
        resolving = true
        resolvingName = info.serviceName
        val ticket = ++resolutionTicket
        val resolver = object : NsdManager.ResolveListener {
            override fun onResolveFailed(service: NsdServiceInfo, code: Int) = handler.post {
                if (current == generation && ticket == resolutionTicket) {
                    activeResolver = null
                    resolving = false
                    resolveNext(current)
                }
            }.let { Unit }
            override fun onServiceResolved(service: NsdServiceInfo) = handler.post {
                if (current != generation || ticket != resolutionTicket || listener == null) return@post
                activeResolver = null
                resolving = false
                val id = service.attributes["device_id"]?.toString(Charsets.UTF_8)
                val local = connectivity.getLinkProperties(connectivity.activeNetwork)?.linkAddresses.orEmpty()
                val addresses = if (android.os.Build.VERSION.SDK_INT >= 34) service.hostAddresses else listOfNotNull(service.host)
                val hosts = addresses.sortedByDescending { address ->
                    local.maxOfOrNull { link -> matchingNetworkPrefix(address.address, link.address.address, link.prefixLength) } ?: 0
                }.mapNotNull { it.hostAddress }.distinct().take(8)
                if (resolvingName == info.serviceName && id != null && registered(id) && hosts.isNotEmpty() && service.port in 1..65535) {
                    val previous = discovered[info.serviceName]?.takeIf { it.deviceId == id && it.port == service.port }?.addresses().orEmpty()
                    val routes = (hosts + previous).distinct().take(8)
                    discovered[info.serviceName] = LanEndpoint(id, routes.first(), service.port, routes.drop(1))
                    publish()
                }
                resolveNext(current)
            }.let { Unit }
        }
        activeResolver = resolver
        try {
            manager.resolveService(info, resolver)
            handler.postDelayed({
                if (current == generation && ticket == resolutionTicket && activeResolver === resolver) {
                    resolutionTicket++
                    cancelResolution()
                    resolving = false
                    resolveNext(current)
                }
            }, 6_000)
        } catch (_: SecurityException) {
            activeResolver = null
            resolving = false
            error = "Android denied LAN discovery. Enter the PC address manually."
            pending.clear()
        } catch (_: IllegalArgumentException) {
            activeResolver = null
            resolving = false
            resolveNext(current)
        }
    }

    private fun cancelResolution() {
        val resolver = activeResolver
        activeResolver = null
        resolvingName = null
        if (resolver != null && android.os.Build.VERSION.SDK_INT >= 34) {
            try { manager.stopServiceResolution(resolver) } catch (_: IllegalArgumentException) { /* Already completed. */ }
        }
    }
}

/** Route preference only, never an authorization or certificate decision. */
internal fun matchingNetworkPrefix(address: ByteArray, local: ByteArray, prefixLength: Int): Int {
    if (address.size != local.size || prefixLength !in 1..(address.size * 8)) return 0
    for (bit in 0 until prefixLength) {
        val mask = 1 shl (7 - bit % 8)
        if ((address[bit / 8].toInt() and mask) != (local[bit / 8].toInt() and mask)) return 0
    }
    return prefixLength
}
