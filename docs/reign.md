# Rift 与 Reign

**两个版本都能直接连接 SSH。** 只有 Online 带有「账号与同步」。登录、加入设备、同步连接库是三个单独的动作。关闭登录页、授权失败或 Reign 暂时不可用时，本地工作区仍可使用。

## 选择版本

| 功能 | Offline | Online |
| --- | --- | --- |
| 桌面本机终端、SSH、SFTP、SMB、S3、转发 | 支持 | 支持 |
| Android 和 iOS 上的独立 SSH | 支持 | 支持 |
| 桌面手动检查 GitHub 更新 | 支持 | 支持 |
| 启动时恢复已启用的账号、自动检查更新 | 关闭 | 支持 |
| Reign 登录及个人空间连接库 | 未编入 | 自选，默认未登录 |
| 桌面独立 RiftServer 共享终端 | 手动连接 | 可恢复已配对设备 |

Offline 的含义是没有 Reign SDK、账号入口和后台更新检查。用户主动发起的网络连接仍然可用。两版保持相同的应用标识和本机配置位置，覆盖安装会切换版本。若需撤销之前授予 Online 的权限，请先退出账号，或在 Reign 撤销。

## 自建服务

1. 按 [Reign 部署说明](https://github.com/R-Open-Source/Reign/blob/v0.4.0-pre.1/docs/deployment.md) 部署 Reign **v0.4.0-pre.1** 或兼容版本。已部署的实例可直接使用服务中心。
2. 从受信任的源核对 [Rift 发布公钥](../server/reign/publisher.pub)。在部署端的 `REIGN_PUBLISHERS` 里追加这一行公钥，多把公钥用英文逗号分隔。保留其他软件的公钥。配置变更按 Reign 部署说明重新载入。部署端只需要公钥。
3. 在 [Rift 预发布页](https://github.com/R-Open-Source/Rift/releases) 下载与 **Reign 服务器** CPU 匹配的 `rift-版本-linux-amd64.reign` 或 `rift-版本-linux-arm64.reign`。管理员在服务中心导入，核对服务 `rift`、权限、版本和三项客户端登记，批准后等待「运行中」。服务使用宿主管理的 SQLite 和内部 Route，部署端不需要额外容器、数据库地址或端口。
4. 按 Reign 文档为每台需要登录的设备准备它自己的入口。默认使用 `http://localhost:8780`。也可以在 Rift 登录页设置受信任的 HTTPS 入口，只填写源地址。回环地址指当前设备。Rift 不内置 Reign Portal，也不会读取或传递 Portal 的设备配置。没有本机入口时，手机要使用可访问、提供 OAuth 和 Route 发现信息的 HTTPS 入口。

如果使用签名发布目录，将 `catalog.rgi` 和两份原名服务包放在同一 HTTPS 目录，将 `REIGN_CATALOG_URL` 配为目录文件的完整 URL。Reign 禁止跟随跳转，GitHub Release 的跳转下载地址适合手动导入。目录有效期为签发后 90 天，过期后仍可手动导入已签名的服务包。

## 登录与同步

- 桌面打开「连接中心 → 账号与同步」，在浏览器授权，或用设备码登录。手机点主机页的账号图标，核对设备码。桌面浏览器使用 PKCE 和临时回环回调。Rift 不收集 Reign 密码。
- 每个个人空间的首台设备选择「设为首台设备」。其他设备登录同一账号，核对服务指纹，在主设备复制配对码并安全传递。配对码限一次、有效期 10 分钟。新邀请会替换旧邀请。每个空间最多 24 台设备。
- 桌面点「立即同步」并确认第一次合并。同步远程连接、登录用户名、分组和标签。本地终端、命令、备注、私钥路径、密码、S3 访问密钥、令牌和终端输入输出均留在本机。发生冲突或连接删除时，先核对后选择本机或云端。更改中的编辑表单不会被后台结果覆盖。
- 手机上「取回连接」只读云端。「合并连接」需确认，手机只追加直连 SSH 名称、主机、端口和用户名。按目标去重，已有主机及凭据保留。手机不会把桌面跳板连接改成直连，亦不会向桌面传播手机上的删除。
- 退出登录后保留本机连接和设备身份，便于同一账号重新登录。主设备可以移除其他设备。撤销后对方不能再从服务读取或写入，已经下载的本地副本仍由对方持有。请保管主设备和同步密钥，账号密码不能恢复遗失的设备密钥。
- 独立 [RiftServer](rift-server.md) 继续使用自己的 `rift1.` 配对码和中继。Reign 的 `rift2.` 码只用于连接库。切换前先暂停独立服务器的自动同步。两个服务的云端数据不会自动互导。切换账号或服务后请在合并前确认本机连接适合上传给新空间。

## 接入边界

[R Open Source 统一接入规范 v2](https://github.com/R-Open-Source/Reign/blob/v0.4.0-pre.1/docs/integration.md) 对应 [服务声明](../server/reign/service.toml) 和 [客户端声明](../server/reign/clients.toml)。Reign 验证账号、授权、空间和路由。Rift 校验设备密钥、角色、邀请、密文版本和写入条件。服务没有终端输入、输出或远程控制权限。

| 权限 | 操作 |
| --- | --- |
| `profile`、`offline_access` | 显示登录身份，按需刷新本机授权 |
| `rift:connect` | 服务发现、设备认证、加入或退出、目录刷新 |
| `rift:manage` | 首台设备登记、邀请和撤销，邀请与撤销另查主设备身份 |
| `rift:sync` | 读取连接库，按基础版本和幂等键提交更新 |

两个 Linux 服务程序为静态链接。SDK 初始化受管数据库，事务内完成版本迁移，启动失败由 Reign 保留可用版本。管理员可暂停连接库写入，仍可读取或撤销设备。业务审计按请求关联配对、移除、邀请和写入结果，不包含连接正文。若提交后未取得审计确认，客户端会提示刷新核对结果。

同步库在客户端用独立组密钥和 AES-256-GCM 加密，绑定账号空间、服务身份和版本。设备名同样密封。服务只保存密文、设备公钥、服务端身份、版本与回执。设备使用 Noise IK 验证配对身份及服务，绑定本次 Route 会话。传输层仍可见路由、调用时机和长度。恢复旧备份后服务会撤销旧授权，客户端拒绝使用低于已确认版本的库自动覆盖本机。

## 验证与签发

在装有 Rust 和 Python 3 的开发机上，令 `REIGN_SOURCE` 指向对应标签的干净源码。测试只在临时回环实例使用一次性测试发布者，结束后销毁。

```sh
export REIGN_SOURCE=../Reign
cargo build --locked --manifest-path "$REIGN_SOURCE/Cargo.toml" -p reign -p reign-portal -p reign-package --bins
"$REIGN_SOURCE/target/debug/reign-pack" check --dir server/reign
cargo build --locked -p rift-reign-server
python3 -B tools/test_reign.py
RIFT_TEST_TCP=1 python3 -B tools/test_reign.py
RIFT_TEST_DESKTOP=1 python3 -B tools/test_reign.py
RIFT_TEST_MOBILE=1 python3 -B tools/test_reign.py
```

[服务构建任务](../.github/workflows/reign.yml) 在原生 Linux amd64 和 arm64 上校验程序、安装、回滚、升级失败、读写控制、备份恢复、多设备和权限撤销。CI 仅提供未签名的服务程序。发布者核对同一提交和构建摘要后，在保管密钥的 Mac 使用已安装的 [RiftReignSigner](../server/reign/examples/publish.rs)。私钥使用独立的本机钥匙串项目，禁止提交、复制到其他设备或写入 GitHub Secrets。签名工具的 `public` 命令只打印公钥，日常发布不要执行初始化。

```sh
signer="$HOME/Library/Application Support/Rift/Signing/Reign/RiftReignSigner"
"$signer" public
# 输入目录含 linux-amd64/ 和 linux-arm64/，每个子目录里各一份 rift-reign-server
"$signer" publish server/reign "$builds" "$output"
```

在线客户端及受管服务使用官方 Route Runtime v1.0.0-pre.2。分发时同时提供 [链接许可](../ROUTE-EXCEPTION)、[对应 SDK 与二进制版本](route/UPSTREAM)、[运行库许可](route/BINARY-LICENSE) 和 [第三方声明](route/THIRD-PARTY-NOTICES)。
