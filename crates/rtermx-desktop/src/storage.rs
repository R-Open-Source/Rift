//! Load secrets for exactly this destination. All calls go to the built-in
//! clients, and an authenticated SSH transport never consults the vault.
use crate::{CredentialVault, LoginKey};
use rtermx_core::{ConnectionProfile, ProtocolError, RemoteFs, SessionAuth};

pub fn open_saved_storage(
    profile: &ConnectionProfile,
    auth: &mut SessionAuth,
    vault: &CredentialVault,
    remember: bool,
    warning: &mut Option<String>,
) -> Result<Box<dyn RemoteFs>, ProtocolError> {
    profile
        .validate()
        .map_err(|e| ProtocolError::InvalidConfig(e.to_string()))?;
    let manual = !auth.password.is_empty();
    let key = LoginKey::for_profile(profile).filter(|_| auth.ssh_control.is_none());
    if let Some(k) = &key
        && !manual
    {
        match vault.load(k) {
            Ok(Some(saved)) => {
                auth.username = saved.username;
                auth.password = saved.password;
                auth.token = saved.token;
            }
            Ok(None) => (),
            Err(error) => *warning = Some(error),
        }
    }
    let fs = rtermx_protocols::open_storage(profile, auth)?;
    if manual && let Some(k) = key {
        let saved = if remember {
            vault.save(&k, auth)
        } else {
            vault.forget(&k)
        };
        if let Err(e) = saved {
            *warning = Some(format!("已连接，但未能更新系统凭据。{e}"));
        }
    }
    Ok(fs)
}
