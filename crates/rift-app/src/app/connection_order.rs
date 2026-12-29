//! Sort the visible name in the same way in connection pickers and the library.
use std::cmp::Ordering;

#[derive(PartialEq, Eq)]
pub(super) struct ConnectionName(String);

impl ConnectionName {
    pub(super) fn new(label: &str) -> Self {
        Self(label.to_lowercase())
    }
}

impl PartialOrd for ConnectionName {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for ConnectionName {
    fn cmp(&self, other: &Self) -> Ordering {
        // Compare a complete login before the host. Comparing the '@' itself
        // against a digit would put ifly3@host before ifly@host.
        let split = |s: &Self| s.0.find('@').unwrap_or(s.0.len());
        let (login, address) = self.0.split_at(split(self));
        let (other_login, other_address) = other.0.split_at(split(other));
        natural_cmp(login.as_bytes(), other_login.as_bytes())
            .then_with(|| natural_cmp(address.as_bytes(), other_address.as_bytes()))
    }
}

// Compare decimal runs by significant length, then digits. No integer limit
// on host suffixes. Fewer leading zeros win when the values are equal.
fn number(bytes: &[u8]) -> (usize, &[u8], usize) {
    let n = bytes.iter().take_while(|b| b.is_ascii_digit()).count();
    let zeros = bytes[..n].iter().take_while(|&&b| b == b'0').count();
    (n - zeros, &bytes[zeros..n], n)
}

fn natural_cmp(mut left: &[u8], mut right: &[u8]) -> Ordering {
    while let (Some(&a), Some(&b)) = (left.first(), right.first()) {
        if a.is_ascii_digit() && b.is_ascii_digit() {
            let lhs = number(left);
            let rhs = number(right);
            match lhs.cmp(&rhs) {
                Ordering::Equal => {
                    left = &left[lhs.2..];
                    right = &right[rhs.2..];
                }
                order => return order,
            }
        } else if a == b {
            left = &left[1..];
            right = &right[1..];
        } else {
            return a.cmp(&b);
        }
    }
    left.len().cmp(&right.len())
}

#[cfg(test)]
mod tests {
    use super::ConnectionName;

    #[test]
    fn login_then_numeric_hosts_ports_and_labels() {
        let mut names = [
            "ifly10@host",
            "ifly3@198.51.100.103",
            "ifly@198.51.100.103",
            "ifly2@host",
            "IFLY@192.0.2.103:220",
            "ifly@192.0.2.103:22",
            "ifly@192.0.2.9",
            "ifly@192.0.2.103",
            "ifly",
        ];
        names.sort_by_cached_key(|name| ConnectionName::new(name));
        assert_eq!(
            names,
            [
                "ifly",
                "ifly@192.0.2.9",
                "ifly@192.0.2.103",
                "ifly@192.0.2.103:22",
                "IFLY@192.0.2.103:220",
                "ifly@198.51.100.103",
                "ifly2@host",
                "ifly3@198.51.100.103",
                "ifly10@host",
            ]
        );
        let mut hosts = [
            "节点10",
            "节点02",
            "节点2",
            "节点10000000000000000000000",
            "节点",
        ];
        hosts.sort_by_cached_key(|name| ConnectionName::new(name));
        assert_eq!(
            hosts,
            [
                "节点",
                "节点2",
                "节点02",
                "节点10",
                "节点10000000000000000000000"
            ]
        );
    }
}
