# Rift 与 Reign

从 Rift 0.3.0 开始，Online 使用 [Reign 统一接入规范 v3](https://github.com/R-Open-Source/Reign/blob/v0.5.1-pre.1/docs/integration.md) 和 [Route 原生登录](https://github.com/R-Open-Source/Reign/blob/v0.5.1-pre.1/docs/native-login.md)。桌面、Android 和 iOS 共用同一套登录与同步逻辑。

## 两个版本都可以免登录使用

| 功能 | Offline | Online |
| --- | --- | --- |
| 桌面本机终端、SSH、跳板机、SFTP、SMB、S3、端口转发 | 支持 | 支持 |
| Android 和 iOS 直连 SSH | 支持 | 支持 |
| 桌面手动检查 GitHub 更新 | 支持 | 支持 |
| 启动时自动检查更新 | 关闭 | 可选 |
| Reign 登录和个人空间 | 未编入 | 可选 |
| 连接库同步 | 未编入 | 默认关闭，单独授权后手动合并 |

桌面 Offline 的连接中心只有「连接」和「登录凭据」。Online 增加「账号与同步」。远程协助交给 [Remote](https://github.com/R-Open-Source/Remote)。两版 Rift 都不连接独立的 RiftServer、不共享终端，也不接受旧版 `rift1.` 码。原来的本地连接、登录凭据和历史配对信息保留在本机。更新应用不会关闭你另行部署的旧服务器。

## 登录

桌面打开「连接中心 → 账号与同步」，手机点主机页的账号图标。Rift 0.5.0 使用 Reign 公共 SDK `v0.5.1-pre.1`，可按管理员给的信息选择入口。

| 收到的内容 | 操作和核验 |
| --- | --- |
| 通用码或链接 | 粘贴完整链接，保留 `#sha256=` 后的指纹。手机也可以「扫码添加」或从图片识别。核对地址、根证书指纹和来源后点「信任并继续」 |
| 设备专属码或链接 | 在接收设备点「设备公钥 → 复制公钥」，只把这 43 位公钥交给管理员。用同一设备扫码或粘贴，核对入口 ID、配对指纹和来源后确认 |
| 裸地址与单独提供的指纹 | 例如 `route://home.example` 或 `route://[fd00::50]:8788`，默认端口 8788。只填写地址，首次探测后需输入从独立可信渠道获得的 64 位 SHA-256 指纹。根证书更换时通过「重新核对指纹」确认 |

扫码和粘贴都先在本机预览，确认前不连接目标。来源不明时请取消。服务器验证通过后才会显示密码框。链接损坏、指纹不匹配、错设备、专属码过期或版本回退时会停止，不会删除链接片段改为直连。

设备密钥由 SDK 在本机生成。私钥与最新配对文件、指纹及版本记录一起受本机系统凭据保护，Windows 在凭据管理器保存加密密钥，在本机保存加密后的设备记录。重启沿用原配对。退出登录会撤销账号授权，保留本机的服务器信任和设备身份。换设备后请使用新设备的公钥重新申请专属码。Route 设备私钥与 SSH 密钥、连接库同步密钥相互独立，不进入连接库。

### 账号和连接库分别授权

1. 核对应用名和授权项3. 核对应用名和授权项，在 Rift 中输入账号、密码，点击「登录并授权」。可以取消或暂不登录。客户端不需要本机 Portal、浏览器或回调端口。密码只用于当前登录，不写入连接配置。保持登录所需的刷新凭据由系统凭据库保护。
2. 默认仅登录账号。需要同步时选择「同时授权连接库同步」，或者登录后点击「授权同步」并以同一账号确认。只登录时不会申请 Rift 业务权限。
3. 首台设备设置名称，选择「设为首台设备」。其他设备登录同一账号并授权同步后，在主设备复制一次性连接库配对码，通过安全渠道交给新设备。该码以 `rift2.` 开头，有效期 10 分钟。新邀请会替换旧邀请。每个个人空间最多 24 台设备。

### 常见问题

- 使用专属码时，先在接收设备上生成公钥。管理员更换目标或轮换叶证书后，请为原设备重新签发。同一设备身份已绑定的入口 ID 或签发身份变化时，原配对不会被新链接静默覆盖。
- 在 Windows 终端执行 `docker compose` 时若出现 `no configuration file provided: not found`，请检查命令在哪台机器、哪个目录执行。在实际部署 Reign 的主机上进入含 `compose.yaml` 的目录。使用离线包时也可以从解压目录运行 `docker compose -f ./deploy/compose.yaml ps`，确认服务后再执行管理命令。首次初始化管理端的 `setup-code` 不能用作客户端连接码。

## 同步哪些内容

Rift 0.4.0 在连接库里加入了登录凭据。先将同一空间下的客户端都更新到 0.4.0 或更新版本。旧连接库可直接读取。第一次写入凭据后，0.3.0 会拒绝含有新字段的文档，避免把新凭据覆盖掉。已有 Reign v3 实例的管理员请先将宿主更新到 v0.5.1-pre.1 或支持本包的兼容版本，再导入 Rift 0.5.0 服务包。数据库结构和发布公钥保持不变。

1. 先在主设备核对「同步设备」。只把信任的设备加入个人空间。
2. 在保存了密码的设备上点「立即同步」。首次合并会提示同步范围。如果系统凭据库锁定，解锁后再试。
3. 在另一台已配对的桌面设备点「立即同步」，或在手机上点「取回连接」。首次连接仍须核对目标主机指纹。服务器要求的动态验证码需要单独填写。

| 内容 | 处理方式 |
| --- | --- |
| 远程连接、分组、标签、跳板机 | 桌面端合并。连接地址或账号改变时不会自动套用另一个目标的密码 |
| SSH 密码、SMB、旧 SFTP 登录信息 | 只同步已保存的凭据。跳板机使用各自保存的登录信息 |
| S3 访问密钥 ID、密钥、会话令牌 | 作为完整凭据一起加密，令牌的有效期由云服务决定 |
| 通用凭据 | 桌面端在「登录凭据」中恢复，独立于各连接的凭据副本 |
| SSH 私钥、配套公钥、用户证书和已保存的私钥口令 | 默认关闭，须手动勾选。仅限连接或通用凭据明确绑定的密钥 |
| 本地终端、执行命令、备注、私钥路径、SSH Agent、主机信任记录、终端输入输出、Reign 登录令牌 | 不进入连接库 |

### 私钥与设备授权

发送和接收私钥时，分别在两端勾选本次的 SSH 私钥选项。只同步已绑定的普通文件，不搜索默认密钥目录。桌面接收端会分配新的本机文件名，在应用密钥目录中保存加密副本，解锁密钥由本机系统凭据库保管。请保留原始密钥备份。手机把密钥写入本机加密主机记录。

**勾选私钥同步后，所有持有当前连接库密钥的已配对设备都可能取回私钥。** 关闭本次选项会跳过本机密钥导入和导出，保留云端已有副本。它不能撤回已发给其他设备的材料。若设备丢失，请及时移除设备并轮换目标服务器上的密码、访问密钥和 SSH 授权。

### 冲突、恢复和限制

- 桌面端使用上次确认的版本合并。双方修改了同一份凭据或一方删除了凭据时，先核对名称，再选「保留本机」或「使用云端」。仅改密码也会产生新版本。合并时如果连接、授权或凭据发生变化，请重新核对。
- 手机只处理直连 SSH。「取回连接」不上传。「合并连接」经确认后发布手机新增的直连 SSH 和已保存的凭据。遇到已保存的不同密码或密钥，需要选择一端。多个连接共用同一主机、端口和用户名时，手机会跳过这些重复项。手机不移除桌面的连接，也不会把跳板机连接当成直连。
- 连接库在客户端使用配对获得的组密钥和 AES-256-GCM 加密，认证数据绑定个人空间、服务身份和版本。PostgreSQL 的连接库字段只保存密文，服务校验封装和版本，设备解密时校验认证标签。本地同步索引用设备专属的 HMAC 比较凭据变更。加密后的整份文档上限为 2 MiB，超出时停止上传。
- 退出账号会保留本地连接、凭据和配对身份。离线退出时会提示服务端撤销是否得到确认。账号密码不能恢复遗失的设备密钥。

## 管理员部署

按 [Reign 部署手册](https://github.com/R-Open-Source/Reign/blob/v0.5.1-pre.1/docs/deployment.md) 准备 Reign v0.5.1-pre.1 和 PostgreSQL 17 或 18。Rift 只用受管数据库，无需对象存储。服务器证书、数据库地址、管理权限都由 Reign 持有。Rift 不需要独立容器、业务端口或额外的数据库配置。

1. 从可信来源核对 [Rift 发布公钥](../server/reign/publisher.pub)。在 Reign 的 `REIGN_PUBLISHERS` 中追加该公钥，保留其他软件的发布者。多把公钥用英文逗号分隔。
2. 在 [Rift 预发布页](https://github.com/R-Open-Source/Rift/releases) 下载与 **Reign 进程** CPU 匹配的 Linux amd64 或 arm64 签名服务包，在管理后台的服务中心导入。若使用签名目录，把 `catalog.rgi` 和两个原名服务包放在同一 HTTPS 目录，按 Reign 文档配置目录地址。GitHub Release 带重定向的下载链接适合手动导入。
3. 为客户端开放 Route 入口。首次核验需要 TCP 可达。登录终端所在局域网的示例地址是 `192.168.1.50:8788`。在 Reign「连接客户端」里选好公网或内网地址，再分享通用码或按接收设备公钥签发专属码。用命令行时，请在含 `compose.yaml` 的部署目录运行。离线部署包的该目录为 `deploy`。以下命令依次获取手动核对信息和完整通用链接。

```sh
docker compose exec -T reign /reign route-info --address 192.168.1.50:8788
docker compose exec -T reign /reign route-info --address 192.168.1.50:8788 --format link
```

### 从 Reign v0.4 升级

**请先备份，并在独立副本验证恢复。** 旧 SQLite 服务包不能直接装到 Reign v3，旧浏览器授权也不会传给新地址。

1. 按 [Reign 的 SQLite 离线迁移步骤](https://github.com/R-Open-Source/Reign/blob/v0.5.1-pre.1/docs/recovery.md#从-sqlite-离线迁移) 把旧实例导出并导入空的 PostgreSQL 实例。保留原 issuer、服务 ID、账号身份、空间、信任根和发布者。
2. 在新实例安装更高版本的 Rift v3 服务包。宿主在候选库提供旧表行。Rift 从 `data_version = 1` 导入到 2，在同一事务里恢复空间身份、加密文档、设备、邀请和幂等回执。遇到不支持的格式、未知表、缺失关联或剩余行会终止切换。
3. 在原设备重新核对服务器并登录，明确授权同步。只有个人空间和同步服务身份与旧记录一致，且设备仍被授权并能解密设备目录时，才会沿用原 Reign 设备身份。旧记录保留。独立 RiftServer 的数据不在此迁移范围内。
4. 先检查设备列表、版本和本地连接，再手动合并。恢复备份会撤销已有授权。客户端会阻止低版本连接库自动覆盖本机。

## 维护者验证

[服务清单](../server/reign/service.toml) 和 [客户端清单](../server/reign/clients.toml) 保留产品 ID、三个客户端 ID 和原发布者。登录仅请求 `profile` 和 `offline_access`。同步授权增加 `rift:connect`、`rift:sync`、`rift:manage`。主设备操作还要验证设备身份。服务使用宿主提供的个人空间和请求上下文，不接受客户端指定的授权范围或数据库位置。刷新令牌只使用一次。写入结果未知时先重新核对状态。

开发机需 Rust、Python、PostgreSQL 服务端和客户端工具。在普通用户环境下运行，令 `REIGN_SOURCE` 指向相同标签的 SDK 源码。下面的脚本使用独立的临时 PostgreSQL 实例、临时账号和测试发布者。管理后台用于安装和切换服务，原生登录测试会停掉管理 Portal。

```sh
export REIGN_SOURCE=../Reign
export PATH="$(pg_config --bindir):$PATH"
cargo build --locked --manifest-path "$REIGN_SOURCE/Cargo.toml" -p reign -p reign-portal -p reign-package --bins
"$REIGN_SOURCE/target/debug/reign-pack" check --dir server/reign
cargo build --locked -p rift-reign-server
cargo test --locked -p rift-desktop --features online --test credential_sync
python3 -B tools/test_reign_db.py
python3 -B tools/test_reign.py
RIFT_TEST_TCP=1 python3 -B tools/test_reign.py
RIFT_TEST_DESKTOP=1 python3 -B tools/test_reign.py
RIFT_TEST_MOBILE=1 python3 -B tools/test_reign.py
```

[服务构建任务](../.github/workflows/reign.yml) 验证两种 Linux 架构、数据迁移、权限、更新回退、备份恢复和客户端同步。CI 只提供未签名服务程序。发行时用支持清单 v3 的本机 [RiftReignSigner](../server/reign/examples/publish.rs) 签名，先核对其 `public` 输出。沿用已有钥匙串项目，禁止重新初始化或向 CI 提供私钥。

```sh
signer="$HOME/Library/Application Support/Rift/Signing/Reign/RiftReignSigner"
"$signer" public
"$signer" publish server/reign "$builds" "$output"
```

在线客户端及受管服务使用官方 Route Runtime v1.0.0-pre.3。分发时附带 [链接许可](../ROUTE-EXCEPTION)、[SDK 版本](route/UPSTREAM)、[运行库许可](route/BINARY-LICENSE) 和 [第三方声明](route/THIRD-PARTY-NOTICES)。
