//! Managed child. No listening port, OAuth password, or terminal access.
mod store;
use reign_service::{
    Audit, Bootstrap, CallContext, LogEvent, LogLevel, Outcome, ServiceDb,
    route::{
        self, Admission, Call, CiphertextHandler, Code, Codec, Host, Mode, Open, Protection,
        SessionInfo, Stream,
    },
};
use rift_account::wire::*;
use route::Result;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use store::Store;

#[derive(Hash, Eq, PartialEq)]
struct Session {
    space: String,
    client: String,
    grant: String,
    id: String,
    epoch: u64,
    generation: u64,
}
impl Session {
    fn from(ctx: CallContext<'_>) -> Self {
        Self {
            space: namespace(ctx.issuer, ctx.sub, ctx.space_id),
            client: ctx.client_id.into(),
            grant: ctx.grant_id.into(),
            id: ctx.session_id.into(),
            epoch: ctx.connection_epoch,
            generation: ctx.generation,
        }
    }
}
struct Binding {
    peer: Key,
    channel: Channel,
    expires: Instant,
}
#[derive(serde::Deserialize, Clone)]
#[serde(deny_unknown_fields)]
struct Config {
    read_only: bool,
}

#[derive(Clone)]
struct SyncHost {
    store: ServiceDb,
    audit: Audit,
    config: Config,
    bindings: Arc<Mutex<HashMap<Session, Binding>>>,
    jobs: Arc<tokio::sync::Semaphore>,
}

fn allowed(open: &Open, app: &str, client: &str, scope: &str) -> Result<()> {
    let op = open.operation.as_str();
    if app != SERVICE
        || open.service_id != SERVICE
        || open.api_major != API
        || !CLIENTS.contains(&client)
        || !OPERATIONS.contains(&(op, scope))
        || (op == "library.put") != open.idempotency_key.is_some()
    {
        return Err(Code::Forbidden);
    }
    let (mode, codec, protection) = match op {
        "space.describe" | "bootstrap.create" => (Mode::Unary, Codec::Json, Protection::Transport),
        "identity.bind" => (Mode::Bidi, Codec::Bytes, Protection::EndToEnd),
        _ => (Mode::Unary, Codec::Bytes, Protection::EndToEnd),
    };
    if open.mode != mode || open.codec != codec || open.protection != protection {
        return Err(Code::Forbidden);
    }
    Ok(())
}

#[route::async_trait]
impl Host for SyncHost {
    async fn authorize(&self, _: &SessionInfo, open: &Open) -> Result<Admission> {
        let ctx = CallContext::from_open(open)?;
        allowed(open, ctx.app_id, ctx.client_id, ctx.scope)?;
        let mut admission = Admission::new(ctx.request_id, open.budget_ms.min(30000));
        admission.limits.message_max = match open.operation.as_str() {
            "identity.bind" => 1024,
            "library.get" | "library.put" => MAX_WIRE as u32,
            "directory.refresh" => 65536,
            _ => 8192,
        };
        if open.protection == Protection::EndToEnd {
            admission.ciphertext = Some(Arc::new(self.clone()));
        }
        Ok(admission)
    }

    async fn dispatch(&self, call: Call, s: &mut Stream) -> Result<()> {
        if call.open.protection != Protection::Transport {
            return Err(Code::Forbidden);
        }
        let open = call.open.clone();
        let ctx = CallContext::from_open(&open)?;
        allowed(&open, ctx.app_id, ctx.client_id, ctx.scope)?;
        let start = Instant::now();
        let ns = namespace(ctx.issuer, ctx.sub, ctx.space_id);
        let Some(buf) = s.recv().await? else {
            return Err(Code::InvalidArgument);
        };
        if buf.len() > 8192 || s.recv().await?.is_some() {
            return Err(Code::InvalidArgument);
        }
        let body = self
            .blocking(move |db| {
                call.remaining_budget_ms()?;
                match call.open.operation.as_str() {
                    "space.describe" if buf.as_ref() == b"{}" => {
                        serde_json::to_vec(&db.space(&ns)?.0).map_err(|_| Code::Internal)
                    }
                    "bootstrap.create" => {
                        let req =
                            serde_json::from_slice(&buf).map_err(|_| Code::InvalidArgument)?;
                        db.bootstrap(&ns, req, || call.remaining_budget_ms().map(drop))?;
                        Ok(b"{}".to_vec())
                    }
                    _ => Err(Code::InvalidArgument),
                }
            })
            .await;
        if open.operation == "bootstrap.create" {
            self.record(ctx, &open.operation, "device.bootstrap", start, &body)
                .await?;
        }
        s.send(body?).await
    }
}
impl SyncHost {
    async fn blocking<T: Send + 'static>(
        &self,
        job: impl FnOnce(&mut Store<'_>) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let slot = self
            .jobs
            .clone()
            .try_acquire_owned()
            .map_err(|_| Code::Busy)?;
        self.store
            .run(move |db| {
                let _permit = slot;
                Ok(job(&mut Store(db)))
            })
            .await
            .map_err(|_| Code::Internal)?
    }

    async fn record<T>(
        &self,
        ctx: CallContext<'_>,
        op: &str,
        action: &str,
        start: Instant,
        result: &Result<T>,
    ) -> Result<()> {
        let outcome = match result {
            Ok(_) => Outcome::Success,
            Err(
                Code::Forbidden
                | Code::Conflict
                | Code::NotFound
                | Code::InvalidArgument
                | Code::TooLarge,
            ) => Outcome::Denied,
            Err(_) => Outcome::Failure,
        };
        let ack = self.audit.record(&ctx, action, outcome).await;
        let mut log = LogEvent::new(
            if ack.is_err() {
                LogLevel::Error
            } else {
                LogLevel::Info
            },
            "Rift 同步操作",
        )
        .request(&ctx, op)
        .elapsed(start.elapsed().as_millis() as u64);
        if ack.is_err() {
            log = log.error_code(Code::OutcomeUnknown.as_str());
        } else if let Err(code) = result {
            log = log.error_code(code.as_str());
        }
        let _ = log.emit();
        if ack.is_err() && result.is_ok() {
            return Err(Code::OutcomeUnknown);
        }
        Ok(())
    }

    fn remember(&self, session: Session, binding: Binding) -> Result<()> {
        let mut all = self.bindings.lock().map_err(|_| Code::Internal)?;
        let now = Instant::now();
        all.retain(|_, v| v.expires > now);
        if all.len() >= 4096 {
            return Err(Code::Busy);
        }
        all.insert(session, binding);
        Ok(())
    }

    async fn bind(&self, session: Session, call: Call, s: &mut Stream) -> Result<()> {
        let hello = s.recv().await?.ok_or(Code::InvalidArgument)?;
        let ns = session.space.clone();
        let context = prologue(&ns, &session.client, &session.id);
        let (peer, answer, mut channel) = self
            .blocking(move |db| {
                let (_, id) = db.space(&ns)?;
                let mut state = id.responder(&context).map_err(|_| Code::Internal)?;
                read_hello(&mut state, &hello).map_err(|_| Code::Forbidden)?;
                let peer: Key = state
                    .get_remote_static()
                    .ok_or(Code::Forbidden)?
                    .try_into()
                    .map_err(|_| Code::Forbidden)?;
                if !db.can_bind(&ns, peer)? {
                    return Err(Code::Forbidden);
                }
                let answer = write_hello(&mut state).map_err(|_| Code::Internal)?;
                Ok((
                    peer,
                    answer,
                    Channel::new(state).map_err(|_| Code::Internal)?,
                ))
            })
            .await?;
        s.send(answer).await?;
        let proof = s.recv().await?.ok_or(Code::InvalidArgument)?;
        channel
            .open::<()>("identity.bind", None, &proof)
            .map_err(|_| Code::Forbidden)?;
        if s.recv().await?.is_some() {
            return Err(Code::InvalidArgument);
        }
        call.remaining_budget_ms()?;
        let ack = channel
            .seal("identity.bind", None, ())
            .map_err(|_| Code::Internal)?;
        self.remember(
            session,
            Binding {
                peer,
                channel,
                expires: Instant::now() + Duration::from_secs(75),
            },
        )?;
        s.send(ack).await
    }
}

#[route::async_trait]
impl CiphertextHandler for SyncHost {
    async fn dispatch_ciphertext(&self, call: Call, s: &mut Stream) -> Result<()> {
        if call.open.protection != Protection::EndToEnd {
            return Err(Code::Forbidden);
        }
        let open = call.open.clone();
        let ctx = CallContext::from_open(&open)?;
        allowed(&open, ctx.app_id, ctx.client_id, ctx.scope)?;
        let session = Session::from(ctx);
        if call.open.operation == "identity.bind" {
            return self.bind(session, call, s).await;
        }
        let msg = s.recv().await?.ok_or(Code::InvalidArgument)?;
        if msg.len() > MAX_WIRE || s.recv().await?.is_some() {
            return Err(Code::TooLarge);
        }
        let mut binding = self
            .bindings
            .lock()
            .map_err(|_| Code::Internal)?
            .remove(&session)
            .filter(|b| b.expires > Instant::now())
            .ok_or(Code::Forbidden)?;
        let op = call.open.operation.clone();
        let key = call.open.idempotency_key.clone();
        let req: Request = binding
            .channel
            .open(&op, key.as_deref(), &msg)
            .map_err(|_| Code::Forbidden)?;
        if req.operation() != op {
            return Err(Code::Forbidden);
        }
        let who = binding.peer;
        let ns = session.space.clone();
        let start = Instant::now();
        let read_only = self.config.read_only;
        let reply = self
            .blocking(move |db| {
                if read_only && matches!(req, Request::Put { .. }) {
                    return Err(Code::Forbidden);
                }
                db.handle(&ns, who, req, call.open.idempotency_key.as_deref(), || {
                    call.remaining_budget_ms().map(drop)
                })
            })
            .await;
        let action = match op.as_str() {
            "devices.enroll" => Some("device.pair"),
            "devices.remove" => Some("device.revoke"),
            "devices.invite" => Some("device.invite"),
            "devices.leave" => Some("device.leave"),
            "library.put" => Some("library.write"),
            _ => None,
        };
        if let Some(action) = action {
            self.record(ctx, &op, action, start, &reply).await?;
        }
        let reply = reply?;
        let sealed = binding
            .channel
            .seal(&op, key.as_deref(), reply)
            .map_err(|_| Code::Internal)?;
        if !matches!(op.as_str(), "devices.enroll" | "devices.leave") {
            self.remember(session, binding)?;
        }
        s.send(sealed).await
    }
}

#[tokio::main(worker_threads = 2)]
async fn main() -> anyhow::Result<()> {
    if std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == "--version")
    {
        println!("Rift Sync {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    let b = Bootstrap::read()?;
    anyhow::ensure!(
        b.registration.service_id == SERVICE && b.registration.api_major == API,
        "Rift 服务协议或标识不匹配"
    );
    let config = b.config::<Config>()?;
    let store = b.database(&[store::schema_1]).await?;
    let audit = b.audit()?;
    b.serve(Arc::new(SyncHost {
        store,
        audit,
        config,
        bindings: Default::default(),
        jobs: Arc::new(tokio::sync::Semaphore::new(16)),
    }))
    .await
}
#[cfg(test)]
mod tests;
