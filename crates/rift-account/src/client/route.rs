//! One short-lived Route connection per action. Each reconnect rechecks the
//! application grant, personal space and pinned service before sending data.
use super::*;
use reign_client::route::{self, CallLimits, Codec, Mode, Open, Protection};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

pub(super) struct Connection(pub route::Connection);
impl Drop for Connection {
    fn drop(&mut self) {
        self.0.close();
    }
}

fn failure(code: route::Code) -> anyhow::Error {
    use route::Code::*;
    anyhow::Error::new(code).context(match code {
        Conflict => "云端状态已变化，请刷新后重新确认",
        Revoked | Unauthenticated => "Reign 授权已失效，请重新登录",
        Forbidden => "没有权限或设备配对已失效，请检查授权和配对",
        TooLarge => "同步内容超出服务限制",
        NotFound | Unavailable => "请在 Reign 服务中心启用 Rift 连接库同步",
        Busy => "同步服务忙，请稍后重试",
        _ => "Reign 通信中断，结果未确认，请先刷新状态",
    })
}
pub(super) fn forbidden(error: &anyhow::Error) -> bool {
    error.downcast_ref::<route::Code>() == Some(&route::Code::Forbidden)
}
pub(super) async fn connect(client: &ReignClient, tokens: &Tokens) -> Result<Connection> {
    let c = tokio::time::timeout(Duration::from_secs(35), client.connect(tokens))
        .await
        .map_err(|_| anyhow!("连接 Reign 超时"))?
        .map_err(|_| anyhow!("连接 Reign 失败，请检查本机入口与授权"))?;
    Ok(Connection(c))
}

impl Connection {
    async fn core<T: DeserializeOwned>(&self, op: &str, body: Value) -> Result<T> {
        let o = Open::new(
            "core",
            1,
            op,
            Mode::Unary,
            Codec::Json,
            Protection::Transport,
            8000,
        );
        let data = self.0.unary(o, body.to_string()).await.map_err(failure)?;
        serde_json::from_slice(&data).map_err(|_| anyhow!("Reign 返回的账号信息无效"))
    }

    pub(super) async fn discover(&self, issuer: &str) -> Result<(String, String, Space)> {
        let profile: reign_client::Profile = self.core("identity.get", json!({})).await?;
        ensure!(
            profile.issuer == issuer && !profile.sub.is_empty(),
            "Reign 账号来源与登录入口不一致"
        );
        let services: Value = self.core("services.list", json!({})).await?;
        ensure!(
            services["services"]
                .as_array()
                .is_some_and(|list| list.iter().any(|s| s["service_id"] == SERVICE
                    && s["api_major"] == API
                    && s["status"] == "ready"
                    && s["operations"].as_array().is_some_and(|ops| OPERATIONS
                        .iter()
                        .all(|(op, _)| ops.iter().any(|v| v == *op))))),
            "请在 Reign 服务中心安装 Rift，并授权连接库同步"
        );
        let spaces: Value = self
            .core("spaces.list", json!({"service_id":SERVICE}))
            .await?;
        let space = spaces["spaces"]
            .as_array()
            .filter(|s| s.len() == 1)
            .and_then(|s| s[0]["space_id"].as_str())
            .filter(|id| !id.is_empty())
            .ok_or_else(|| anyhow!("未找到唯一的 Rift 个人空间"))?;
        let name = if profile.display_name.is_empty() {
            profile.username
        } else {
            profile.display_name
        };
        let name = name.chars().filter(|c| !c.is_control()).take(64).collect();
        let ns = namespace(issuer, &profile.sub, space);
        let server: Space = self.transport("space.describe", json!({})).await?;
        ensure!(server.server != [0; 32], "同步服务身份无效");
        Ok((name, ns, server))
    }

    pub(super) async fn transport<T: DeserializeOwned>(
        &self,
        op: &str,
        body: impl Serialize,
    ) -> Result<T> {
        let o = Open::new(
            SERVICE,
            API,
            op,
            Mode::Unary,
            Codec::Json,
            Protection::Transport,
            15000,
        );
        let bytes = self
            .0
            .unary(o, serde_json::to_vec(&body)?)
            .await
            .map_err(failure)?;
        serde_json::from_slice(&bytes).map_err(|_| anyhow!("同步服务响应无效"))
    }

    pub(super) async fn bind(&self, account: &Account, id: &Identity) -> Result<Channel> {
        self.handshake(account, id).await.map_err(|e| {
            if forbidden(&e) {
                e.context(DeviceRejected)
            } else {
                e
            }
        })
    }

    async fn handshake(&self, account: &Account, id: &Identity) -> Result<Channel> {
        let prologue = prologue(&account.namespace, account.client_id, self.0.session_id());
        let mut noise = id.initiator(&account.server, &prologue)?;
        let mut stream = self
            .0
            .open_ciphertext(
                Open::new(
                    SERVICE,
                    API,
                    "identity.bind",
                    Mode::Bidi,
                    Codec::Bytes,
                    Protection::EndToEnd,
                    30000,
                ),
                CallLimits {
                    message_max: 1024,
                    ..Default::default()
                },
            )
            .await
            .map_err(failure)?;
        stream
            .send(write_hello(&mut noise)?)
            .await
            .map_err(failure)?;
        read_hello(
            &mut noise,
            &stream
                .recv()
                .await
                .map_err(failure)?
                .context("无法确认同步服务身份")?,
        )?;
        let mut channel = Channel::new(noise)?;
        stream
            .send(channel.seal("identity.bind", None, ())?)
            .await
            .map_err(failure)?;
        stream.finish().map_err(failure)?;
        let ack = stream
            .recv()
            .await
            .map_err(failure)?
            .context("未收到设备绑定确认")?;
        channel.open::<()>("identity.bind", None, &ack)?;
        ensure!(
            stream.recv().await.map_err(failure)?.is_none(),
            "设备绑定响应异常"
        );
        Ok(channel)
    }

    pub(super) async fn call(&self, channel: &mut Channel, request: Request) -> Result<Reply> {
        let op = request.operation();
        let key = (op == "library.put").then(|| uuid::Uuid::new_v4().to_string());
        let mut open = Open::new(
            SERVICE,
            API,
            op,
            Mode::Unary,
            Codec::Bytes,
            Protection::EndToEnd,
            30000,
        );
        open.idempotency_key = key.clone();
        let bytes = channel.seal(op, key.as_deref(), request)?;
        let mut stream = self
            .0
            .open_ciphertext(
                open,
                CallLimits {
                    message_max: MAX_WIRE as u32,
                    ..Default::default()
                },
            )
            .await
            .map_err(failure)?;
        stream.send(bytes).await.map_err(failure)?;
        stream.finish().map_err(failure)?;
        let response = stream
            .recv()
            .await
            .map_err(failure)?
            .context("服务未确认请求，请先刷新")?;
        ensure!(
            stream.recv().await.map_err(failure)?.is_none(),
            "同步响应异常"
        );
        channel.open(op, key.as_deref(), &response)
    }
}
