package org.ropensource.rift

import android.app.Application
import android.content.Context
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.util.Base64
import androidx.compose.runtime.*
import androidx.lifecycle.AndroidViewModel
import androidx.lifecycle.viewModelScope
import kotlinx.coroutines.*
import kotlinx.coroutines.sync.withLock
import org.json.JSONArray
import org.json.JSONObject
import org.ropensource.rift.core.MobileTerminal
import org.ropensource.rift.core.Phase
import org.ropensource.rift.core.SshTarget
import org.ropensource.rift.core.TerminalFrame
import java.security.KeyStore
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

internal data class Host(
    val host: String = "", val port: String = "22", val user: String = "",
    val password: String = "", val privateKey: String = "", val passphrase: String = "",
    val label: String = "", val remember: Boolean = true, val certificate: String = ""
) {
    val endpoint: String get() = user + "@" + (if (host.contains(':')) "[" + host + "]" else host) +
        if (port == "22") "" else ":$port"
    val title: String get() = label.ifBlank { endpoint }
    override fun toString() = "SSH Host"

    fun withSyncedLogin(remote: Host): Host {
        require(user == remote.user && host.equals(remote.host, true) && port == remote.port)
        val key = remote.privateKey.isNotEmpty()
        return copy(password = remote.password.ifEmpty { password },
            privateKey = if (key) remote.privateKey else privateKey,
            passphrase = if (key && (remote.passphrase.isNotEmpty() || privateKey.trim() != remote.privateKey.trim())) remote.passphrase else passphrase,
            certificate = if (key) remote.certificate else certificate)
    }

    fun normalized(): Host? {
        val parsed = address(host)
        val number = parsed.port.toIntOrNull()?.takeIf { it in 1..65535 } ?: return null
        val addr = parsed.host
        if (addr.count { it == ':' } == 1) return null
        if (parsed.user.isBlank() || addr.isBlank() || '@' in addr || '/' in addr || addr.any { it.isWhitespace() }) return null
        return parsed.copy(user = parsed.user.trim(), port = number.toString(), label = label.trim())
    }
    fun address(input: String): Host {
        // A newly typed destination must not inherit a saved secret.
        val base = if (host == input) this else copy(password = "", privateKey = "", passphrase = "", certificate = "")
        val value = input.trim().removePrefix("ssh://")
        val login = if ('@' in value) value.substringBefore('@') else user
        val tail = value.substringAfter('@').trimEnd('/')
        val portSuffix = tail.substringAfterLast(':')
        val hasPort = (if (tail.startsWith("[")) "]:" in tail else tail.count { it == ':' } == 1) &&
            portSuffix.all { it in '0'..'9' }
        val name = if (hasPort) tail.substringBeforeLast(':') else tail
        return base.copy(host = name.removeSurrounding("[", "]"), user = login, port = if (hasPort) portSuffix else port)
    }
}

// Addresses, usernames, private keys and passwords share one authenticated
// encrypted record. The key never leaves the platform keystore.
internal class HostVault(context: Context, private val alias: String = "org.ropensource.rift.hosts.v1") {
    private val preferences = context.getSharedPreferences("rift-vault", Context.MODE_PRIVATE)
    private fun key(create: Boolean): SecretKey {
        val ks = KeyStore.getInstance("AndroidKeyStore").apply { load(null) }
        (ks.getKey(alias, null) as? SecretKey)?.let { return it }
        check(create)
        return KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore").run {
            init(KeyGenParameterSpec.Builder(alias, KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE).build())
            generateKey()
        }
    }

    fun unlock(slot: String): String {
        val data = preferences.getString(slot, null) ?: return ""
        val bytes = Base64.decode(data, Base64.NO_WRAP)
        check(bytes.size >= 28)
        val cipher = Cipher.getInstance("AES/GCM/NoPadding")
        cipher.init(Cipher.DECRYPT_MODE, key(false), GCMParameterSpec(128, bytes, 0, 12))
        // Keep compatibility with the original local hosts record. Bind each
        // account slot to its name and give it a separate Keystore key.
        if (slot != "hosts") cipher.updateAAD(slot.toByteArray())
        val decoded = cipher.doFinal(bytes, 12, bytes.size - 12)
        return try { String(decoded, Charsets.UTF_8) } finally { decoded.fill(0) }
    }

    fun read(): List<Host> {
        val array = JSONArray(unlock("hosts").ifEmpty { "[]" })
        return List(array.length()) { i ->
            val item = array.getJSONObject(i)
            Host(item.getString("host"), item.getString("port"), item.getString("user"),
                item.getString("password"), item.getString("key"), item.getString("passphrase"), item.getString("label"), certificate = item.optString("certificate"))
        }
    }

    fun write(hosts: List<Host>) {
        val json = JSONArray()
        hosts.forEach { h ->
            json.put(JSONObject().put("host", h.host).put("port", h.port).put("user", h.user)
                .put("password", h.password).put("key", h.privateKey)
                .put("passphrase", h.passphrase).put("label", h.label).put("certificate", h.certificate))
        }
        protect("hosts", json.toString())
    }

    fun protect(slot: String, value: String?) {
        if (value == null) {
            check(preferences.edit().remove(slot).commit())
            return
        }
        val cipher = Cipher.getInstance("AES/GCM/NoPadding")
        cipher.init(Cipher.ENCRYPT_MODE, key(true))
        if (slot != "hosts") cipher.updateAAD(slot.toByteArray())
        check(cipher.iv.size == 12)
        val plain = value.toByteArray(Charsets.UTF_8)
        val encoded = try { cipher.iv + cipher.doFinal(plain) } finally { plain.fill(0) }
        check(preferences.edit().putString(slot, Base64.encodeToString(encoded, Base64.NO_WRAP)).commit())
    }
}

internal class SessionModel(app: Application) : AndroidViewModel(app) {
    private val vault = HostVault(app)
    private val folder = app.noBackupFilesDir.absolutePath
    var saved by mutableStateOf(listOf<Host>())
        private set
    var draft by mutableStateOf(Host())
    var editing by mutableStateOf(false)
    var loaded by mutableStateOf(false)
    var message by mutableStateOf("")
    var frame by mutableStateOf<TerminalFrame?>(null)
        private set
    var current by mutableStateOf<Host?>(null)
        private set
    var ctrl by mutableStateOf(false)
    var session by mutableStateOf<MobileTerminal?>(null)
        private set
    private var canStore = false
    private var saving = 0
    private var saveFailed = false
    var saveSerial = 0L
        private set
    val syncReady get() = loaded && canStore && saving == 0 && !saveFailed
    private var reader: Job? = null

    init {
        viewModelScope.launch {
            try {
                saved = withContext(Dispatchers.IO) { vault.read() }
                canStore = true
            } catch (_: Exception) {
                message = "无法解锁已保存的连接，本次仅临时连接"
                draft = Host(remember = false)
            }
            editing = saved.isEmpty()
            loaded = true
        }
    }

    private val vaultLock = kotlinx.coroutines.sync.Mutex()
    private fun persist(next: List<Host>) {
        if (!canStore) return
        saved = next
        saving++
        viewModelScope.launch {
            vaultLock.lock()
            try {
                withContext(Dispatchers.IO) { vault.write(next) }
                saveFailed = false
                saveSerial++
            } catch (_: Exception) {
                saveFailed = true
                message = "设备加密存储不可用，连接未保存"
            } finally {
                saving--
                vaultLock.unlock()
            }
        }
    }
    suspend fun importAddresses(before: List<Host>, incoming: List<Host>): Int = vaultLock.withLock {
        check(canStore && before == saved)
        val next = before.toMutableList()
        var changed = 0
        for (remote in incoming) {
            check(remote.normalized() == remote)
            val i = next.indexOfFirst { it.user == remote.user && it.host.equals(remote.host, true) && it.port == remote.port }
            if (i < 0) {
                next.add(remote)
                changed++
            } else {
                val h = next[i]
                val updated = h.withSyncedLogin(remote)
                if (h != updated) { next[i] = updated; changed++ }
            }
        }
        if (changed > 0) {
            withContext(Dispatchers.IO) { vault.write(next) }
            check(saved == before)
            saved = next
            if (draft == Host()) editing = false
        }
        changed
    }
    fun remove(h: Host) {
        persist(saved.filterNot { it.endpoint == h.endpoint })
        if (saved.isEmpty()) { draft = Host(); editing = true }
    }
    fun connect(host: Host) {
        val h = host.normalized() ?: run { message = "请检查主机地址、用户名和端口"; return }
        disconnect()
        current = h
        draft = Host()
        message = ""
        val t = try {
            MobileTerminal(SshTarget(h.host, h.port.toUShort(), h.user, h.password, h.privateKey, h.passphrase, h.certificate),
                folder, 48u, 24u)
        } catch (_: Exception) {
            message = "无法初始化 SSH，请检查连接参数"
            current = null
            draft = h
            editing = true
            return
        }
        session = t
        reader = viewModelScope.launch {
            var revision = 0uL
            var recorded = false
            while (isActive && session === t) {
                val screen = withContext(Dispatchers.IO) { t.nextFrame(revision, 1200u) } ?: continue
                if (session !== t) break
                frame = screen
                revision = screen.revision
                if (screen.phase == Phase.CONNECTED && !recorded) {
                    recorded = true
                    current?.takeIf { it.remember }?.let { login ->
                        persist(listOf(login) + saved.filterNot { it.endpoint == login.endpoint })
                    }
                }
                if (screen.phase == Phase.DISCONNECTED) break
                delay(16)
            }
        }
    }
    fun answer(value: String) {
        val screen = frame ?: return
        val t = session ?: return
        if (t.answer(screen.promptId, screen.phase == Phase.CONFIRM_HOST, value)) {
            when (screen.phase) {
                Phase.PASSWORD -> current = current?.copy(password = value)
                Phase.KEY_PASSPHRASE -> current = current?.copy(passphrase = value)
                else -> Unit
            }
        }
    }
    fun submit(text: String) {
        val ctrlCode = if (ctrl && text.length == 1) text[0].uppercaseChar().code else 0
        ctrl = false
        send { it.write(if (ctrlCode in 64..95) (ctrlCode - 64).toChar().toString() else text) }
    }
    fun send(block: (MobileTerminal) -> Unit) {
        val t = session ?: return
        if (frame?.phase != Phase.CONNECTED) return
        try { block(t) }
        catch (_: Exception) { message = "输入没有发送，请检查连接或缩短输入" }
    }
    fun disconnect() {
        val previous = current
        val failed = frame?.phase == Phase.DISCONNECTED && saved.isEmpty()
        reader?.cancel()
        reader = null
        session?.let { it.disconnect(); it.close() }
        session = null
        frame = null
        current = null
        ctrl = false
        editing = saved.isEmpty()
        if (failed && previous != null) draft = previous
    }
    override fun onCleared() { disconnect() }
}
