//! [Claude] The checks of the addresses that Chrome loads: only `http` and `https`, and only hosts on the public
//! [Claude] internet, so that a page cannot make Claude read the router, Syncthing, the CDP port of the bills browser or
//! [Claude] anything else on the home network or the tailnet.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs as _};
use url::{Host, Url};

/// [Claude] Represents which addresses may be loaded: the public internet, and, for the tests only, the ports of
/// [Claude] `allowed_loopback_ports` on the loopback address, where the tests serve their pages.
#[derive(Clone, Debug, Default)]
pub struct AddressPolicy {
    pub allowed_loopback_ports: Vec<u16>,
}

impl AddressPolicy {
    /// [Claude] Checks an address before it is loaded, resolving its host name, and returns why it is refused.
    pub fn check_url(&self, address: &str) -> Result<Url, String> {
        let url = Url::parse(address).map_err(|e| format!("The address {address} is not a valid address ({e})."))?;
        if url.scheme() != "http" && url.scheme() != "https" {
            return Err(format!("The address {address} is refused: only http and https addresses can be loaded."));
        }
        let port = url.port_or_known_default().unwrap_or(80);
        let ips: Vec<IpAddr> = match url.host() {
            None => return Err(format!("The address {address} has no host.")),
            Some(Host::Ipv4(ip)) => vec![IpAddr::V4(ip)],
            Some(Host::Ipv6(ip)) => vec![IpAddr::V6(ip)],
            Some(Host::Domain(name)) => match (name, port).to_socket_addrs() {
                Ok(addresses) => addresses.map(|a| a.ip()).collect(),
                Err(_) => return Err(format!("The host {name} of the address {address} can't be found.")),
            },
        };
        if ips.is_empty() {
            return Err(format!("The host of the address {address} can't be found."));
        }
        for ip in ips {
            if !self.allows(SocketAddr::new(ip, port)) {
                return Err(format!(
                    "The address {address} is refused: its host is at {ip}, which is not on the public internet."
                ));
            }
        }
        Ok(url)
    }

    /// [Claude] Returns whether content may come from `address`.
    pub fn allows(&self, address: SocketAddr) -> bool {
        if address.ip().is_loopback() && self.allowed_loopback_ports.contains(&address.port()) {
            return true;
        }
        is_public(address.ip())
    }
}

/// [Claude] Returns whether `ip` is an address on the public internet: none of loopback, the private and shared ranges
/// [Claude] (the tailnet is in 100.64.0.0/10), link-local, multicast, and the ranges reserved for documentation,
/// [Claude] benchmarks and the future.
pub fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => is_public_v4(ip),
        IpAddr::V6(ip) => match ip.to_ipv4_mapped() {
            Some(v4) => is_public_v4(v4),
            None => is_public_v6(ip),
        },
    }
}

fn is_public_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    !(a == 0
        || a == 10
        || a == 127
        || (a == 100 && (64..128).contains(&b))
        || (a == 169 && b == 254)
        || (a == 172 && (16..32).contains(&b))
        || (a == 192 && b == 0 && c == 0)
        || (a == 192 && b == 0 && c == 2)
        || (a == 192 && b == 168)
        || (a == 198 && (18..20).contains(&b))
        || (a == 198 && b == 51 && c == 100)
        || (a == 203 && b == 0 && c == 113)
        || a >= 224)
}

fn is_public_v6(ip: Ipv6Addr) -> bool {
    let first = ip.segments()[0];
    !(ip.is_unspecified()
        || ip.is_loopback()
        || (first & 0xfe00) == 0xfc00
        || (first & 0xffc0) == 0xfe80
        || (first & 0xff00) == 0xff00
        || (first == 0x2001 && ip.segments()[1] == 0x0db8)
        // [Claude] Refuse the IPv4-compatible and NAT64 forms too, because they can carry a private IPv4 address.
        || ip.segments()[..6].iter().all(|&s| s == 0)
        || (first == 0x0064 && ip.segments()[1] == 0xff9b))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_and_special_addresses_are_not_public() {
        for ip in [
            "127.0.0.1",
            "10.1.2.3",
            "192.168.1.1",
            "172.16.0.1",
            "172.31.255.255",
            "100.100.1.2",
            "169.254.1.1",
            "0.0.0.0",
            "224.0.0.1",
            "255.255.255.255",
            "::1",
            "::",
            "fd7a:115c:a1e0::1",
            "fe80::1",
            "::ffff:192.168.1.1",
            "::ffff:127.0.0.1",
            "64:ff9b::a00:1",
            "2001:db8::1",
        ] {
            assert!(!is_public(ip.parse().unwrap()), "{ip} counts as public");
        }
        for ip in ["8.8.8.8", "172.32.0.1", "100.128.0.1", "2a00:1450:400e::200e", "::ffff:8.8.8.8"] {
            assert!(is_public(ip.parse().unwrap()), "{ip} does not count as public");
        }
    }

    #[test]
    fn only_http_and_https_on_public_hosts_are_allowed() {
        let policy = AddressPolicy::default();
        assert!(policy.check_url("file:///etc/passwd").unwrap_err().contains("only http and https"));
        assert!(policy.check_url("http://127.0.0.1:9230/json").unwrap_err().contains("not on the public internet"));
        assert!(policy.check_url("http://localhost/").unwrap_err().contains("not on the public internet"));
        assert!(policy.check_url("http://[::1]/").unwrap_err().contains("not on the public internet"));
        assert!(policy.check_url("http://192.168.1.1/").unwrap_err().contains("not on the public internet"));
        assert!(policy.check_url("not an address").unwrap_err().contains("not a valid address"));
        assert!(policy.check_url("http://8.8.8.8/").is_ok());
    }

    #[test]
    fn allowed_loopback_ports_are_allowed_and_no_others() {
        let policy = AddressPolicy { allowed_loopback_ports: vec![8123] };
        assert!(policy.check_url("http://127.0.0.1:8123/page").is_ok());
        assert!(policy.check_url("http://127.0.0.1:8124/page").is_err());
    }
}
