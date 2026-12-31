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
import androidx.compose.material.icons.filled.Close
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.unit.dp
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties
import androidx.lifecycle.AndroidViewModel
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.repeatOnLifecycle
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
    var publicKey by mutableStateOf("")
        private set
    var name by mutableStateOf("我的 Android 设备")
    var code by mutableStateOf("")
    private var generation = 0
    var autoOnPair by mutableStateOf(true)
    var autoConflict by mutableStateOf(false)
        private set
    private var needsRestore = true
    private var observed = -1L
    private var delayTicks = 0

    fun foreground() {
        needsRestore = info == null
        delayTicks = 0
    }

    fun tick(model: SessionModel) {
        if (!model.syncReady || busy || challenge != null || review != null || includeKeys || autoConflict) return
        if (needsRestore && info == null && !show) {
            if (delayTicks > 0) { delayTicks--; return }
            delayTicks = 60
            runTask({ client.resumeAutomatic() }) { account ->
                needsRestore = false
                if (account != null) update(account)
            }
            return
        }
        val account = info ?: return
        if (!account.paired || !account.autoSync) return
        if (model.saveSerial != observed) {
            observed = model.saveSerial
            delayTicks = 2
            forcePass = true
        }
        if (delayTicks > 0) { delayTicks--; return }
        delayTicks = 60
        sync(model, true, automatic = true)
    }
    private var forcePass = true

    fun toggleSync(enabled: Boolean) {
        runTask({ client.setAutoSync(enabled) }) {
            info = info?.copy(autoSync = enabled)
            autoConflict = false
            observed = -1L
        }
    }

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
        if (info?.autoSync != state?.autoSync || info?.paired != state?.paired) {
            observed = -1L
            autoConflict = false
        }
        needsRestore = false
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
            if (current == generation && show) {
                if (prompt.link != null) {
                    // Never retain the encrypted link in the visible address field.
                    origin = ""
                    publicKey = ""
                }
                prompt.verifiedAddress?.let { origin = it }
                challenge = prompt
            } else client.cancelLogin()
        }
    }

    fun start(recheck: Boolean = false) {
        val address = info?.origin ?: origin.trim()
        val sync = info != null || wantsSync
        origin = if (address.contains('#')) "" else address
        request { client.beginLogin(address, sync, recheck) }
    }

    fun scan(text: String) {
        if (!show || busy || info != null || challenge != null) return
        val sync = wantsSync
        origin = ""
        request { client.previewLink(text, sync) }
    }
    fun paste() {
        val clipboard = getApplication<Application>().getSystemService(ClipboardManager::class.java)
        val raw = clipboard.primaryClip?.takeIf { it.itemCount == 1 }?.getItemAt(0)?.text?.toString()?.trim()
        if (raw.isNullOrEmpty() || !raw.startsWith("route://") || raw.length > 2300) {
            message = "请粘贴一个完整的 Route 地址或链接"
        } else if (raw.contains('#')) {
            scan(raw)
        } else {
            origin = raw
            message = ""
        }
    }
    fun canRecheck() = origin.isNotBlank() && client.canRecheck(origin)
    fun confirmLink() = request { client.confirmLink() }
    fun deviceKey() {
        if (publicKey.isNotEmpty()) { publicKey = ""; return }
        val serial = generation
        runTask({ client.routePublicKey() }) {
            if (serial == generation && show) publicKey = it
        }
    }
    fun copyPublicKey() {
        if (publicKey.isEmpty()) return
        val clip = ClipData.newPlainText("Rift Route 公钥", publicKey)
        getApplication<Application>().getSystemService(ClipboardManager::class.java).setPrimaryClip(clip)
        message = "已复制设备公钥"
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
        val automatic = autoOnPair
        runTask({ client.join(label, token) }) { joined ->
            update(joined)
            if (automatic && joined.paired) {
                withContext(Dispatchers.IO) { client.setAutoSync(true) }
                info = joined.copy(autoSync = true)
                observed = -1L
            }
        }
    }
    fun cancel() {
        includeKeys = false
        review = null
        generation++
        publicKey = ""
        if (origin.contains('#')) origin = ""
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

    fun sync(model: SessionModel, publish: Boolean, decision: Boolean? = null, automatic: Boolean = false) {
        if (busy) return
        if (!model.syncReady) {
            message = "请先确认本机连接已安全保存"
            return
        }
        val serial = model.saveSerial
        val force = forcePass
        val before = model.saved
        val pending = review
        review = null
        val selected = !automatic && (pending?.keys ?: includeKeys)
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
            try {
                if (automatic) client.automaticAddresses(local, force)
                else client.syncAddresses(local, publish, selected, resolution)
            } finally { local.forEach { it.login?.close() } }
        }) { book ->
            if (book == null) return@runTask
            try {
                if (!automatic && generation != current) return@runTask
                if (book.conflicts > 0u) {
                    autoConflict = true
                    if (automatic) return@runTask
                    review = Review(before, publish, selected, book.revision, book.conflicts)
                    return@runTask
                }
                val n = model.importAddresses(before, book.hosts.map { h ->
                    val login = h.login
                    Host(host = h.host, user = h.user, label = h.label, port = h.port.toString(),
                        password = login?.password().orEmpty(), privateKey = login?.privateKey().orEmpty(),
                        passphrase = login?.passphrase().orEmpty(), certificate = login?.certificate().orEmpty())
                })
                withContext(Dispatchers.IO) { client.acknowledgeAddresses(book.revision) }
                info = info?.copy(revision = book.revision)
                observed = serial
                forcePass = false
                autoConflict = false
                delayTicks = 60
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

// Camera results and verification can change the form twice within a frame.
// A fixed viewport keeps the destination and actions reachable even with
// system animation disabled. Only the form scrolls when the IME appears.
@Composable
private fun AccountPanel(dismiss: () -> Unit, content: @Composable ColumnScope.() -> Unit) {
    Dialog(onDismissRequest = dismiss, properties = DialogProperties(
        usePlatformDefaultWidth = false, decorFitsSystemWindows = false
    )) {
        Surface(color = MaterialTheme.colorScheme.background) {
            Box(Modifier.fillMaxSize().safeDrawingPadding(), contentAlignment = Alignment.TopCenter) {
                Column(
                    Modifier.widthIn(max = 560.dp).fillMaxWidth().verticalScroll(rememberScrollState())
                        .padding(horizontal = 22.dp, vertical = 16.dp),
                    verticalArrangement = Arrangement.spacedBy(14.dp),
                    content = content
                )
            }
        }
    }
}

// Run while the app is in the foreground, including terminal tabs. No
// scheduled background service is installed and Offline has no account SDK.
@Composable
internal fun ForegroundSync(model: SessionModel) {
    val activity = LocalContext.current as? ComponentActivity ?: return
    val state = remember(activity) { ViewModelProvider(activity)[AccountModel::class.java] }
    LaunchedEffect(activity, model) {
        activity.lifecycle.repeatOnLifecycle(Lifecycle.State.RESUMED) {
            state.foreground()
            while (isActive) {
                delay(1000)
                state.tick(model)
            }
        }
    }
}

@Composable
internal fun AccountAction(model: SessionModel) {
    val activity = LocalContext.current as? ComponentActivity ?: return
    val state = remember(activity) { ViewModelProvider(activity)[AccountModel::class.java] }
    IconButton(onClick = { state.show = true; state.refresh() }) {
        Icon(Icons.Default.AccountCircle, "账号与同步",
            tint = if (state.autoConflict) MaterialTheme.colorScheme.error else MaterialTheme.colorScheme.onSurfaceVariant)
    }
    if (!state.show) return
    val info = state.info
    var confirm by remember { mutableStateOf<AccountPeer?>(null) }
    var merge by remember { mutableStateOf(false) }
    val can = !state.busy
    var scanning by remember { mutableStateOf(false) }
    if (scanning) {
        ServerScanner(activity) { result ->
            scanning = false
            if (result != null) state.scan(result)
        }
        return
    }
    val dismiss = { state.cancel(); state.show = false }
    AccountPanel(dismiss) {
        Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
            Text("账号与同步", Modifier.weight(1f), style = MaterialTheme.typography.titleLarge)
            if (state.challenge == null) TextButton(onClick = state::deviceKey, enabled = can) {
                Text(if (state.publicKey.isBlank()) "设备公钥" else "收起公钥")
            }
            IconButton(onClick = dismiss) { Icon(Icons.Default.Close, "关闭账号与同步") }
        }
        if (state.busy) LinearProgressIndicator(Modifier.fillMaxWidth())
        val prompt = state.challenge
        if (state.publicKey.isNotBlank() && prompt == null) {
            Surface(shape = MaterialTheme.shapes.medium, color = MaterialTheme.colorScheme.surfaceVariant) {
                Column(Modifier.fillMaxWidth().padding(12.dp)) {
                    Text(state.publicKey, fontFamily = FontFamily.Monospace, style = MaterialTheme.typography.bodyMedium)
                    Text("将公钥交给管理员，获取本机专属码。", style = MaterialTheme.typography.bodySmall)
                    TextButton(onClick = state::copyPublicKey) { Text("复制公钥") }
                }
            }
        }
        val link = prompt?.link
        if (prompt != null && link != null) {
            Text(if (link.switching) "确认切换服务器" else "确认服务器", style = MaterialTheme.typography.titleMedium)
            Text(if (link.device) "设备专属码 · 入口 ID" else "通用码 · 服务器地址")
            Text(link.destination, fontFamily = FontFamily.Monospace)
            Text(if (link.device) "配对指纹 · SHA-256" else "根证书指纹 · SHA-256")
            Text(prompt.fingerprint.chunked(32).joinToString("\n"), fontFamily = FontFamily.Monospace,
                style = MaterialTheme.typography.bodySmall)
            Text("请核对目标，仅在链接来自可信管理员时继续。", style = MaterialTheme.typography.bodyMedium)
            Row(horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                Button(onClick = state::confirmLink, enabled = can) { Text("信任并继续") }
                TextButton(onClick = state::cancel) { Text("取消") }
            }
        } else if (prompt != null) {
            // No credential field enters savedInstanceState.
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
            if (state.origin.isNotBlank()) Text(state.origin, style = MaterialTheme.typography.bodyMedium)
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
            Text("添加 Reign 服务器", style = MaterialTheme.typography.titleMedium)
            OutlinedTextField(state.origin, { state.origin = it }, label = { Text("Route 地址或完整链接") },
                placeholder = { Text("route://主机:8788") }, keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Ascii),
                singleLine = true, enabled = can, modifier = Modifier.fillMaxWidth())
            Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                OutlinedButton(modifier = Modifier.weight(1f), onClick = { scanning = true }, enabled = can) { Text("扫码添加") }
                OutlinedButton(modifier = Modifier.weight(1f), onClick = state::paste, enabled = can) { Text("粘贴链接") }
            }
            Row(verticalAlignment = Alignment.CenterVertically) {
                Checkbox(state.wantsSync, { state.wantsSync = it }, enabled = can)
                Text("同时授权连接库同步")
            }
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                Button(onClick = { state.start() }, enabled = can && state.origin.isNotBlank()) { Text("继续") }
                if (state.canRecheck())
                    TextButton(onClick = { state.start(true) }, enabled = can) { Text("重新核对指纹") }
                TextButton(onClick = dismiss) { Text("暂不登录") }
            }
        } else {
            Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
                Text(info.displayName, Modifier.weight(1f), style = MaterialTheme.typography.titleMedium)
                TextButton(onClick = state::logout, enabled = can) { Text("退出登录") }
            }
            Text(info.origin, style = MaterialTheme.typography.bodySmall)
            if (!info.syncEnabled) {
                Text("连接库同步未开启，连接仅保存在本机。")
                Button(onClick = { state.start() }, enabled = can) { Text("授权同步") }
            } else if (!info.paired) {
                Text("加入加密连接库")
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Text("配对后自动同步", Modifier.weight(1f))
                    Switch(checked = state.autoOnPair, enabled = can, onCheckedChange = { state.autoOnPair = it })
                }
                Text("自动合并直连 SSH 和已保存的密码。私钥仅手动同步。", style = MaterialTheme.typography.bodySmall)
                OutlinedTextField(state.name, { state.name = it }, label = { Text("设备名称") },
                    enabled = can, singleLine = true, modifier = Modifier.fillMaxWidth())
                if (info.initialized) OutlinedTextField(state.code, { state.code = it }, label = { Text("主设备配对码") },
                    enabled = can, singleLine = true, visualTransformation = PasswordVisualTransformation(),
                    modifier = Modifier.fillMaxWidth())
                Button(onClick = state::join, enabled = can && state.name.isNotBlank() &&
                    (!info.initialized || state.code.isNotBlank())) { Text(if (info.initialized) "加入同步" else "设为首台设备") }
            } else {
                Text("连接库 · 版本 ${info.revision}", style = MaterialTheme.typography.titleMedium)
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Text("自动同步", Modifier.weight(1f))
                    Switch(checked = info.autoSync, enabled = can, onCheckedChange = state::toggleSync)
                }
                Text("在前台自动合并直连 SSH 和已保存的密码。", style = MaterialTheme.typography.bodySmall)
                if (state.autoConflict && info.autoSync) Text("凭据冲突，自动同步已暂停。请手动取回或合并核对。", color = MaterialTheme.colorScheme.error)
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Text("仅本次手动同步包含 SSH 私钥和口令", modifier = Modifier.weight(1f))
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
