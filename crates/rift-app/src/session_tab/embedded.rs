//! Each pane owns a local PTY, a native SSH channel, or a remote subscription.
//! Only a real local shell has an OS process id.
use rift_core::{
    LocalTerminalConfig, ProtocolError, ShellSession, TerminalSize, TerminalSnapshot,
    TerminalSubscription,
};
use rift_desktop::{LocalPtySession, SshLink, SshTerminal};
use rift_link::{Link, RemoteTerminal, Share};
use std::sync::Arc;

pub enum EmbeddedSession {
    Local {
        pty: Arc<LocalPtySession>,
        share: Option<Share>,
    },
    Ssh {
        channel: Arc<SshTerminal>,
        share: Option<Share>,
        control_id: u32,
    },
    Remote(RemoteTerminal),
}

impl EmbeddedSession {
    pub(super) fn open(
        config: &LocalTerminalConfig,
        ssh: Option<&SshLink>,
        size: TerminalSize,
        wake: Option<rift_terminal::WakeCallback>,
    ) -> Result<Self, String> {
        if let Some(link) = ssh {
            return Ok(Self::Ssh {
                channel: Arc::new(link.terminal(size)?),
                share: None,
                control_id: (uuid::Uuid::new_v4().as_u128() as u32) | 0x8000_0000,
            });
        }
        Ok(Self::Local {
            pty: Arc::new(LocalPtySession::spawn(config, size, wake).map_err(|e| e.to_string())?),
            share: None,
        })
    }
    fn shell_session(&self) -> &dyn ShellSession {
        match self {
            Self::Local { pty, .. } => pty.as_ref(),
            Self::Ssh { channel, .. } => channel.as_ref(),
            Self::Remote(s) => s,
        }
    }
    pub fn remote(&self) -> Option<&RemoteTerminal> {
        match self {
            Self::Remote(s) => Some(s),
            _ => None,
        }
    }
    pub fn share(&self) -> Option<&Share> {
        match self {
            Self::Local { share, .. } | Self::Ssh { share, .. } => share.as_ref(),
            _ => None,
        }
    }
    pub(crate) fn publish(
        &mut self,
        link: &Arc<Link>,
        title: &str,
        writable: bool,
    ) -> Result<(), String> {
        let (terminal, share): (Arc<dyn ShellSession>, _) = match self {
            Self::Local { pty, share } => (pty.clone(), share),
            Self::Ssh { channel, share, .. } if channel.ready() => (channel.clone(), share),
            Self::Ssh { .. } => return Err("SSH 尚未登录".into()),
            Self::Remote(_) => return Err("远程终端不能重复共享".into()),
        };
        *share = None;
        *share = Some(
            link.share(terminal, title, writable)
                .map_err(|e| e.to_string())?,
        );
        Ok(())
    }
    pub(crate) fn unpublish(&mut self) {
        if let Self::Local { share, .. } | Self::Ssh { share, .. } = self {
            *share = None
        }
    }
    pub fn shell(&self) -> &str {
        match self {
            Self::Local { pty, .. } => pty.shell(),
            Self::Ssh { .. } => "SSH",
            Self::Remote(_) => "远程终端",
        }
    }
    pub fn process_id(&self) -> Option<u32> {
        if let Self::Local { pty, .. } = self {
            pty.process_id()
        } else {
            None
        }
    }
    #[cfg(unix)]
    pub(crate) fn control_id(&self) -> Option<u32> {
        match self {
            Self::Ssh {
                channel,
                control_id,
                ..
            } if channel.ready() => Some(*control_id),
            _ => self.process_id(),
        }
    }
    pub fn write_str(&self, text: &str) -> Result<(), ProtocolError> {
        self.write_bytes(text.as_bytes())
    }
    pub(crate) fn mouse_protocol(&self) -> Option<rift_terminal::MouseProtocol> {
        match self {
            Self::Local { pty, .. } => pty.mouse_protocol(),
            Self::Ssh { channel, .. } => channel.mouse_protocol(),
            Self::Remote(s) => s.mouse_protocol(),
        }
    }
    pub fn scroll(&self, delta: i32) {
        match self {
            Self::Local { pty, .. } => pty.scroll(delta),
            Self::Ssh { channel, .. } => channel.scroll(delta),
            Self::Remote(s) => s.scroll(delta),
        }
    }
    pub fn selection_text(&self, start: (usize, usize), end: (usize, usize)) -> Option<String> {
        match self {
            Self::Local { pty, .. } => pty.selection_text(start, end),
            Self::Ssh { channel, .. } => channel.selection_text(start, end),
            Self::Remote(s) => s.selection_text(start, end),
        }
    }
    pub fn clear_screen(&self) {
        match self {
            Self::Local { pty, .. } => pty.clear_screen(),
            Self::Ssh { channel, .. } => channel.clear_screen(),
            Self::Remote(_) => {}
        }
    }
}

impl ShellSession for EmbeddedSession {
    fn write_bytes(&self, data: &[u8]) -> Result<(), ProtocolError> {
        self.shell_session().write_bytes(data)
    }
    fn resize(&self, size: TerminalSize) -> Result<(), ProtocolError> {
        self.shell_session().resize(size)
    }
    fn snapshot(&self) -> TerminalSnapshot {
        self.shell_session().snapshot()
    }
    fn read_text(&self, rows: Option<usize>) -> Result<String, ProtocolError> {
        self.shell_session().read_text(rows)
    }
    fn subscribe_output(&self) -> Result<TerminalSubscription, ProtocolError> {
        self.shell_session().subscribe_output()
    }
    fn is_alive(&self) -> bool {
        self.shell_session().is_alive()
    }
    fn close(&self) -> Result<(), ProtocolError> {
        self.shell_session().close()
    }
}
