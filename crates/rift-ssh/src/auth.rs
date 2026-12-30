use super::{Error, Login, Result, host};
use rift_core::SshAuth;
use russh::{
    MethodKind,
    client::{self, AuthResult, KeyboardInteractiveAuthResponse as Interactive},
    keys::{self, PrivateKeyWithHashAlg},
};
use std::{path::Path, sync::Arc, time::Duration};
use tokio::time::timeout;
use zeroize::Zeroizing;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum SecretKind {
    Password,
    KeyPassphrase,
}

/// Choices advertised at this stage of authentication. A second factor is
/// never interchangeable with an already accepted key.
#[derive(Clone, Copy)]
pub struct LoginMethods {
    pub password: bool,
    pub public_key: bool,
    pub interactive: bool,
    pub retry: Option<SecretKind>,
}

/// A key passphrase only unlocks the selected local file. It must never
/// enter the SSH password or keyboard-interactive response.
pub enum LoginChoice {
    Password(Zeroizing<String>),
    Interactive,
    KeyFile {
        path: std::path::PathBuf,
        passphrase: Zeroizing<String>,
    },
}

pub enum Challenge {
    HostKey {
        address: String,
        algorithm: String,
        fingerprint: String,
    },
    Secret {
        kind: SecretKind,
        retry: bool,
        can_save: bool,
    },
    /// A server-supplied prompt is never eligible for automatic vault access.
    Interactive(String),
}

#[async_trait::async_trait]
pub trait Interaction: Send + Sync {
    async fn answer(&self, challenge: Challenge) -> Result<Zeroizing<String>>;
    /// Existing non-desktop clients keep their configured authentication flow.
    fn offers_key_picker(&self) -> bool {
        false
    }
    async fn choose_login(&self, methods: LoginMethods) -> Result<Option<LoginChoice>> {
        if !methods.password {
            return Ok(None);
        }
        self.answer(Challenge::Secret {
            kind: SecretKind::Password,
            retry: methods.retry.is_some(),
            can_save: true,
        })
        .await
        .map(LoginChoice::Password)
        .map(Some)
    }
    /// Desktop may wrap an imported file with a device-local vault key.
    /// The SSH client still checks the host key and matching certificate.
    async fn read_key_file(&self, path: &Path) -> Result<Zeroizing<String>> {
        read_identity(path).await
    }
    /// A key explicitly selected by a sandboxed mobile file picker.
    fn private_key(&self) -> Option<Arc<Zeroizing<String>>> {
        None
    }
    /// Certificate for an in-memory private key. The same validation as
    /// a desktop certificate file applies before contacting the SSH server.
    fn user_certificate(&self) -> Option<&str> {
        None
    }
    /// Called only after the entire authentication sequence succeeds.
    async fn accepted(&self, _kind: SecretKind) {}
}

type Handle = client::Handle<host::Client>;

fn expand_home(path: &Path) -> std::path::PathBuf {
    path.strip_prefix("~/")
        .ok()
        .and_then(|p| std::env::home_dir().map(|home| home.join(p)))
        .unwrap_or_else(|| path.to_path_buf())
}

async fn key_file(
    path: &Path,
    ui: &dyn Interaction,
    explicit: bool,
) -> Result<(keys::PrivateKey, bool)> {
    let raw = Arc::new(ui.read_key_file(path).await?);
    decode_key(raw, ui, explicit).await
}

async fn read_identity(path: &Path) -> Result<Zeroizing<String>> {
    use tokio::io::AsyncReadExt;
    let meta = tokio::fs::metadata(path).await.map_err(|_| Error::Key)?;
    if !meta.is_file() || meta.len() > 1024 * 1024 {
        return Err(Error::Key);
    }
    let mut raw = Zeroizing::new(String::new());
    tokio::fs::File::open(path)
        .await
        .map_err(|_| Error::Key)?
        .take(1024 * 1024 + 1)
        .read_to_string(&mut raw)
        .await
        .map_err(|_| Error::Key)?;
    if raw.len() > 1024 * 1024 {
        return Err(Error::Key);
    }
    Ok(raw)
}

// An encrypted PKCS#8 envelope is not a plain PrivateKeyInfo. Recognize its
// explicit marker before decoding so import and login both request a passphrase.
pub(super) fn unprotected_key(raw: &str) -> std::result::Result<keys::PrivateKey, keys::Error> {
    if raw
        .trim_start()
        .starts_with("-----BEGIN ENCRYPTED PRIVATE KEY-----")
    {
        return Err(keys::Error::KeyIsEncrypted);
    }
    keys::decode_secret_key(raw, None)
}

async fn decode_key(
    raw: Arc<Zeroizing<String>>,
    ui: &dyn Interaction,
    explicit: bool,
) -> Result<(keys::PrivateKey, bool)> {
    let raw1 = raw.clone();
    match tokio::task::spawn_blocking(move || unprotected_key(&raw1))
        .await
        .map_err(|_| Error::Key)?
    {
        Ok(key) => return Ok((key, false)),
        Err(keys::Error::KeyIsEncrypted) => {}
        Err(_) => return Err(Error::Key),
    }
    // A discovered encrypted default is an option in the desktop picker.
    // Do not demand its passphrase before the user can choose a password.
    if !explicit && ui.offers_key_picker() {
        return Err(Error::Key);
    }
    for attempt in 0..3 {
        let secret = ui
            .answer(Challenge::Secret {
                kind: SecretKind::KeyPassphrase,
                retry: attempt != 0,
                can_save: explicit,
            })
            .await?;
        let raw = raw.clone();
        let result = tokio::task::spawn_blocking(move || {
            keys::decode_secret_key(&raw, Some(secret.as_str()))
        })
        .await
        .map_err(|_| Error::Key)?;
        if let Ok(key) = result {
            return Ok((key, true));
        }
    }
    Err(Error::Authentication)
}

async fn sign(handle: &mut Handle, user: &str, key: keys::PrivateKey) -> Result<AuthResult> {
    let hash = handle.best_supported_rsa_hash().await?.flatten();
    Ok(handle
        .authenticate_publickey(user, PrivateKeyWithHashAlg::new(Arc::new(key), hash))
        .await?)
}

async fn sign_identity(
    handle: &mut Handle,
    user: &str,
    path: &Path,
    key: keys::PrivateKey,
) -> Result<AuthResult> {
    if let Some(cert) = super::identity::load_certificate(path, key.public_key()).await? {
        let hash = handle.best_supported_rsa_hash().await?.flatten();
        Ok(handle
            .authenticate_openssh_cert(user, PrivateKeyWithHashAlg::new(Arc::new(key), hash), cert)
            .await?)
    } else {
        sign(handle, user, key).await
    }
}

async fn selected_key(
    ui: &dyn Interaction,
    handle: &mut Handle,
    user: &str,
    path: &Path,
    passphrase: Zeroizing<String>,
) -> Result<AuthResult> {
    let raw = ui.read_key_file(path).await?;
    let key = tokio::task::spawn_blocking(move || {
        if passphrase.is_empty() {
            unprotected_key(&raw)
        } else {
            keys::decode_secret_key(&raw, Some(passphrase.as_str()))
        }
    })
    .await
    .map_err(|_| Error::Key)?
    .map_err(|_| Error::Key)?;
    sign_identity(handle, user, path, key).await
}

fn accepted_step(result: &AuthResult) -> bool {
    matches!(
        result,
        AuthResult::Success
            | AuthResult::Failure {
                partial_success: true,
                ..
            }
    )
}

#[cfg(any(unix, windows))]
async fn agent(handle: &mut Handle, user: &str) -> Option<AuthResult> {
    use keys::agent::{AgentIdentity, client::AgentClient};
    // The agent is optional. It is never forwarded to the server.
    #[cfg(unix)]
    let connect = AgentClient::connect_env();
    #[cfg(windows)]
    let connect = AgentClient::connect_named_pipe(r"\\.\pipe\openssh-ssh-agent");
    let mut agent = timeout(Duration::from_secs(3), connect).await.ok()?.ok()?;
    if let Some(binding) = handle.agent_session_binding() {
        let _ = agent.bind_session(binding, false).await;
    }
    let ids = agent.request_identities().await.ok()?;
    let hash = handle.best_supported_rsa_hash().await.ok()?.flatten();
    for id in ids.into_iter().take(4) {
        let result = match id {
            AgentIdentity::PublicKey { key, .. } => {
                handle
                    .authenticate_publickey_with(user, key, hash, &mut agent)
                    .await
            }
            AgentIdentity::Certificate { certificate, .. } => {
                handle
                    .authenticate_certificate_with(user, certificate, hash, &mut agent)
                    .await
            }
        };
        if let Ok(r) = result
            && accepted_step(&r)
        {
            return Some(r);
        }
    }
    None
}

async fn public_key(handle: &mut Handle, login: &Login) -> Result<Option<(AuthResult, bool)>> {
    let user = login.config.username.trim();
    let interaction = login.interaction.as_ref();
    if let Some(raw) = interaction.private_key() {
        let (key, encrypted) = decode_key(raw, interaction, true).await?;
        let result = if let Some(cert) = interaction.user_certificate() {
            let cert = super::identity::check_user_certificate(cert, key.public_key())
                .map_err(|e| Error::Invalid(e.into()))?;
            let hash = handle.best_supported_rsa_hash().await?.flatten();
            handle
                .authenticate_openssh_cert(
                    user,
                    PrivateKeyWithHashAlg::new(Arc::new(key), hash),
                    cert,
                )
                .await?
        } else {
            sign(handle, user, key).await?
        };
        return Ok(Some((result, encrypted)));
    }
    match &login.config.auth {
        SshAuth::PrivateKey { key_path, .. } => {
            let path = expand_home(key_path);
            let (key, encrypted) = key_file(&path, interaction, true).await?;
            let result = sign_identity(handle, user, &path, key).await?;
            Ok(Some((result, encrypted)))
        }
        SshAuth::Agent if login.use_system_identities => {
            #[cfg(any(unix, windows))]
            if let Some(result) = agent(handle, user).await {
                return Ok(Some((result, false)));
            }
            if let Some(home) = std::env::home_dir() {
                for name in ["id_ed25519", "id_ecdsa", "id_rsa"] {
                    let path = home.join(".ssh").join(name);
                    let (key, _) = match key_file(&path, interaction, false).await {
                        Ok(k) => k,
                        Err(Error::Key) => continue,
                        Err(e) => return Err(e),
                    };
                    let result = sign(handle, user, key).await?;
                    if accepted_step(&result) {
                        return Ok(Some((result, false)));
                    }
                }
            }
            Ok(None)
        }
        _ => Ok(None),
    }
}

fn permits(status: &AuthResult, method: MethodKind) -> bool {
    matches!(status,AuthResult::Failure{remaining_methods,..} if remaining_methods.contains(&method))
}

async fn keyboard(handle: &mut Handle, login: &Login) -> Result<bool> {
    let mut response = handle
        .authenticate_keyboard_interactive_start(login.config.username.trim(), None::<String>)
        .await?;
    for _ in 0..8 {
        match response {
            Interactive::Success => return Ok(true),
            Interactive::Failure { .. } => return Ok(false),
            Interactive::InfoRequest { prompts, .. } if prompts.len() <= 8 => {
                let mut replies = Vec::new();
                for prompt in prompts {
                    let text = prompt
                        .prompt
                        .chars()
                        .filter(|c| !c.is_control())
                        .take(240)
                        .collect::<String>();
                    let reply = login
                        .interaction
                        .answer(Challenge::Interactive(text))
                        .await?;
                    replies.push(reply.as_str().to_owned());
                }
                response = handle
                    .authenticate_keyboard_interactive_respond(replies)
                    .await?;
            }
            _ => return Err(Error::Authentication),
        }
    }
    Err(Error::Authentication)
}

pub(super) async fn authenticate(handle: &mut Handle, login: &Login) -> Result<()> {
    let user = login.config.username.trim();
    let mut status = timeout(super::IO_TIMEOUT, handle.authenticate_none(user))
        .await
        .map_err(|_| Error::Timeout)??;
    let mut used_key = false;
    let mut used_password = false;
    let mut retry = None;
    if permits(&status, MethodKind::PublicKey) {
        match public_key(handle, login).await {
            Ok(Some((result, encrypted))) => {
                used_key = encrypted && accepted_step(&result);
                status = result;
            }
            Ok(None) => (),
            // A removed or unreadable file is recoverable at the desktop
            // prompt. Certificate errors and explicit cancellation still stop.
            Err(Error::Key) if login.interaction.offers_key_picker() => {
                retry = Some(SecretKind::KeyPassphrase);
            }
            Err(error) => return Err(error),
        }
    }
    for _ in 0..3 {
        if status.success() {
            break;
        }
        let password = permits(&status, MethodKind::Password);
        let public_key = login.interaction.offers_key_picker()
            && !used_key
            && !accepted_step(&status)
            && permits(&status, MethodKind::PublicKey);
        if !password && !public_key {
            break;
        }
        let methods = LoginMethods {
            password,
            public_key,
            interactive: !password && permits(&status, MethodKind::KeyboardInteractive),
            retry,
        };
        let choice = login.interaction.choose_login(methods).await?;
        match choice {
            Some(LoginChoice::Password(value)) if password => {
                status = timeout(
                    super::IO_TIMEOUT,
                    handle.authenticate_password(user, value.as_str()),
                )
                .await
                .map_err(|_| Error::Timeout)??;
                if accepted_step(&status) {
                    used_password = true;
                    break;
                }
                retry = Some(SecretKind::Password);
            }
            Some(LoginChoice::KeyFile { path, passphrase }) if public_key => {
                retry = Some(SecretKind::KeyPassphrase);
                match selected_key(
                    login.interaction.as_ref(),
                    handle,
                    user,
                    &expand_home(&path),
                    passphrase,
                )
                .await
                {
                    Ok(result) => {
                        used_key = accepted_step(&result);
                        if used_key {
                            retry = None;
                        }
                        status = result;
                    }
                    Err(Error::Key) => continue,
                    Err(e) => return Err(e),
                }
            }
            Some(LoginChoice::Interactive) if methods.interactive => break,
            None => break,
            _ => return Err(Error::Authentication),
        }
    }
    if !status.success()
        && !(permits(&status, MethodKind::KeyboardInteractive) && keyboard(handle, login).await?)
    {
        return Err(Error::Authentication);
    }
    if used_password {
        login.interaction.accepted(SecretKind::Password).await;
    }
    if used_key {
        login.interaction.accepted(SecretKind::KeyPassphrase).await;
    }
    Ok(())
}
