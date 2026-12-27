use anyhow::{Context, Result, ensure};
use iroh::{EndpointId, SecretKey};
use rift_link::{
    Invite, ServerAddress,
    protocol::{INVITE_TTL, LEASE, MAX_CARD, MAX_DEVICES, MAX_DOCUMENT, Member, Reply, Request},
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use std::{
    collections::HashMap,
    path::Path,
    sync::Mutex,
    time::{Duration, Instant},
};

struct State {
    db: Connection,
    live: HashMap<EndpointId, (Instant, String)>,
}

/// The single-user service stores only public identifiers, sealed names and
/// the latest sealed connection library. No terminal bytes or live listings.
pub struct Database {
    inner: Mutex<State>,
    identity: SecretKey,
}

fn valid_blob(s: &str, max: usize) -> bool {
    (38..=max).contains(&s.len())
        && s.bytes()
            .all(|x| x.is_ascii_alphanumeric() || matches!(x, b'_' | b'-'))
}

fn enrolled(db: &Connection, id: EndpointId) -> rusqlite::Result<Option<bool>> {
    db.query_row(
        "SELECT owner FROM devices WHERE id=?1",
        [id.to_string()],
        |r| r.get(0),
    )
    .optional()
}

fn pending(db: &Connection, id: EndpointId) -> rusqlite::Result<Option<bool>> {
    db.query_row(
        "SELECT bootstrap FROM invites WHERE id=?1 AND expires>unixepoch()",
        [id.to_string()],
        |r| r.get(0),
    )
    .optional()
}

fn devices(db: &Connection) -> Result<Vec<Member>> {
    let mut stmt = db.prepare("SELECT id,label,owner FROM devices ORDER BY owner DESC,rowid")?;
    let mut rows = stmt.query([])?;
    let mut list = Vec::new();
    while let Some(row) = rows.next()? {
        list.push(Member {
            id: row.get::<_, String>(0)?.parse()?,
            label: row.get(1)?,
            owner: row.get(2)?,
            card: None,
        });
    }
    Ok(list)
}
fn revision(db: &Connection) -> rusqlite::Result<u64> {
    db.query_row("SELECT revision FROM document WHERE id=1", [], |row| {
        Ok(row.get::<_, i64>(0)? as u64)
    })
}

impl Database {
    pub fn open(dir: &Path) -> Result<Self> {
        let mut folder = std::fs::DirBuilder::new();
        folder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            folder.mode(0o700);
        }
        folder.create(dir).context("无法创建数据目录")?;
        let path = dir.join("rift.sqlite3");
        ensure!(!path.is_symlink(), "数据库不能是符号链接");
        let mut file = std::fs::OpenOptions::new();
        file.create(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            file.mode(0o600);
        }
        file.open(&path).context("无法创建数据库")?;
        let mut db = Connection::open(path)?;
        db.busy_timeout(Duration::from_secs(3))?;
        db.execute_batch("PRAGMA journal_mode=WAL;
         PRAGMA secure_delete=ON;
         CREATE TABLE IF NOT EXISTS identity(id INTEGER PRIMARY KEY CHECK(id=1), secret BLOB NOT NULL);
         CREATE TABLE IF NOT EXISTS devices(id TEXT PRIMARY KEY, label TEXT NOT NULL, owner INTEGER NOT NULL);
         CREATE UNIQUE INDEX IF NOT EXISTS one_owner ON devices(owner) WHERE owner=1;
         CREATE TABLE IF NOT EXISTS invites(id TEXT PRIMARY KEY, bootstrap INTEGER NOT NULL, expires INTEGER NOT NULL, capsule TEXT);
         CREATE TABLE IF NOT EXISTS document(id INTEGER PRIMARY KEY CHECK(id=1),revision INTEGER NOT NULL, envelope TEXT);
         INSERT OR IGNORE INTO document VALUES (1,0,NULL);")?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let secret = tx
            .query_row("SELECT secret FROM identity WHERE id=1", [], |r| {
                r.get::<_, [u8; 32]>(0)
            })
            .optional()?;
        let identity = if let Some(key) = secret {
            SecretKey::from_bytes(&key)
        } else {
            let key = SecretKey::generate();
            tx.execute("INSERT INTO identity VALUES(1,?1)", [key.to_bytes()])?;
            key
        };
        tx.execute("DELETE FROM invites WHERE expires<=unixepoch()", [])?;
        tx.commit()?;
        Ok(Self {
            inner: Mutex::new(State {
                db,
                live: HashMap::new(),
            }),
            identity,
        })
    }

    pub fn id(&self) -> EndpointId {
        self.identity.public()
    }
    pub(crate) fn secret(&self) -> SecretKey {
        self.identity.clone()
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, State>> {
        self.inner
            .lock()
            .map_err(|_| anyhow::anyhow!("存储暂不可用"))
    }

    pub fn bootstrap(&self, url: &str, discovery_port: Option<u16>) -> Result<Invite> {
        let address = ServerAddress {
            url: url.into(),
            id: self.id(),
            discovery_port,
        };
        address.validate()?;
        let invite = Invite::bootstrap(address);
        let mut state = self.lock()?;
        let tx = state
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        ensure!(
            devices(&tx)?.is_empty() && revision(&tx)? == 0,
            "已有配对设备，请在主设备上添加新设备"
        );
        tx.execute("DELETE FROM invites", [])?;
        tx.execute(
            "INSERT INTO invites VALUES(?1,1,unixepoch()+?2,NULL)",
            params![invite.id().to_string(), INVITE_TTL as i64],
        )?;
        tx.commit()?;
        Ok(invite)
    }

    pub fn devices(&self) -> Result<Vec<Member>> {
        devices(&self.lock()?.db)
    }
    pub fn admitted(&self, id: EndpointId) -> Result<bool> {
        if id == self.id() {
            return Ok(true);
        }
        let state = self.lock()?;
        Ok(enrolled(&state.db, id)?.is_some() || pending(&state.db, id)?.is_some())
    }

    pub fn revoke(&self, device: EndpointId) -> Result<bool> {
        let mut state = self.lock()?;
        let removed = state.db.execute(
            "DELETE FROM devices WHERE id=?1 AND owner=0",
            [device.to_string()],
        )? > 0;
        state.live.remove(&device);
        Ok(removed)
    }

    pub(crate) fn handle(&self, caller: EndpointId, request: Request) -> Result<Reply> {
        let mut state = self.lock()?;
        let State { db, live } = &mut *state;
        // Separate CLI processes may issue a new bootstrap while the server is
        // running. Redeeming a ticket and assigning the new ID must be atomic.
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut members = devices(&tx)?;
        let owner = enrolled(&tx, caller)?;
        if owner.is_none() && !matches!(&request, Request::Enroll { .. } | Request::Pairing) {
            return Ok(Reply::Denied);
        }
        let answer = match request {
            Request::Pairing => {
                let capsule: Option<Option<String>> = tx
                    .query_row(
                        "SELECT capsule FROM invites WHERE id=?1 AND expires>unixepoch()",
                        [caller.to_string()],
                        |r| r.get(0),
                    )
                    .optional()?;
                match capsule {
                    None => Reply::Denied,
                    Some(capsule) => Reply::Pairing { capsule },
                }
            }
            Request::Enroll {
                device,
                label,
                bootstrap,
            } => {
                let Some(is_owner) = pending(&tx, caller)? else {
                    return Ok(Reply::Denied);
                };
                if is_owner != bootstrap
                    || is_owner != members.is_empty()
                    || device == caller
                    || device == self.id()
                    || enrolled(&tx, device)?.is_some()
                    || pending(&tx, device)?.is_some()
                    || !valid_blob(&label, 512)
                {
                    return Ok(Reply::Invalid);
                }
                if members.len() >= MAX_DEVICES {
                    return Ok(Reply::Full);
                }
                tx.execute("DELETE FROM invites WHERE id=?1", [caller.to_string()])?;
                tx.execute(
                    "INSERT INTO devices VALUES(?1,?2,?3)",
                    params![device.to_string(), label, is_owner],
                )?;
                Reply::Enrolled { owner: is_owner }
            }
            Request::Presence { card } => {
                if !valid_blob(&card, MAX_CARD) {
                    return Ok(Reply::Invalid);
                }
                live.retain(|_, (t, _)| t.elapsed() < LEASE);
                live.insert(caller, (Instant::now(), card));
                for m in &mut members {
                    m.card = live.get(&m.id).map(|(_, s)| s.clone());
                }
                Reply::Directory {
                    members,
                    observed: None,
                    revision: revision(&tx)?,
                }
            }
            Request::Invite {
                invitation,
                capsule,
            } if owner == Some(true) => {
                if !valid_blob(&capsule, 512) {
                    return Ok(Reply::Invalid);
                }
                if invitation == self.id() || enrolled(&tx, invitation)?.is_some() {
                    return Ok(Reply::Invalid);
                }
                if members.len() >= MAX_DEVICES {
                    return Ok(Reply::Full);
                }
                // At most one unused pairing code. Replacing it invalidates the old one.
                tx.execute("DELETE FROM invites", [])?;
                tx.execute(
                    "INSERT INTO invites VALUES (?1,0,unixepoch()+?2,?3)",
                    params![invitation.to_string(), INVITE_TTL as i64, capsule],
                )?;
                Reply::Invited
            }
            Request::Revoke { device } if owner == Some(true) || device == caller => {
                let changed = tx.execute(
                    "DELETE FROM devices WHERE id=?1 AND owner=0",
                    [device.to_string()],
                )?;
                if changed == 0 {
                    return Ok(Reply::Denied);
                }
                live.remove(&device);
                Reply::Removed
            }
            Request::Get => tx.query_row(
                "SELECT revision,envelope FROM document WHERE id=1",
                [],
                |row| {
                    Ok(Reply::Document {
                        revision: row.get::<_, i64>(0)? as u64,
                        envelope: row.get(1)?,
                    })
                },
            )?,
            Request::Put { base, envelope } => {
                if !valid_blob(&envelope, MAX_DOCUMENT) || base >= i64::MAX as u64 {
                    return Ok(Reply::Invalid);
                }
                let changed=tx.execute("UPDATE document SET envelope=?1,revision=revision+1 WHERE id=1 AND revision=?2",
                    params![envelope,base as i64])?;
                if changed == 1 {
                    Reply::Saved { revision: base + 1 }
                } else {
                    Reply::Conflict
                }
            }
            _ => Reply::Denied,
        };
        tx.commit()?;
        Ok(answer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invitation_expires_is_single_use_and_grants_no_other_operations() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let db = Database::open(temp.path())?;
        let url = "http://127.0.0.1:8787";
        assert!(db.bootstrap("http://remote.example.org", None).is_err());
        let old = db.bootstrap(url, None)?.id();
        db.lock()?
            .db
            .execute("UPDATE invites SET expires=unixepoch()-1", [])?;
        assert!(!db.admitted(old)?);
        assert!(matches!(db.handle(old, Request::Pairing)?, Reply::Denied));
        let invite = db.bootstrap(url, None)?.id();
        assert!(matches!(db.handle(invite, Request::Get)?, Reply::Denied));
        let owner = SecretKey::generate().public();
        let enroll = || Request::Enroll {
            device: owner,
            label: "X".repeat(96),
            bootstrap: true,
        };
        assert!(matches!(
            db.handle(invite, enroll())?,
            Reply::Enrolled { owner: true }
        ));
        assert!(matches!(db.handle(invite, enroll())?, Reply::Denied));
        assert!(matches!(
            db.handle(invite, Request::Pairing)?,
            Reply::Denied
        ));
        let token = SecretKey::generate().public();
        let invite = |invitation| Request::Invite {
            invitation,
            capsule: "Y".repeat(132),
        };
        assert!(matches!(db.handle(owner, invite(token))?, Reply::Invited));
        let next = SecretKey::generate().public();
        assert!(matches!(db.handle(owner, invite(next))?, Reply::Invited));
        assert!(!db.admitted(token)?);
        assert!(db.admitted(next)?);
        assert!(matches!(
            db.handle(next, Request::Pairing)?,
            Reply::Pairing { capsule: Some(_) }
        ));
        assert!(matches!(
            db.handle(next, Request::Revoke { device: owner })?,
            Reply::Denied
        ));
        assert!(!db.revoke(owner)?);
        Ok(())
    }

    #[test]
    fn stale_or_oversized_upload_cannot_replace_the_newer_record() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let db = Database::open(temp.path())?;
        let code = db.bootstrap("http://127.0.0.1:8787", None)?;
        let device = SecretKey::generate().public();
        db.handle(
            code.id(),
            Request::Enroll {
                device,
                label: "L".repeat(96),
                bootstrap: true,
            },
        )?;
        let put = |base, envelope| db.handle(device, Request::Put { base, envelope });
        assert!(matches!(
            put(0, "A".repeat(100))?,
            Reply::Saved { revision: 1 }
        ));
        assert!(matches!(put(0, "B".repeat(100))?, Reply::Conflict));
        assert!(matches!(
            put(1, "C".repeat(MAX_DOCUMENT + 1))?,
            Reply::Invalid
        ));
        assert!(
            matches!(db.handle(device,Request::Get)?,Reply::Document{revision:1,envelope:Some(s)} if s=="A".repeat(100))
        );
        Ok(())
    }
}
