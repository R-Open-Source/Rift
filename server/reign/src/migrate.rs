//! Consume only the signed Rift v2 / data v1 schema exported by Reign.
//! This runs on the inactive candidate, in one transaction, before readiness.
use crate::store::{opaque, receipt_id};
use anyhow::{Result, anyhow, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use reign_service::{
    PreviousData, ServiceDb,
    sqlx::{self, PgConnection, query, query_scalar},
};
use rift_account::wire::{Identity, MAX_DEVICES, MAX_DOCUMENT};
use serde::{Deserialize, de::DeserializeOwned};
use zeroize::Zeroizing;

pub fn requires_import(previous: Option<PreviousData>) -> Result<bool> {
    let Some(p) = previous else { return Ok(false) };
    ensure!(p.schema_version == Some(1), "无法识别原连接库结构");
    match (p.manifest_version, p.data_version) {
        (2, 1) => Ok(true),
        (3, 2) => Ok(false),
        _ => anyhow::bail!("不兼容的 Rift 连接库版本"),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Blob {
    #[serde(rename = "$bytes")]
    value: String,
}
impl Blob {
    fn decode(self) -> Result<Zeroizing<Vec<u8>>> {
        let text = Zeroizing::new(self.value);
        let bytes = STANDARD
            .decode(text.as_bytes())
            .map_err(|_| anyhow!("旧版二进制字段无效"))?;
        Ok(Zeroizing::new(bytes))
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Space {
    ns: String,
    identity: Blob,
    revision: i64,
    envelope: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Device {
    ns: String,
    public: Blob,
    owner: i64,
    name: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Invite {
    ns: String,
    temporary: Blob,
    expires: i64,
    capsule: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    ns: String,
    id: String,
    digest: String,
    version: i64,
    created: i64,
}

fn parse<T: DeserializeOwned>(row: &str) -> Result<T> {
    serde_json::from_str(row).map_err(|_| anyhow!("旧版连接库字段不兼容"))
}
fn hash(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
}
async fn insert(db: &mut PgConnection, table: &str, row: &str) -> Result<()> {
    match table {
        "spaces" => {
            let s: Space = parse(row)?;
            ensure!(
                hash(&s.ns)
                    && s.revision >= 0
                    && (s.revision == 0) == s.envelope.is_none()
                    && s.envelope.as_ref().is_none_or(|e| opaque(e, MAX_DOCUMENT)),
                "无效的旧空间"
            );
            let raw = s.identity.decode()?;
            let identity: Identity =
                serde_json::from_slice(&raw).map_err(|_| anyhow!("旧服务身份无效"))?;
            ensure!(identity.public != [0; 32], "旧服务身份无效");
            query("INSERT INTO spaces(ns,identity,revision,envelope) VALUES($1,$2,$3,$4)")
                .bind(s.ns)
                .bind(raw.as_slice())
                .bind(s.revision)
                .bind(s.envelope)
                .execute(db)
                .await?;
        }
        "devices" => {
            let s: Device = parse(row)?;
            let public = s.public.decode()?;
            ensure!(
                matches!(s.owner, 0 | 1) && opaque(&s.name, 512) && public.as_slice() != [0; 32],
                "无效的旧设备"
            );
            query("INSERT INTO devices(ns,public,name,owner) VALUES($1,$2,$3,$4)")
                .bind(s.ns)
                .bind(public.as_slice())
                .bind(s.name)
                .bind(s.owner == 1)
                .execute(db)
                .await?;
        }
        "invitations" => {
            let s: Invite = parse(row)?;
            let peer = s.temporary.decode()?;
            ensure!(
                s.expires > 0
                    && s.capsule.as_ref().is_none_or(|c| opaque(c, 512))
                    && peer.as_slice() != [0; 32],
                "无效的旧邀请"
            );
            query("INSERT INTO invitations(ns,temporary,expires,capsule) VALUES($1,$2,$3,$4)")
                .bind(s.ns)
                .bind(peer.as_slice())
                .bind(s.expires)
                .bind(s.capsule)
                .execute(db)
                .await?;
        }
        "receipts" => {
            let s: Receipt = parse(row)?;
            ensure!(
                receipt_id(&s.id) && hash(&s.digest) && s.version > 0 && s.created >= 0,
                "无效的旧写入回执"
            );
            query("INSERT INTO receipts(ns,id,digest,version,created) VALUES($1,$2,$3,$4,$5)")
                .bind(s.ns)
                .bind(s.id)
                .bind(s.digest)
                .bind(s.version)
                .bind(s.created)
                .execute(db)
                .await?;
        }
        _ => anyhow::bail!("发现未知旧表"),
    }
    Ok(())
}

pub async fn import(pool: &ServiceDb) -> Result<()> {
    // Never return a database error containing a row or a user-supplied value.
    import_checked(pool)
        .await
        .map_err(|_| anyhow!("旧版 Rift 连接库校验或迁移失败，未启用候选版本"))
}
async fn import_checked(pool: &ServiceDb) -> Result<()> {
    let mut tx = pool.begin().await?;
    let db = &mut *tx;
    let total: i64 = query_scalar("SELECT count(*) FROM public.reign_legacy_rows")
        .fetch_one(&mut *db)
        .await?;
    let mut converted = 0;
    // Process parents first. A library envelope can be 2 MiB, so bound batches.
    for relation in ["spaces", "devices", "invitations", "receipts"] {
        let mut last = 0i64;
        loop {
            let rows = sqlx::query_as::<_, (i64, String)>(
                "SELECT ordinal,data::text FROM public.reign_legacy_rows
                    WHERE relation=$1 AND ordinal>$2 ORDER BY ordinal LIMIT 8",
            )
            .bind(relation)
            .bind(last)
            .fetch_all(&mut *db)
            .await?;
            if rows.is_empty() {
                break;
            }
            for (ordinal, row) in rows {
                ensure!(ordinal == last + 1, "旧行顺序不完整");
                insert(db, relation, &Zeroizing::new(row)).await?;
                converted += 1;
                last = ordinal;
            }
        }
    }
    ensure!(converted == total, "存在未识别的旧表");
    let invalid: bool = query_scalar(
        "SELECT EXISTS(
        SELECT FROM spaces s LEFT JOIN devices d ON d.ns=s.ns
        GROUP BY s.ns,s.revision HAVING count(d.public)>$1 OR
        ((count(d.public)>0 OR s.revision>0) AND count(*) FILTER(WHERE d.owner)<>1))
        OR EXISTS(SELECT FROM receipts r JOIN spaces s USING(ns) WHERE r.version>s.revision)
        OR EXISTS(SELECT FROM invitations i WHERE
          (i.capsule IS NULL) = EXISTS(SELECT FROM devices d WHERE d.ns=i.ns)
          OR EXISTS(SELECT FROM devices d WHERE d.ns=i.ns AND d.public=i.temporary))",
    )
    .bind(MAX_DEVICES as i64)
    .fetch_one(&mut *db)
    .await?;
    ensure!(!invalid, "旧连接库的权限或版本关系不完整");
    let cleared = query("DELETE FROM public.reign_legacy_rows")
        .execute(&mut *db)
        .await?
        .rows_affected();
    ensure!(cleared == total as u64, "旧行未完全迁移");
    tx.commit().await?;
    Ok(())
}
