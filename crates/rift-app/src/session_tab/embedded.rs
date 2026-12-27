//! A native tab may own a PTY or display one remote subscription. Never
//! assign a PID, expose a filesystem, or spawn a fallback shell for a viewer.
use rift_core::{
    ProtocolError, ShellSession, TerminalSize, TerminalSnapshot, TerminalSubscription,
};
use rift_desktop::LocalPtySession;
use rift_link::{Link, RemoteTerminal, Share};
use std::sync::Arc;

pub enum EmbeddedSession {
    Local {
        pty: Arc<LocalPtySession>,
        share: Option<Share>,
    },
    Remote(RemoteTerminal),
}

impl From<LocalPtySession> for EmbeddedSession {
    fn from(pty: LocalPtySession) -> Self {
        Self::Local {
            pty: Arc::new(pty),
            share: None,
        }
    }
}
impl EmbeddedSession {
    fn shell_session(&self) -> &dyn ShellSession {
        match self {
            Self::Local { pty, .. } => pty.as_ref(),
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
            Self::Local { share, .. } => share.as_ref(),
            _ => None,
        }
    }
    pub(crate) fn publish(
        &mut self,
        link: &Arc<Link>,
        title: &str,
        writable: bool,
    ) -> Result<(), String> {
        let Self::Local { pty, share } = self else {
            return Err("远程终端不能重复共享".into());
        };
        // A permission change revokes the previous ID and attached streams.
        *share = None;
        *share = Some(
            link.share(pty.clone(), title, writable)
                .map_err(|e| e.to_string())?,
        );
        Ok(())
    }
    pub(crate) fn unpublish(&mut self) {
        if let Self::Local { share, .. } = self {
            *share = None
        }
    }
    pub fn shell(&self) -> &str {
        match self {
            Self::Local { pty, .. } => pty.shell(),
            Self::Remote(_) => "远程终端",
        }
    }
    pub fn process_id(&self) -> Option<u32> {
        match self {
            Self::Local { pty, .. } => pty.process_id(),
            Self::Remote(_) => None,
        }
    }
    pub fn write_str(&self, text: &str) -> Result<(), ProtocolError> {
        self.write_bytes(text.as_bytes())
    }
    pub fn scroll(&self, delta: i32) {
        match self {
            Self::Local { pty, .. } => pty.scroll(delta),
            Self::Remote(s) => s.scroll(delta),
        }
    }
    pub fn selection_text(&self, start: (usize, usize), end: (usize, usize)) -> Option<String> {
        match self {
            Self::Local { pty, .. } => pty.selection_text(start, end),
            Self::Remote(s) => s.selection_text(start, end),
        }
    }
    pub fn clear_screen(&self) {
        if let Self::Local { pty, .. } = self {
            pty.clear_screen()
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
