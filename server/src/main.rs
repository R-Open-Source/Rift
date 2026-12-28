use anyhow::{Context, Result, ensure};
use rift_server::{Database, RiftServer};
use std::{
    env,
    io::{Read, Write},
    net::{SocketAddr, TcpStream},
    path::PathBuf,
    sync::Arc,
    time::Duration,
};

const HELP: &str = "RiftServer · 个人设备中继与云同步
  rift-server init <访问地址>   生成首台主设备的一次性配对码，10 分钟有效
  rift-server serve             启动服务（默认）
  rift-server devices           列出设备公钥，不显示云端内容
  rift-server revoke <设备公钥>  移除普通设备
  rift-server health            本机检查中继
环境变量 RIFT_SERVER_DATA、RIFT_SERVER_BIND、RIFT_SERVER_URL
公网 UDP 地址发现 RIFT_SERVER_UDP_PORT，默认同端口，设为 0 可关闭";

fn bind() -> Result<SocketAddr> {
    env::var("RIFT_SERVER_BIND")
        .unwrap_or_else(|_| "127.0.0.1:8787".into())
        .parse()
        .context("RIFT_SERVER_BIND 格式无效")
}

fn discovery_addr() -> Result<Option<SocketAddr>> {
    let mut addr = bind()?;
    if let Ok(port) = env::var("RIFT_SERVER_UDP_PORT") {
        addr.set_port(port.parse().context("RIFT_SERVER_UDP_PORT 格式无效")?);
    }
    Ok((addr.port() != 0).then_some(addr))
}

fn health() -> Result<()> {
    let mut addr = bind()?;
    if addr.ip().is_unspecified() {
        addr.set_ip(if addr.is_ipv4() {
            std::net::Ipv4Addr::LOCALHOST.into()
        } else {
            std::net::Ipv6Addr::LOCALHOST.into()
        });
    }
    let limit = Duration::from_secs(3);
    let mut sock = TcpStream::connect_timeout(&addr, limit)?;
    sock.set_read_timeout(Some(limit))?;
    sock.set_write_timeout(Some(limit))?;
    sock.write_all(b"GET /healthz HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")?;
    let mut status = [0u8; 12];
    sock.read_exact(&mut status)?;
    ensure!(&status[9..] == b"200", "中继健康检查失败");
    println!("RiftServer OK");
    Ok(())
}

async fn stop() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        if let Ok(mut term) = signal(SignalKind::terminate()) {
            tokio::select! {_=term.recv()=>{},_=tokio::signal::ctrl_c()=>{}}
            return;
        }
    }
    let _ = tokio::signal::ctrl_c().await;
}

#[tokio::main(worker_threads = 2)]
async fn main() -> Result<()> {
    let mut args = env::args().skip(1);
    let command = args.next().unwrap_or_else(|| "serve".to_owned());
    match command.as_str() {
        "--version" | "-V" => {
            println!("RiftServer {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        "help" | "--help" | "-h" => {
            println!("{HELP}");
            return Ok(());
        }
        "health" => return health(),
        "init" | "serve" | "devices" | "revoke" => {}
        _ => anyhow::bail!("{HELP}"),
    }
    let dir =
        env::var_os("RIFT_SERVER_DATA").map_or_else(|| PathBuf::from("rift-data"), PathBuf::from);
    let db = Arc::new(Database::open(&dir)?);
    match command.as_str() {
        "init" => {
            let url = args
                .next()
                .or_else(|| env::var("RIFT_SERVER_URL").ok())
                .context("请指定客户端可访问的 RiftServer 地址")?;
            let invite = db.bootstrap(&url, discovery_addr()?.map(|a| a.port()))?;
            eprintln!("首台设备专用，10 分钟内在「连接中心 → 远程设备」粘贴。请勿公开配对码。");
            println!("{}", invite.encode()?.as_str());
        }
        "devices" => {
            for m in db.devices()? {
                println!("{}\t{}", if m.owner { "主设备" } else { "设备" }, m.id);
            }
        }
        "revoke" => {
            let id = args.next().context("请指定设备公钥")?.parse()?;
            ensure!(db.revoke(id)?, "未找到设备，或它是主设备");
            println!("已移除设备 {id}");
        }
        _ => {
            // A supervisor may stop us as soon as the HTTP listener opens,
            // before the directory has connected to the internal relay.
            let shutdown = stop();
            tokio::pin!(shutdown);
            let app = tokio::select! {
                biased;
                _=&mut shutdown=>return Ok(()),
                server=RiftServer::start(db,bind()?,discovery_addr()?)=>server?
            };
            eprintln!("RiftServer 已就绪，监听 {}", app.address());
            app.run(shutdown).await?;
        }
    }
    Ok(())
}
