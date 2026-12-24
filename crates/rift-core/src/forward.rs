//! Saved TCP forwards. A running tunnel always belongs to a live SSH session.
use crate::CoreError;
use serde::{Deserialize, Serialize};
use std::net::IpAddr;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ForwardKind {
    #[default]
    Local,
    Remote,
    Dynamic,
}
impl ForwardKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Local => "本地转发",
            Self::Remote => "远程转发",
            Self::Dynamic => "动态代理",
        }
    }
    pub fn flag(self) -> &'static str {
        match self {
            Self::Local => "-L",
            Self::Remote => "-R",
            Self::Dynamic => "-D",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForwardRule {
    pub id: u64,
    pub name: String,
    pub profile_id: String,
    pub ssh_endpoint: String,
    pub kind: ForwardKind,
    pub bind_host: String,
    pub bind_port: u16,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub target_host: String,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub target_port: u16,
}
fn is_zero(p: &u16) -> bool {
    *p == 0
}
fn valid_destination(host: &str) -> bool {
    host.parse::<IpAddr>().is_ok()
        || (host.len() <= 253
            && host.trim_end_matches('.').split('.').all(|label| {
                !label.is_empty()
                    && label.len() <= 63
                    && !label.starts_with('-')
                    && !label.ends_with('-')
                    && label
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
            })
            && !host.ends_with(".."))
}
fn socket(host: &str, port: u16) -> String {
    if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}
impl ForwardRule {
    pub fn validate(&self) -> Result<(), CoreError> {
        let fail = |s: &str| Err(CoreError::Validation(s.into()));
        if self.id == 0
            || self.profile_id.trim().is_empty()
            || !self.ssh_endpoint.starts_with("ssh://")
        {
            return fail("请选择 SSH 主机");
        }
        if self.name.trim().is_empty()
            || self.name.chars().count() > 80
            || self.name.chars().any(char::is_control)
        {
            return fail("请填写 1 到 80 个字符的规则名称");
        }
        if self.bind_host != "localhost" && self.bind_host.parse::<IpAddr>().is_err() {
            return fail("监听地址须为 IP 地址或 localhost");
        }
        if self.bind_port == 0 {
            return fail("监听端口应在 1 到 65535 之间");
        }
        if self.kind != ForwardKind::Dynamic {
            if !valid_destination(&self.target_host) {
                return fail("请输入有效的目标主机名或 IP 地址");
            }
            if self.target_port == 0 {
                return fail("目标端口应在 1 到 65535 之间");
            }
        } else if !self.target_host.is_empty() || self.target_port != 0 {
            return fail("动态代理无需指定目标");
        }
        Ok(())
    }
    pub fn is_loopback(&self) -> bool {
        self.bind_host == "localhost"
            || self
                .bind_host
                .parse::<IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
    }
    pub fn listener(&self) -> String {
        socket(&self.bind_host, self.bind_port)
    }
    pub fn target(&self) -> String {
        if self.kind == ForwardKind::Dynamic {
            "SOCKS 4/5".into()
        } else {
            socket(&self.target_host, self.target_port)
        }
    }
    pub fn specification(&self) -> Result<String, CoreError> {
        self.validate()?;
        if self.kind == ForwardKind::Dynamic {
            Ok(self.listener())
        } else {
            Ok(format!("{}:{}", self.listener(), self.target()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn forward_specs_are_validated_and_unambiguous() {
        let mut rule = ForwardRule {
            id: 1,
            name: "数据库".into(),
            profile_id: "dev".into(),
            ssh_endpoint: "ssh://lin@host:22".into(),
            kind: ForwardKind::Local,
            bind_host: "127.0.0.1".into(),
            bind_port: 15432,
            target_host: "db.internal".into(),
            target_port: 5432,
        };
        assert_eq!(
            rule.specification().unwrap(),
            "127.0.0.1:15432:db.internal:5432"
        );
        assert!(rule.is_loopback());
        rule.bind_host = "::1".into();
        rule.target_host = "2001:db8::1".into();
        rule.kind = ForwardKind::Remote;
        assert_eq!(
            rule.specification().unwrap(),
            "[::1]:15432:[2001:db8::1]:5432"
        );
        for invalid in [
            "",
            "-oProxyCommand",
            "host:123",
            "test..",
            "a b",
            "x/y",
            "x\nz",
            "$(x)",
            "user@host",
        ] {
            rule.target_host = invalid.into();
            assert!(rule.specification().is_err());
        }
        rule.kind = ForwardKind::Dynamic;
        rule.target_host.clear();
        rule.target_port = 0;
        assert_eq!(rule.specification().unwrap(), "[::1]:15432");
        rule.bind_host = "0.0.0.0".into();
        assert!(!rule.is_loopback());
        rule.bind_port = 0;
        assert!(rule.validate().is_err());
    }
}
