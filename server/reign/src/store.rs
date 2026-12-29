//! Reign is the only source of a tenant id. Neither a request body nor a
//! display name can select the space. The service never has a library key.
use reign_service::route::{Code, Result};
use reign_service::rusqlite::{self, Connection, OptionalExtension, Transaction, params};
use rift_account::wire::*;
use sha2::{Digest, Sha256};
use std::time::{SystemTime, UNIX_EPOCH};
use zeroize::Zeroizing;

pub struct Store<'a>(pub &'a mut Connection);

pub fn schema_1(tx: &Transaction<'_>) -> anyhow::Result<()> {
    tx.execute_batch(include_str!("schema.sql"))?;
    Ok(())
}
fn internal<T>(_: T) -> Code {
    Code::Internal
}
fn opaque(s: &str, max: usize) -> bool {
    (38..=max).contains(&s.len())
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-_".contains(&c))
}

fn now() -> Result<i64> {
    Ok(SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(internal)?
        .as_secs() as i64)
}

impl Store<'_> {
    pub fn space(&self, ns: &str) -> Result<(Space, Identity)> {
        let db = &self.0;
        let maybe: Option<Vec<u8>> = db
            .query_row("SELECT identity FROM spaces WHERE ns=?", [ns], |row| {
                row.get(0)
            })
            .optional()
            .map_err(internal)?;
        let identity = if let Some(bytes) = maybe {
            serde_json::from_slice::<Identity>(&Zeroizing::new(bytes)).map_err(internal)?
        } else {
            let key = Identity::generate().map_err(internal)?;
            let stored = Zeroizing::new(serde_json::to_vec(&key).map_err(internal)?);
            db.execute(
                "INSERT INTO spaces(ns,identity) VALUES(?,?)",
                params![ns, &*stored],
            )
            .map_err(internal)?;
            key
        };
        let initialized = db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM devices WHERE ns=?)",
                [ns],
                |row| row.get(0),
            )
            .map_err(internal)?;
        Ok((
            Space {
                server: identity.public,
                initialized,
            },
            identity,
        ))
    }
    pub fn bootstrap(
        &mut self,
        ns: &str,
        first: BootstrapRequest,
        check: impl Fn() -> Result<()>,
    ) -> Result<()> {
        let (state, _) = self.space(ns)?;
        if state.initialized || state.server != first.server || first.temporary == [0; 32] {
            return Err(Code::Conflict);
        }
        let db = self.0.transaction().map_err(internal)?;
        let time = now()?;
        db.execute(
            "DELETE FROM invitations WHERE ns=? AND expires<=?",
            params![ns, time],
        )
        .map_err(internal)?;
        if db.execute("INSERT OR IGNORE INTO invitations(ns,temporary,expires) SELECT ?1,?2,?3 WHERE (SELECT revision FROM spaces WHERE ns=?1)=0",
        params![ns,first.temporary,time+60]).map_err(internal)?!=1{return Err(Code::Conflict);}
        check()?;
        db.commit().map_err(internal)
    }

    pub fn can_bind(&self, ns: &str, key: Key) -> Result<bool> {
        self.0
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM devices WHERE ns=?1 AND public=?2)
      OR EXISTS(SELECT 1 FROM invitations WHERE ns=?1 AND temporary=?2 AND expires>?3)",
                params![ns, key, now()?],
                |r| r.get(0),
            )
            .map_err(internal)
    }

    pub fn handle(
        &mut self,
        ns: &str,
        who: Key,
        request: Request,
        key: Option<&str>,
        check: impl Fn() -> Result<()>,
    ) -> Result<Reply> {
        check()?;
        let db = self.0.transaction().map_err(internal)?;
        let time = now()?;
        let role: Option<bool> = db
            .query_row(
                "SELECT owner FROM devices WHERE ns=? AND public=?",
                params![ns, who],
                |r| r.get(0),
            )
            .optional()
            .map_err(internal)?;
        let revision: i64 = db
            .query_row("SELECT revision FROM spaces WHERE ns=?", [ns], |r| r.get(0))
            .map_err(internal)?;
        let revision = u64::try_from(revision).map_err(internal)?;
        let invitation = || -> Result<Option<String>> {
            if role.is_some() {
                return Err(Code::Forbidden);
            }
            db.query_row(
                "SELECT capsule FROM invitations WHERE ns=? AND temporary=? AND expires>?",
                params![ns, who, time],
                |r| r.get(0),
            )
            .optional()
            .map_err(internal)?
            .ok_or(Code::Forbidden)
        };
        let response = match request {
            Request::Pairing => Reply::Invitation {
                capsule: invitation()?,
            },
            Request::Enroll { public, name } => {
                let first = invitation()?.is_none();
                if public == [0; 32] || public == who || !opaque(&name, 512) {
                    return Err(Code::InvalidArgument);
                }
                let count: i64 = db
                    .query_row("SELECT COUNT(*) FROM devices WHERE ns=?", [ns], |r| {
                        r.get(0)
                    })
                    .map_err(internal)?;
                if count >= MAX_DEVICES as i64 || first != (count == 0) || (first && revision != 0)
                {
                    return Err(Code::Conflict);
                }
                let changed = db
                    .execute(
                        "INSERT OR IGNORE INTO devices(ns,public,name,owner) VALUES(?,?,?,?)",
                        params![ns, public, name, first],
                    )
                    .map_err(internal)?;
                if changed != 1 {
                    return Err(Code::Conflict);
                }
                if db
                    .execute(
                        "DELETE FROM invitations WHERE ns=? AND temporary=? AND expires>?",
                        params![ns, who, now()?],
                    )
                    .map_err(internal)?
                    != 1
                {
                    return Err(Code::Forbidden);
                }
                Reply::Done
            }
            _ if role.is_none() => return Err(Code::Forbidden),
            Request::Directory => {
                let mut query=db.prepare("SELECT public,name,owner FROM devices WHERE ns=? ORDER BY owner DESC,rowid").map_err(internal)?;
                let devices = query
                    .query_map([ns], |r| {
                        Ok(Member {
                            public: r.get(0)?,
                            name: r.get(1)?,
                            owner: r.get(2)?,
                        })
                    })
                    .map_err(internal)?
                    .collect::<rusqlite::Result<Vec<_>>>()
                    .map_err(internal)?;
                Reply::Members { devices, revision }
            }
            Request::Invite { temporary, capsule } => {
                if role != Some(true) {
                    return Err(Code::Forbidden);
                }
                if !opaque(&capsule, 512) || temporary == [0; 32] {
                    return Err(Code::InvalidArgument);
                }
                let valid:bool=db.query_row("SELECT COUNT(*) < ? AND COUNT(CASE WHEN public=? THEN 1 END)=0 FROM devices WHERE ns=?",params![MAX_DEVICES as i64,temporary,ns],|r|r.get(0)).map_err(internal)?;
                if !valid {
                    return Err(Code::Conflict);
                }
                db.execute("INSERT OR REPLACE INTO invitations(ns,temporary,capsule,expires) VALUES(?,?,?,?)",
                params![ns,temporary,capsule,time+INVITE_TTL as i64]).map_err(internal)?;
                Reply::Done
            }
            Request::Remove { public } => {
                if role != Some(true) || public == who {
                    return Err(Code::Forbidden);
                }
                if db
                    .execute(
                        "DELETE FROM devices WHERE ns=? AND public=? AND owner=0",
                        params![ns, public],
                    )
                    .map_err(internal)?
                    != 1
                {
                    return Err(Code::NotFound);
                }
                Reply::Done
            }
            Request::Leave => {
                if role != Some(false) {
                    return Err(Code::Forbidden);
                }
                db.execute(
                    "DELETE FROM devices WHERE ns=? AND public=? AND owner=0",
                    params![ns, who],
                )
                .map_err(internal)?;
                Reply::Done
            }
            Request::Get => {
                let envelope = db
                    .query_row("SELECT envelope FROM spaces WHERE ns=?", [ns], |r| r.get(0))
                    .map_err(internal)?;
                Reply::Document { revision, envelope }
            }
            Request::Put { base, envelope } => {
                let id = key
                    .filter(|s| {
                        (16..=128).contains(&s.len())
                            && s.bytes()
                                .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
                    })
                    .ok_or(Code::InvalidArgument)?;
                if !opaque(&envelope, MAX_DOCUMENT) {
                    return Err(Code::InvalidArgument);
                }
                let mut h = Sha256::new();
                h.update(who);
                h.update(base.to_be_bytes());
                h.update(envelope.as_bytes());
                let digest = format!("{:x}", h.finalize());
                let last: Option<(String, i64)> = db
                    .query_row(
                        "SELECT digest,version FROM receipts WHERE ns=? AND id=?",
                        params![ns, id],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()
                    .map_err(internal)?;
                if let Some((previous, version)) = last {
                    if previous != digest {
                        return Err(Code::Conflict);
                    }
                    Reply::Saved {
                        revision: version.try_into().map_err(internal)?,
                    }
                } else {
                    if revision != base || revision >= i64::MAX as u64 {
                        return Err(Code::Conflict);
                    }
                    let next = base + 1;
                    if db
                        .execute(
                            "UPDATE spaces SET envelope=?,revision=? WHERE ns=? AND revision=?",
                            params![envelope, next as i64, ns, base as i64],
                        )
                        .map_err(internal)?
                        != 1
                    {
                        return Err(Code::Conflict);
                    }
                    db.execute(
                        "INSERT INTO receipts(ns,id,digest,version,created) VALUES(?,?,?,?,?)",
                        params![ns, id, digest, next as i64, time],
                    )
                    .map_err(internal)?;
                    db.execute(
                        "DELETE FROM receipts WHERE ns=? AND created<?",
                        params![ns, time.saturating_sub(86400)],
                    )
                    .map_err(internal)?;
                    Reply::Saved { revision: next }
                }
            }
        };
        check()?;
        db.commit().map_err(internal)?;
        Ok(response)
    }
}
