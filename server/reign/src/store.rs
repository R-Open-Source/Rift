//! The namespace comes only from Reign's authenticated call context. All
//! state transitions lock the space row before checking the device or revision.
use reign_service::{
    ServiceDb,
    route::{Code, Result},
    sqlx::{PgConnection, query, query_as, query_scalar},
};
use rift_account::wire::*;
use sha2::{Digest, Sha256};
use std::time::{SystemTime, UNIX_EPOCH};
use zeroize::Zeroizing;

pub struct Store<'a>(pub &'a ServiceDb);
pub const SCHEMA_1: &str = include_str!("schema.sql");

fn internal<T>(_: T) -> Code {
    Code::Internal
}
pub fn opaque(s: &str, max: usize) -> bool {
    (38..=max).contains(&s.len()) && token(s)
}
/// Accept only the bounded, canonical ciphertext envelope. The service
/// never receives a library key and cannot inspect credentials or verify
/// the authentication tag. Clients authenticate before deserialization.
pub(crate) fn library_envelope(s: &str) -> bool {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    const MIN_BYTES: usize = 12 + 16 + 2;
    s.len() <= MAX_DOCUMENT
        && URL_SAFE_NO_PAD
            .decode(s)
            .is_ok_and(|bytes| bytes.len() >= MIN_BYTES)
}
fn token(s: &str) -> bool {
    s.bytes()
        .all(|c| c.is_ascii_alphanumeric() || b"-_".contains(&c))
}
pub fn receipt_id(id: &str) -> bool {
    (16..=128).contains(&id.len()) && token(id)
}
fn now() -> Result<i64> {
    Ok(SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(internal)?
        .as_secs() as i64)
}
async fn invitation(db: &mut PgConnection, ns: &str, who: &Key) -> Result<Option<String>> {
    query_scalar("SELECT capsule FROM invitations WHERE ns=$1 AND temporary=$2 AND expires>$3")
        .bind(ns)
        .bind(who.as_slice())
        .bind(now()?)
        .fetch_optional(db)
        .await
        .map_err(internal)?
        .ok_or(Code::Forbidden)
}

impl Store<'_> {
    pub async fn space(&self, ns: &str) -> Result<(Space, Identity)> {
        const READ: &str =
            "SELECT identity,EXISTS(SELECT FROM devices WHERE ns=$1) FROM spaces WHERE ns=$1";
        let get = || {
            query_as::<_, (Vec<u8>, bool)>(READ)
                .bind(ns)
                .fetch_optional(self.0)
        };
        let existing = match get().await.map_err(internal)? {
            Some(row) => row,
            None => {
                let key = Identity::generate().map_err(internal)?;
                let stored = Zeroizing::new(serde_json::to_vec(&key).map_err(internal)?);
                query("INSERT INTO spaces(ns,identity) VALUES($1,$2) ON CONFLICT(ns) DO NOTHING")
                    .bind(ns)
                    .bind(stored.as_slice())
                    .execute(self.0)
                    .await
                    .map_err(internal)?;
                // Another request may have created the space first.
                get().await.map_err(internal)?.ok_or(Code::Internal)?
            }
        };
        let identity: Identity =
            serde_json::from_slice(&Zeroizing::new(existing.0)).map_err(internal)?;
        Ok((
            Space {
                server: identity.public,
                initialized: existing.1,
            },
            identity,
        ))
    }

    pub async fn bootstrap(
        &self,
        ns: &str,
        first: BootstrapRequest,
        check: impl Fn() -> Result<()>,
    ) -> Result<()> {
        check()?;
        let (state, _) = self.space(ns).await?;
        if state.server != first.server || state.initialized || first.temporary == [0; 32] {
            return Err(Code::Conflict);
        }
        let mut db = self.0.begin().await.map_err(internal)?;
        let revision: i64 = query_scalar("SELECT revision FROM spaces WHERE ns=$1 FOR UPDATE")
            .bind(ns)
            .fetch_one(&mut *db)
            .await
            .map_err(internal)?;
        let time = now()?;
        if revision!=0 || query("INSERT INTO invitations(ns,temporary,expires)
            SELECT $1,$2,$3 WHERE NOT EXISTS (SELECT FROM devices WHERE ns=$1)
            ON CONFLICT(ns) DO UPDATE SET temporary=excluded.temporary,expires=excluded.expires,capsule=NULL
            WHERE invitations.expires<=$4")
            .bind(ns).bind(first.temporary.as_slice()).bind(time+60).bind(time)
            .execute(&mut *db).await.map_err(internal)?.rows_affected()!=1 {
            return Err(Code::Conflict);
        }
        check()?;
        db.commit().await.map_err(|_| Code::OutcomeUnknown)
    }

    pub async fn can_bind(&self, ns: &str, key: Key) -> Result<bool> {
        query_scalar(
            "SELECT EXISTS(SELECT FROM devices WHERE ns=$1 AND public=$2)
            OR EXISTS(SELECT FROM invitations WHERE ns=$1 AND temporary=$2 AND expires>$3)",
        )
        .bind(ns)
        .bind(key.as_slice())
        .bind(now()?)
        .fetch_one(self.0)
        .await
        .map_err(internal)
    }

    pub async fn handle(
        &self,
        ns: &str,
        who: Key,
        request: Request,
        key: Option<&str>,
        check: impl Fn() -> Result<()>,
    ) -> Result<Reply> {
        check()?;
        let mut tx = self.0.begin().await.map_err(internal)?;
        let db = &mut *tx;
        let revision: i64 = query_scalar("SELECT revision FROM spaces WHERE ns=$1 FOR UPDATE")
            .bind(ns)
            .fetch_optional(&mut *db)
            .await
            .map_err(internal)?
            .ok_or(Code::Forbidden)?;
        let revision = u64::try_from(revision).map_err(internal)?;
        let role: Option<bool> =
            query_scalar("SELECT owner FROM devices WHERE ns=$1 AND public=$2")
                .bind(ns)
                .bind(who.as_slice())
                .fetch_optional(&mut *db)
                .await
                .map_err(internal)?;
        let time = now()?;
        let response = match request {
            Request::Pairing if role.is_none() => Reply::Invitation {
                capsule: invitation(db, ns, &who).await?,
            },
            Request::Enroll { public, name } if role.is_none() => {
                let first = invitation(db, ns, &who).await?.is_none();
                if public == [0; 32] || public == who || !opaque(&name, 512) {
                    return Err(Code::InvalidArgument);
                }
                let count: i64 = query_scalar("SELECT COUNT(*) FROM devices WHERE ns=$1")
                    .bind(ns)
                    .fetch_one(&mut *db)
                    .await
                    .map_err(internal)?;
                if count >= MAX_DEVICES as i64 || first != (count == 0) || (first && revision != 0)
                {
                    return Err(Code::Conflict);
                }
                if query("INSERT INTO devices(ns,public,name,owner) VALUES($1,$2,$3,$4) ON CONFLICT DO NOTHING")
                    .bind(ns).bind(public.as_slice()).bind(name).bind(first)
                    .execute(&mut *db).await.map_err(internal)?.rows_affected()!=1{return Err(Code::Conflict);}
                if query("DELETE FROM invitations WHERE ns=$1 AND temporary=$2 AND expires>$3")
                    .bind(ns)
                    .bind(who.as_slice())
                    .bind(now()?)
                    .execute(&mut *db)
                    .await
                    .map_err(internal)?
                    .rows_affected()
                    != 1
                {
                    return Err(Code::Forbidden);
                }
                Reply::Done
            }
            Request::Pairing | Request::Enroll { .. } => return Err(Code::Forbidden),
            _ if role.is_none() => return Err(Code::Forbidden),
            Request::Directory => {
                let rows=query_as::<_,(Vec<u8>,String,bool)>("SELECT public,name,owner FROM devices WHERE ns=$1 ORDER BY owner DESC,enrolled")
                    .bind(ns).fetch_all(&mut *db).await.map_err(internal)?;
                let devices = rows
                    .into_iter()
                    .map(|(raw, name, owner)| {
                        Ok(Member {
                            public: raw.try_into().map_err(internal)?,
                            name,
                            owner,
                        })
                    })
                    .collect::<Result<_>>()?;
                Reply::Members { devices, revision }
            }
            Request::Invite { temporary, capsule } => {
                if role != Some(true) {
                    return Err(Code::Forbidden);
                }
                if !opaque(&capsule, 512) || temporary == [0; 32] {
                    return Err(Code::InvalidArgument);
                }
                let valid:bool=query_scalar("SELECT COUNT(*) < $1 AND COUNT(*) FILTER(WHERE public=$2)=0 FROM devices WHERE ns=$3")
                    .bind(MAX_DEVICES as i64).bind(temporary.as_slice()).bind(ns).fetch_one(&mut *db).await.map_err(internal)?;
                if !valid {
                    return Err(Code::Conflict);
                }
                query("INSERT INTO invitations(ns,temporary,capsule,expires) VALUES($1,$2,$3,$4)
                   ON CONFLICT(ns) DO UPDATE SET temporary=excluded.temporary,capsule=excluded.capsule,expires=excluded.expires")
                    .bind(ns).bind(temporary.as_slice()).bind(capsule).bind(time+INVITE_TTL as i64)
                    .execute(&mut *db).await.map_err(internal)?;
                Reply::Done
            }
            Request::Remove { public } => {
                if role != Some(true) || public == who {
                    return Err(Code::Forbidden);
                }
                if query("DELETE FROM devices WHERE ns=$1 AND public=$2 AND NOT owner")
                    .bind(ns)
                    .bind(public.as_slice())
                    .execute(&mut *db)
                    .await
                    .map_err(internal)?
                    .rows_affected()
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
                query("DELETE FROM devices WHERE ns=$1 AND public=$2 AND NOT owner")
                    .bind(ns)
                    .bind(who.as_slice())
                    .execute(&mut *db)
                    .await
                    .map_err(internal)?;
                Reply::Done
            }
            Request::Get => {
                let envelope = query_scalar("SELECT envelope FROM spaces WHERE ns=$1")
                    .bind(ns)
                    .fetch_one(&mut *db)
                    .await
                    .map_err(internal)?;
                Reply::Document { revision, envelope }
            }
            Request::Put { base, envelope } => {
                let id = key.filter(|s| receipt_id(s)).ok_or(Code::InvalidArgument)?;
                if !library_envelope(&envelope) {
                    return Err(Code::InvalidArgument);
                }
                let mut h = Sha256::new();
                h.update(who);
                h.update(base.to_be_bytes());
                h.update(envelope.as_bytes());
                let digest = format!("{:x}", h.finalize());
                let last: Option<(String, i64)> =
                    query_as("SELECT digest,version FROM receipts WHERE ns=$1 AND id=$2")
                        .bind(ns)
                        .bind(id)
                        .fetch_optional(&mut *db)
                        .await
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
                    if query(
                        "UPDATE spaces SET envelope=$1,revision=$2 WHERE ns=$3 AND revision=$4",
                    )
                    .bind(envelope)
                    .bind(next as i64)
                    .bind(ns)
                    .bind(base as i64)
                    .execute(&mut *db)
                    .await
                    .map_err(internal)?
                    .rows_affected()
                        != 1
                    {
                        return Err(Code::Conflict);
                    }
                    query(
                        "INSERT INTO receipts(ns,id,digest,version,created) VALUES($1,$2,$3,$4,$5)",
                    )
                    .bind(ns)
                    .bind(id)
                    .bind(digest)
                    .bind(next as i64)
                    .bind(time)
                    .execute(&mut *db)
                    .await
                    .map_err(internal)?;
                    query("DELETE FROM receipts WHERE ns=$1 AND created<$2")
                        .bind(ns)
                        .bind(time.saturating_sub(86400))
                        .execute(&mut *db)
                        .await
                        .map_err(internal)?;
                    Reply::Saved { revision: next }
                }
            }
        };
        check()?;
        tx.commit().await.map_err(|_| Code::OutcomeUnknown)?;
        Ok(response)
    }
}
