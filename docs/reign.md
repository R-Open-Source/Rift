# Rift 与 Reign

从 Rift 0.3.0 开始，Online 使用 [Reign 统一接入规范 v3](https://github.com/R-Open-Source/Reign/blob/v0.5.0-pre.1/docs/integration.md) 和 [Route 原生登录](https://github.com/R-Open-Source/Reign/blob/v0.5.0-pre.1/docs/native-login.md)。桌面、Android 和 iOS 共用同一套登录与同步逻辑。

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

1. 桌面打开「连接中心 → 账号与同步」。手机点主机页的账号图标。填写自己的 Reign 地址，如 `route://192.168.1.50:8788`、`route://home.example` 或 `route://[fd00::50]:8788`。省略端口时使用 8788。地址中不填密码、用户、路径或查询参数。
2. 首次连接仅探测公开证书。在可信渠道向管理员索取 64 位 SHA-256 指纹并填写。核对失败立即停止，核对前不显示密码输入框。已核对的服务器信任信息保存在系统保护的存储中。更换证书根时，点击「重新核对指纹」，重新通过独立渠道确认。
3. 核对应用名和授权项，在 Rift 中输入账号、密码，点击「登录并授权」。可以取消或暂不登录。客户端不需要本机 Portal、浏览器或回调端口。密码只用于当前登录，不写入连接配置。保持登录所需的刷新凭据由系统凭据库保护。
4. 默认仅登录账号。需要同步时选择「同时授权连接库同步」，或者登录后点击「授权同步」并以同一账号确认。只登录时不会申请 Rift 业务权限。
5. 首台设备设置名称，选择「设为首台设备」。其他设备登录同一账号并授权同步后，在主设备复制一次性连接库配对码，通过安全渠道交给新设备。该码以 `rift2.` 开头，有效期 10 分钟。新邀请会替换旧邀请。每个个人空间最多 24 台设备。

## 同步范围

- 桌面点击「立即同步」并确认首次合并。同步远程连接、用户名、分组和标签。出现冲突或删除时先核对，再选择本机或云端。已打开的编辑表单不会被后台同步覆盖。
- 手机点「取回连接」只读取云端。点击「合并连接」需要确认，仅追加直连 SSH 的名称、主机、端口和用户名。已有连接和凭据保留，跳板机连接不会被降级为直连，手机删除也不会向桌面传播。
- 本地终端、命令、备注、私钥路径、密码、S3 访问密钥、令牌和终端输入输出都不会进入同步连接库。数据在设备上用独立组密钥加密。配对、登录和终端控制权限相互独立。
- 退出登录保留本机连接和同步设备身份。离线退出时会提示服务端撤销是否得到确认。主设备移除其他设备后，对方不能继续读写云端，已经下载的副本仍由对方持有。请保管好主设备和同步密钥，账号密码不能恢复遗失的设备密钥。

## 管理员部署

按 [Reign 部署手册](https://github.com/R-Open-Source/Reign/blob/v0.5.0-pre.1/docs/deployment.md) 准备 Reign v0.5.0-pre.1 和 PostgreSQL 17 或 18。Rift 只用受管数据库，无需对象存储。服务器证书、数据库地址、管理权限都由 Reign 持有。Rift 不需要独立容器、业务端口或额外的数据库配置。

1. 从可信来源核对 [Rift 发布公钥](../server/reign/publisher.pub)。在 Reign 的 `REIGN_PUBLISHERS` 中追加该公钥，保留其他软件的发布者。多把公钥用英文逗号分隔。
2. 在 [Rift 预发布页](https://github.com/R-Open-Source/Rift/releases) 下载与 **Reign 进程** CPU 匹配的 Linux amd64 或 arm64 签名服务包，在管理后台的服务中心导入。若使用签名目录，把 `catalog.rgi` 和两个原名服务包放在同一 HTTPS 目录，按 Reign 文档配置目录地址。GitHub Release 带重定向的下载链接适合手动导入。
3. 为客户端开放 Route 入口。首次核验需要 TCP 可达。登录终端所在局域网的示例地址是 `192.168.1.50:8788`。在管理员的可信终端运行下列命令，分发实际地址和指纹。

```sh
docker compose exec -T reign /reign route-info --address 192.168.1.50:8788
```

### 从 Reign v0.4 升级

**请先备份，并在独立副本验证恢复。** 旧 SQLite 服务包不能直接装到 Reign v3，旧浏览器授权也不会传给新地址。

1. 按 [Reign 的 SQLite 离线迁移步骤](https://github.com/R-Open-Source/Reign/blob/v0.5.0-pre.1/docs/recovery.md#从-sqlite-离线迁移) 把旧实例导出并导入空的 PostgreSQL 实例。保留原 issuer、服务 ID、账号身份、空间、信任根和发布者。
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

在线客户端及受管服务使用官方 Route Runtime v1.0.0-pre.2。分发时附带 [链接许可](../ROUTE-EXCEPTION)、[SDK 版本](route/UPSTREAM)、[运行库许可](route/BINARY-LICENSE) 和 [第三方声明](route/THIRD-PARTY-NOTICES)。
