//! Test-only lifetime guard for the isolated loopback services.
use serde::Deserialize;
use std::{
    io::{BufRead, BufReader},
    path::PathBuf,
    process::{Child, Command, Stdio},
};
#[derive(Deserialize)]
pub struct Fixture {
    #[serde(skip)]
    _running: Option<Servers>,
    pub ports: [u16; 3],
    pub password: String,
    pub endpoint: String,
    pub smb: u16,
    pub base: PathBuf,
}

struct Servers(Child);
impl Drop for Servers {
    fn drop(&mut self) {
        drop(self.0.stdin.take());
        // A failed UI assertion may leave a connection open until the view drops.
        for _ in 0..100 {
            if matches!(self.0.try_wait(), Ok(Some(_))) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(30));
        }
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

pub fn start(with_examples: bool) -> Fixture {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut running = Servers(
        Command::new(root.join("target/storage-venv/bin/python"))
            // This process impersonates the *server* (including optional remote scp).
            // Rift itself may be started with an empty PATH in the native SSH tests.
            .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
            .arg("-W")
            .arg("ignore")
            .arg(root.join("tools/storage_fixtures.py"))
            .env(
                "RIFT_FIXTURE_EXAMPLES",
                if with_examples { "1" } else { "0" },
            )
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut line = String::new();
    BufReader::new(running.0.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let mut svc: Fixture = serde_json::from_str(&line).expect("test services did not start");

    assert!(svc.base.is_dir() && svc.smb > 0 && svc.endpoint.starts_with("http://127.0.0.1:"));
    svc._running = Some(running);
    svc
}
