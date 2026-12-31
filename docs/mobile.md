# Rift 移动端

安卓和 iOS 使用相同的 Rust SSH 客户端和 VT 终端。连接直接从手机发起，只需能访问目标 SSH 服务。手机无需安装命令行客户端，无需运行桌面版或 RiftServer。

## 可选的 Reign 账号

两种发行版本都可以从手机独立连接 SSH。Offline 不链接 Reign。Online 的主机页右上角有账号图标。点开后可以粘贴管理员给的完整 Route 链接，或选择「扫码添加」。相机只在扫码时使用。没有相机或未授予权限时，可以选择「从图片识别」。二维码在本机识别。Offline 版不请求相机权限。

- 通用码会显示目标地址和根证书 SHA-256 指纹。使用专属码前，在本机点「设备公钥 → 复制公钥」交给管理员。管理员为这台设备签发后，扫码确认入口 ID 和配对指纹。不要把本机私钥、账号密码或连接库配对码交给管理员。
- 核对信息与来源后点「信任并继续」。仍可只填 `route://主机:8788`，手动核对管理员从独立渠道提供的指纹。验证通过后再输入账号和密码。

同步授权默认关闭。授权后设为首台设备或加入现有加密连接库。配对时可以关闭「配对后自动同步」。旧版已配对的手机请在本机打开一次「自动同步」。

自动同步仅在前台运行，保存主机后会合并直连 SSH 地址和密码，空闲时约每分钟核对云端版本。关闭开关后仍可手动取回或合并。手机移除主机不会删除云端连接，自动同步不会把已知遭删除的云端主机或密码再次传回。私钥和口令仅支持手动选择。详见 [Reign 部署与权限](reign.md)。

从 0.4.0 起，「取回连接」会取回直连 SSH 配置和保存的密码，不上传手机记录。「合并连接」会在确认后将本机新增的直连 SSH 和保存的凭据端到端加密同步。SSH 私钥、用户证书和口令默认关闭，需要在两端分别勾选本次同步。请先核对已配对设备。密码或密钥冲突需要确认，重复目标会跳过。手机不上传删除操作，也不修改跳板机、SMB、S3 和通用凭据。首次登录仍需核对主机指纹。验证码、Reign 登录令牌和终端内容不会写入连接库。退出账号会保留本机记录。

## 连接与输入

1. 填入主机地址、端口与用户名。也可粘贴 `demo@host.example:2222`。登录密码和私钥按需提供，选择加密私钥后，连接时会另行询问私钥口令。
2. 首次连接时，将公钥指纹和从管理员处获得的指纹核对。只有指纹一致时才选择「信任并连接」。已知主机的密钥变化会中断登录。
3. 轻触终端调出键盘，滑动查看历史。快捷栏支持 Esc、Tab、方向键、粘贴和单次 Ctrl 组合。例如轻触 Ctrl 再输入 c 可发送中断。右上角菜单可复制当前屏幕、重新连接或断开。
4. 返回主机列表会断开当前会话。从已保存主机可以重连、编辑或删除连接。移动端首版只提供单会话 SSH 直连。桌面端的 SFTP、端口转发、跳板机和共享会话暂未在手机界面开放。后台网络连接可能被系统暂停。

## 本机存储

- 登录成功且打开「加密保存到本机」时才会保存。关闭后本次输入不写入已保存列表。删除原有记录请用主机菜单。用户名、密码、地址、名称和所选私钥一起保存，Android 用 Android Keystore 中的密钥进行 AES-GCM 加密，iOS 用本机钥匙串的 `WhenUnlockedThisDeviceOnly` 保护。验证问题和一次性验证码不写入连接记录。
- 设备在应用私有目录保存已核对的主机公钥，按主机和端口区分。取消保存登录资料不会取消指纹校验。手机不读取桌面 SSH 代理、配置文件或 SSH 私钥目录。
- 私钥选择器只读用户选中的 OpenSSH 或 PEM 文件，大小上限为 1 MiB。密钥不会作为程序参数传入。选择保存前请确认设备受锁屏保护。

## 开发与测试

工作区的版本号由根目录 `Cargo.toml` 决定。生成的 Kotlin、Swift 和平台库在 `apps/generated` 下，不加入 Git。变更 Rust 接口或版本后重新运行相应平台的构建命令。

### Android

在 Linux 或 macOS 上安装 JDK 17、Gradle 8.13、Android SDK 35、NDK 29.0.14206865 以及 Rust 稳定版。设置 `ANDROID_HOME`，如使用非默认 NDK 路径，设置 `ANDROID_NDK_HOME`。

```sh
rustup target add aarch64-linux-android
tools/mobile.sh android offline  # 或 online
gradle -p apps/android :app:testDebugUnitTest :app:assembleDebug
```

默认构建 ARM64。Intel 模拟器另安装 `x86_64-linux-android` 并把 `RIFT_ANDROID_TARGETS` 设为以空格分隔的目标列表。开发包位于 `apps/android/app/build/outputs/apk/debug/`，可安装到 Android 9 或更高版本的测试设备。

### Android 发布签名

公开安装包为 `Rift-<版本>-Online-android-arm64.apk` 和 `Rift-<版本>-Offline-android-arm64.apk`。发布证书的 SHA-256 指纹见 [release-cert.sha256](../apps/android/release-cert.sha256)。这与 APK 文件的 SHA-256 不同。Android 通过签名识别同一个应用，升级时要沿用同一份签名。

发布 Mac 使用本地的 `RiftAndroidSigner` 和登录钥匙串，CI 测试开发包并检查未签名发行包的对齐。私钥和口令均不上传。发布者先运行 `tools/mobile.sh android` 和 `gradle -p apps/android :app:testDebugUnitTest :app:assembleRelease`，再运行 `tools/package-android.sh offline` 或 `tools/package-android.sh online`。每一版都需先运行对应的 `tools/mobile.sh android offline` 或 `tools/mobile.sh android online` 并重新执行 Gradle。脚本会在签名前检查对齐，签名后验证 APK 和发布证书，把安装包写入 `target/release/updates`。首次生成签名的工具源码为 [sign-android.swift](../tools/sign-android.swift)，已有发行密钥时不可重新初始化。

### iOS

在有完整 Xcode 的 Apple Silicon Mac 上构建。最低系统版本为 iOS 17。

```sh
rustup target add aarch64-apple-ios aarch64-apple-ios-sim
tools/mobile.sh ios offline  # 或 online
open apps/ios/Rift.xcodeproj
```

只编译一种平台可使用 `tools/mobile.sh simulator` 或 `tools/mobile.sh device`。Intel Mac 上的模拟器目标为 `x86_64-apple-ios`。选择 Rift Scheme。模拟器无需开发者账号，真机安装需配置你自己的 Apple 开发团队和签名。未签名真机构建和模拟器包都不能直接安装到 iPhone。

### 回环测试

按 [README 的测试说明](../README.md#测试) 安装隔离服务依赖。运行 `cargo test --locked -p rift-mobile --test phone -- --ignored`，可检查指纹确认、拒绝已更换的主机密钥、密码与私钥登录、中文与颜色、窗口变化和输入输出。iOS UI 测试使用 `tools/mobile_fixture.py` 在本机回环地址提供固定应答，不会执行任意命令。请使用临时模拟器，不要连接实际服务器。
