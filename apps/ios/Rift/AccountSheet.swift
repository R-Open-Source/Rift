#if RIFT_ONLINE
import SwiftUI
import Security
import UIKit

private final class AccountSlots: AccountStorage, @unchecked Sendable {
    @MainActor weak var state: ReignModel?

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
    func authorization(url: String, code: String) {
        Task { @MainActor [weak self] in
            guard let state = self?.state, state.loginPending else { return }
            var parts = URLComponents(string: url)
            parts?.queryItems = [URLQueryItem(name: "user_code", value: code)]
            state.prompt = (code, parts?.url)
        }
    }
}

@MainActor
private final class ReignModel: ObservableObject {
    @Published var info: AccountInfo?
    @Published var prompt: (String, URL?)?
    @Published var busy = false
    @Published var message = ""
    @Published var name = UIDevice.current.userInterfaceIdiom == .pad ? "我的 iPad" : "我的 iPhone"
    @Published var origin = ""
    @Published var code = ""
    var loginPending = false
    private let client: MobileAccount
    init() {
        let slots = AccountSlots()
        client = MobileAccount(storage: slots)
        slots.state = self
    }

    private func perform<T>(_ operation: @escaping (MobileAccount) throws -> T,
                            done: @escaping (T) throws -> Void) {
        guard !busy else { return }
        busy = true
        message = ""
        Task {
            defer { busy = false; loginPending = false; prompt = nil }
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
        info = state
        message = state?.note ?? ""
        code = ""
    }
    func refresh() { perform({ try $0.resume() }) { self.update($0) } }
    func login() {
        let url = origin
        loginPending = true
        perform({ try $0.signIn(origin: url) }) { self.update($0) }
    }
    func cancel() { if loginPending { client.cancelLogin() } }
    func logout() {
        update(nil)
        perform({ try $0.signOut() }) { self.message = "已退出，本机连接已保留" }
    }
    func join() {
        let label = name
        let token: String? = info?.initialized == true ? code : nil
        code = ""
        perform({ try $0.join(name: label, code: token) }) { self.update($0) }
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
    func sync(_ model: SessionModel, upload: Bool) {
        let add: [Address] = upload ? model.hosts.compactMap { h in
            guard let p = UInt16(h.port) else { return nil }
            return Address(label: h.label, host: h.host, port: p, user: h.user)
        } : []
        perform({ try $0.syncAddresses(add: add) }) { book in
            let added = try model.importAddresses(book.hosts)
            self.info?.revision = book.revision
            self.message = "本机新增 \(added) 项 · 云端新增 \(book.uploaded) 项"
        }
    }
}

struct AccountSheet: View {
    @ObservedObject var model: SessionModel
    @StateObject private var state = ReignModel()
    @State private var configure = false
    @State private var merge = false
    @State private var removing: AccountPeer?
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        NavigationStack {
            Form {
                if state.busy { ProgressView().frame(maxWidth: .infinity) }
                if let prompt = state.prompt {
                    Section("登录 Reign 并核对授权码") {
                        Text(prompt.0).font(.title.monospaced()).textSelection(.enabled)
                        if let url = prompt.1 { Link("打开浏览器", destination: url) }
                        Button("取消登录", action: state.cancel)
                    }
                } else if let info = state.info {
                    signedIn(info).disabled(state.busy)
                } else {
                    Section {
                        Button("登录 Reign", action: state.login).accessibilityIdentifier("reign.login")
                        DisclosureGroup("服务地址", isExpanded: $configure) {
                            TextField("http://localhost:8780", text: $state.origin)
                                .keyboardType(.URL).textInputAutocapitalization(.never).autocorrectionDisabled()
                        }
                    } footer: { Text("用 Reign 在自己的设备间同步 SSH 地址。直接连接无需登录。") }
                    .disabled(state.busy)
                }
                if !state.message.isEmpty { Text(state.message).font(.callout).textSelection(.enabled) }
            }
            .navigationTitle("账号与同步").navigationBarTitleDisplayMode(.inline)
            .toolbar { Button("完成") { dismiss() }.accessibilityIdentifier("reign.done") }
            .onAppear { state.refresh() }
            .onDisappear { state.cancel() }
            .confirmationDialog("合并本机和云端的 SSH 地址？", isPresented: $merge, titleVisibility: .visible) {
                Button("确认合并") { state.sync(model, upload: true) }
            } message: { Text("上传本机新增的名称、地址、端口和用户名，同时取回新地址。") }
            .confirmationDialog("移除设备？", isPresented: Binding(get: { removing != nil },
                set: { if !$0 { removing = nil } }), titleVisibility: .visible, presenting: removing) { peer in
                Button("移除「\(peer.label)」", role: .destructive) { state.remove(peer) }
            } message: { _ in Text("移除后无法继续同步，已保存的连接保留。") }
        }
    }
    @ViewBuilder private func signedIn(_ info: AccountInfo) -> some View {
        Section {
            LabeledContent("Reign", value: info.displayName)
            Text(info.origin).font(.footnote).textSelection(.enabled)
        } footer: { Text("服务指纹  \(info.fingerprint)").textSelection(.enabled) }
        if !info.paired {
            Section {
                TextField("设备名称", text: $state.name)
                if info.initialized {
                    SecureField("主设备配对码", text: $state.code)
                        .textInputAutocapitalization(.never).autocorrectionDisabled()
                }
                Button(info.initialized ? "加入同步" : "设为首台设备", action: state.join)
                    .disabled(state.name.isEmpty || (info.initialized && state.code.isEmpty))
            } footer: { Text("配对只用于连接库，不会开放终端。") }
        } else {
            Section {
                Button("取回连接") { state.sync(model, upload: false) }
                Button("合并连接") { merge = true }.disabled(model.hosts.isEmpty)
            } header: { Text("连接库 · 版本 \(info.revision)") }
              footer: { Text("只新增直连 SSH 地址。已有连接、密码和私钥保留在本机。") }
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
        Button("刷新设备", action: state.refresh)
        Button("退出登录", role: .destructive, action: state.logout)
    }
}
#endif
