package org.ropensource.rift

import android.content.ClipData
import android.content.ClipboardManager
import android.net.Uri
import android.os.Bundle
import android.widget.Toast
import androidx.activity.ComponentActivity
import androidx.activity.compose.BackHandler
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.SystemBarStyle
import androidx.activity.result.contract.ActivityResultContracts.OpenDocument
import androidx.activity.viewModels
import androidx.core.view.WindowCompat
import androidx.compose.foundation.*
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material.icons.automirrored.filled.ArrowForward
import androidx.compose.material.icons.filled.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.focus.onFocusChanged
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.*
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.viewinterop.AndroidView
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import org.ropensource.rift.core.Phase
import java.io.ByteArrayOutputStream

private val Background = Color(0xff131419)
private val Panel = Color(0xff1e2029)
private val Muted = Color(0xffa8adbd)
private val Accent = Color(0xffadb1ff)
private val Border = Color(0xff333640)
private val palette = darkColorScheme(
    primary = Accent, onPrimary = Color(0xff151831), background = Background,
    surface = Panel, onSurface = Color(0xffedeef5), onSurfaceVariant = Muted, outline = Border
)

class MainActivity : ComponentActivity() {
    private val model: SessionModel by viewModels()

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        val chrome = SystemBarStyle.dark(0xff131419.toInt())
        enableEdgeToEdge(statusBarStyle = chrome, navigationBarStyle = chrome)
        WindowCompat.getInsetsController(window, window.decorView).isAppearanceLightNavigationBars = false
        setContent {
            MaterialTheme(colorScheme = palette) {
                val ctx = LocalContext.current
                LaunchedEffect(model.message) {
                    if (model.message.isNotEmpty()) {
                        Toast.makeText(ctx, model.message, Toast.LENGTH_LONG).show()
                        model.message = ""
                    }
                }
                ForegroundSync(model)
                Surface(Modifier.fillMaxSize(), color = Background) {
                    Box(Modifier.safeDrawingPadding().imePadding()) {
                        when {
                            !model.loaded -> CircularProgressIndicator(Modifier.align(Alignment.Center))
                            model.current != null -> SessionScreen(model)
                            else -> Connections(model)
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun Connections(model: SessionModel) {
    val editing = model.editing
    val back = editing && model.saved.isNotEmpty()
    var removing by remember { mutableStateOf<Host?>(null) }
    BackHandler(back) { model.editing = false; model.draft = Host() }
    Column(Modifier.fillMaxSize().verticalScroll(rememberScrollState())
        .padding(horizontal = 22.dp, vertical = 16.dp), horizontalAlignment = Alignment.CenterHorizontally) {
        Column(Modifier.widthIn(max = 540.dp)) {
            Row(Modifier.fillMaxWidth().height(44.dp), verticalAlignment = Alignment.CenterVertically) {
                if (back) {
                    IconButton(onClick = { model.editing = false; model.draft = Host() }) {
                        Icon(Icons.AutoMirrored.Default.ArrowBack, "返回")
                    }
                } else {
                    Box(Modifier.size(31.dp).clip(RoundedCornerShape(9.dp)).background(Accent),
                        contentAlignment = Alignment.Center) {
                        Text(">_", color = Color(0xff1f2343), fontFamily = FontFamily.Monospace,
                            fontWeight = FontWeight.Bold, fontSize = 18.sp)
                    }
                    Spacer(Modifier.width(10.dp))
                }
                Text("Rift", fontSize = 21.sp, fontWeight = FontWeight.Bold)
                Spacer(Modifier.weight(1f))
                AccountAction(model)
                if (editing) {
                    Text("SSH", color = Accent, fontWeight = FontWeight.Medium, fontSize = 12.sp,
                        modifier = Modifier.background(Accent.copy(alpha = 0.1f), RoundedCornerShape(8.dp))
                            .padding(vertical = 6.dp, horizontal = 11.dp))
                } else {
                    FilledTonalIconButton(onClick = { model.draft = Host(); model.editing = true }) {
                        Icon(Icons.Default.Add, "新建连接")
                    }
                }
            }
            Spacer(Modifier.height(32.dp))
            Text(if (editing) "连接主机" else "我的主机", fontWeight = FontWeight.SemiBold, fontSize = 24.sp)
            Spacer(Modifier.height(20.dp))
            if (editing) ConnectionForm(model)
            else for (h in model.saved) {
                key(h.endpoint) {
                    var menu by remember { mutableStateOf(false) }
                    Row(Modifier.fillMaxWidth().padding(bottom = 10.dp)
                        .clip(RoundedCornerShape(15.dp)).background(Panel)
                        .clickable { model.connect(h) }.padding(start = 14.dp, top = 12.dp, bottom = 12.dp),
                        verticalAlignment = Alignment.CenterVertically) {
                        Box(Modifier.size(40.dp).clip(RoundedCornerShape(12.dp))
                            .background(Accent.copy(alpha = .12f)), contentAlignment = Alignment.Center) {
                            Text(">_", fontFamily = FontFamily.Monospace, color = Accent, fontSize = 17.sp)
                        }
                        Spacer(Modifier.width(12.dp))
                        Column(Modifier.weight(1f)) {
                            Text(h.title, maxLines = 1, overflow = TextOverflow.Ellipsis,
                                fontSize = 15.sp, fontWeight = FontWeight.SemiBold)
                            Spacer(Modifier.height(3.dp))
                            Text(if (h.label.isBlank()) "SSH  ·  " + if (h.privateKey.isEmpty()) "密码" else "私钥" else h.endpoint,
                                color = Muted, fontSize = 12.sp, maxLines = 1, overflow = TextOverflow.Ellipsis)
                        }
                        Box {
                            IconButton(onClick = { menu = true }) { Icon(Icons.Default.MoreVert, "管理连接", tint = Muted) }
                            DropdownMenu(expanded = menu, onDismissRequest = { menu = false }) {
                                DropdownMenuItem(text = { Text("编辑") }, onClick = {
                                    menu = false; model.draft = h; model.editing = true
                                })
                                DropdownMenuItem(text = { Text("删除", color = MaterialTheme.colorScheme.error) },
                                    onClick = { menu = false; removing = h })
                            }
                        }
                    }
                }
            }
        }
    }
    removing?.let { h ->
        AlertDialog(onDismissRequest = { removing = null }, title = { Text("删除连接？") },
            text = { Text(h.title) }, confirmButton = {
                TextButton(onClick = { model.remove(h); removing = null }) { Text("删除") }
            }, dismissButton = { TextButton(onClick = { removing = null }) { Text("取消") } })
    }
}

@Composable
private fun Field(label: String, text: String, modifier: Modifier = Modifier,
    kind: KeyboardType = KeyboardType.Text, secret: Boolean = false,
    onDone: (() -> Unit)? = null, change: (String) -> Unit) {
    var reveal by remember { mutableStateOf(false) }
    OutlinedTextField(value = text, onValueChange = change, singleLine = true,
        modifier = modifier.fillMaxWidth(), shape = RoundedCornerShape(12.dp),
        label = { Text(label, fontSize = 13.sp) },
        colors = OutlinedTextFieldDefaults.colors(
            unfocusedBorderColor = Border, unfocusedContainerColor = Panel,
            focusedContainerColor = Panel, focusedBorderColor = Accent),
        keyboardOptions = KeyboardOptions(autoCorrectEnabled = false, keyboardType = kind,
            imeAction = if (onDone == null) ImeAction.Next else ImeAction.Done),
        keyboardActions = KeyboardActions(onDone = { onDone?.invoke() }),
        visualTransformation = if (secret && !reveal) PasswordVisualTransformation() else VisualTransformation.None,
        trailingIcon = if (secret) ({
            TextButton(onClick = { reveal = !reveal }) {
                Text(if (reveal) "隐藏" else "显示", color = Muted, fontSize = 12.sp)
            }
        }) else null)
}

@Composable
private fun ConnectionForm(model: SessionModel) {
    val h = model.draft
    val focus = LocalFocusManager.current
    // Keep the caret in the typed address while showing the parsed fields.
    var typed by remember { mutableStateOf<String?>(null) }
    var originalUser by remember { mutableStateOf("") }
    var originalPort by remember { mutableStateOf("") }
    val scope = rememberCoroutineScope()
    val ctx = LocalContext.current
    val pick = rememberLauncherForActivityResult(OpenDocument()) { uri: Uri? ->
        if (uri != null) scope.launch {
            try {
                val material = withContext(Dispatchers.IO) {
                    ctx.contentResolver.openInputStream(uri)!!.use { stream ->
                        val buffer = ByteArray(8192)
                        val output = ByteArrayOutputStream()
                        while (true) {
                            val n = stream.read(buffer)
                            if (n < 0) break
                            check(output.size() + n <= 1024 * 1024)
                            output.write(buffer, 0, n)
                        }
                        buffer.fill(0)
                        output.toString("UTF-8")
                    }
                }
                require(material.contains("PRIVATE KEY-----"))
                model.draft = model.draft.copy(privateKey = material, passphrase = "", certificate = "")
            } catch (_: Exception) { model.message = "请选择 1 MB 以内的 OpenSSH 或 PEM 私钥文件" }
        }
    }
    Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
        Row(horizontalArrangement = Arrangement.spacedBy(10.dp)) {
            Field("主机地址", typed ?: h.host, Modifier.weight(1f).onFocusChanged {
                if (!it.isFocused) typed = null
            }, KeyboardType.Uri) { input ->
                if (typed == null) {
                    originalUser = h.user
                    originalPort = h.port
                }
                typed = input
                model.draft = h.copy(user = originalUser, port = originalPort).address(input)
            }
            Field("端口", h.port, Modifier.width(90.dp), KeyboardType.Number) {
                if (it.length <= 5 && it.all(Char::isDigit)) model.draft = h.copy(port = it, password = "", privateKey = "", passphrase = "", certificate = "")
            }
        }
        Field("用户名", h.user, kind = KeyboardType.Ascii) {
            model.draft = h.copy(user = it, password = "", privateKey = "", passphrase = "", certificate = "")
        }
        Field(if (h.privateKey.isBlank()) "登录密码" else "登录密码（可选）", h.password,
            kind = KeyboardType.Password, secret = true) { model.draft = h.copy(password = it) }
        Row(Modifier.fillMaxWidth().clip(RoundedCornerShape(12.dp)).background(Panel)
            .clickable { focus.clearFocus(); pick.launch(arrayOf("*/*")) }.padding(horizontal = 15.dp).height(52.dp),
            verticalAlignment = Alignment.CenterVertically) {
            Icon(Icons.Default.Lock, null, tint = Accent, modifier = Modifier.size(18.dp))
            Spacer(Modifier.width(10.dp))
            Text(if (h.privateKey.isEmpty()) "选择私钥" else "已选私钥", fontSize = 14.sp)
            Spacer(Modifier.weight(1f))
            if (h.privateKey.isEmpty()) Text("可选", color = Muted, fontSize = 13.sp)
            else IconButton(onClick = { model.draft = h.copy(privateKey = "", passphrase = "", certificate = "") }) {
                Icon(Icons.Default.Close, "移除私钥", tint = Muted, modifier = Modifier.size(18.dp))
            }
        }
        Field("连接名称（可选）", h.label, onDone = { model.connect(h) }) { model.draft = h.copy(label = it) }
        Row(Modifier.fillMaxWidth().height(54.dp), verticalAlignment = Alignment.CenterVertically) {
            Text("加密保存到本机", fontSize = 14.sp, color = Muted, modifier = Modifier.weight(1f))
            Switch(checked = h.remember, onCheckedChange = { model.draft = h.copy(remember = it) })
        }
        Button(onClick = { model.connect(h) }, modifier = Modifier.fillMaxWidth().height(52.dp),
            shape = RoundedCornerShape(14.dp)) {
            Text("连接", fontWeight = FontWeight.SemiBold, fontSize = 16.sp)
            Spacer(Modifier.width(8.dp))
            Icon(Icons.AutoMirrored.Default.ArrowForward, null, modifier = Modifier.size(18.dp))
        }
    }
}

@Composable
private fun SessionScreen(model: SessionModel) {
    val h = model.current ?: return
    val frame = model.frame
    val ctx = LocalContext.current
    val board = remember { ctx.getSystemService(ClipboardManager::class.java) }
    val phase = frame?.phase ?: Phase.CONNECTING
    val connected = phase == Phase.CONNECTED
    var showMenu by remember { mutableStateOf(false) }
    fun leave() { model.disconnect() }
    BackHandler { leave() }
    Column(Modifier.fillMaxSize()) {
        Row(Modifier.height(48.dp), verticalAlignment = Alignment.CenterVertically) {
            IconButton(onClick = { leave() }) { Icon(Icons.AutoMirrored.Default.ArrowBack, "断开并返回") }
            Box(Modifier.size(7.dp).background(if (connected) Color(0xff62d7b5) else Muted, CircleShape))
            Spacer(Modifier.width(10.dp))
            Text(h.title, modifier = Modifier.weight(1f), fontWeight = FontWeight.Medium,
                fontSize = 14.sp, maxLines = 1, overflow = TextOverflow.Ellipsis)
            Box {
                IconButton(onClick = { showMenu = true }) { Icon(Icons.Default.MoreVert, "会话操作") }
                DropdownMenu(expanded = showMenu, onDismissRequest = { showMenu = false }) {
                    DropdownMenuItem(text = { Text("复制当前屏幕") }, onClick = {
                        showMenu = false
                        model.session?.let { board?.setPrimaryClip(ClipData.newPlainText("Rift", it.copyScreen())) }
                    })
                    DropdownMenuItem(text = { Text("重新连接") }, onClick = { showMenu = false; model.connect(h) })
                    DropdownMenuItem(text = { Text("断开连接") }, onClick = { showMenu = false; leave() })
                }
            }
        }
        Box(Modifier.fillMaxWidth().weight(1f), contentAlignment = Alignment.Center) {
            key(model.session) {
                AndroidView(factory = { TerminalView(it, model) }, modifier = Modifier.fillMaxSize(), update = { it.screen = frame })
            }
            if (phase == Phase.CONNECTING) {
                Column(horizontalAlignment = Alignment.CenterHorizontally) {
                    CircularProgressIndicator(modifier = Modifier.size(28.dp), strokeWidth = 2.dp)
                    Spacer(Modifier.height(14.dp))
                    Text("正在连接…", color = Muted, fontSize = 13.sp)
                }
            }
        }
        if (connected) {
            Row(Modifier.fillMaxWidth().horizontalScroll(rememberScrollState())
                .background(Panel).padding(6.dp), horizontalArrangement = Arrangement.spacedBy(5.dp)) {
                for ((key, label) in listOf("esc" to "Esc", "tab" to "Tab", "ctrl" to "Ctrl",
                    "left" to "←", "up" to "↑", "down" to "↓", "right" to "→", "paste" to "粘贴")) {
                    Box(Modifier.size(if (key == "ctrl" || key == "paste") 49.dp else 40.dp, 39.dp)
                        .clip(RoundedCornerShape(9.dp))
                        .background(if (key == "ctrl" && model.ctrl) Accent else Color(0xff2b2d38))
                        .clickable {
                            when (key) {
                                "ctrl" -> model.ctrl = !model.ctrl
                                "paste" -> {
                                    val text = board?.primaryClip?.getItemAt(0)?.text?.toString().orEmpty()
                                    if (text.isNotEmpty()) model.send { it.paste(text) }
                                }
                                else -> model.send { it.key(key) }
                            }
                        }, contentAlignment = Alignment.Center) {
                        Text(label, fontSize = if (label.length == 1) 18.sp else 13.sp,
                            color = if (key == "ctrl" && model.ctrl) Background else Color.White)
                    }
                }
            }
        } else if (phase == Phase.DISCONNECTED) {
            Row(Modifier.background(Panel).padding(horizontal = 14.dp, vertical = 8.dp),
                verticalAlignment = Alignment.CenterVertically) {
                Text(frame?.message.orEmpty(), color = Muted, fontSize = 13.sp, modifier = Modifier.weight(1f))
                TextButton(onClick = { model.connect(h) }) { Text("重新连接") }
            }
        }
    }
    if (frame != null && frame.promptId != 0uL) {
        val hostKey = phase == Phase.CONFIRM_HOST
        var answer by remember(frame.promptId) { mutableStateOf("") }
        val focus = remember { FocusRequester() }
        AlertDialog(onDismissRequest = { leave() },
            title = { Text(if (hostKey) "核对主机指纹" else "登录验证") },
            text = {
                Column(verticalArrangement = Arrangement.spacedBy(12.dp)) {
                    Text(frame.message, color = Muted)
                    if (hostKey) {
                        SelectionContainer {
                            Text(frame.fingerprint, modifier = Modifier.clip(RoundedCornerShape(10.dp))
                                .background(Background).padding(12.dp), fontFamily = FontFamily.Monospace, fontSize = 14.sp)
                        }
                        Text("确认与服务器一致后，Rift 会在本机记住此指纹。", color = Muted, fontSize = 13.sp)
                    } else {
                        Field(if (phase == Phase.KEY_PASSPHRASE) "私钥口令" else "验证信息", answer,
                            Modifier.focusRequester(focus), KeyboardType.Password, secret = true,
                            onDone = { model.answer(answer) }) { answer = it }
                        LaunchedEffect(frame.promptId) { focus.requestFocus() }
                    }
                }
            },
            confirmButton = { Button(onClick = { model.answer(answer) }) { Text(if (hostKey) "信任并连接" else "继续") } },
            dismissButton = { TextButton(onClick = { leave() }) { Text("取消") } })
    }
}
