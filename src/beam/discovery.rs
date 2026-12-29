use mdns_sd::{ServiceDaemon, ServiceEvent, ServiceInfo};
use std::io;
use std::net::IpAddr;
use std::time::Duration;

/// mDNS service type used by ParchBeam.
pub const SERVICE_TYPE: &str = "_parchbeam._udp.local.";
/// Wire protocol version carried in the TXT record.
pub const PROTOCOL_VERSION: &str = "1";

/// A beam sender discovered on the LAN.
#[derive(Debug, Clone)]
pub struct DiscoveryInfo {
    /// Instance name, e.g. `ParchBeam on old-pc`.
    pub instance_name: String,
    pub hostname: String,
    pub addr: IpAddr,
    pub port: u16,
    pub properties: Vec<(String, String)>,
}

impl DiscoveryInfo {
    pub fn property(&self, key: &str) -> Option<&str> {
        self.properties
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }
}

/// Advertises this host as a beam sender. Returns the daemon to keep alive
/// for the duration of the session (drop it to stop advertising).
pub fn advertise(
    instance_name: &str,
    hostname: &str,
    port: u16,
    discovery_token: &str,
) -> io::Result<ServiceDaemon> {
    let daemon = ServiceDaemon::new()
        .map_err(|e| io::Error::new(io::ErrorKind::Other, format!("mDNS daemon: {}", e)))?;

    // mDNS hostnames must end in ".local."; normalize if the caller passed a
    // bare machine name.
    let hostname = if hostname.ends_with(".local.") {
        hostname.to_string()
    } else {
        format!("{}.local.", hostname)
    };

    let props = [
        ("protocol_version", PROTOCOL_VERSION),
        ("discovery_token", discovery_token),
    ];
    // Passing an empty address set plus `enable_addr_auto()` lets the daemon
    // advertise every interface address on this host.
    let info = ServiceInfo::new(SERVICE_TYPE, instance_name, &hostname, (), port, &props[..])
        .map_err(|e| io::Error::new(io::ErrorKind::Other, format!("mDNS service info: {}", e)))?
        .enable_addr_auto();

    daemon
        .register(info)
        .map_err(|e| io::Error::new(io::ErrorKind::Other, format!("mDNS register: {}", e)))?;
    Ok(daemon)
}

/// Browses the LAN for beam senders for up to `timeout`. Returns the first
/// discovered sender.
pub fn discover_one(timeout: Duration) -> io::Result<DiscoveryInfo> {
    let daemon = ServiceDaemon::new()
        .map_err(|e| io::Error::new(io::ErrorKind::Other, format!("mDNS daemon: {}", e)))?;
    let receiver = daemon
        .browse(SERVICE_TYPE)
        .map_err(|e| io::Error::new(io::ErrorKind::Other, format!("mDNS browse: {}", e)))?;

    let deadline = std::time::Instant::now() + timeout;
    while std::time::Instant::now() < deadline {
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        match receiver.recv_timeout(remaining) {
            Ok(ServiceEvent::ServiceResolved(info)) => {
                let instance_name = info
                    .get_fullname()
                    .trim_end_matches(&format!(".{}", SERVICE_TYPE))
                    .to_string();
                let addr = pick_address(info.get_addresses().iter().copied()).ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::AddrNotAvailable,
                        "no connectable address for discovered peer",
                    )
                })?;
                let properties = info
                    .get_properties()
                    .iter()
                    .map(|p| (p.key().to_string(), p.val_str().to_string()))
                    .collect();
                return Ok(DiscoveryInfo {
                    instance_name,
                    hostname: info.get_hostname().to_string(),
                    addr,
                    port: info.get_port(),
                    properties,
                });
            }
            Ok(ServiceEvent::SearchStopped(_)) => break,
            Ok(_) | Err(_) => continue,
        }
    }
    Err(io::Error::new(
        io::ErrorKind::TimedOut,
        "no ParchBeam sender discovered on the LAN",
    ))
}

/// Picks a connectable address from a peer: IPv4 first (most reliable on a
/// LAN), then globally-scoped IPv6, and never IPv6 link-local (fe80::/10)
/// which is only valid on the same interface and needs a scope id.
fn pick_address(addrs: impl IntoIterator<Item = IpAddr>) -> Option<IpAddr> {
    let mut v4 = None;
    let mut v6_global = None;
    for addr in addrs {
        if addr.is_ipv4() {
            v4.get_or_insert(addr);
        } else if let IpAddr::V6(v6) = addr {
            if is_global_v6(&v6) {
                v6_global.get_or_insert(addr);
            }
        }
    }
    v4.or(v6_global)
}

/// True for IPv6 addresses usable across the LAN: not unspecified, loopback,
/// link-local (fe80::/10) or multicast.
fn is_global_v6(v6: &std::net::Ipv6Addr) -> bool {
    !v6.is_unspecified()
        && !v6.is_loopback()
        && !v6.is_multicast()
        && (v6.segments()[0] & 0xffc0) != 0xfe80
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn service_type_format() {
        assert!(SERVICE_TYPE.starts_with('_'));
        assert!(SERVICE_TYPE.ends_with(".local."));
    }

    #[test]
    fn pick_address_prefers_ipv4() {
        let v4: IpAddr = "192.168.1.5".parse().unwrap();
        let v6_ll: IpAddr = "fe80::1".parse().unwrap();
        let v6_global: IpAddr = "2001:db8::1".parse().unwrap();
        assert_eq!(pick_address(vec![v6_ll, v4, v6_global]), Some(v4));
        assert_eq!(pick_address(vec![v6_ll, v6_global]), Some(v6_global));
        assert_eq!(pick_address(vec![v6_ll]), None);
    }
}
