//! Which networks this computer is on, leaving out VPNs and virtual adapters.
use std::net::Ipv4Addr;

#[derive(Debug, Clone, PartialEq)]
pub struct Network {
    pub name: String,
    pub ip: Ipv4Addr,
    pub broadcast: Ipv4Addr,
    pub prefix: u32,
    pub wifi: bool,
}

fn network(name: String, ip: Ipv4Addr, prefix: u32, wifi: bool) -> Option<Network> {
    if !(ip.is_private() || ip.is_link_local()) || !(8..=30).contains(&prefix) {
        return None;
    }
    let host = u32::MAX >> prefix;
    Some(Network { name, ip, broadcast: Ipv4Addr::from(u32::from(ip) | host), prefix, wifi })
}

impl Network {
    /// Whether an address is on this network, so that no router lies in between.
    pub fn contains(&self, ip: Ipv4Addr) -> bool {
        (u32::from(ip) ^ u32::from(self.ip)) >> (32 - self.prefix) == 0
    }
}

/// The address under which the other laptop most likely reaches this one.
pub fn main_address() -> Option<Ipv4Addr> {
    let nets = home_networks();
    // Connecting a UDP socket sends nothing, but picks the way out. The target is reserved for examples.
    let out = std::net::UdpSocket::bind("0.0.0.0:0").ok().and_then(|s| {
        s.connect("192.0.2.1:9").ok()?;
        s.local_addr().ok()
    });
    nets.iter().find(|n| out.is_some_and(|o| o.ip() == n.ip)).or(nets.first()).map(|n| n.ip)
}

#[cfg(windows)]
pub fn home_networks() -> Vec<Network> {
    use windows::Win32::NetworkManagement::IpHelper::*;
    use windows::Win32::NetworkManagement::Ndis::IfOperStatusUp;
    use windows::Win32::Networking::WinSock::{AF_INET, SOCKADDR_IN};
    const ETHERNET: u32 = 6;
    const WIFI: u32 = 71;
    let mut out = vec![];
    let mut size = 32 * 1024u32;
    let mut buf = vec![0u64; size as usize / 8];
    let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
    let mut err = 111;
    for _ in 0..3 {
        err = unsafe { GetAdaptersAddresses(AF_INET.0 as u32, flags, None, Some(buf.as_mut_ptr().cast()), &mut size) };
        if err != 111 {
            break;
        }
        buf.resize(size as usize / 8 + 1, 0);
    }
    if err != 0 {
        return out;
    }
    let mut p = buf.as_ptr() as *const IP_ADAPTER_ADDRESSES_LH;
    while let Some(a) = unsafe { p.as_ref() } {
        p = a.Next;
        if a.OperStatus != IfOperStatusUp || !matches!(a.IfType, ETHERNET | WIFI) {
            continue;
        }
        // Bit 0 is "HardwareInterface": false for VPN and virtual machine adapters. They pose as Ethernet,
        // so a virtual Wi-Fi adapter can only be this laptop's own hotspot.
        let mut row = MIB_IF_ROW2 { InterfaceLuid: a.Luid, ..Default::default() };
        let known = unsafe { GetIfEntry2(&mut row) }.0 == 0;
        if !known || (a.IfType == ETHERNET && row.InterfaceAndOperStatusFlags._bitfield & 1 == 0) {
            continue;
        }
        let name = unsafe { a.FriendlyName.to_string() }.unwrap_or_default();
        let mut u = a.FirstUnicastAddress;
        while let Some(x) = unsafe { u.as_ref() } {
            u = x.Next;
            let Some(sa) = (unsafe { (x.Address.lpSockaddr as *const SOCKADDR_IN).as_ref() }) else { continue };
            let ip = Ipv4Addr::from(unsafe { sa.sin_addr.S_un.S_addr }.to_ne_bytes());
            out.extend(network(name.clone(), ip, x.OnLinkPrefixLength as u32, a.IfType == WIFI));
        }
    }
    out
}

#[cfg(target_os = "macos")]
pub fn home_networks() -> Vec<Network> {
    let mut out = vec![];
    let mut list = std::ptr::null_mut();
    if unsafe { libc::getifaddrs(&mut list) } != 0 {
        return out;
    }
    let mut p = list;
    while let Some(a) = unsafe { p.as_ref() } {
        p = a.ifa_next;
        let name = unsafe { std::ffi::CStr::from_ptr(a.ifa_name) }.to_string_lossy().into_owned();
        let up = a.ifa_flags as i32 & libc::IFF_UP != 0;
        // Wi-Fi and Ethernet are always en0, en1, ...; VPNs, bridges and AirDrop are not.
        if !up || !name.starts_with("en") || a.ifa_addr.is_null() || a.ifa_netmask.is_null() {
            continue;
        }
        if unsafe { (*a.ifa_addr).sa_family } as i32 != libc::AF_INET {
            continue;
        }
        let addr = |s: *mut libc::sockaddr| Ipv4Addr::from(unsafe { (*(s as *const libc::sockaddr_in)).sin_addr.s_addr }.to_ne_bytes());
        let prefix = u32::from(addr(a.ifa_netmask)).count_ones();
        out.extend(network(name, addr(a.ifa_addr), prefix, false));
    }
    unsafe { libc::freeifaddrs(list) };
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn broadcast_addresses() {
        let b = |ip: [u8; 4], p| network(String::new(), ip.into(), p, false).map(|n| n.broadcast.octets());
        assert_eq!(b([192, 168, 1, 7], 24), Some([192, 168, 1, 255]));
        assert_eq!(b([10, 1, 2, 3], 22), Some([10, 1, 3, 255]));
        assert_eq!(b([8, 8, 8, 8], 24), None);
        assert_eq!(b([26, 1, 2, 3], 8), None);
    }

    #[test]
    fn same_network_or_not() {
        let n = network(String::new(), [192, 168, 27, 142].into(), 24, false).unwrap();
        assert!(n.contains([192, 168, 27, 9].into()));
        assert!(!n.contains([192, 168, 2, 9].into()));
        let n = network(String::new(), [10, 1, 2, 3].into(), 22, false).unwrap();
        assert!(n.contains([10, 1, 0, 1].into()) && !n.contains([10, 1, 4, 1].into()));
    }
}
