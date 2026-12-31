#if RIFT_ONLINE
import SwiftUI
import Security
import UIKit

private final class AccountSlots: AccountStorage, @unchecked Sendable {
    private func key(_ slot: String) -> [String: Any] {
        [kSecClass as String: kSecClassGenericPassword,
         kSecAttrService as String: "org.ropensource.rift.reign.v1",
         kSecAttrSynchronizable as String: false,
         kSecAttrAccount as String: slot]
    }
    func readSlot(slot: String) -> String? {
        var query = key(slot)
        query[kSecReturnData as String] = true
        var item: CFTypeRef?
        let result = SecItemCopyMatching(query as CFDictionary, &item)
        if result == errSecItemNotFound { return "" }
        guard result == errSecSuccess, let data = item as? Data else { return nil }
        return String(data: data, encoding: .utf8)
    }
    func writeSlot(slot: String, value: String?) -> Bool {
        let query = key(slot)
        guard let value else {
            let status = SecItemDelete(query as CFDictionary)
            return status == errSecSuccess || status == errSecItemNotFound
        }
        let data: [String: Any] = [
            kSecValueData as String: Data(value.utf8),
            kSecAttrAccessible as String: kSecAttrAccessibleWhenUnlockedThisDeviceOnly
        ]
        let status = SecItemUpdate(query as CFDictionary, data as CFDictionary)
        if status == errSecItemNotFound {
            let fresh = query.merging(data) { _, new in new }
            return SecItemAdd(fresh as CFDictionary, nil) == errSecSuccess
        }
        return status == errSecSuccess
    }
}

@MainActor
final class ReignModel: ObservableObject {
    @Published var info: AccountInfo?
    @Published var prompt: LoginPrompt?
    @Published var wantsSync = false
    @Published var includeKeys = false
    struct Review {
        let hosts: [Host]
        let upload: Bool
        let keys: Bool
        let revision: UInt64
        let count: UInt32
    }
    @Published var review: Review?
    @Published var busy = false
    @Published var message = ""
    @Published var name = UIDevice.current.userInterfaceIdiom == .pad ? "我的 iPad" : "我的 iPhone"
    @Published var origin = ""
    @Published var publicKey = ""
    @Published var code = ""
    private var generation = 0
    @Published var autoOnPair = true
    @Published private(set) var autoConflict = false
    var presented = false
    private var needsRestore = true
    private var observed = -1
    private var delayTicks = 0
    private var forcePass = true

    func foreground() {
        needsRestore = info == nil
        delayTicks = 0
    }
    func tick(_ model: SessionModel) {
        guard model.syncReady, !busy, prompt == nil, review == nil, !includeKeys, !autoConflict else { return }
        if needsRestore, info == nil, !presented {
            if delayTicks > 0 { delayTicks -= 1; return }
            delayTicks = 60
            perform({ try $0.resumeAutomatic() }) { status in
                self.needsRestore = false
                if let status { self.update(status) }
            }
            return
        }
        guard let active = info, active.paired, active.autoSync else { return }
        if observed != model.saveSerial {
            observed = model.saveSerial
            delayTicks = 2
            forcePass = true
        }
        if delayTicks > 0 { delayTicks -= 1; return }
        delayTicks = 60
        sync(model, upload: true, automatic: true)
    }
    func toggleSync(_ enabled: Bool) {
        perform({ try $0.setAutoSync(enabled: enabled) }) {
            self.info?.autoSync = enabled
            self.autoConflict = false
            self.observed = -1
        }
    }
    private let client: MobileAccount
    init() {
        let slots = AccountSlots()
        client = MobileAccount(storage: slots)
    }

    private func perform<T>(_ operation: @escaping (MobileAccount) throws -> T,
                            done: @escaping (T) throws -> Void) {
        guard !busy else { return }
        busy = true
        message = ""
        Task {
            defer { busy = false }
            do {
                let api = client
                let value = try await Task.detached { try operation(api) }.value
                try done(value)
            } catch MobileError.Failed(let detail) {
                message = detail
            } catch {
                message = "无法保存，请检查网络和设备钥匙串"
            }
        }
    }
    private func update(_ state: AccountInfo?) {
        if info?.autoSync != state?.autoSync || info?.paired != state?.paired {
            observed = -1
            autoConflict = false
        }
        needsRestore = false
        info = state
        prompt = nil
        if let state { origin = state.origin }
        message = state?.note ?? ""
        code = ""
    }
    func refresh() {
        perform({ (try $0.resume(), try $0.savedAddress()) }) { status in
            if self.origin.isEmpty { self.origin = status.1 }
            self.update(status.0)
        }
    }
    private func request(_ action: @escaping (MobileAccount) throws -> LoginPrompt) {
        let token = generation
        prompt = nil
        perform(action) { next in
            guard self.generation == token else {
                self.client.cancelLogin()
                return
            }
            if next.link != nil { self.publicKey = "" }
            if let verified = next.verifiedAddress { self.origin = verified }
            self.prompt = next
        }
    }
    func begin(recheck: Bool = false) {
        let address = info?.origin ?? origin.trimmingCharacters(in: .whitespacesAndNewlines)
        let sync = info != nil || wantsSync
        origin = address.contains("#") ? "" : address
        request { try $0.beginLogin(origin: address, sync: sync, recheck: recheck) }
    }
    func scan(_ text: String) {
        guard !busy, info == nil, prompt == nil else { return }
        let sync = wantsSync
        origin = ""
        request { try $0.previewLink(text: text, sync: sync) }
    }
    func paste(_ values: [String]) {
        guard values.count == 1, let value = values.first?.trimmingCharacters(in: .whitespacesAndNewlines),
              value.hasPrefix("route://"), value.utf8.count <= 2300 else {
            message = "请粘贴一个完整的 Route 地址或链接"
            return
        }
        if value.contains("#") { scan(value) }
        else { origin = value; message = "" }
    }
    var canRecheck: Bool { !origin.isEmpty && client.canRecheck(origin: origin) }
    func confirmLink() { request { try $0.confirmLink() } }
    func deviceKey() {
        if !publicKey.isEmpty { publicKey = ""; return }
        let token = generation
        perform({ try $0.routePublicKey() }) { key in
            if self.generation == token { self.publicKey = key }
        }
    }
    func copyDeviceKey() {
        guard !publicKey.isEmpty else { return }
        UIPasteboard.general.setItems([["public.utf8-plain-text": publicKey]], options: [.localOnly: true])
        message = "已复制设备公钥"
    }
    func verify(_ pin: String) {
        request { try $0.verifyServer(pin: pin) }
    }
    func approve(_ username: String, _ password: String) {
        prompt = nil
        perform({ try $0.approveLogin(username: username, password: password) }) { self.update($0) }
    }
    func cancel() {
        review = nil
        includeKeys = false
        publicKey = ""
        if origin.contains("#") { origin = "" }
        generation += 1
        client.cancelLogin()
        prompt = nil
        code = ""
        message = ""
    }
    func logout() {
        cancel()
        update(nil)
        perform({ try $0.signOut() }) { self.message = "已退出，本机连接已保留" }
    }
    func join() {
        let label = name
        let token: String? = info?.initialized == true ? code : nil
        code = ""
        let automatic = autoOnPair
        perform({ try $0.join(name: label, code: token) }) { joined in
            self.update(joined)
            if automatic && joined.paired {
                try self.client.setAutoSync(enabled: true)
                self.info?.autoSync = true
                self.observed = -1
            }
        }
    }
    func invite() {
        perform({ try $0.invite() }) { token in
            UIPasteboard.general.setItems([["public.utf8-plain-text": token]], options: [
                .localOnly: true, .expirationDate: Date().addingTimeInterval(600)
            ])
            self.message = "已复制，一次有效，10 分钟后过期"
        }
    }
    func remove(_ peer: AccountPeer) {
        perform({ api in
            if peer.local { return try api.leave() }
            return try api.removeDevice(id: peer.id)
        }) { self.update($0) }
    }
    func sync(_ model: SessionModel, upload: Bool, review pending: Review? = nil,
              preferLocal: Bool = false, automatic: Bool = false) {
        guard !busy else { return }
        guard model.syncReady else { message = "请先确认本机连接已安全保存"; return }
        let before = model.hosts
        let serial = model.saveSerial
        let force = forcePass
        let selected = !automatic && (pending?.keys ?? includeKeys)
        if let pending, pending.hosts != before || pending.upload != upload {
            message = "本机连接已变更，请重新同步"
            return
        }
        let token = generation
        let decision = pending.map { CredentialChoice(revision: $0.revision, preferLocal: preferLocal) }
        let local: [Address] = before.compactMap { h in
            guard let p = UInt16(h.port) else { return nil }
            let login = MobileLogin(password: h.password, privateKey: selected ? h.privateKey : "",
                                    passphrase: selected ? h.passphrase : "", certificate: selected ? (h.certificate ?? "") : "")
            return Address(label: h.label, host: h.host, port: p, user: h.user, login: login)
        }
        includeKeys = false
        review = nil
        perform({ api -> AddressBook? in
            if automatic { return try api.automaticAddresses(local: local, force: force) }
            return try api.syncAddresses(local: local, upload: upload, includeKeys: selected, choice: decision)
        }) { result in
            guard let book = result, automatic || token == self.generation else { return }
            if book.conflicts > 0 {
                self.autoConflict = true
                if automatic { return }
                self.review = Review(hosts: before, upload: upload, keys: selected,
                                     revision: book.revision, count: book.conflicts)
                return
            }
            let n = try model.importAddresses(before: before, book.hosts)
            try self.client.acknowledgeAddresses(revision: book.revision)
            self.info?.revision = book.revision
            self.observed = serial
            self.forcePass = false
            self.autoConflict = false
            self.delayTicks = 60
            self.message = "本机更新 \(n) 项 · 云端更新 \(book.uploaded) 项" +
                (book.skipped == 0 ? "" : " · 同址重复，跳过 \(book.skipped) 项")
        }
    }
}

struct AccountSheet: View {
    @ObservedObject var model: SessionModel
    @ObservedObject var state: ReignModel
    @State private var username = ""
    @State private var password = ""
    @State private var pin = ""
    @State private var merge = false
    @State private var scanning = false
    @State private var removing: AccountPeer?
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        NavigationStack {
            Form {
                if state.busy { ProgressView().frame(maxWidth: .infinity) }
                if let prompt = state.prompt, let link = prompt.link {
                    linkPreview(prompt, link)
                } else if let prompt = state.prompt {
                    Section {
                        if !state.origin.isEmpty { Text(state.origin).font(.footnote) }
                        if prompt.verify {
                            Text("核对服务器指纹").font(.headline)
                            Text(prompt.fingerprint).font(.footnote.monospaced())
                            TextField("粘贴管理员提供的 64 位指纹", text: $pin)
                                .textInputAutocapitalization(.never).autocorrectionDisabled()
                                .accessibilityIdentifier("reign.pin")
                            Button("核对并继续") {
                                state.verify(pin)
                                pin = ""
                            }.disabled(pin.trimmingCharacters(in: .whitespacesAndNewlines).count != 64)
                        } else {
                            Text(prompt.app).font(.headline)
                            ForEach(prompt.permissions, id: \.self) { scope in Text(scope).font(.footnote) }
                            TextField("账号", text: $username)
                                .textInputAutocapitalization(.never).autocorrectionDisabled()
                                .accessibilityIdentifier("reign.user")
                            SecureField("密码", text: $password).accessibilityIdentifier("reign.password")
                            Button("登录并授权") {
                                state.approve(username, password)
                                clearFields()
                            }.disabled(username.isEmpty || password.isEmpty)
                        }
                        Button("取消", role: .cancel) {
                            clearFields()
                            state.cancel()
                        }
                    }.disabled(state.busy)
                    .task(id: prompt.expiresMs) {
                        guard !prompt.verify else { return }
                        do { try await Task.sleep(for: .milliseconds(Int(prompt.expiresMs))) }
                        catch { return }
                        guard !Task.isCancelled && state.prompt != nil else { return }
                        clearFields()
                        state.cancel()
                        state.message = "授权请求已超时，请重新连接"
                    }
                } else if let info = state.info {
                    signedIn(info).disabled(state.busy)
                } else {
                    addServer
                }
                if state.prompt == nil { deviceKey }
                if !state.message.isEmpty { Text(state.message).font(.callout).textSelection(.enabled) }
            }
            .navigationTitle("账号与同步").navigationBarTitleDisplayMode(.inline)
            .toolbar { Button("完成") { dismiss() }.accessibilityIdentifier("reign.done") }
            .onAppear { state.presented = true; state.refresh() }
            .sheet(isPresented: $scanning) {
                ServerScanner { code in
                    scanning = false
                    state.scan(code)
                }
            }
            .onDisappear { state.presented = false; clearFields(); state.cancel() }
            .confirmationDialog("登录凭据不同", isPresented: Binding(get: { state.review != nil },
                set: { if !$0 { state.review = nil } }), titleVisibility: .visible, presenting: state.review) { pending in
                Button("使用云端") { state.sync(model, upload: pending.upload, review: pending) }
                if pending.upload {
                    Button("使用本机") { state.sync(model, upload: true, review: pending, preferLocal: true) }
                }
                Button("取消", role: .cancel) {}
            } message: { pending in Text("\(pending.count) 个连接的凭据不同。只替换冲突项。") }
            .confirmationDialog("合并连接和登录凭据？", isPresented: $merge, titleVisibility: .visible) {
                Button("确认合并") { state.sync(model, upload: true) }
            } message: { Text(state.includeKeys
                ? "包含已保存的密码、SSH 私钥和口令。已配对设备可取回并使用。"
                : "已配对设备可取回已保存的 SSH 密码。本次不同步私钥。") }
            .confirmationDialog("移除设备？", isPresented: Binding(get: { removing != nil },
                set: { if !$0 { removing = nil } }), titleVisibility: .visible, presenting: removing) { peer in
                Button("移除「\(peer.label)」", role: .destructive) { state.remove(peer) }
            } message: { _ in Text("移除后无法继续同步，已保存的连接保留。") }
        }
    }
    private var addServer: some View {
        Section("添加 Reign 服务器") {
            TextField("Route 地址或完整链接", text: $state.origin)
                .keyboardType(.asciiCapable).textInputAutocapitalization(.never).autocorrectionDisabled()
                .privacySensitive().accessibilityIdentifier("reign.origin")
            HStack {
                Button { scanning = true } label: { Label("扫码添加", systemImage: "qrcode.viewfinder") }
                    .accessibilityIdentifier("reign.scan")
                Spacer()
                PasteButton(payloadType: String.self, onPaste: state.paste)
                    .accessibilityIdentifier("reign.paste")
            }
            .buttonStyle(.borderless)
            Toggle("同时授权连接库同步", isOn: $state.wantsSync)
            Button("继续") { state.begin() }.accessibilityIdentifier("reign.login")
                .disabled(state.origin.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
            if state.canRecheck {
                Button("重新核对指纹") { state.begin(recheck: true) }
            }
            Button("暂不登录") { dismiss() }
        }
        .disabled(state.busy)
    }
    private var deviceKey: some View {
        Section {
            Button { state.deviceKey() } label: {
                Label(state.publicKey.isEmpty ? "设备公钥" : "收起公钥", systemImage: "key")
            }
            .accessibilityIdentifier("reign.deviceKey")
            if !state.publicKey.isEmpty {
                Text(state.publicKey).font(.callout.monospaced()).textSelection(.enabled)
                    .accessibilityIdentifier("reign.devicePublic")
                Button("复制公钥", action: state.copyDeviceKey).accessibilityIdentifier("reign.copyPublic")
            }
        } footer: {
            if !state.publicKey.isEmpty { Text("将公钥交给管理员，获取本机专属码。") }
        }.disabled(state.busy)
    }
    private func linkPreview(_ prompt: LoginPrompt, _ link: LinkTarget) -> some View {
        Section {
            Text(link.device ? "设备专属码 · 入口 ID" : "通用码 · 服务器地址")
                .foregroundStyle(.secondary)
            Text(link.destination).font(.body.monospaced()).textSelection(.enabled)
                .accessibilityIdentifier("reign.destination")
            VStack(alignment: .leading, spacing: 6) {
                Text(link.device ? "配对指纹 · SHA-256" : "根证书指纹 · SHA-256")
                    .foregroundStyle(.secondary)
                Text(String(prompt.fingerprint.prefix(32)) + "\n" + String(prompt.fingerprint.suffix(32)))
                    .font(.footnote.monospaced()).textSelection(.enabled).minimumScaleFactor(0.72)
            }
            Text("请核对目标，仅在链接来自可信管理员时继续。").font(.callout)
            Button("信任并继续", action: state.confirmLink).accessibilityIdentifier("reign.confirmLink")
            Button("取消", role: .cancel) { clearFields(); state.cancel() }
                .accessibilityIdentifier("reign.cancelLink")
        } header: { Text(link.switching ? "确认切换服务器" : "确认服务器") }
        .disabled(state.busy)
    }
    private func clearFields() {
        username = ""
        password = ""
        pin = ""
    }
    @ViewBuilder private func signedIn(_ info: AccountInfo) -> some View {
        Section {
            LabeledContent("Reign", value: info.displayName)
            Text(info.origin).font(.footnote).textSelection(.enabled)
        } footer: {
            if info.syncEnabled {
                Text("连接库指纹  \(info.fingerprint)").textSelection(.enabled)
            }
        }
        if !info.syncEnabled {
            Section {
                Button("授权同步") { state.begin() }
            } header: { Text("连接库同步") }
              footer: { Text("未开启，连接仅保存在本机。") }
        } else if !info.paired {
            Section {
                Toggle("配对后自动同步", isOn: $state.autoOnPair)
                TextField("设备名称", text: $state.name)
                if info.initialized {
                    SecureField("主设备配对码", text: $state.code)
                        .textInputAutocapitalization(.never).autocorrectionDisabled()
                }
                Button(info.initialized ? "加入同步" : "设为首台设备", action: state.join)
                    .disabled(state.name.isEmpty || (info.initialized && state.code.isEmpty))
            } header: { Text("加入加密连接库") }
              footer: { Text("自动合并直连 SSH 和已保存的密码。私钥仅手动同步。") }
        } else {
            Section {
                Toggle("自动同步", isOn: Binding(get: { info.autoSync }, set: state.toggleSync))
                    .accessibilityIdentifier("reign.autoSync")
                if state.autoConflict && info.autoSync {
                    Text("凭据冲突，自动同步已暂停。请手动取回或合并核对。").foregroundStyle(.orange)
                }
                Toggle("仅本次手动同步包含 SSH 私钥和口令", isOn: $state.includeKeys)
                    .accessibilityIdentifier("reign.includeKeys")
                Button("取回连接") { state.sync(model, upload: false) }
                Button("合并连接") { merge = true }.disabled(model.hosts.isEmpty)
            } header: { Text("连接库 · 版本 \(info.revision)") }
              footer: { Text("在前台自动合并直连 SSH 和已保存的密码。") }
            Section("同步设备") {
                ForEach(info.peers, id: \.id) { peer in
                    HStack {
                        Text(peer.label + (peer.local ? " · 本机" : peer.owner ? " · 主设备" : ""))
                        Spacer()
                        if !peer.owner && (peer.local || info.owner) {
                            Button(peer.local ? "退出同步" : "移除", role: .destructive) { removing = peer }
                        }
                    }
                }
                if info.owner { Button("复制配对码", action: state.invite) }
            }
        }
        if info.syncEnabled { Button("刷新设备", action: state.refresh) }
        Button("退出登录", role: .destructive, action: state.logout)
    }
}
#endif
