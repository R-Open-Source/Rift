import Foundation
import Security
import Combine

struct Host: Codable, Equatable, Identifiable {
    var host = ""
    var user = ""
    var port = "22"
    var label = ""
    var password = ""
    var privateKey = ""
    var passphrase = ""
    var certificate: String?
    var remember = true

    var id: String {
        let name = host.contains(":") ? "[\(host)]" : host
        return "\(user)@\(name)" + (port == "22" ? "" : ":\(port)")
    }
    var title: String { label.isEmpty ? id : label }
    mutating func clearSecrets() {
        password = ""
        privateKey = ""
        passphrase = ""
        certificate = nil
    }
    mutating func setAddress(_ value: String) {
        if value != host { clearSecrets() }
        var address = value.trimmingCharacters(in: .whitespacesAndNewlines)
        if address.hasPrefix("ssh://") { address.removeFirst(6) }
        if let at = address.firstIndex(of: "@") {
            user = String(address[..<at])
            address = String(address[address.index(after: at)...])
        }
        if address.hasSuffix("/") { address.removeLast() }
        if let colon = address.lastIndex(of: ":"),
           address.hasPrefix("[") ? address.contains("]:") : address.filter({$0 == ":"}).count == 1 {
            let suffix = address[address.index(after: colon)...]
            if suffix.allSatisfy({ $0.isASCII && $0.isNumber }) {
                port = String(suffix)
                address = String(address[..<colon])
            }
        }
        if address.hasPrefix("[") && address.hasSuffix("]") {
            address = String(address.dropFirst().dropLast())
        }
        host = address
    }
}

enum HostVault {
    private static var query: [String: Any] {
        [kSecClass as String: kSecClassGenericPassword,
         kSecAttrService as String: "org.ropensource.rift",
         kSecAttrAccount as String: "ssh-hosts-v1"]
    }
    static func load() throws -> [Host] {
        var request = query
        request[kSecReturnData as String] = true
        var item: CFTypeRef?
        let status = SecItemCopyMatching(request as CFDictionary, &item)
        if status == errSecItemNotFound { return [] }
        guard status == errSecSuccess, let data = item as? Data else {
            throw NSError(domain: NSOSStatusErrorDomain, code: Int(status))
        }
        return try JSONDecoder().decode([Host].self, from: data)
    }
    static func save(_ hosts: [Host]) throws {
        var values = [kSecValueData as String: try JSONEncoder().encode(hosts)] as [String: Any]
        values[kSecAttrAccessible as String] = kSecAttrAccessibleWhenUnlockedThisDeviceOnly
        var status = SecItemUpdate(query as CFDictionary, values as CFDictionary)
        if status == errSecItemNotFound {
            status = SecItemAdd(query.merging(values) { _, new in new } as CFDictionary, nil)
        }
        guard status == errSecSuccess else {
            throw NSError(domain: NSOSStatusErrorDomain, code: Int(status))
        }
    }
}

@MainActor
final class SessionModel: ObservableObject {
    @Published var hosts: [Host] = []
    @Published var draft = Host()
    @Published var editing = false
    @Published var frame: TerminalFrame?
    @Published var current: Host?
    @Published var error = ""
    @Published var ctrl = false
    @Published var session: MobileTerminal?
    private var reader: Task<Void, Never>?
    private var canStore = true
    var syncReady: Bool { canStore }
    private(set) var saveSerial = 0
    private var recorded = false

    init() {
        do { hosts = try HostVault.load() }
        catch {
            self.error = "无法解锁已保存的连接，本次仅临时连接"
            canStore = false
            draft.remember = false
        }
        editing = hosts.isEmpty
    }

    private func persist(_ list: [Host]) {
        guard canStore else { return }
        do {
            try HostVault.save(list)
            hosts = list
            saveSerial += 1
        } catch { self.error = "设备钥匙串不可用，连接未保存" }
    }
    #if RIFT_ONLINE
    func importAddresses(before: [Host], _ addresses: [Address]) throws -> Int {
        guard canStore && hosts == before else { throw CocoaError(.fileWriteNoPermission) }
        var next = before
        var changed = 0
        for addr in addresses {
            guard !addr.user.isEmpty, !addr.host.isEmpty else { throw CocoaError(.fileReadCorruptFile) }
            let i = next.firstIndex {
                $0.host.lowercased() == addr.host.lowercased() && $0.user == addr.user && UInt16($0.port) == addr.port
            }
            var host = i.map { next[$0] } ?? Host(host: addr.host, user: addr.user,
                                                   port: String(addr.port), label: addr.label)
            if let login = addr.login {
                let password = login.password()
                if !password.isEmpty { host.password = password }
                let file = login.privateKey()
                if !file.isEmpty {
                    let passphrase = login.passphrase()
                    if !passphrase.isEmpty ||
                        host.privateKey.trimmingCharacters(in: .whitespacesAndNewlines) != file.trimmingCharacters(in: .whitespacesAndNewlines) {
                        host.passphrase = passphrase
                    }
                    host.privateKey = file
                    host.certificate = login.certificate()
                }
            }
            if let i {
                guard next[i] != host else { continue }
                next[i] = host
            } else {
                next.append(host)
            }
            changed += 1
        }
        if changed > 0 {
            try HostVault.save(next)
            hosts = next
            if draft == Host() { editing = false }
        }
        return changed
    }
    #endif
    func remove(_ host: Host) {
        persist(hosts.filter { $0.id != host.id })
        if hosts.isEmpty { draft = Host(); editing = true }
    }

    func connect(_ input: Host) {
        var host = input
        host.setAddress(host.host)
        host.user = host.user.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !host.user.isEmpty, !host.host.isEmpty,
              host.host.filter({ $0 == ":" }).count != 1,
              let port = UInt16(host.port), port > 0 else {
            error = "请检查主机地址、用户名和端口"
            return
        }
        host.port = String(port)
        disconnect()
        error = ""
        do {
            let root = try FileManager.default.url(for: .applicationSupportDirectory, in: .userDomainMask,
                appropriateFor: nil, create: true)
            let target = SshTarget(host: host.host, port: port, user: host.user, password: host.password,
                                   privateKey: host.privateKey, passphrase: host.passphrase, certificate: host.certificate ?? "")
            let live = try MobileTerminal(target: target, privateDirectory: root.path, cols: 48, rows: 24)
            session = live
            current = host
            draft = Host()
            recorded = false
            reader = Task.detached(priority: .userInitiated) { [weak self] in
                var last: UInt64 = 0
                while !Task.isCancelled {
                    guard let next = live.nextFrame(after: last, waitMs: 1200) else { continue }
                    guard !Task.isCancelled else { break }
                    last = next.revision
                    await self?.update(next, from: live)
                    if next.phase == .disconnected { break }
                    try? await Task.sleep(nanoseconds: 16_000_000)
                }
            }
        } catch {
            draft = host
            editing = true
            self.error = "无法初始化 SSH，请检查连接参数"
        }
    }
    private func update(_ next: TerminalFrame, from source: MobileTerminal) {
        guard session === source else { return }
        frame = next
        if next.phase == .connected && !recorded, let host = current {
            recorded = true
            if host.remember { persist([host] + hosts.filter { $0.id != host.id }) }
        }
    }
    func answer(_ answer: String) {
        guard let screen = frame,
              session?.answer(id: screen.promptId, confirmHost: screen.phase == .confirmHost, text: answer) == true else { return }
        if screen.phase == .password { current?.password = answer }
        if screen.phase == .keyPassphrase { current?.passphrase = answer }
    }
    func submit(_ text: String) {
        var content = text
        if ctrl, text.count == 1, let ascii = text.uppercased().first?.asciiValue, (64...95).contains(ascii) {
            content = String(UnicodeScalar(ascii - 64))
        }
        ctrl = false
        send { try $0.write(text: content) }
    }
    func send(_ block: (MobileTerminal) throws -> Void) {
        guard let live = session, frame?.phase == .connected else { return }
        do { try block(live) }
        catch { self.error = "输入没有发送，请检查连接或缩短输入" }
    }
    func disconnect() {
        reader?.cancel()
        reader = nil
        session?.disconnect()
        if let host = current, frame?.phase == .disconnected, hosts.isEmpty { draft = host }
        session = nil
        frame = nil
        current = nil
        ctrl = false
        editing = hosts.isEmpty
    }
    deinit { reader?.cancel() }
}
