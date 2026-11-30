use std::net::{IpAddr, Ipv4Addr};

pub(crate) fn broadcast_targets() -> Vec<IpAddr> {
    let mut targets = vec![IpAddr::V4(Ipv4Addr::BROADCAST)];
    #[cfg(any(unix, windows))]
    append_broadcasts(&mut targets);
    targets
}

#[cfg(any(unix, windows))]
fn push_target(targets: &mut Vec<IpAddr>, native_address: u32) {
    let ip = IpAddr::V4(Ipv4Addr::from(native_address.to_ne_bytes()));
    if targets.len() < 32 && !targets.contains(&ip) {
        targets.push(ip);
    }
}

#[cfg(unix)]
fn append_broadcasts(targets: &mut Vec<IpAddr>) {
    let mut head = std::ptr::null_mut();
    // SAFETY: getifaddrs returns an owned linked list. The addresses remain valid until freeifaddrs.
    unsafe {
        if libc::getifaddrs(&mut head) == 0 {
            let mut next = head;
            while let Some(interface) = next.as_ref() {
                next = interface.ifa_next;
                let flags = interface.ifa_flags as libc::c_int;
                if flags & (libc::IFF_UP | libc::IFF_BROADCAST) != (libc::IFF_UP | libc::IFF_BROADCAST)
                    || flags & (libc::IFF_LOOPBACK | libc::IFF_POINTOPOINT) != 0
                {
                    continue;
                }
                let (Some(addr), Some(mask)) = (interface.ifa_addr.as_ref(), interface.ifa_netmask.as_ref()) else {
                    continue;
                };
                if addr.sa_family as libc::c_int != libc::AF_INET || mask.sa_family as libc::c_int != libc::AF_INET {
                    continue;
                }
                let addr = interface.ifa_addr.cast::<libc::sockaddr_in>().read().sin_addr.s_addr;
                let mask = interface.ifa_netmask.cast::<libc::sockaddr_in>().read().sin_addr.s_addr;
                if mask == 0 || (!mask).count_ones() < 2 {
                    continue;
                }
                push_target(targets, addr | !mask);
            }
            libc::freeifaddrs(head);
        }
    }
}

#[cfg(windows)]
fn append_broadcasts(targets: &mut Vec<IpAddr>) {
    use windows_sys::Win32::Foundation::ERROR_BUFFER_OVERFLOW;
    use windows_sys::Win32::NetworkManagement::{IpHelper::*, Ndis::IfOperStatusUp};
    use windows_sys::Win32::Networking::WinSock::{AF_INET, SOCKADDR_IN};

    let mut size = 15_360u32;
    let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
    for _ in 0..3 {
        if size > 1024 * 1024 {
            return;
        }
        let mut buffer = vec![0u64; (size as usize).div_ceil(8)];
        let mut head = buffer.as_mut_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
        // SAFETY: The aligned buffer has at least size bytes. Windows fills it with linked records
        // and address pointers that remain valid while the buffer is alive.
        unsafe {
            let status = GetAdaptersAddresses(u32::from(AF_INET), flags, std::ptr::null(), head, &mut size);
            if status == ERROR_BUFFER_OVERFLOW {
                continue;
            }
            if status != 0 {
                return;
            }
            while let Some(adapter) = head.as_ref() {
                head = adapter.Next;
                if adapter.OperStatus != IfOperStatusUp
                    || matches!(adapter.IfType, IF_TYPE_SOFTWARE_LOOPBACK | IF_TYPE_PPP | IF_TYPE_TUNNEL)
                {
                    continue;
                }
                let mut next = adapter.FirstUnicastAddress;
                while let Some(unicast) = next.as_ref() {
                    next = unicast.Next;
                    let prefix = unicast.OnLinkPrefixLength;
                    if !(1..=30).contains(&prefix)
                        || unicast.Address.iSockaddrLength < std::mem::size_of::<SOCKADDR_IN>() as i32
                        || unicast.Address.lpSockaddr.as_ref().is_none_or(|addr| addr.sa_family != AF_INET)
                    {
                        continue;
                    }
                    let addr = &*unicast.Address.lpSockaddr.cast::<SOCKADDR_IN>();
                    let mask = (u32::MAX >> prefix).to_be();
                    push_target(targets, addr.sin_addr.S_un.S_addr | mask);
                }
            }
        }
        return;
    }
}
