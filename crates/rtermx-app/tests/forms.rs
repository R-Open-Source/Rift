use std::collections::BTreeMap;
use std::path::PathBuf;

use gpui::TestAppContext;
use rtermx_app::{ConnectionDraft, CustomTerminalDraft, RtermxApp};
use rtermx_core::{
    ConnectionConfig, ConnectionProfile, LocalTerminalConfig, ProfileStore, S3Config, SftpConfig,
    SmbConfig, SshAuth, SshConfig, TerminalTarget,
};

fn profiles_with_hidden_settings() -> Vec<ConnectionProfile> {
    let configs = [
        ConnectionConfig::LocalTerminal(LocalTerminalConfig {
            shell: Some("/bin/zsh".into()),
            args: vec!["-l".into()],
            working_dir: Some(PathBuf::from("/tmp/project with spaces")),
            env: BTreeMap::from([("PROJECT_NAME".into(), "测试".into())]),
            terminal_target: Some(TerminalTarget::external("ghostty")),
        }),
        ConnectionConfig::Ssh(SshConfig {
            host: "host.example".into(),
            port: 2222,
            username: "ops".into(),
            auth: SshAuth::PrivateKey {
                key_path: PathBuf::from("/tmp/key with spaces"),
                has_passphrase: true,
            },
            jump_host: Some("ops@bastion.example".into()),
            jump_profile_id: None,
            keepalive_secs: 75,
            terminal_target: Some(TerminalTarget::Embedded),
        }),
        ConnectionConfig::Sftp(SftpConfig {
            host: "files.example".into(),
            port: 2222,
            username: "deploy".into(),
            auth: SshAuth::PasswordRef {
                keyring_account: "account-reference".into(),
            },
            remote_path: "/srv/www".into(),
        }),
        ConnectionConfig::Smb(SmbConfig {
            host: "nas.example".into(),
            port: 1445,
            share: "team".into(),
            domain: Some("WORKGROUP".into()),
            username: None,
            remote_path: "/projects".into(),
        }),
        ConnectionConfig::S3(S3Config {
            endpoint: None,
            region: "ap-east-1".into(),
            bucket: "backups".into(),
            prefix: "2026/".into(),
            access_key_id: Some("named-credential-reference".into()),
            force_path_style: true,
            use_tls: false,
        }),
    ];
    configs
        .into_iter()
        .enumerate()
        .map(|(idx, config)| {
            let mut profile = ConnectionProfile::new(format!("saved-{idx}"), "工作连接", config);
            profile.group = Some("Team".into());
            profile.tags = vec!["production".into(), "important".into()];
            profile.notes = "  Keep this note verbatim.\n".into();
            profile
        })
        .collect()
}

#[test]
fn editing_roundtrip_retains_all_saved_fields_for_every_protocol() {
    let mut store = ProfileStore::new_in_memory();
    for profile in profiles_with_hidden_settings() {
        store.add(profile.clone()).unwrap();
        let draft = ConnectionDraft::from_profile(&profile);
        let rebuilt = draft.build_updated_profile(&profile, &store).unwrap();
        assert_eq!(
            rebuilt,
            profile,
            "{} changed during a form roundtrip",
            profile.kind()
        );
    }
}

#[test]
fn editing_changes_exposed_fields_without_resetting_authentication_or_identity() {
    let original = profiles_with_hidden_settings().remove(1);
    let store = ProfileStore::new_in_memory();
    let mut draft = ConnectionDraft::from_profile(&original);
    draft.name = "Renamed connection".into();
    draft.host = "new-host.example".into();
    let updated = draft.build_updated_profile(&original, &store).unwrap();
    assert_eq!(updated.id, original.id);
    assert_eq!(updated.tags, original.tags);
    assert_eq!(updated.name, "Renamed connection");
    let ConnectionConfig::Ssh(config) = updated.config else {
        panic!("expected SSH")
    };
    assert_eq!(config.host, "new-host.example");
    assert_eq!(config.keepalive_secs, 75);
    assert!(matches!(
        config.auth,
        SshAuth::PrivateKey {
            has_passphrase: true,
            ..
        }
    ));

    draft.key_path.clear();
    let updated = draft.build_updated_profile(&original, &store).unwrap();
    let ConnectionConfig::Ssh(config) = updated.config else {
        panic!("expected SSH")
    };
    assert_eq!(config.auth, SshAuth::Agent);
}

#[test]
fn custom_terminal_form_parses_quoted_arguments_and_reports_incomplete_input() {
    let mut draft = CustomTerminalDraft {
        id: "my-terminal".into(),
        name: "My Terminal".into(),
        program: "/Applications/My Terminal.app/Contents/MacOS/terminal".into(),
        base_args: r#"--config-file "/Users/me/My Config/config" --title 'Test console'"#.into(),
        working_dir_args: r#"--working-directory="{cwd}""#.into(),
        exec_args: "--".into(),
        error: None,
    };
    let terminal = draft.build_terminal().unwrap();
    assert_eq!(
        terminal.base_args,
        [
            "--config-file",
            "/Users/me/My Config/config",
            "--title",
            "Test console"
        ]
    );
    assert_eq!(terminal.working_dir_args, ["--working-directory={cwd}"]);
    assert_eq!(terminal.program, draft.program);
    draft.base_args.push('"');
    assert!(draft.build_terminal().is_err());
}

#[gpui::test]
fn editing_a_saved_connection_updates_it_in_place_and_cancel_discards_the_draft(
    cx: &mut TestAppContext,
) {
    let original = profiles_with_hidden_settings().remove(1);
    let mut store = ProfileStore::new_in_memory();
    store.add(original.clone()).unwrap();
    let (view, visual_cx) = cx.add_window_view(|_, cx| RtermxApp::new(store, cx));
    view.update(visual_cx, |app, _| {
        app.open_edit_profile(&original.id);
        assert!(app.is_editing_profile());
        app.draft_mut().name = "Updated SSH".into();
        app.draft_mut().host = "new.example".into();
        assert!(app.save_new_profile());
        assert_eq!(app.store().len(), 1);
        let saved = app.store().get(&original.id).unwrap().clone();
        assert_eq!(saved.name, "Updated SSH");
        assert_eq!(saved.tags, original.tags);
        assert!(!app.is_editing_profile());
        app.open_edit_profile(&original.id);
        app.draft_mut().name = "Not saved".into();
        app.close_new_profile_modal();
        assert_eq!(app.store().get(&original.id).unwrap(), &saved);
        app.open_new_profile_modal(None);
        assert!(!app.is_editing_profile());
    });
}

#[gpui::test]
fn failed_profile_save_keeps_the_form_and_original_store(cx: &mut TestAppContext) {
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let temp = std::env::temp_dir().join(format!(
        "rtermx-save-failure-{}-{unique}",
        std::process::id()
    ));
    std::fs::create_dir_all(&temp).unwrap();
    let path = temp.join("connections.toml");
    let store = ProfileStore::load_or_default(&path).unwrap();
    // A directory at the target file path makes atomic replacement fail on every platform.
    std::fs::create_dir(&path).unwrap();
    let original = store.get("local-default").unwrap().clone();
    let (view, visual_cx) = cx.add_window_view(|_, cx| RtermxApp::new(store, cx));
    view.update(visual_cx, |app, _| {
        app.open_edit_profile(&original.id);
        app.draft_mut().name = "Cannot be saved".into();
        assert!(!app.save_new_profile());
        assert!(app.is_new_profile_modal_open());
        assert!(app.is_editing_profile());
        assert!(app.draft_mut().error.is_some());
        assert_eq!(app.store().get(&original.id).unwrap(), &original);
    });
    std::fs::remove_dir_all(temp).unwrap();
}
