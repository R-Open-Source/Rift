//! Limit the encrypted candidate list *after* reserving space for usable
//! public mappings and IPv6. Never guess TCP addresses from UDP observations.
use std::net::{IpAddr, SocketAddr};

pub(crate) fn local(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(ip) => {
            ip.is_private()
                || ip.is_loopback()
                || u32::from(ip) >> 22 == u32::from(std::net::Ipv4Addr::new(100, 64, 0, 0)) >> 22
        }
        IpAddr::V6(ip) => ip.is_unique_local() || ip.is_loopback(),
    }
}
pub(crate) fn usable(addr: SocketAddr, loopback: bool) -> bool {
    let ip = addr.ip().to_canonical();
    if addr.port() == 0
        || ip.is_unspecified()
        || ip.is_multicast()
        || (ip.is_loopback() && !loopback)
    {
        return false;
    }
    match ip {
        IpAddr::V4(ip) => {
            let [a, b, _, _] = ip.octets();
            !ip.is_link_local()
                && !ip.is_documentation()
                && !matches!(a, 0 | 240..=255)
                && !(a == 198 && (b == 18 || b == 19))
        }
        IpAddr::V6(ip) => {
            !ip.is_unicast_link_local() && (ip.segments()[0] != 0x2001 || ip.segments()[1] != 0xdb8)
        }
    }
}

pub(crate) fn candidates(
    addrs: impl IntoIterator<Item = SocketAddr>,
    mapped: Option<SocketAddr>,
    loopback: bool,
) -> Vec<SocketAddr> {
    let mut result: Vec<_> = addrs
        .into_iter()
        .chain(mapped)
        .filter(|a| usable(*a, loopback))
        .collect();
    result.sort_unstable_by_key(|a| (Some(*a) != mapped, local(a.ip()), a.is_ipv4(), *a));
    result.dedup();
    result.truncate(16);
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn public_mapping_and_ipv6_survive_a_long_adapter_list() {
        let public = "93.184.216.34:3000".parse().unwrap();
        let v6 = "[2606:4700:4700::1111]:8000".parse().unwrap();
        let mut addrs: Vec<SocketAddr> = (1..=24).map(|i| ([10, 0, 0, i], 3000).into()).collect();
        addrs.extend([public, v6]);
        let best = candidates(addrs, Some(public), false);
        assert_eq!(best.len(), 16);
        assert_eq!(&best[..2], &[public, v6]);
        for addr in [
            "127.0.0.1:70",
            "[::ffff:127.0.0.1]:70",
            "[::]:60",
            "192.168.1.1:0",
            "198.18.1.5:3000",
            "169.254.1.2:3",
        ] {
            assert!(!usable(addr.parse().unwrap(), false));
        }
    }
}
