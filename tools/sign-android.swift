#!/usr/bin/env swift
// Run only on the release Mac. The APK build never receives signing secrets.
// The encrypting password lives in the local login keychain, not argv, a file
// or a CI environment variable. Initialization never overwrites a prior key.
import Foundation
import Security
import Darwin

enum SignerError: Error { case problem(String) }

let files = FileManager.default
let root = files.homeDirectoryForCurrentUser.appendingPathComponent("Library/Application Support/Rift/Signing/Android", isDirectory: true)
let identity = root.appendingPathComponent("Rift-Android.p12")
let service = "org.ropensource.rift.android.signing"
let alias = "Rift-Android"
let query: [String:Any] = [
    kSecClass as String: kSecClassGenericPassword,
    kSecAttrService as String: service,
    kSecAttrAccount as String: alias
]

func password() throws -> Data? {
    var search = query
    search[kSecReturnData as String] = true
    var item: CFTypeRef?
    let status = SecItemCopyMatching(search as CFDictionary, &item)
    if status == errSecItemNotFound { return nil }
    guard status == errSecSuccess, let pass = item as? Data, pass.count > 32 else {
        throw SignerError.problem("无法从登录钥匙串读取签名口令（\(status)）")
    }
    return pass
}

func invoke(_ url: URL, _ args: [String], _ pass: Data) throws {
    guard files.isExecutableFile(atPath: url.path) else { throw SignerError.problem("缺少 \(url.lastPathComponent)") }
    let pipe = Pipe()
    let tool = Process()
    tool.executableURL = url
    tool.arguments = args
    tool.standardInput = pipe
    tool.standardOutput = FileHandle.nullDevice
    tool.standardError = FileHandle.nullDevice
    // The password is sent only through this anonymous pipe.
    try tool.run()
    pipe.fileHandleForWriting.write(pass)
    pipe.fileHandleForWriting.closeFile()
    tool.waitUntilExit()
    guard tool.terminationStatus == 0 else {
        throw SignerError.problem("\(url.lastPathComponent) 失败（\(tool.terminationStatus)）")
    }
}

func initialize(java: URL) throws {
    guard !files.fileExists(atPath: identity.path), try password() == nil else {
        throw SignerError.problem("已有 Rift 签名记录，拒绝覆盖")
    }
    try files.createDirectory(at: root, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
    let attributes = try files.attributesOfItem(atPath: root.path)
    guard attributes[.type] as? FileAttributeType == .typeDirectory,
          (attributes[.ownerAccountID] as? NSNumber)?.uint32Value == getuid() else {
        throw SignerError.problem("签名目录所有者或类型无效")
    }
    try files.setAttributes([.posixPermissions: 0o700], ofItemAtPath: root.path)
    var bytes = [UInt8](repeating: 0, count: 48)
    guard SecRandomCopyBytes(kSecRandomDefault, bytes.count, &bytes) == errSecSuccess else {
        throw SignerError.problem("系统随机源不可用")
    }
    let secret = Data(bytes).base64EncodedData()
    var attributesToAdd = query
    attributesToAdd[kSecAttrLabel as String] = "Rift Android 发布签名"
    attributesToAdd[kSecValueData as String] = secret
    attributesToAdd[kSecAttrSynchronizable as String] = false
    let result = SecItemAdd(attributesToAdd as CFDictionary, nil)
    guard result == errSecSuccess else { throw SignerError.problem("无法写入登录钥匙串（\(result)）") }
    guard try password() == secret else { throw SignerError.problem("签名口令回读失败") }
    let temporary = root.appendingPathComponent(UUID().uuidString + ".p12")
    do {
        let nl = Data([10])
        try invoke(java.appendingPathComponent("bin/keytool"), [
            "-genkeypair", "-noprompt", "-alias", alias, "-storetype", "PKCS12",
            "-keystore", temporary.path, "-keyalg", "RSA", "-keysize", "3072",
            "-sigalg", "SHA256withRSA", "-validity", "10950",
            "-dname", "CN=Rift Android, O=R Open Source"
        ], secret + nl + secret + nl + nl)
        try files.setAttributes([.posixPermissions: 0o600], ofItemAtPath: temporary.path)
        try invoke(java.appendingPathComponent("bin/keytool"), [
            "-list", "-keystore", temporary.path, "-storetype", "PKCS12", "-alias", alias
        ], secret + nl)
        try files.moveItem(at: temporary, to: identity)
    } catch {
        // This run created the record. Never delete an existing identity if any file was created.
        if !files.fileExists(atPath: temporary.path) && !files.fileExists(atPath: identity.path) {
            SecItemDelete(query as CFDictionary)
        }
        throw error
    }
    print("已创建并验证本机 Rift Android 签名")
}

func main() throws {
    umask(0o077)
    let args = Array(CommandLine.arguments.dropFirst())
    if args == ["--init"], let home = ProcessInfo.processInfo.environment["JAVA_HOME"] {
        try initialize(java: URL(fileURLWithPath: home))
        return
    }
    guard args.count == 3, args[0] == "--sign",
          let sdk = ProcessInfo.processInfo.environment["ANDROID_HOME"] else {
        throw SignerError.problem("使用 --init 或 --sign <unsigned.apk> <signed.apk>，需配置 JDK 及 Android SDK")
    }
    let output = URL(fileURLWithPath: args[2]).standardizedFileURL
    guard files.fileExists(atPath: identity.path),
          !files.fileExists(atPath: output.path), let pass = try password() else {
        throw SignerError.problem("签名不可用或目标文件已存在")
    }
    let tools = URL(fileURLWithPath: sdk).appendingPathComponent("build-tools/35.0.0")
    try invoke(tools.appendingPathComponent("apksigner"), [
        "sign", "--ks", identity.path, "--ks-key-alias", alias, "--ks-type", "PKCS12",
        "--ks-pass", "stdin", "--v4-signing-enabled", "false",
        "--out", output.path, URL(fileURLWithPath: args[1]).standardizedFileURL.path
    ], pass + Data([10]))
    print("已签名 \(output.lastPathComponent)")
}

do {
    try main()
} catch SignerError.problem(let message) {
    FileHandle.standardError.write(Data((message + "\n").utf8))
    exit(1)
} catch {
    FileHandle.standardError.write(Data("签名失败，请检查本机签名目录和钥匙串\n".utf8))
    exit(1)
}
