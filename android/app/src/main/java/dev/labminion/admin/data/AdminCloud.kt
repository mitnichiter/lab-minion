package dev.labminion.admin.data

import java.io.IOException
import java.util.concurrent.TimeUnit
import kotlin.coroutines.resume
import kotlin.coroutines.resumeWithException
import kotlinx.coroutines.suspendCancellableCoroutine
import kotlinx.coroutines.sync.Semaphore
import kotlinx.coroutines.sync.withPermit
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put
import okhttp3.Call
import okhttp3.Callback
import okhttp3.MediaType.Companion.toMediaType
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.RequestBody.Companion.toRequestBody
import okhttp3.Response
import okhttp3.HttpUrl

internal val wireJson = Json { ignoreUnknownKeys = true; explicitNulls = false }
internal class AuthorizationUnavailable : IOException("Authorization unavailable. This phone needs a newly provisioned administrator APK.")
internal class AdminApiException(val status: Int) : IOException(when (status) {
    400 -> "The server rejected these values. Check the request and try again."
    403 -> "This administrator is not authorized for that operation."
    404 -> "This record is no longer available in this lab."
    409 -> "This record changed. Refresh before trying again."
    429 -> "Too many requests. Please wait before retrying."
    else -> "The lab service is unavailable (HTTP $status)."
})

internal fun boundedClient(): OkHttpClient = OkHttpClient.Builder()
    .connectTimeout(5, TimeUnit.SECONDS).readTimeout(10, TimeUnit.SECONDS)
    .writeTimeout(10, TimeUnit.SECONDS).callTimeout(10, TimeUnit.SECONDS)
    .followRedirects(false).followSslRedirects(false).retryOnConnectionFailure(false).build()

internal class AdminCloud(
    private val baseUrl: HttpUrl,
    private val publicKey: String,
    private val client: OkHttpClient = boundedClient(),
) {
    private val requests = Semaphore(2)

    suspend fun bootstrap(body: JsonObject): JsonObject = post("admin-bootstrap", body, null)
    suspend fun action(token: String, action: String, payload: JsonObject): JsonObject =
        post("admin-api", buildJsonObject { put("action", action); put("payload", payload) }, token)

    private suspend fun post(function: String, body: JsonObject, token: String?): JsonObject = requests.withPermit {
        val text = body.toString()
        require(text.toByteArray(Charsets.UTF_8).size <= 64 * 1024) { "Request exceeds the lab service limit." }
        val url = baseUrl.newBuilder().addPathSegments("functions/v1/$function").build()
        val request = Request.Builder().url(url).header("apikey", publicKey)
            .header("Accept", "application/json")
            .apply { if (token != null) header("Authorization", "Bearer $token") }
            .post(text.toRequestBody("application/json; charset=utf-8".toMediaType())).build()
        val response = client.newCall(request).awaitResponse()
        response.use {
            if (it.code == 401) throw AuthorizationUnavailable()
            if (!it.isSuccessful) throw AdminApiException(it.code)
            val source = it.body?.source() ?: throw IOException("The lab service returned no data.")
            if (source.request(MAX_RESPONSE + 1) && source.buffer.size > MAX_RESPONSE) {
                throw IOException("The lab service response exceeds the safety limit.")
            }
            wireJson.parseToJsonElement(source.readUtf8()) as? JsonObject
                ?: throw IOException("The lab service returned an invalid response.")
        }
    }

    private companion object { const val MAX_RESPONSE = 4L * 1024 * 1024 }
}

internal suspend fun Call.awaitResponse(): Response = suspendCancellableCoroutine { continuation ->
    continuation.invokeOnCancellation { cancel() }
    enqueue(object : Callback {
        override fun onFailure(call: Call, e: IOException) {
            if (continuation.isActive) continuation.resumeWithException(IOException("Cannot reach the lab service. Check your connection.", e))
        }
        override fun onResponse(call: Call, response: Response) {
            if (continuation.isActive) continuation.resume(response) { _, value, _ -> value.close() }
            else response.close()
        }
    })
}
