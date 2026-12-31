import SwiftUI
import UniformTypeIdentifiers

private extension Color {
    static let canvas = Color(red: 19/255, green: 20/255, blue: 25/255)
    static let panel = Color(red: 30/255, green: 32/255, blue: 41/255)
    static let ink = Color(red: 173/255, green: 177/255, blue: 1)
    static let subtle = Color(red: 168/255, green: 173/255, blue: 189/255)
}

@main
struct RiftApp: App {
    @StateObject private var model = SessionModel()
    #if RIFT_ONLINE
    @StateObject private var account = ReignModel()
    #endif
    @Environment(\.scenePhase) private var scene
    var body: some Scene {
        WindowGroup {
            ZStack {
                Color.canvas.ignoresSafeArea()
                if let current = model.current {
                    TerminalScreen(model: model, host: current)
                } else {
                    Connections(model: model)
                }
                if let screen = model.frame, screen.promptId != 0 {
                    Verification(model: model, screen: screen).id(screen.promptId)
                }
                if scene == .background { Color.canvas.ignoresSafeArea() }
            }
            #if RIFT_ONLINE
            .environmentObject(account)
            .task(id: scene) {
                guard scene == .active else { return }
                account.foreground()
                while !Task.isCancelled {
                    do { try await Task.sleep(nanoseconds: 1_000_000_000) }
                    catch { return }
                    account.tick(model)
                }
            }
            #endif
            .preferredColorScheme(.dark)
            .tint(.ink)
            .alert("Rift", isPresented: Binding(get: { !model.error.isEmpty },
                                                set: { if !$0 { model.error = "" } })) {
                Button("好") { model.error = "" }
            } message: { Text(model.error) }
        }
    }
}

private struct Connections: View {
    @ObservedObject var model: SessionModel
    @State private var removing: Host?
    #if RIFT_ONLINE
    @EnvironmentObject private var account: ReignModel
    @State private var showingAccount = false
    #endif
    @State private var pickingKey = false
    @State private var reveal = false
    @FocusState private var addressFocused: Bool
    @State private var typing: (text: String, user: String, port: String)?
    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 0) {
                HStack(spacing: 10) {
                    if model.editing && !model.hosts.isEmpty {
                        Button {
                            model.draft = Host()
                            model.editing = false
                        } label: { Image(systemName: "chevron.left").frame(width: 32, height: 40) }
                        .accessibilityLabel("返回")
                    } else {
                        Image(systemName: "terminal.fill").font(.system(size: 18, weight: .bold))
                            .foregroundStyle(Color.canvas).frame(width: 32, height: 32)
                            .background(Color.ink, in: RoundedRectangle(cornerRadius: 9))
                    }
                    Text("Rift").font(.system(size: 21, weight: .bold))
                    Spacer()
                    #if RIFT_ONLINE
                    Button { showingAccount = true } label: {
                        Image(systemName: "person.crop.circle").font(.system(size: 20))
                            .foregroundStyle(account.autoConflict ? Color.orange : Color.subtle)
                            .frame(width: 40, height: 40)
                    }
                    .accessibilityLabel("账号与同步").accessibilityIdentifier("reign.open")
                    .sheet(isPresented: $showingAccount) { AccountSheet(model: model, state: account) }
                    #endif
                    if model.editing {
                        Text("SSH").font(.system(size: 12, weight: .medium)).foregroundStyle(Color.ink)
                            .padding(.horizontal, 11).padding(.vertical, 7)
                            .background(Color.ink.opacity(0.1), in: RoundedRectangle(cornerRadius: 8))
                    } else {
                        Button {
                            model.draft = Host()
                            reveal = false
                            model.editing = true
                        } label: {
                            Image(systemName: "plus").frame(width: 40, height: 40)
                                .background(Color.ink.opacity(0.14), in: Circle())
                        }.accessibilityLabel("新建连接")
                    }
                }.frame(height: 44)
                Text(model.editing ? "连接主机" : "我的主机")
                    .font(.system(size: 24, weight: .semibold))
                    .padding(.top, 32).padding(.bottom, 20)
                if model.editing { form } else {
                    ForEach(model.hosts) { host in hostRow(host) }
                }
            }
            .frame(maxWidth: 540, alignment: .leading)
            .padding(.horizontal, 22).padding(.vertical, 16)
        }
        .scrollDismissesKeyboard(.interactively)
        .confirmationDialog("删除连接？", isPresented: Binding(
            get: { removing != nil }, set: { if !$0 { removing = nil } }
        ), presenting: removing) { h in
            Button("删除 \(h.title)", role: .destructive) { model.remove(h) }
        }
        .fileImporter(isPresented: $pickingKey, allowedContentTypes: [.item]) { result in
            guard case .success(let url) = result else { return }
            do {
                let scoped = url.startAccessingSecurityScopedResource()
                defer { if scoped { url.stopAccessingSecurityScopedResource() } }
                let handle = try FileHandle(forReadingFrom: url)
                defer { try? handle.close() }
                guard let data = try handle.read(upToCount: 1_048_577), data.count <= 1_048_576,
                      let text = String(data: data, encoding: .utf8), text.contains("PRIVATE KEY-----")
                else { throw CocoaError(.fileReadCorruptFile) }
                model.draft.privateKey = text
                model.draft.certificate = nil
                model.draft.passphrase = ""
            } catch { model.error = "请选择 1 MB 以内的 OpenSSH 或 PEM 私钥文件" }
        }
    }

    private func hostRow(_ host: Host) -> some View {
        HStack(spacing: 12) {
            Button { model.connect(host) } label: {
                HStack(spacing: 12) {
                    Image(systemName: "terminal").frame(width: 40, height: 40)
                        .foregroundStyle(Color.ink)
                        .background(Color.ink.opacity(0.12), in: RoundedRectangle(cornerRadius: 12))
                    VStack(alignment: .leading, spacing: 5) {
                        Text(host.title).font(.system(size: 15, weight: .semibold))
                        Text(host.label.isEmpty ? (host.privateKey.isEmpty ? "SSH  ·  密码" : "SSH  ·  私钥") : host.id)
                            .font(.system(size: 12)).foregroundStyle(Color.subtle)
                    }.lineLimit(1)
                    Spacer(minLength: 0)
                }.contentShape(Rectangle())
            }.buttonStyle(.plain).accessibilityIdentifier("host.saved")
            Menu {
                Button("编辑", systemImage: "pencil") { model.draft = host; reveal = false; model.editing = true }
                Button("删除", systemImage: "trash", role: .destructive) { removing = host }
            } label: {
                Image(systemName: "ellipsis").foregroundStyle(Color.subtle).frame(width: 40, height: 40)
            }
        }
        .padding(.leading, 14).padding(.trailing, 4).padding(.vertical, 12)
        .background(Color.panel, in: RoundedRectangle(cornerRadius: 15))
        .padding(.bottom, 10)
    }

    // Let the user edit a whole SSH address without moving the caret as the
    // username and port are extracted. On blur only the hostname stays here.
    private var address: Binding<String> {
        Binding(get: { typing?.text ?? model.draft.host }, set: { value in
            var next = model.draft
            let original = typing ?? (text: "", user: next.user, port: next.port)
            typing = (value, original.user, original.port)
            next.user = original.user
            next.port = original.port
            next.setAddress(value)
            model.draft = next
        })
    }
    private func field(_ path: WritableKeyPath<Host, String>) -> Binding<String> {
        Binding(get: { model.draft[keyPath: path] }, set: { value in
            if model.draft[keyPath: path] != value { model.draft.clearSecrets() }
            model.draft[keyPath: path] = value
        })
    }
    private var form: some View {
        VStack(spacing: 12) {
            HStack(spacing: 10) {
                TextField("主机地址", text: address)
                    .focused($addressFocused)
                    .onChange(of: addressFocused) { if !addressFocused { typing = nil } }
                    .keyboardType(.URL).accessibilityIdentifier("host.address").fieldStyle()
                TextField("端口", text: field(\.port))
                    .keyboardType(.numberPad).accessibilityIdentifier("host.port").fieldStyle().frame(width: 86)
            }
            TextField("用户名", text: field(\.user))
                .textContentType(.username).accessibilityIdentifier("host.user").fieldStyle()
            HStack {
                Group {
                    if reveal { TextField("登录密码", text: $model.draft.password) }
                    else { SecureField("登录密码", text: $model.draft.password) }
                }.textContentType(.password).accessibilityIdentifier("host.password")
                Button(reveal ? "隐藏" : "显示") { reveal.toggle() }.font(.system(size: 13)).foregroundStyle(Color.subtle)
            }.fieldStyle()
            HStack {
                Button { addressFocused = false; pickingKey = true } label: {
                    HStack {
                        Image(systemName: "key").foregroundStyle(Color.ink)
                        Text(model.draft.privateKey.isEmpty ? "选择私钥" : "已选私钥")
                        Spacer()
                        if model.draft.privateKey.isEmpty { Text("可选").foregroundStyle(Color.subtle) }
                    }.contentShape(Rectangle())
                }.buttonStyle(.plain)
                if !model.draft.privateKey.isEmpty {
                    Button {
                        model.draft.privateKey = ""
                        model.draft.certificate = nil
                        model.draft.passphrase = ""
                    } label: { Image(systemName: "xmark.circle.fill").foregroundStyle(Color.subtle) }
                }
            }.fieldStyle()
            TextField("连接名称（可选）", text: $model.draft.label)
                .submitLabel(.go).onSubmit { model.connect(model.draft) }.fieldStyle()
            Toggle("加密保存到本机", isOn: $model.draft.remember)
                .font(.system(size: 14)).foregroundStyle(Color.subtle).frame(height: 44)
            Button { model.connect(model.draft) } label: {
                HStack {
                    Text("连接")
                    Image(systemName: "arrow.right")
                }.frame(maxWidth: .infinity).frame(height: 52)
                    .font(.system(size: 16, weight: .semibold))
                    .foregroundStyle(Color.canvas)
                    .background(Color.ink, in: RoundedRectangle(cornerRadius: 14))
            }.accessibilityIdentifier("host.connect")
        }
        .textInputAutocapitalization(.never)
        .autocorrectionDisabled()
    }
}

private extension View {
    func fieldStyle() -> some View {
        self.font(.system(size: 15))
            .padding(.horizontal, 15).frame(height: 54)
            .background(Color.panel, in: RoundedRectangle(cornerRadius: 12))
            .overlay(RoundedRectangle(cornerRadius: 12).stroke(.white.opacity(0.09), lineWidth: 1))
    }
}

private struct Verification: View {
    @ObservedObject var model: SessionModel
    let screen: TerminalFrame
    @State private var answer = ""
    @FocusState private var focused: Bool
    var hostKey: Bool { screen.phase == .confirmHost }
    var body: some View {
        ZStack {
            Color.black.opacity(0.6).ignoresSafeArea()
            VStack(alignment: .leading, spacing: 16) {
                Text(hostKey ? "核对主机指纹" : "登录验证").font(.title3.bold())
                Text(screen.message).foregroundStyle(Color.subtle).font(.subheadline)
                if hostKey {
                    Text(screen.fingerprint).font(.system(.footnote, design: .monospaced))
                        .textSelection(.enabled).frame(maxWidth: .infinity, alignment: .leading)
                        .padding(12).background(Color.canvas, in: RoundedRectangle(cornerRadius: 10))
                    Text("确认与服务器一致后，Rift 会在本机记住此指纹。").font(.footnote).foregroundStyle(Color.subtle)
                } else {
                    SecureField(screen.phase == .keyPassphrase ? "私钥口令" : "验证信息", text: $answer)
                        .focused($focused).onSubmit { model.answer(answer) }.fieldStyle()
                }
                HStack(spacing: 20) {
                    Spacer()
                    Button("取消") { model.disconnect() }
                    Button(hostKey ? "信任并连接" : "继续") { model.answer(answer) }
                        .buttonStyle(.borderedProminent).foregroundStyle(Color.canvas)
                        .accessibilityIdentifier("ssh.accept")
                }
            }
            .padding(22).background(Color.panel, in: RoundedRectangle(cornerRadius: 22))
            .frame(maxWidth: 390).padding(24)
        }.onAppear { focused = !hostKey }
    }
}

private struct TerminalScreen: View {
    @ObservedObject var model: SessionModel
    let host: Host
    private var phase: Phase { model.frame?.phase ?? .connecting }
    private let shortcuts = [("esc","Esc"), ("tab","Tab"), ("ctrl","Ctrl"),
                             ("left","←"), ("up","↑"), ("down","↓"), ("right","→"), ("paste","粘贴")]
    var body: some View {
        VStack(spacing: 0) {
            HStack(spacing: 10) {
                Button { model.disconnect() } label: {
                    Image(systemName: "chevron.left").frame(width: 40, height: 44)
                }.accessibilityLabel("断开并返回").accessibilityIdentifier("ssh.back")
                Circle().fill(phase == .connected ? Color.mint : Color.subtle).frame(width: 7, height: 7)
                Text(host.title).font(.system(size: 14, weight: .medium)).lineLimit(1)
                Spacer()
                Menu {
                    Button("复制当前屏幕", systemImage: "doc.on.doc") {
                        UIPasteboard.general.string = model.session?.copyScreen()
                    }
                    Button("重新连接", systemImage: "arrow.clockwise") { model.connect(host) }
                    Button("断开连接", systemImage: "xmark", role: .destructive) { model.disconnect() }
                } label: {
                    Image(systemName: "ellipsis").frame(width: 44, height: 44)
                }.accessibilityLabel("会话操作")
            }.tint(.white)
            ZStack {
                TerminalCanvas(model: model).id(model.session.map(ObjectIdentifier.init))
                if phase == .connecting { ProgressView("正在连接…") }
            }.frame(maxWidth: .infinity, maxHeight: .infinity)
            if phase == .connected {
                HStack(spacing: 4) {
                    ForEach(shortcuts, id: \.0) { key, label in
                        let selected = key == "ctrl" && model.ctrl
                        Button(label) {
                            switch key {
                            case "ctrl": model.ctrl.toggle()
                            case "paste":
                                if let text = UIPasteboard.general.string { model.send { try $0.paste(text: text) } }
                            default: model.send { try $0.key(key: key) }
                            }
                        }
                        .font(.system(size: label.count == 1 ? 18 : 13))
                        .frame(maxWidth: .infinity, minHeight: 40)
                        .foregroundStyle(selected ? Color.canvas : Color.white)
                        .background(selected ? Color.ink : Color.white.opacity(0.075), in: RoundedRectangle(cornerRadius: 9))
                    }
                }.padding(6).background(Color.panel)
            } else if phase == .disconnected {
                HStack {
                    Text(model.frame?.message ?? "").font(.footnote).foregroundStyle(Color.subtle)
                    Spacer()
                    Button("重新连接") { model.connect(host) }
                }.padding(14).background(Color.panel)
            }
        }
    }
}
