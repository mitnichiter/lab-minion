package dev.labminion.admin.data

import android.content.Context
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.util.Base64
import dev.labminion.admin.core.ControlGrant
import dev.labminion.admin.core.LabSnapshot
import java.io.IOException
import java.security.KeyStore
import java.security.SecureRandom
import java.util.UUID
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec
import kotlinx.serialization.Serializable
import kotlinx.serialization.encodeToString

@Serializable
internal data class AdminIdentity(
    val instanceId: String,
    val recoverySecret: String,
    val token: String? = null,
    val clientId: String? = null,
    val labId: String? = null,
)

@Serializable
internal data class CachedGrant(val grant: ControlGrant, val issuedAtMillis: Long)

internal class AdminStorage(context: Context) {
    private val preferences = context.getSharedPreferences("admin_private", Context.MODE_PRIVATE)
    private val snapshotFile = java.io.File(context.noBackupFilesDir, "last-snapshot.json")
    private val key: SecretKey by lazy {
        val store = KeyStore.getInstance("AndroidKeyStore").apply { load(null) }
        (store.getKey(KEY_ALIAS, null) as? SecretKey) ?: KeyGenerator.getInstance(
            KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore",
        ).apply {
            init(KeyGenParameterSpec.Builder(KEY_ALIAS, KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM).setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .setRandomizedEncryptionRequired(true).build())
        }.generateKey()
    }

    @Synchronized
    fun identity(): AdminIdentity {
        getSecret("identity")?.let { return wireJson.decodeFromString(it) }
        val random = ByteArray(32).also { SecureRandom().nextBytes(it) }
        return AdminIdentity(UUID.randomUUID().toString(), Base64.encodeToString(random, Base64.URL_SAFE or Base64.NO_WRAP or Base64.NO_PADDING))
            .also { saveIdentity(it) }
    }

    @Synchronized
    fun saveIdentity(identity: AdminIdentity) = putSecret("identity", wireJson.encodeToString(identity))

    @Synchronized
    fun grant(key: String): CachedGrant? = getSecret("grant:$key")?.let { wireJson.decodeFromString(it) }

    @Synchronized
    fun saveGrant(key: String, grant: CachedGrant) = putSecret("grant:$key", wireJson.encodeToString(grant))

    @Synchronized
    fun clearGrants(deviceId: String? = null) {
        val names = preferences.all.keys.filter { it.startsWith("grant:") && (deviceId == null || it.startsWith("grant:$deviceId|")) }
        if (names.isEmpty()) return
        val editor = preferences.edit()
        names.forEach { editor.remove(it) }
        if (!editor.commit()) throw IOException("Cannot clear local authorization.")
    }

    fun snapshot(): LabSnapshot? {
        if (!snapshotFile.exists() || snapshotFile.length() > 4 * 1024 * 1024) return null
        return try { wireJson.decodeFromString<LabSnapshot>(snapshotFile.readText()) }
        catch (_: kotlinx.serialization.SerializationException) { null }
        catch (_: IllegalArgumentException) { null }
        catch (_: IOException) { null }
    }

    fun saveSnapshot(snapshot: LabSnapshot) {
        val atomic = android.util.AtomicFile(snapshotFile)
        val output = atomic.startWrite()
        try {
            output.write(wireJson.encodeToString(snapshot).toByteArray(Charsets.UTF_8))
            atomic.finishWrite(output)
        } catch (error: Exception) {
            atomic.failWrite(output)
            throw error
        }
    }

    private fun putSecret(name: String, value: String) {
        val cipher = Cipher.getInstance("AES/GCM/NoPadding").apply { init(Cipher.ENCRYPT_MODE, key); updateAAD(name.toByteArray()) }
        val encrypted = cipher.doFinal(value.toByteArray(Charsets.UTF_8))
        val blob = Base64.encodeToString(cipher.iv + encrypted, Base64.NO_WRAP)
        if (!preferences.edit().putString(name, blob).commit()) throw IOException("Cannot securely save administrator authorization.")
    }

    private fun getSecret(name: String): String? {
        val stored = preferences.getString(name, null) ?: return null
        val bytes = Base64.decode(stored, Base64.NO_WRAP)
        require(bytes.size >= 12 + 16) { "Stored administrator authorization is damaged. Reprovision this app." }
        val cipher = Cipher.getInstance("AES/GCM/NoPadding").apply {
            init(Cipher.DECRYPT_MODE, key, GCMParameterSpec(128, bytes, 0, 12)); updateAAD(name.toByteArray())
        }
        return cipher.doFinal(bytes, 12, bytes.size - 12).toString(Charsets.UTF_8)
    }

    private companion object { const val KEY_ALIAS = "lab-minion-admin-v1" }
}
