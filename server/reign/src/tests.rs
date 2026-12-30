use super::*;
use reign_service::sqlx;
use std::cell::Cell;
const A: &str = "space-a";
const B: &str = "space-b";
const OWNER: Key = [7; 32];
const TEMP: Key = [9; 32];
const PHONE: Key = [11; 32];

async fn prepared() -> ServiceDb {
    let url = std::env::var("RIFT_TEST_PG").expect("run tools/test_reign_db.py");
    let options = sqlx::postgres::PgPoolOptions::new().max_connections(4);
    let db = options.connect(&url).await.unwrap();
    sqlx::raw_sql(store::SCHEMA_1).execute(&db).await.unwrap();
    db
}

async fn first(db: &Store<'_>, ns: &str) -> Result<()> {
    let server = db.space(ns).await?.0.server;
    db.bootstrap(
        ns,
        BootstrapRequest {
            server,
            temporary: TEMP,
        },
        || Ok(()),
    )
    .await?;
    db.handle(ns, TEMP, enroll(OWNER), None, || Ok(())).await?;
    Ok(())
}
fn enroll(public: Key) -> Request {
    Request::Enroll {
        public,
        name: "z".repeat(48),
    }
}
fn put(value: &str, base: u64) -> Request {
    Request::Put {
        base,
        envelope: value.repeat(92),
    }
}

#[test]
fn manifest_and_host_agree_and_never_delegate_terminal_control() {
    let (m, apps) = reign_package::check_manifests(
        include_bytes!("../service.toml"),
        include_bytes!("../clients.toml"),
    )
    .unwrap();
    assert_eq!(m.manifest_version, 3);
    assert_eq!(m.data_version, 2);
    assert_eq!(m.migrate_from, vec![1]);
    assert_eq!(m.database.unwrap().schema_version, 1);
    assert_eq!(m.release.to_string(), env!("CARGO_PKG_VERSION"));
    assert_eq!(m.operations.len(), OPERATIONS.len());
    assert_eq!(apps.len(), CLIENTS.len());
    for app in &apps {
        assert!(CLIENTS.contains(&app.id.as_str()));
        assert!(app.native_login && app.redirect_uris.is_empty() && !app.device_flow);
        assert!(app.scopes.iter().all(|s| matches!(
            s.as_str(),
            "profile" | "offline_access" | "rift:connect" | "rift:sync" | "rift:manage"
        )));
        for (name, scope) in OPERATIONS {
            let op = m.operations.iter().find(|o| o.name == *name).unwrap();
            assert_eq!(op.scope, *scope);
            assert!(app.scopes.iter().any(|s| s == scope));
            let mut call = Open::new(
                SERVICE,
                API,
                *name,
                op.mode.parse().unwrap(),
                op.codec.parse().unwrap(),
                op.protection.parse().unwrap(),
                30000,
            );
            call.idempotency_key = (*name == "library.put").then(|| "attempt-00000001".into());
            assert_eq!(allowed(&call, SERVICE, &app.id, scope), Ok(()));
            assert_eq!(
                allowed(&call, "other", &app.id, scope),
                Err(Code::Forbidden)
            );
            assert_eq!(
                allowed(&call, SERVICE, "other", scope),
                Err(Code::Forbidden)
            );
            assert_eq!(
                allowed(&call, SERVICE, &app.id, "rift:terminal"),
                Err(Code::Forbidden)
            );
            assert!(CallContext::from_open(&call).is_err());
            call.protection = if call.protection == Protection::Transport {
                Protection::EndToEnd
            } else {
                Protection::Transport
            };
            assert_eq!(
                allowed(&call, SERVICE, &app.id, scope),
                Err(Code::Forbidden)
            );
        }
    }
}
#[tokio::test]
#[ignore = "run tools/test_reign_db.py against an isolated PostgreSQL database"]
async fn invitation_is_scoped_unique_replaceable_and_expires() -> Result<()> {
    let pool = prepared().await;
    let db = Store(&pool);
    let a = db.space(A).await?.0.server;
    assert_ne!(a, db.space(B).await?.0.server);
    first(&db, A).await?;
    assert!(
        db.bootstrap(
            A,
            BootstrapRequest {
                server: a,
                temporary: TEMP
            },
            || Ok(())
        )
        .await
        .is_err()
    );
    assert!(!db.can_bind(B, OWNER).await? && !db.can_bind(A, TEMP).await?);
    assert!(matches!(
        db.handle(B, OWNER, Request::Get, None, || Ok(())).await,
        Err(Code::Forbidden)
    ));
    let invite = |temporary| Request::Invite {
        temporary,
        capsule: "b".repeat(61),
    };
    db.handle(A, OWNER, invite(TEMP), None, || Ok(())).await?;
    assert!(db.can_bind(A, TEMP).await?);
    db.handle(A, OWNER, invite([10; 32]), None, || Ok(()))
        .await?;
    assert!(!db.can_bind(A, TEMP).await?);
    sqlx::query("UPDATE invitations SET expires=0")
        .execute(&pool)
        .await
        .unwrap();
    assert!(!db.can_bind(A, [10; 32]).await?);
    db.handle(A, OWNER, invite(TEMP), None, || Ok(())).await?;
    assert!(matches!(
        db.handle(A, TEMP, Request::Get, None, || Ok(())).await,
        Err(Code::Forbidden)
    ));
    db.handle(A, TEMP, enroll(PHONE), None, || Ok(())).await?;
    assert!(!db.can_bind(A, TEMP).await?);
    assert!(matches!(
        db.handle(A, TEMP, enroll([45; 32]), None, || Ok(())).await,
        Err(Code::Forbidden)
    ));
    assert!(matches!(
        db.handle(A, PHONE, invite(TEMP), None, || Ok(())).await,
        Err(Code::Forbidden)
    ));
    assert!(matches!(
        db.handle(A, OWNER, Request::Leave, None, || Ok(())).await,
        Err(Code::Forbidden)
    ));
    db.handle(A, OWNER, Request::Remove { public: PHONE }, None, || Ok(()))
        .await?;
    assert!(!db.can_bind(A, PHONE).await?);
    assert!(matches!(
        db.handle(A, PHONE, Request::Get, None, || Ok(())).await,
        Err(Code::Forbidden)
    ));
    assert!(db.can_bind(A, OWNER).await?);
    Ok(())
}
#[tokio::test]
#[ignore = "run tools/test_reign_db.py against an isolated PostgreSQL database"]
async fn conditional_write_receipts_survive_reopen_and_cancel_is_atomic() -> Result<()> {
    let pool = prepared().await;
    let db = Store(&pool);
    first(&db, A).await?;
    first(&db, B).await?;
    let server = db.space(A).await?.0.server;
    let op = Some("attempt-00000001");
    for envelope in [
        r#"{"password":"fixture-login-password"}"#.into(),
        "a".repeat(39),
        "b".repeat(91),
        "x".repeat(MAX_DOCUMENT + 1),
    ] {
        assert!(matches!(
            db.handle(A, OWNER, Request::Put { base: 0, envelope }, op, || Ok(()))
                .await,
            Err(Code::InvalidArgument)
        ));
    }
    let checked = Cell::new(false);
    let result = db
        .handle(A, OWNER, put("a", 0), op, || {
            if checked.replace(true) {
                Err(Code::Revoked)
            } else {
                Ok(())
            }
        })
        .await;
    assert!(matches!(result, Err(Code::Revoked)));
    assert!(matches!(
        db.handle(A, OWNER, Request::Get, None, || Ok(())).await?,
        Reply::Document {
            revision: 0,
            envelope: None
        }
    ));
    assert!(matches!(
        db.handle(A, OWNER, put("a", 0), None, || Ok(())).await,
        Err(Code::InvalidArgument)
    ));
    assert!(matches!(
        db.handle(A, OWNER, put("a", 0), op, || Ok(())).await?,
        Reply::Saved { revision: 1 }
    ));
    pool.close().await;
    let pool = ServiceDb::connect(&std::env::var("RIFT_TEST_PG").unwrap())
        .await
        .unwrap();
    let db = Store(&pool);
    assert_eq!(db.space(A).await?.0.server, server);
    assert!(matches!(
        db.handle(A, OWNER, put("a", 0), op, || Ok(())).await?,
        Reply::Saved { revision: 1 }
    ));
    assert!(matches!(
        db.handle(A, OWNER, put("b", 0), op, || Ok(())).await,
        Err(Code::Conflict)
    ));
    assert!(matches!(
        db.handle(A, OWNER, put("a", 0), Some("attempt-00000002"), || Ok(()))
            .await,
        Err(Code::Conflict)
    ));
    assert!(matches!(
        db.handle(B, OWNER, put("b", 0), op, || Ok(())).await?,
        Reply::Saved { revision: 1 }
    ));
    assert!(
        matches!(db.handle(A,OWNER,Request::Get,None,||Ok(())).await?,Reply::Document{revision:1,envelope:Some(data)} if data=="a".repeat(92))
    );
    Ok(())
}

#[tokio::test]
#[ignore = "run tools/test_reign_db.py against an isolated PostgreSQL database"]
async fn concurrent_requests_serialize_per_space() -> Result<()> {
    let pool = prepared().await;
    let db = Store(&pool);
    let (one, two) = tokio::join!(db.space(A), db.space(A));
    let server = one?.0.server;
    assert_eq!(server, two?.0.server);
    let bootstrap = || {
        db.bootstrap(
            A,
            BootstrapRequest {
                server,
                temporary: TEMP,
            },
            || Ok(()),
        )
    };
    let (left, right) = tokio::join!(bootstrap(), bootstrap());
    assert_ne!(left.is_ok(), right.is_ok());
    let enroll = || db.handle(A, TEMP, enroll(OWNER), None, || Ok(()));
    let (left, right) = tokio::join!(enroll(), enroll());
    assert_ne!(left.is_ok(), right.is_ok());
    let save = |id| db.handle(A, OWNER, put("c", 0), Some(id), || Ok(()));
    let (one, two) = tokio::join!(save("race-00000000001"), save("race-00000000002"));
    assert!(matches!(
        (one, two),
        (Ok(Reply::Saved { revision: 1 }), Err(Code::Conflict))
            | (Err(Code::Conflict), Ok(Reply::Saved { revision: 1 }))
    ));
    Ok(())
}

#[test]
fn accept_only_published_previous_formats() {
    let mut prev = reign_service::PreviousData {
        manifest_version: 2,
        data_version: 1,
        schema_version: Some(1),
        restoring: false,
    };
    assert!(!migrate::requires_import(None).unwrap());
    assert!(migrate::requires_import(Some(prev)).unwrap());
    prev.restoring = true;
    assert!(migrate::requires_import(Some(prev)).unwrap());
    prev.schema_version = Some(2);
    assert!(migrate::requires_import(Some(prev)).is_err());
    prev.schema_version = Some(1);
    prev.manifest_version = 3;
    assert!(migrate::requires_import(Some(prev)).is_err());
    prev.data_version = 2;
    assert!(!migrate::requires_import(Some(prev)).unwrap());
}

#[tokio::test]
#[ignore = "run tools/test_reign_db.py against an isolated PostgreSQL database"]
async fn import_v2_is_atomic_and_preserves_spaces_and_versions() -> anyhow::Result<()> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    use serde_json::json;
    let pool = prepared().await;
    sqlx::query("CREATE TABLE public.reign_legacy_rows(relation text NOT NULL,ordinal bigint NOT NULL,data jsonb NOT NULL,PRIMARY KEY(relation,ordinal))").execute(&pool).await?;
    let ns = &namespace("issuer", "a", "demo");
    let id = Identity::generate()?;
    let bytes = |b: &[u8]| json!({"$bytes":STANDARD.encode(b)});
    let mut h = sha2::Sha256::default();
    use sha2::Digest;
    h.update(OWNER);
    h.update(3u64.to_be_bytes());
    h.update("z".repeat(92).as_bytes());
    let rows = [
        (
            "spaces",
            json!({"ns":ns,"identity":bytes(&serde_json::to_vec(&id)?),"revision":4,"envelope":"z".repeat(92)}),
        ),
        (
            "devices",
            json!({"ns":ns,"public":bytes(&OWNER),"name":"n".repeat(54),"owner":1}),
        ),
        (
            "invitations",
            json!({"ns":ns,"temporary":bytes(&TEMP),"expires":4102444800_i64,"capsule":"w".repeat(68)}),
        ),
        (
            "receipts",
            json!({"ns":ns,"id":"previous-write-01","version":4,"digest":format!("{:x}",h.finalize()),"created":1700000000}),
        ),
        ("unexpected", json!({"untrusted":"sensitive-test-marker"})),
    ];
    for (relation, data) in rows {
        sqlx::query("INSERT INTO public.reign_legacy_rows VALUES($1,1,$2::jsonb)")
            .bind(relation)
            .bind(data.to_string())
            .execute(&pool)
            .await?;
    }
    let err = migrate::import(&pool).await.unwrap_err();
    assert!(!format!("{err:#}").contains("sensitive-test-marker"));
    for (a, b) in [
        ("SELECT count(*) FROM spaces", 0),
        ("SELECT count(*) FROM public.reign_legacy_rows", 5),
    ] {
        assert_eq!(sqlx::query_scalar::<_, i64>(a).fetch_one(&pool).await?, b);
    }
    sqlx::query("DELETE FROM public.reign_legacy_rows WHERE relation='unexpected'")
        .execute(&pool)
        .await?;
    sqlx::query("UPDATE public.reign_legacy_rows SET data=jsonb_set(data,'{owner}','0') WHERE relation='devices'").execute(&pool).await?;
    assert!(migrate::import(&pool).await.is_err());
    sqlx::query("UPDATE public.reign_legacy_rows SET data=jsonb_set(data,'{owner}','1') WHERE relation='devices'").execute(&pool).await?;
    migrate::import(&pool).await?;
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM public.reign_legacy_rows")
            .fetch_one(&pool)
            .await?,
        0
    );
    let db = Store(&pool);
    assert_eq!(db.space(ns).await?.0.server, id.public);
    assert!(db.can_bind(ns, TEMP).await?);
    assert!(
        matches!(db.handle(ns,OWNER,Request::Get,None,||Ok(())).await?, Reply::Document{revision:4,envelope:Some(v)} if v=="z".repeat(92))
    );
    assert!(matches!(
        db.handle(ns, OWNER, put("z", 3), Some("previous-write-01"), || Ok(()))
            .await?,
        Reply::Saved { revision: 4 }
    ));
    Ok(())
}
