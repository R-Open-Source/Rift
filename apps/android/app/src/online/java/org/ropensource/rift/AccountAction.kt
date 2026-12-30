package org.ropensource.rift

import android.app.Application
import android.content.ClipData
import android.content.ClipboardManager
import android.os.PersistableBundle
import androidx.activity.ComponentActivity
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.AccountCircle
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.unit.dp
import androidx.lifecycle.AndroidViewModel
import androidx.lifecycle.ViewModelProvider
import androidx.lifecycle.viewModelScope
import kotlinx.coroutines.*
import org.ropensource.rift.core.*

private class Slots(app: Application) : AccountStorage {
    private val vault = HostVault(app, "org.ropensource.rift.reign.v1")
    override fun readSlot(slot: String): String? =
        runCatching { vault.unlock("reign-$slot") }.getOrNull()
    override fun writeSlot(slot: String, value: String?) =
        runCatching { vault.protect("reign-$slot", value) }.isSuccess

}

internal class AccountModel(app: Application) : AndroidViewModel(app) {
    private val client = MobileAccount(Slots(app))
    var show by mutableStateOf(false)
    var busy by mutableStateOf(false)
    var challenge by mutableStateOf<LoginPrompt?>(null)
    var wantsSync by mutableStateOf(false)
    var includeKeys by mutableStateOf(false)
    class Review(val hosts: List<Host>, val upload: Boolean, val keys: Boolean,
                 val revision: ULong, val count: UInt)
    var review by mutableStateOf<Review?>(null)
    var info by mutableStateOf<AccountInfo?>(null)
    var message by mutableStateOf("")
    var origin by mutableStateOf("")
    var name by mutableStateOf("我的 Android 设备")
    var code by mutableStateOf("")
    private var generation = 0

    private fun <T> runTask(action: () -> T, done: suspend (T) -> Unit) {
        if (busy) return
        busy = true
        message = ""
        viewModelScope.launch {
            try { done(withContext(Dispatchers.IO) { action() }) }
            catch (error: CancellationException) { throw error }
            catch (error: MobileException.Failed) { message = error.detail }
            catch (_: Exception) { message = "连接未保存，请检查网络与设备加密存储" }
            finally { busy = false }
        }
    }
    private fun update(state: AccountInfo?) {
        info = state
        challenge = null
        if (state != null) origin = state.origin
        message = state?.note.orEmpty()
        code = ""
    }
    fun refresh() = runTask({ client.resume() to client.savedAddress() }) { (account, address) ->
        if (origin.isBlank()) origin = address
        update(account)
    }

    private fun request(action: () -> LoginPrompt) {
        val current = generation
        challenge = null
        runTask(action) { prompt ->
            if (current == generation && show) challenge = prompt else client.cancelLogin()
        }
    }

    fun start(recheck: Boolean = false) {
        val address = info?.origin ?: origin.trim()
        val sync = info != null || wantsSync
        origin = address
        request { client.beginLogin(address, sync, recheck) }
    }

    fun verify(pin: String) = request { client.verifyServer(pin) }

    fun approve(username: String, password: String) {
        challenge = null
        runTask({ client.approveLogin(username, password) }) { update(it) }
    }
    fun join() {
        val label = name
        val token = if (info?.initialized == true) code else null
        code = ""
        runTask({ client.join(label, token) }) { update(it) }
    }
    fun cancel() {
        includeKeys = false
        review = null
        generation++
        client.cancelLogin()
        challenge = null
        code = ""
        message = ""
    }
    fun logout() {
        cancel()
        update(null)
        runTask({ client.signOut() }) { message = "已退出，本机连接已保留" }
    }
    fun invite() = runTask({ client.invite() }) {
        val clip = ClipData.newPlainText("Rift 配对码", it)
        clip.description.extras = PersistableBundle().apply { putBoolean("android.content.extra.IS_SENSITIVE", true) }
        getApplication<Application>().getSystemService(ClipboardManager::class.java).setPrimaryClip(clip)
        message = "已复制，一次有效，10 分钟后过期"
    }
    fun remove(peer: AccountPeer) =
        runTask({ if (peer.local) client.leave() else client.removeDevice(peer.id) }) { update(it) }

    fun sync(model: SessionModel, publish: Boolean, decision: Boolean? = null) {
        if (busy) return
        val before = model.saved
        val pending = review
        review = null
        val selected = pending?.keys ?: includeKeys
        val current = generation
        if (pending != null && (before != pending.hosts || publish != pending.upload)) {
            message = "本机连接已变更，请重新同步"
            return
        }
        val resolution = if (pending != null && decision != null) CredentialChoice(pending.revision, decision) else null
        val local = before.map { h ->
            val login = MobileLogin(h.password, if (selected) h.privateKey else "",
                if (selected) h.passphrase else "", if (selected) h.certificate else "")
            Address(h.label, h.host, h.port.toUShort(), h.user, login)
        }
        includeKeys = false
        runTask({
            try { client.syncAddresses(local, publish, selected, resolution) }
            finally { local.forEach { it.login?.close() } }
        }) { book ->
            try {
                if (generation != current) return@runTask
                if (book.conflicts > 0u) {
                    review = Review(before, publish, selected, book.revision, book.conflicts)
                    return@runTask
                }
                val n = model.importAddresses(before, book.hosts.map { h ->
                    val login = h.login
                    Host(host = h.host, user = h.user, label = h.label, port = h.port.toString(),
                        password = login?.password().orEmpty(), privateKey = login?.privateKey().orEmpty(),
                        passphrase = login?.passphrase().orEmpty(), certificate = login?.certificate().orEmpty())
                })
                info = info?.copy(revision = book.revision)
                message = "本机更新 $n 项 · 云端更新 ${book.uploaded} 项" +
                    if (book.skipped > 0u) " · 同址重复，跳过 ${book.skipped} 项" else ""
            } finally { book.hosts.forEach { it.login?.close() } }
        }
    }
    override fun onCleared() {
        client.cancelLogin()
        client.close()
        super.onCleared()
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
internal fun AccountAction(model: SessionModel) {
    val activity = LocalContext.current as? ComponentActivity ?: return
    val state = remember(activity) { ViewModelProvider(activity)[AccountModel::class.java] }
    IconButton(onClick = { state.show = true; state.refresh() }) {
        Icon(Icons.Default.AccountCircle, "账号与同步", tint = MaterialTheme.colorScheme.onSurfaceVariant)
    }
    if (!state.show) return
    val info = state.info
    var confirm by remember { mutableStateOf<AccountPeer?>(null) }
    var merge by remember { mutableStateOf(false) }
    val can = !state.busy
    ModalBottomSheet(onDismissRequest = {
        state.cancel(); state.code = ""; state.show = false
    }, sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true)) {
        Column(Modifier.fillMaxWidth().imePadding().verticalScroll(rememberScrollState())
            .padding(horizontal = 24.dp).padding(bottom = 30.dp), verticalArrangement = Arrangement.spacedBy(14.dp)) {
            Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
                Text("账号与同步", Modifier.weight(1f), style = MaterialTheme.typography.titleLarge)
                if (info != null && state.challenge == null) TextButton(onClick = state::logout, enabled = can) { Text("退出登录") }
            }
            if (state.busy) LinearProgressIndicator(Modifier.fillMaxWidth())
            val prompt = state.challenge
            if (prompt != null) {
                // Input lives only in this sheet. Nothing enters savedInstanceState.
                var pin by remember(prompt) { mutableStateOf("") }
                var user by remember(prompt) { mutableStateOf("") }
                var password by remember(prompt) { mutableStateOf("") }
                LaunchedEffect(prompt) {
                    if (!prompt.verify) {
                        delay(prompt.expiresMs.toLong())
                        if (state.challenge === prompt) {
                            password = ""
                            state.cancel()
                            state.message = "授权请求已超时，请重新连接"
                        }
                    }
                }
                Text(state.origin, style = MaterialTheme.typography.bodyMedium)
                if (prompt.verify) {
                    Text("核对服务器指纹", style = MaterialTheme.typography.titleMedium)
                    Text("SHA-256\n" + prompt.fingerprint.chunked(32).joinToString("\n"),
                        fontFamily = FontFamily.Monospace, style = MaterialTheme.typography.bodySmall)
                    OutlinedTextField(pin, { pin = it }, singleLine = true, enabled = can,
                        label = { Text("粘贴管理员提供的 64 位指纹") },
                        modifier = Modifier.fillMaxWidth())
                } else {
                    Text(prompt.app, style = MaterialTheme.typography.titleMedium)
                    prompt.permissions.forEach { Text(it, style = MaterialTheme.typography.bodySmall) }
                    OutlinedTextField(user, { user = it }, label = { Text("账号") },
                        singleLine = true, enabled = can, modifier = Modifier.fillMaxWidth())
                    OutlinedTextField(password, { password = it }, label = { Text("密码") },
                        singleLine = true, enabled = can, visualTransformation = PasswordVisualTransformation(),
                        keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Password),
                        modifier = Modifier.fillMaxWidth())
                }
                Row(horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                    Button(onClick = {
                        if (prompt.verify) state.verify(pin) else state.approve(user, password)
                        password = ""
                        pin = ""
                    }, enabled = can && (if (prompt.verify) pin.trim().length == 64 else user.isNotBlank() && password.isNotEmpty())) {
                        Text(if (prompt.verify) "核对并继续" else "登录并授权")
                    }
                    TextButton(onClick = state::cancel) { Text("取消") }
                }
            } else if (info == null) {
                OutlinedTextField(state.origin, { state.origin = it }, label = { Text("Reign 服务器") },
                    placeholder = { Text("route://主机:8788") }, keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Uri),
                    singleLine = true, enabled = can, modifier = Modifier.fillMaxWidth())
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Checkbox(state.wantsSync, { state.wantsSync = it }, enabled = can)
                    Text("同时授权连接库同步")
                }
                Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    Button(onClick = { state.start() }, enabled = can && state.origin.isNotBlank()) { Text("继续") }
                    if (state.origin.isNotBlank())
                        TextButton(onClick = { state.start(true) }, enabled = can) { Text("重新核对指纹") }
                    TextButton(onClick = { state.cancel(); state.show = false }) { Text("暂不登录") }
                }
            } else {
                Text(info.displayName, style = MaterialTheme.typography.titleMedium)
                Text(info.origin, style = MaterialTheme.typography.bodySmall)
                if (!info.syncEnabled) {
                    Text("连接库同步未开启，连接仅保存在本机。")
                    Button(onClick = { state.start() }, enabled = can) { Text("授权同步") }
                } else if (!info.paired) {
                    Text("加入加密连接库")
                    OutlinedTextField(state.name, { state.name = it }, label = { Text("设备名称") },
                        enabled = can, singleLine = true, modifier = Modifier.fillMaxWidth())
                    if (info.initialized) OutlinedTextField(state.code, { state.code = it }, label = { Text("主设备配对码") },
                        enabled = can, singleLine = true, visualTransformation = PasswordVisualTransformation(),
                        modifier = Modifier.fillMaxWidth())
                    Button(onClick = state::join, enabled = can && state.name.isNotBlank() &&
                        (!info.initialized || state.code.isNotBlank())) { Text(if (info.initialized) "加入同步" else "设为首台设备") }
                } else {
                    Text("连接库 · 版本 ${info.revision}", style = MaterialTheme.typography.titleMedium)
                    Text("直连 SSH 和已保存的密码端到端加密同步。")
                    Row(verticalAlignment = Alignment.CenterVertically) {
                        Text("本次同步 SSH 私钥和口令", modifier = Modifier.weight(1f))
                        Switch(checked = state.includeKeys, enabled = can, onCheckedChange = { state.includeKeys = it })
                    }
                    Row(horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                        Button(onClick = { state.sync(model, false) }, enabled = can) { Text("取回连接") }
                        OutlinedButton(onClick = { merge = true },enabled = can && model.saved.isNotEmpty()) { Text("合并连接") }
                    }
                    if (info.owner) TextButton(onClick = state::invite, enabled = can) { Text("复制配对码") }
                    for (peer in info.peers) {
                        Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
                            Text(peer.label + if (peer.local) " · 本机" else if (peer.owner) " · 主设备" else "",
                                modifier = Modifier.weight(1f))
                            if (!peer.owner && (info.owner || peer.local)) TextButton(onClick = {confirm = peer}, enabled = can) {
                                Text(if (peer.local) "退出同步" else "移除")
                            }
                        }
                    }
                }
                if (info.syncEnabled) {
                    TextButton(onClick = state::refresh, enabled = can) { Text("刷新设备") }
                    Text("连接库指纹  ${info.fingerprint}", style = MaterialTheme.typography.labelSmall)
                }
            }
            if (state.message.isNotEmpty()) Text(state.message, color = MaterialTheme.colorScheme.primary)
        }
    }
    state.review?.let { pending ->
        AlertDialog(onDismissRequest = { state.review = null },
            title = { Text("${pending.count} 个连接的凭据不同") },
            text = { Text("只替换有冲突的凭据。其他连接和本机未选中的私钥会保留。") },
            confirmButton = { TextButton(onClick = { state.sync(model,pending.upload,false) }) { Text("使用云端") } },
            dismissButton = { Row {
                TextButton(onClick = { state.review = null }) { Text("取消") }
                if (pending.upload) TextButton(onClick = { state.sync(model,true,true) }) { Text("使用本机") }
            } })
    }
    if (merge || confirm != null) AlertDialog(onDismissRequest = { merge = false; confirm = null },
        title = {Text(if (merge) "合并连接和登录凭据？" else "移除「${confirm?.label}」？")},
        text = {Text(if (merge) if (state.includeKeys) "包含已保存的密码、SSH 私钥和口令。已配对设备可取回并使用。" else "已配对设备可取回已保存的 SSH 密码。本次不同步私钥。" else "此设备将无法继续同步，已保存的连接保留。")},
        confirmButton = {TextButton(onClick = {
            if (merge) state.sync(model, true) else confirm?.let(state::remove)
            merge = false; confirm = null
        }) {Text("确认")}}, dismissButton = {TextButton(onClick = { merge=false; confirm=null }) {Text("取消")}})
}
