use super::*;
use reign_service::rusqlite::Connection;
use std::cell::Cell;
const A: &str = "space-a";
const B: &str = "space-b";
const OWNER: Key = [7; 32];
const TEMP: Key = [9; 32];
const PHONE: Key = [11; 32];

fn prepared() -> Connection {
    let mut c = Connection::open_in_memory().unwrap();
    let tx = c.transaction().unwrap();
    store::schema_1(&tx).unwrap();
    tx.commit().unwrap();
    c
}
fn first(db: &mut Store<'_>, ns: &str) -> Result<()> {
    let server = db.space(ns)?.0.server;
    db.bootstrap(
        ns,
        BootstrapRequest {
            server,
            temporary: TEMP,
        },
        || Ok(()),
    )?;
    db.handle(ns, TEMP, enroll(OWNER), None, || Ok(()))?;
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
        envelope: value.repeat(91),
    }
}

#[test]
fn manifest_and_host_agree_and_never_delegate_terminal_control() {
    let (m, apps) = reign_package::check_manifests(
        include_bytes!("../service.toml"),
        include_bytes!("../clients.toml"),
    )
    .unwrap();
    assert_eq!(m.manifest_version, 2);
    assert_eq!(m.database.unwrap().schema_version, 1);
    assert_eq!(m.release.to_string(), env!("CARGO_PKG_VERSION"));
    assert_eq!(m.operations.len(), OPERATIONS.len());
    assert_eq!(apps.len(), CLIENTS.len());
    for app in &apps {
        assert!(CLIENTS.contains(&app.id.as_str()));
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
#[test]
fn invitation_is_scoped_unique_replaceable_and_expires() -> Result<()> {
    let mut conn = prepared();
    let mut db = Store(&mut conn);
    let a = db.space(A)?.0.server;
    assert_ne!(a, db.space(B)?.0.server);
    first(&mut db, A)?;
    assert!(
        db.bootstrap(
            A,
            BootstrapRequest {
                server: a,
                temporary: TEMP
            },
            || Ok(())
        )
        .is_err()
    );
    assert!(!db.can_bind(B, OWNER)? && !db.can_bind(A, TEMP)?);
    assert!(matches!(
        db.handle(B, OWNER, Request::Get, None, || Ok(())),
        Err(Code::Forbidden)
    ));
    let invite = |temporary| Request::Invite {
        temporary,
        capsule: "b".repeat(61),
    };
    db.handle(A, OWNER, invite(TEMP), None, || Ok(()))?;
    assert!(db.can_bind(A, TEMP)?);
    db.handle(A, OWNER, invite([10; 32]), None, || Ok(()))?;
    assert!(!db.can_bind(A, TEMP)?);
    db.0.execute("UPDATE invitations SET expires=0", [])
        .unwrap();
    assert!(!db.can_bind(A, [10; 32])?);
    db.handle(A, OWNER, invite(TEMP), None, || Ok(()))?;
    assert!(matches!(
        db.handle(A, TEMP, Request::Get, None, || Ok(())),
        Err(Code::Forbidden)
    ));
    db.handle(A, TEMP, enroll(PHONE), None, || Ok(()))?;
    assert!(!db.can_bind(A, TEMP)?);
    assert!(matches!(
        db.handle(A, TEMP, enroll([45; 32]), None, || Ok(())),
        Err(Code::Forbidden)
    ));
    assert!(matches!(
        db.handle(A, PHONE, invite(TEMP), None, || Ok(())),
        Err(Code::Forbidden)
    ));
    assert!(matches!(
        db.handle(A, OWNER, Request::Leave, None, || Ok(())),
        Err(Code::Forbidden)
    ));
    db.handle(A, OWNER, Request::Remove { public: PHONE }, None, || Ok(()))?;
    assert!(!db.can_bind(A, PHONE)?);
    assert!(matches!(
        db.handle(A, PHONE, Request::Get, None, || Ok(())),
        Err(Code::Forbidden)
    ));
    assert!(db.can_bind(A, OWNER)?);
    Ok(())
}
#[test]
fn conditional_write_receipts_survive_reopen_and_cancel_is_atomic() -> Result<()> {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("test.sqlite3");
    let mut c = Connection::open(&path).unwrap();
    let tx = c.transaction().unwrap();
    store::schema_1(&tx).unwrap();
    tx.commit().unwrap();
    let mut db = Store(&mut c);
    first(&mut db, A)?;
    first(&mut db, B)?;
    let server = db.space(A)?.0.server;
    let op = Some("attempt-00000001");
    let checked = Cell::new(false);
    let result = db.handle(A, OWNER, put("a", 0), op, || {
        if checked.replace(true) {
            Err(Code::Revoked)
        } else {
            Ok(())
        }
    });
    assert!(matches!(result, Err(Code::Revoked)));
    assert!(matches!(
        db.handle(A, OWNER, Request::Get, None, || Ok(()))?,
        Reply::Document {
            revision: 0,
            envelope: None
        }
    ));
    assert!(matches!(
        db.handle(A, OWNER, put("a", 0), None, || Ok(())),
        Err(Code::InvalidArgument)
    ));
    assert!(matches!(
        db.handle(A, OWNER, put("a", 0), op, || Ok(()))?,
        Reply::Saved { revision: 1 }
    ));
    drop(c);
    let mut c = Connection::open(&path).unwrap();
    let mut db = Store(&mut c);
    assert_eq!(db.space(A)?.0.server, server);
    assert!(matches!(
        db.handle(A, OWNER, put("a", 0), op, || Ok(()))?,
        Reply::Saved { revision: 1 }
    ));
    assert!(matches!(
        db.handle(A, OWNER, put("b", 0), op, || Ok(())),
        Err(Code::Conflict)
    ));
    assert!(matches!(
        db.handle(A, OWNER, put("a", 0), Some("attempt-00000002"), || Ok(())),
        Err(Code::Conflict)
    ));
    assert!(matches!(
        db.handle(B, OWNER, put("b", 0), op, || Ok(()))?,
        Reply::Saved { revision: 1 }
    ));
    assert!(
        matches!(db.handle(A,OWNER,Request::Get,None,||Ok(()))?,Reply::Document{revision:1,envelope:Some(data)} if data=="a".repeat(91))
    );
    Ok(())
}
