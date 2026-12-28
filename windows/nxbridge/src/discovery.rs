//! Finds consoles in the local network.
//!
//! An answer proves nothing about who sent it. Only a connection does.

use std::io;
use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::ptr::null_mut;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{ERROR_BUFFER_OVERFLOW, ERROR_SUCCESS};
use windows_sys::Win32::NetworkManagement::IpHelper::{
    GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_MULTICAST, GetAdaptersAddresses,
    IF_TYPE_ETHERNET_CSMACD, IF_TYPE_IEEE80211, IP_ADAPTER_ADDRESSES_LH,
};
use windows_sys::Win32::NetworkManagement::Ndis::IfOperStatusUp;
use windows_sys::Win32::Networking::WinSock::{AF_INET, SOCKADDR_IN};

use crate::PORT;

const QUESTION: &[u8; 16] = b"NXBRIDGE-FIND-1\0";
const ANSWER: &[u8; 16] = b"NXBRIDGE-HERE-1\0";
/// More answers than this are not from consoles.
const MAX_FOUND: usize = 4;
const WAIT: Duration = Duration::from_secs(1);

/// Asks all devices in the networks this computer is part of.
pub fn search() -> Vec<SocketAddr> {
    let targets: Vec<_> =
        broadcast_addresses().into_iter().map(|ip| SocketAddr::new(ip.into(), PORT)).collect();
    if targets.is_empty() { Vec::new() } else { ask(&targets, WAIT).unwrap_or_default() }
}

/// Returns the addresses that answer within `wait`.
pub fn ask(targets: &[SocketAddr], wait: Duration) -> io::Result<Vec<SocketAddr>> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
    socket.set_broadcast(true)?;
    for target in targets {
        // One network that is just going away must not hide the others.
        let _ = socket.send_to(QUESTION, target);
    }
    let end = Instant::now() + wait;
    let mut found = Vec::new();
    while found.len() < MAX_FOUND {
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        socket.set_read_timeout(Some(left))?;
        let mut buf = [0; ANSWER.len() + 1];
        // Errors here are about single packets, such as one that is too long.
        if let Ok((len, from)) = socket.recv_from(&mut buf)
            && buf[..len] == *ANSWER
            && !found.contains(&from)
        {
            found.push(from);
        }
    }
    Ok(found)
}

fn broadcast(ip: Ipv4Addr, prefix: u8) -> Option<Ipv4Addr> {
    // Smaller networks have no broadcast address.
    (1..=30).contains(&prefix).then(|| Ipv4Addr::from_bits(ip.to_bits() | (u32::MAX >> prefix)))
}

fn broadcast_addresses() -> Vec<Ipv4Addr> {
    let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
    let mut size = 16 * 1024u32;
    // As `u64` for the alignment.
    let mut buf: Vec<u64> = Vec::new();
    let mut status = ERROR_BUFFER_OVERFLOW;
    for _ in 0..3 {
        buf = vec![0; (size as usize).div_ceil(8)];
        status = unsafe {
            GetAdaptersAddresses(AF_INET.into(), flags, null_mut(), buf.as_mut_ptr().cast(), &mut size)
        };
        if status != ERROR_BUFFER_OVERFLOW {
            break;
        }
    }
    let mut found = Vec::new();
    if status != ERROR_SUCCESS {
        return found;
    }
    let mut next = buf.as_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
    while let Some(adapter) = unsafe { next.as_ref() } {
        next = adapter.Next;
        if adapter.OperStatus != IfOperStatusUp
            || !matches!(adapter.IfType, IF_TYPE_ETHERNET_CSMACD | IF_TYPE_IEEE80211)
        {
            continue;
        }
        let mut address = adapter.FirstUnicastAddress;
        while let Some(a) = unsafe { address.as_ref() } {
            address = a.Next;
            // Only IPv4 was asked for.
            let ip = unsafe { (*a.Address.lpSockaddr.cast::<SOCKADDR_IN>()).sin_addr.S_un.S_addr };
            found.extend(broadcast(Ipv4Addr::from(ip.to_ne_bytes()), a.OnLinkPrefixLength));
        }
    }
    found.sort();
    found.dedup();
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn broadcast_addresses_cover_the_network() {
        let ip = Ipv4Addr::new(192, 168, 1, 23);
        assert_eq!(broadcast(ip, 24), Some(Ipv4Addr::new(192, 168, 1, 255)));
        assert_eq!(broadcast(ip, 20), Some(Ipv4Addr::new(192, 168, 15, 255)));
        assert_eq!(broadcast(ip, 30), Some(Ipv4Addr::new(192, 168, 1, 23)));
        assert_eq!(broadcast(ip, 31), None);
        assert_eq!(broadcast(ip, 0), None);
    }

    #[test]
    fn this_computer_can_be_asked_about_its_networks() {
        for ip in broadcast_addresses() {
            assert!(!ip.is_loopback() && !ip.is_unspecified(), "{ip}");
        }
    }
}
