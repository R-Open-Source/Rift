//! One registry per authenticated connection. A remote channel is accepted
//! only while an exact listener requested by this client is still registered.
use super::{Channel, Connection, Error, IO_TIMEOUT, Result};
use rift_core::{ForwardKind, ForwardRule};
use russh::client::ChannelOpenHandle;
use std::{
    collections::HashMap,
    net::{Ipv4Addr, Ipv6Addr},
    sync::{Arc, Mutex, Weak},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, copy_bidirectional},
    net::{TcpListener, TcpStream},
    sync::watch,
    task::JoinHandle,
    time::timeout,
};

#[derive(Clone)]
pub(super) struct Route {
    target: (String, u16),
    stopped: watch::Receiver<()>,
}
pub(super) type Remote = Arc<Mutex<HashMap<(String, u32), Route>>>;

struct Listener {
    rule: ForwardRule,
    _stop: watch::Sender<()>,
    task: Option<JoinHandle<()>>,
}

#[derive(Default)]
pub(super) struct Forwards {
    active: tokio::sync::Mutex<HashMap<u64, Listener>>,
    remote: Remote,
}
impl Forwards {
    pub(super) fn remote(&self) -> Remote {
        self.remote.clone()
    }
    pub(super) fn stop_all(&mut self) {
        self.active.get_mut().clear();
        self.remote.lock().unwrap().clear();
    }
}

type Target = (String, u16);

impl Connection {
    pub async fn change_forward(self: &Arc<Self>, rule: &ForwardRule, start: bool) -> Result<()> {
        rule.validate().map_err(|e| Error::Invalid(e.to_string()))?;
        let mut active = self.forwards.active.lock().await;
        let bind = (rule.bind_host.clone(), u32::from(rule.bind_port));
        let remote = rule.kind == ForwardKind::Remote;
        let server = &self.forwards.remote;
        if !start {
            if !active.get(&rule.id).is_some_and(|a| a.rule == *rule) {
                return Err(Error::Invalid("未找到当前会话的转发规则".into()));
            }
            if remote {
                timeout(
                    IO_TIMEOUT,
                    self.client.cancel_tcpip_forward(&bind.0, bind.1),
                )
                .await
                .map_err(|_| Error::Timeout)??;
                server.lock().unwrap().remove(&bind);
            }
            if let Some(mut listener) = active.remove(&rule.id) {
                let task = listener.task.take();
                drop(listener);
                if let Some(task) = task {
                    let _ = task.await;
                }
            }
            return Ok(());
        }
        if active.contains_key(&rule.id) || !self.is_open() {
            return Err(Error::Invalid("转发已启动或连接已关闭".into()));
        }
        let (stop, mut stopped) = watch::channel(());
        let target = (rule.target_host.clone(), rule.target_port);
        let task = if remote {
            if server.lock().unwrap().contains_key(&bind) {
                return Err(Error::Invalid("该远端地址已经在监听".into()));
            }
            timeout(IO_TIMEOUT, self.client.tcpip_forward(&bind.0, bind.1))
                .await
                .map_err(|_| Error::Timeout)??;
            server
                .lock()
                .unwrap()
                .insert(bind, Route { target, stopped });
            None
        } else {
            let listener = TcpListener::bind((rule.bind_host.as_str(), rule.bind_port)).await?;
            let target = (rule.kind == ForwardKind::Local).then_some(target);
            let ssh = Arc::downgrade(self);
            Some(tokio::spawn(async move {
                let mut jobs = tokio::task::JoinSet::new();
                loop {
                    tokio::select! {
                        _=stopped.changed()=>break,
                        Some(_)=jobs.join_next(),if !jobs.is_empty()=>{},
                        stream=listener.accept(),if jobs.len()<128=>{
                            let Ok((socket,_))=stream else { break; };
                            jobs.spawn(local(ssh.clone(),socket,target.clone()));
                        }
                    }
                }
            }))
        };
        active.insert(
            rule.id,
            Listener {
                rule: rule.clone(),
                _stop: stop,
                task,
            },
        );
        Ok(())
    }
}

pub(super) fn incoming(
    routes: &Remote,
    host: &str,
    port: u32,
    channel: Channel,
    reply: ChannelOpenHandle,
) {
    let Some(Route {
        target,
        mut stopped,
    }) = routes
        .lock()
        .unwrap()
        .get(&(host.to_owned(), port))
        .cloned()
    else {
        return; // dropping the reply rejects the channel
    };
    tokio::spawn(async move {
        tokio::select! {
            _ = stopped.changed()=>{},
            _ = async {
                let Ok(Ok(mut socket))=timeout(IO_TIMEOUT,TcpStream::connect(target)).await else {return};
                reply.accept().await;
                let _=copy_bidirectional(&mut socket,&mut channel.into_stream()).await;
            }=>{}
        }
    });
}

async fn local(ssh: Weak<Connection>, mut socket: TcpStream, fixed: Option<Target>) -> Result<()> {
    let source = socket.peer_addr()?;
    let (version, (host, port)) = if let Some(target) = fixed {
        (0, target)
    } else {
        timeout(IO_TIMEOUT, socks_connect(&mut socket))
            .await
            .map_err(|_| Error::Timeout)??
    };
    let channel = ssh
        .upgrade()
        .ok_or(Error::Closed)?
        .direct(&host, port, &source.ip().to_string(), source.port())
        .await;
    if version == 5 {
        socket
            .write_all(&[
                5,
                if channel.is_ok() { 0 } else { 5 },
                0,
                1,
                0,
                0,
                0,
                0,
                0,
                0,
            ])
            .await?;
    } else if version == 4 {
        socket
            .write_all(&[0, if channel.is_ok() { 90 } else { 91 }, 0, 0, 0, 0, 0, 0])
            .await?;
    }
    copy_bidirectional(&mut socket, &mut channel?.into_stream()).await?;
    Ok(())
}

async fn cstring(stream: &mut TcpStream) -> Result<Vec<u8>> {
    let mut bytes = vec![];
    for _ in 0..256 {
        let b = stream.read_u8().await?;
        if b == 0 {
            return Ok(bytes);
        }
        bytes.push(b);
    }
    Err(Error::Invalid("SOCKS 请求过长".into()))
}

/// Like -D, only CONNECT is implemented. Domain names travel to the server
/// unmodified so private names resolve in the remote network.
async fn socks_connect(stream: &mut TcpStream) -> Result<(u8, Target)> {
    let invalid = || Error::Invalid("无效的 SOCKS 连接请求".into());
    let version = stream.read_u8().await?;
    let (host, port) = match version {
        5 => {
            let mut methods = vec![0; stream.read_u8().await? as usize];
            stream.read_exact(&mut methods).await?;
            if !methods.contains(&0) {
                stream.write_all(&[5, 255]).await?;
                return Err(invalid());
            }
            stream.write_all(&[5, 0]).await?;
            let mut header = [0; 4];
            stream.read_exact(&mut header).await?;
            if header[..3] != [5, 1, 0] {
                return Err(invalid());
            }
            let host = match header[3] {
                1 => Ipv4Addr::from(stream.read_u32().await?).to_string(),
                4 => Ipv6Addr::from(stream.read_u128().await?).to_string(),
                3 => {
                    let mut b = vec![0; stream.read_u8().await? as usize];
                    stream.read_exact(&mut b).await?;
                    String::from_utf8(b).map_err(|_| invalid())?
                }
                _ => return Err(invalid()),
            };
            (host, stream.read_u16().await?)
        }
        4 => {
            if stream.read_u8().await? != 1 {
                return Err(invalid());
            }
            let port = stream.read_u16().await?;
            let addr = stream.read_u32().await?;
            cstring(stream).await?;
            let name = if (1..256).contains(&addr) {
                String::from_utf8(cstring(stream).await?).map_err(|_| invalid())?
            } else {
                Ipv4Addr::from(addr).to_string()
            };
            (name, port)
        }
        _ => return Err(invalid()),
    };
    if port == 0 || host.is_empty() || host.contains(char::is_control) {
        return Err(invalid());
    }
    Ok((version, (host, port)))
}
