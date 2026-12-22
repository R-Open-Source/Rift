//! Transport-independent terminal output. Snapshot and subscription are
//! acquired under the same emulator lock, so a viewer can join mid-session.
use crate::{ProtocolError, TerminalSize};
use serde::{Deserialize, Serialize};
use std::sync::{
    Arc, Weak,
    atomic::{AtomicBool, Ordering},
    mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError},
};
use std::time::Duration;

#[derive(Default, Debug, Copy, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ControlAccess {
    #[default]
    Disabled,
    ReadOnly,
    ReadWrite,
}

/// Bytes from the renderer are used only to initialize a newly attached
/// viewer. Subsequent Output events contain unchanged PTY bytes.
#[derive(Clone, Serialize, Deserialize)]
pub struct TerminalFrame {
    pub sequence: u64,
    pub size: TerminalSize,
    pub alternate_screen: bool,
    pub vt: String,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct TerminalEvent {
    pub sequence: u64,
    pub change: TerminalChange,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "type", content = "data")]
pub enum TerminalChange {
    Output(Vec<u8>),
    Resized(TerminalSize),
    Clear,
    Closed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum StreamError {
    #[error("等待终端输出超时")]
    Timeout,
    #[error("终端已关闭")]
    Closed,
    #[error("订阅者处理过慢，输出不再连续，请重新订阅")]
    Lagged,
}

pub struct TerminalSubscription {
    pub initial: TerminalFrame,
    receiver: Receiver<Arc<TerminalEvent>>,
    lagged: Arc<AtomicBool>,
}
impl TerminalSubscription {
    pub fn recv_timeout(&self, timeout: Duration) -> Result<Arc<TerminalEvent>, StreamError> {
        self.receiver.recv_timeout(timeout).map_err(|e| match e {
            RecvTimeoutError::Timeout => StreamError::Timeout,
            RecvTimeoutError::Disconnected if self.lagged.load(Ordering::Acquire) => {
                StreamError::Lagged
            }
            RecvTimeoutError::Disconnected => StreamError::Closed,
        })
    }
}

struct Subscriber {
    sender: SyncSender<Arc<TerminalEvent>>,
    lagged: Weak<AtomicBool>,
}

/// Each consumer holds at most 256 reads (at most 1 MiB per desktop PTY).
/// Slow consumers are detached instead of ever blocking the PTY reader.
#[derive(Default)]
pub struct TerminalOutput {
    listeners: Vec<Subscriber>,
    sequence: u64,
    closed: bool,
}
impl TerminalOutput {
    pub fn subscribe(
        &mut self,
        mut initial: TerminalFrame,
    ) -> Result<TerminalSubscription, ProtocolError> {
        self.listeners.retain(|s| s.lagged.strong_count() > 0);
        if self.closed {
            return Err(ProtocolError::Io("终端已关闭".into()));
        }
        if self.listeners.len() >= 16 {
            return Err(ProtocolError::Io("此终端的订阅数已达上限".into()));
        }
        let (sender, receiver) = mpsc::sync_channel(256);
        let lagged = Arc::new(AtomicBool::new(false));
        self.listeners.push(Subscriber {
            sender,
            lagged: Arc::downgrade(&lagged),
        });
        initial.sequence = self.sequence;
        Ok(TerminalSubscription {
            initial,
            receiver,
            lagged,
        })
    }
    pub fn output(&mut self, bytes: &[u8]) {
        if !bytes.is_empty() {
            self.publish(|| TerminalChange::Output(bytes.to_vec()));
        }
    }
    pub fn resized(&mut self, size: TerminalSize) {
        self.publish(|| TerminalChange::Resized(size));
    }
    pub fn clear(&mut self) {
        self.publish(|| TerminalChange::Clear);
    }
    pub fn close(&mut self) {
        self.publish(|| TerminalChange::Closed);
        self.closed = true;
        self.listeners.clear();
    }
    fn publish(&mut self, change: impl FnOnce() -> TerminalChange) {
        if self.closed {
            return;
        }
        self.sequence = self.sequence.wrapping_add(1);
        if self.listeners.is_empty() {
            return;
        }
        let event = Arc::new(TerminalEvent {
            sequence: self.sequence,
            change: change(),
        });
        self.listeners.retain(
            |subscriber| match subscriber.sender.try_send(event.clone()) {
                Ok(()) => true,
                Err(TrySendError::Disconnected(_)) => false,
                Err(TrySendError::Full(_)) => {
                    if let Some(lagged) = subscriber.lagged.upgrade() {
                        lagged.store(true, Ordering::Release);
                    }
                    false
                }
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn frame() -> TerminalFrame {
        TerminalFrame {
            sequence: 0,
            size: TerminalSize::DEFAULT,
            alternate_screen: false,
            vt: String::new(),
        }
    }
    #[test]
    fn slow_consumer_does_not_stall_another_and_cannot_silently_lose_events() {
        let mut out = TerminalOutput::default();
        out.output(b"previous");
        let slow = out.subscribe(frame()).unwrap();
        assert_eq!(slow.initial.sequence, 1);
        let fast = out.subscribe(frame()).unwrap();
        for n in 0..300 {
            out.output(&[0xff, n as u8]);
            let event = fast.recv_timeout(Duration::ZERO).unwrap();
            assert_eq!(event.sequence, n + 2);
            assert!(
                matches!(&event.change,TerminalChange::Output(bytes) if bytes==&[0xff,n as u8])
            );
        }
        for _ in 0..256 {
            assert!(slow.recv_timeout(Duration::ZERO).is_ok());
        }
        assert!(matches!(
            slow.recv_timeout(Duration::ZERO),
            Err(StreamError::Lagged)
        ));
        let again = out.subscribe(frame()).unwrap();
        assert_eq!(again.initial.sequence, 301);
        out.close();
        assert!(matches!(
            again.recv_timeout(Duration::ZERO).unwrap().change,
            TerminalChange::Closed
        ));
        assert!(matches!(
            again.recv_timeout(Duration::ZERO),
            Err(StreamError::Closed)
        ));
        assert!(out.subscribe(frame()).is_err());
    }
}
