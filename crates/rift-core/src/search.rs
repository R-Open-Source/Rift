//! One matcher for the connection library and the session picker. A smaller
//! rank is better. A profile's label, actual endpoint and aliases are searched
//! separately so the tail of one field can't complete a word in another.
use crate::{ConnectionConfig, ConnectionProfile};
use std::path::Path;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct SearchRank {
    pub metadata_only: bool,
    cost: usize,
}

pub struct ConnectionSearch {
    terms: Vec<String>,
}

const METADATA: usize = 100;

impl ConnectionSearch {
    pub fn new(query: &str) -> Self {
        Self {
            terms: query.split_whitespace().map(str::to_lowercase).collect(),
        }
    }

    pub fn profile(&self, profile: &ConnectionProfile) -> Option<SearchRank> {
        self.session(Some(profile), "", "")
    }

    /// Each space-separated word must match. Different words can refer to the
    /// connection, its group, or the title of the open tab at the same time.
    pub fn session(
        &self,
        profile: Option<&ConnectionProfile>,
        title: &str,
        detail: &str,
    ) -> Option<SearchRank> {
        if self.terms.is_empty() {
            return Some(SearchRank::default());
        }
        let mut best = vec![usize::MAX; self.terms.len()];
        let mut field = |text: &str, penalty: usize| {
            if text.is_empty() {
                return;
            }
            let text = text.to_lowercase();
            for (term, cost) in self.terms.iter().zip(&mut best) {
                if penalty < *cost
                    && let Some(distance) = match_term(&text, term)
                {
                    *cost = (*cost).min(distance + penalty);
                }
            }
        };
        field(title, 0);
        field(detail, 4);
        if let Some(p) = profile {
            field(p.display_name(), 0);
            field(&p.endpoint_summary(), 4);
            field(p.kind().short_label(), 3);
            match &p.config {
                ConnectionConfig::Ssh(ssh) => {
                    field(&ssh.host, 1);
                    field(&ssh.username, 2);
                }
                ConnectionConfig::Sftp(sftp) => {
                    field(&sftp.host, 1);
                    field(&sftp.username, 2);
                }
                ConnectionConfig::Smb(smb) => {
                    field(&smb.host, 1);
                    field(smb.username.as_deref().unwrap_or_default(), 2);
                    field(&smb.share, 1);
                }
                ConnectionConfig::S3(s3) => field(&s3.bucket, 1),
                ConnectionConfig::LocalTerminal(local) => {
                    let shell = crate::resolve_default_shell(local);
                    if let Some(name) = Path::new(&shell).file_name() {
                        field(&name.to_string_lossy(), 1);
                    }
                    if p.id == "local-default" {
                        field("本机终端 本地终端 local shell", 3);
                    }
                }
            }
            if let Some(group) = &p.group {
                field(group, METADATA);
            }
            for tag in &p.tags {
                field(tag, METADATA);
            }
        }
        if best.contains(&usize::MAX) {
            return None;
        }
        Some(SearchRank {
            metadata_only: best.iter().all(|&cost| cost >= METADATA),
            cost: best.into_iter().sum(),
        })
    }
}

fn match_term(text: &str, term: &str) -> Option<usize> {
    if text == term {
        return Some(0);
    }
    if let Some(rest) = text.strip_prefix(term) {
        // Prefer "ops@host" to "ops2@host" for the login name "ops".
        return Some(if rest.starts_with('@') { 1 } else { 6 });
    }
    if let Some(start) = text.find(term) {
        return Some(if text[..start].ends_with(|c: char| !c.is_alphanumeric()) {
            10
        } else {
            15
        });
    }
    // Explicit quick-connect destinations must never be redirected by a
    // scattered character match. Numeric searches may omit address dots,
    // but a different IP containing scattered digits isn't a good match.
    if term.contains('@') || term.contains("://") {
        return None;
    }
    if term.chars().all(|c| c.is_ascii_digit() || c == '.') {
        return (text.contains('.') && text.replace('.', "").contains(term)).then_some(20);
    }

    // A trailing account digit belongs to the username. Do not match
    // "ops3" by borrowing a stray 3 from "ops@10.0.0.103".
    if let Some((login, host)) = text.rsplit_once('@') {
        let prefix = term.trim_end_matches(|c: char| c.is_ascii_digit());
        let suffix = &term[prefix.len()..];
        if !prefix.is_empty()
            && suffix.len() >= 2
            && host.contains(suffix)
            && let Some(cost) = abbreviation(login, prefix)
        {
            return Some(cost + 5);
        }
        return abbreviation(login, term)
            .into_iter()
            .chain(abbreviation(host, term))
            .min();
    }
    abbreviation(text, term)
}

fn abbreviation(text: &str, term: &str) -> Option<usize> {
    // Ordered abbreviation, e.g. "nva103" or "开服". Bound the gaps so
    // short abbreviations don't match unrelated parts of a long URI.
    let mut chars = text.chars();
    let mut gaps = 0;
    for (i, ch) in term.chars().enumerate() {
        let skip = chars.position(|c| c == ch)?;
        if i == 0 {
            gaps += skip.min(8);
        } else {
            if skip > 24 {
                return None;
            }
            gaps += skip;
        }
    }
    Some(25 + gaps.min(60))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ProfileStore, ProtocolKind, parse_quick_uri};

    fn profile(name: &str, uri: &str) -> ConnectionProfile {
        let mut p = parse_quick_uri(uri).unwrap();
        p.name = name.into();
        p.group = Some("NovaLab".into());
        p.tags = vec!["开发环境".into()];
        p
    }

    #[test]
    fn rank_login_and_host_before_group_hits_in_both_case_and_spaced_search() {
        let mut store = ProfileStore::new_in_memory();
        for p in [
            profile("Artifacts", "s3://example-bucket"),
            profile("ops3@192.0.2.103", "ssh://ops3@192.0.2.103"),
            profile("ops@192.0.2.103", "ssh://ops@192.0.2.103"),
            profile("构建服务器", "ssh://demo@build-host.internal:2022"),
        ] {
            store.add(p).unwrap();
        }
        let labels = |q: &str| {
            store
                .filter(None, q)
                .into_iter()
                .map(|p| p.name.as_str())
                .collect::<Vec<_>>()
        };
        assert_eq!(labels("oPs"), ["ops@192.0.2.103", "ops3@192.0.2.103"]);
        assert_eq!(labels("op3 02103"), ["ops3@192.0.2.103"]);
        assert_eq!(labels("  103  OP3 NvLb  "), ["ops3@192.0.2.103"]);
        assert_eq!(labels("构服 2022 开环"), ["构建服务器"]);
        assert_eq!(labels("bldhst"), ["构建服务器"]);
        assert_eq!(labels("19202103").len(), 2);
        assert_eq!(labels("NOVA").len(), 4);
        assert_eq!(store.filter(Some(ProtocolKind::S3), "nova").len(), 1);
        assert!(labels("2022 103").is_empty());
        assert!(labels("ops3@192.0.22.103").is_empty());
        assert!(labels("发开").is_empty());
        assert_eq!(labels("  ")[0], "Artifacts");
    }

    #[test]
    fn secondary_matches_cannot_displace_direct_or_partial_names() {
        let direct = profile("nova@host", "ssh://nova@host");
        let partial = profile("nova3@host", "ssh://nova@host");
        let storage = profile("Artifacts", "s3://example-bucket");
        let q = ConnectionSearch::new("nova");
        let a = q.profile(&direct).unwrap();
        let b = q.profile(&partial).unwrap();
        let c = q.profile(&storage).unwrap();
        assert!(a < b && b < c && !a.metadata_only && c.metadata_only);
        assert!(
            ConnectionSearch::new("发版 端")
                .session(None, "发版", "终端")
                .is_some()
        );
        let mut data = storage;
        data.notes = "not-searchable".into();
        assert!(
            ConnectionSearch::new("not-searchable")
                .profile(&data)
                .is_none()
        );
    }
}
