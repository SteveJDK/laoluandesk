//! Per-network incoming remote-control / Web management access selection.
//!
//! By default (`blocked-networks` empty), incoming connections and discovery are
//! allowed across all connected networks (LAN 1, LAN 2, Wi-Fi, Tailscale, VPN, etc.).
//! Users can blacklist individual networks in Settings (`<iface>@<cidr>` or `<cidr>`)
//! to reject incoming P2P (`28118/tcp`), Web management (`28117/tcp`), and UDP
//! discovery (`28119/udp`) on those networks while keeping other networks open.

use hbb_common::lazy_static::lazy_static;
use serde_derive::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    sync::Mutex,
    time::{Duration, Instant},
};

pub const TAILSCALE_V4_CIDR: &str = "100.64.0.0/10";
pub const TAILSCALE_V6_CIDR: &str = "fd7a:115c:a1e0::/48";

const IFACE_CACHE_TTL: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum IpSubnet {
    V4 { net: u32, mask: u32, prefix: u8 },
    V6 { net: u128, mask: u128, prefix: u8 },
}

impl IpSubnet {
    pub fn from_v4(addr: Ipv4Addr, prefix: u8) -> Self {
        let p = prefix.min(32);
        let mask = if p == 0 {
            0
        } else {
            (!0u32) << (32 - p)
        };
        let net = u32::from(addr) & mask;
        Self::V4 {
            net,
            mask,
            prefix: p,
        }
    }

    pub fn from_v6(addr: Ipv6Addr, prefix: u8) -> Self {
        let p = prefix.min(128);
        let mask = if p == 0 {
            0
        } else {
            (!0u128) << (128 - p)
        };
        let net = u128::from_be_bytes(addr.octets()) & mask;
        Self::V6 {
            net,
            mask,
            prefix: p,
        }
    }

    pub fn parse_cidr(raw: &str) -> Option<Self> {
        let s = raw.trim();
        if s.is_empty() {
            return None;
        }
        let (ip_part, prefix_opt) = match s.split_once('/') {
            Some((ip_s, p_s)) => (ip_s.trim(), Some(p_s.trim().parse::<u8>().ok()?)),
            None => (s, None),
        };
        let ip_clean = ip_part.split('%').next().unwrap_or(ip_part).trim();
        match normalize_ip(ip_clean.parse::<IpAddr>().ok()?) {
            IpAddr::V4(v4) => {
                let p = prefix_opt.unwrap_or(32);
                if p > 32 {
                    return None;
                }
                Some(Self::from_v4(v4, p))
            }
            IpAddr::V6(v6) => {
                let p = prefix_opt.unwrap_or(128);
                if p > 128 {
                    return None;
                }
                Some(Self::from_v6(v6, p))
            }
        }
    }

    pub fn canonical_cidr(&self) -> String {
        match *self {
            Self::V4 { net, prefix, .. } => format!("{}/{}", Ipv4Addr::from(net), prefix),
            Self::V6 { net, prefix, .. } => {
                format!("{}/{}", Ipv6Addr::from(net.to_be_bytes()), prefix)
            }
        }
    }

    pub fn contains(&self, ip: IpAddr) -> bool {
        match (*self, normalize_ip(ip)) {
            (Self::V4 { net, mask, .. }, IpAddr::V4(v4)) => (u32::from(v4) & mask) == net,
            (Self::V6 { net, mask, .. }, IpAddr::V6(v6)) => {
                (u128::from_be_bytes(v6.octets()) & mask) == net
            }
            _ => false,
        }
    }

    pub fn is_tailscale(&self) -> bool {
        let c = self.canonical_cidr();
        c == TAILSCALE_V4_CIDR || c == TAILSCALE_V6_CIDR
    }
}

#[inline]
pub fn normalize_ip(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) if !v6.is_loopback() => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                IpAddr::V4(v4)
            } else {
                IpAddr::V6(v6)
            }
        }
        other => other,
    }
}

#[inline]
pub fn is_tailscale_ip(ip: IpAddr) -> bool {
    match normalize_ip(ip) {
        IpAddr::V4(v4) => matches!(v4.octets(), [100, 64..=127, ..]),
        IpAddr::V6(v6) => {
            let seg = v6.segments();
            seg[0] == 0xfd7a && seg[1] == 0x115c && seg[2] == 0xa1e0
        }
    }
}

#[inline]
fn is_ipv6_link_local(v6: Ipv6Addr) -> bool {
    (v6.segments()[0] & 0xffc0) == 0xfe80
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlockedNetworkRule {
    pub iface: Option<String>,
    pub subnet: IpSubnet,
}

impl BlockedNetworkRule {
    pub fn parse(token: &str) -> Option<Self> {
        let t = token.trim();
        if t.is_empty() {
            return None;
        }
        if let Some((iface_part, cidr_part)) = t.split_once('@') {
            let iface = sanitize_iface_token(iface_part);
            let subnet = IpSubnet::parse_cidr(cidr_part)?;
            if iface.is_empty() {
                Some(Self {
                    iface: None,
                    subnet,
                })
            } else {
                Some(Self {
                    iface: Some(iface),
                    subnet,
                })
            }
        } else {
            let subnet = IpSubnet::parse_cidr(t)?;
            Some(Self {
                iface: None,
                subnet,
            })
        }
    }

    pub fn canonical_token(&self) -> String {
        let cidr = if self.subnet.is_tailscale() {
            TAILSCALE_V4_CIDR.to_owned()
        } else {
            self.subnet.canonical_cidr()
        };
        match &self.iface {
            Some(iface) if !iface.is_empty() => format!("{}@{}", iface, cidr),
            _ => cidr,
        }
    }

    pub fn matches_ip_or_tailscale_pair(&self, ip: IpAddr) -> bool {
        if self.subnet.is_tailscale() {
            is_tailscale_ip(ip)
        } else {
            self.subnet.contains(ip)
        }
    }
}

pub fn parse_blocked_rules(blocked_csv: &str) -> Vec<BlockedNetworkRule> {
    if blocked_csv.trim().is_empty() {
        return Vec::new();
    }
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for raw in blocked_csv.split(|c| c == ',' || c == ';' || c == '\n') {
        if let Some(rule) = BlockedNetworkRule::parse(raw) {
            let key = rule.canonical_token().to_ascii_lowercase();
            if seen.insert(key) {
                out.push(rule);
            }
        }
    }
    out
}

fn sanitize_iface_token(s: &str) -> String {
    s.trim()
        .chars()
        .filter(|c| !matches!(c, ',' | ';' | '@' | '\n' | '\r'))
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DetectedIfaceNetwork {
    pub iface: String,
    pub display_iface: String,
    pub kind: String, // "ethernet" | "wifi" | "tailscale" | "vpn" | "other"
    pub primary_subnet: IpSubnet,
    pub cidr: String,
    pub rule: String,
    pub ips: Vec<IpAddr>,
    pub all_local_ips: Vec<IpAddr>,
    pub companion_subnets: Vec<IpSubnet>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct NetworkAccessEntry {
    pub rule: String,
    pub cidr: String,
    pub kind: String,
    pub iface: String,
    pub display_iface: String,
    pub slot: usize,
    pub ips: Vec<String>,
    pub online: bool,
    pub blocked: bool,
}

fn is_container_bridge_name(name: &str) -> bool {
    let n = name.trim().to_ascii_lowercase();
    n.starts_with("docker")
        || n.starts_with("br-")
        || n.starts_with("veth")
        || n.starts_with("virbr")
        || n.starts_with("cni")
        || n.starts_with("flannel")
        || n.starts_with("cali")
        || n.starts_with("podman")
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn is_linux_wireless_sysfs(iface_name: &str) -> bool {
    if iface_name.is_empty() || iface_name.contains('/') {
        return false;
    }
    let wireless = format!("/sys/class/net/{}/wireless", iface_name);
    let phy = format!("/sys/class/net/{}/phy80211", iface_name);
    std::path::Path::new(&wireless).exists() || std::path::Path::new(&phy).exists()
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn is_linux_wireless_sysfs(_iface_name: &str) -> bool {
    false
}

#[cfg(not(target_os = "ios"))]
fn classify_interface(iface: &default_net::Interface, has_ts_addr: bool) -> &'static str {
    use default_net::interface::InterfaceType;

    let name_l = iface.name.to_ascii_lowercase();
    let friendly_l = iface
        .friendly_name
        .as_deref()
        .unwrap_or("")
        .to_ascii_lowercase();
    let desc_l = iface
        .description
        .as_deref()
        .unwrap_or("")
        .to_ascii_lowercase();

    if has_ts_addr
        || name_l.contains("tailscale")
        || friendly_l.contains("tailscale")
        || desc_l.contains("tailscale")
    {
        return "tailscale";
    }

    if iface.if_type == InterfaceType::Wireless80211
        || is_linux_wireless_sysfs(&iface.name)
        || name_l.starts_with("wl")
        || name_l.starts_with("wifi")
        || name_l.starts_with("ath")
        || friendly_l.contains("wi-fi")
        || friendly_l.contains("wifi")
        || friendly_l.contains("wlan")
        || friendly_l.contains("无线")
        || friendly_l.contains("無線")
        || desc_l.contains("wi-fi")
        || desc_l.contains("wireless")
        || desc_l.contains("802.11")
        || desc_l.contains("wlan")
    {
        return "wifi";
    }

    if matches!(
        iface.if_type,
        InterfaceType::Tunnel | InterfaceType::Ppp
    ) || iface.is_tun()
        || name_l.starts_with("wg")
        || name_l.starts_with("tun")
        || name_l.starts_with("utun")
        || name_l.starts_with("tap")
        || name_l.starts_with("zt")
        || name_l.starts_with("ppp")
        || friendly_l.contains("wireguard")
        || friendly_l.contains("zerotier")
        || friendly_l.contains("vpn")
        || desc_l.contains("wireguard")
        || desc_l.contains("zerotier")
        || desc_l.contains("wintun")
        || desc_l.contains("tap-windows")
    {
        return "vpn";
    }

    if matches!(
        iface.if_type,
        InterfaceType::Ethernet
            | InterfaceType::GigabitEthernet
            | InterfaceType::FastEthernetT
            | InterfaceType::FastEthernetFx
            | InterfaceType::Ethernet3Megabit
    ) || name_l.starts_with("en")
        || name_l.starts_with("eth")
        || name_l.starts_with("em")
        || name_l.starts_with("lan")
        || friendly_l.contains("ethernet")
        || friendly_l.contains("以太网")
        || friendly_l.contains("乙太網路")
    {
        return "ethernet";
    }

    "other"
}

#[cfg(not(target_os = "ios"))]
pub fn collect_live_iface_networks() -> Vec<DetectedIfaceNetwork> {
    let mut results = Vec::new();
    for iface in default_net::get_interfaces() {
        if iface.is_loopback() || !iface.is_up() {
            continue;
        }
        if is_container_bridge_name(&iface.name) {
            continue;
        }
        let iface_id = sanitize_iface_token(&iface.name);
        if iface_id.is_empty() {
            continue;
        }
        let display_iface = iface
            .friendly_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| iface.name.trim().to_owned());

        let mut all_local_ips = Vec::new();
        let mut v4_nets: Vec<(Ipv4Addr, u8)> = Vec::new();
        let mut v6_global_nets: Vec<(Ipv6Addr, u8)> = Vec::new();
        let mut has_ts_addr = false;

        for net4 in &iface.ipv4 {
            let ip = net4.addr;
            if ip.is_loopback() || ip.is_unspecified() {
                continue;
            }
            all_local_ips.push(IpAddr::V4(ip));
            if ip.is_link_local() {
                continue;
            }
            let prefix = if net4.prefix_len == 0 || net4.prefix_len > 32 {
                32
            } else {
                net4.prefix_len
            };
            if is_tailscale_ip(IpAddr::V4(ip))
                && (prefix == 32
                    || iface.is_tun()
                    || iface.name.to_ascii_lowercase().contains("tailscale")
                    || iface.name.to_ascii_lowercase().starts_with("utun")
                    || iface.name.to_ascii_lowercase().starts_with("tun"))
            {
                has_ts_addr = true;
            }
            v4_nets.push((ip, prefix));
        }

        for net6 in &iface.ipv6 {
            let ip = net6.addr;
            if ip.is_loopback() || ip.is_unspecified() {
                continue;
            }
            let norm = normalize_ip(IpAddr::V6(ip));
            all_local_ips.push(norm);
            if is_tailscale_ip(norm) {
                has_ts_addr = true;
            }
            if is_ipv6_link_local(ip) {
                continue;
            }
            let prefix = if net6.prefix_len == 0 || net6.prefix_len > 128 {
                128
            } else {
                net6.prefix_len
            };
            v6_global_nets.push((ip, prefix));
        }

        if v4_nets.is_empty() && v6_global_nets.is_empty() {
            continue;
        }

        let kind = classify_interface(&iface, has_ts_addr).to_owned();
        if kind == "tailscale" {
            let ts_subnet = IpSubnet::parse_cidr(TAILSCALE_V4_CIDR).unwrap();
            let mut display_ips: Vec<IpAddr> = v4_nets
                .iter()
                .map(|(ip, _)| IpAddr::V4(*ip))
                .collect();
            for (ip6, _) in &v6_global_nets {
                if is_tailscale_ip(IpAddr::V6(*ip6)) && display_ips.is_empty() {
                    display_ips.push(IpAddr::V6(*ip6));
                }
            }
            let mut companions = Vec::new();
            if let Some(ts6) = IpSubnet::parse_cidr(TAILSCALE_V6_CIDR) {
                companions.push(ts6);
            }
            let rule = format!("{}@{}", iface_id, TAILSCALE_V4_CIDR);
            results.push(DetectedIfaceNetwork {
                iface: iface_id,
                display_iface,
                kind,
                primary_subnet: ts_subnet,
                cidr: TAILSCALE_V4_CIDR.to_owned(),
                rule,
                ips: display_ips,
                all_local_ips,
                companion_subnets: companions,
            });
            continue;
        }

        let companion_v6: Vec<IpSubnet> = v6_global_nets
            .iter()
            .map(|(ip6, p)| IpSubnet::from_v6(*ip6, *p))
            .collect();

        if !v4_nets.is_empty() {
            let mut grouped: Vec<(IpSubnet, Vec<IpAddr>)> = Vec::new();
            for (ip4, prefix) in &v4_nets {
                let sub = IpSubnet::from_v4(*ip4, *prefix);
                if let Some((_, ips)) = grouped.iter_mut().find(|(s, _)| *s == sub) {
                    ips.push(IpAddr::V4(*ip4));
                } else {
                    grouped.push((sub, vec![IpAddr::V4(*ip4)]));
                }
            }
            for (sub, ips) in grouped {
                let cidr = sub.canonical_cidr();
                let rule = format!("{}@{}", iface_id, cidr);
                results.push(DetectedIfaceNetwork {
                    iface: iface_id.clone(),
                    display_iface: display_iface.clone(),
                    kind: kind.clone(),
                    primary_subnet: sub,
                    cidr,
                    rule,
                    ips,
                    all_local_ips: all_local_ips.clone(),
                    companion_subnets: companion_v6.clone(),
                });
            }
        } else {
            let mut grouped6: Vec<(IpSubnet, Vec<IpAddr>)> = Vec::new();
            for (ip6, prefix) in &v6_global_nets {
                let sub = IpSubnet::from_v6(*ip6, *prefix);
                if let Some((_, ips)) = grouped6.iter_mut().find(|(s, _)| *s == sub) {
                    ips.push(IpAddr::V6(*ip6));
                } else {
                    grouped6.push((sub, vec![IpAddr::V6(*ip6)]));
                }
            }
            for (sub, ips) in grouped6 {
                let cidr = sub.canonical_cidr();
                let rule = format!("{}@{}", iface_id.clone(), cidr);
                results.push(DetectedIfaceNetwork {
                    iface: iface_id.clone(),
                    display_iface: display_iface.clone(),
                    kind: kind.clone(),
                    primary_subnet: sub,
                    cidr,
                    rule,
                    ips,
                    all_local_ips: all_local_ips.clone(),
                    companion_subnets: Vec::new(),
                });
            }
        }
    }

    #[cfg(all(unix, not(target_os = "ios")))]
    supplement_unix_ifaddrs(&mut results);

    results.sort_by(|a, b| {
        kind_rank(&a.kind)
            .cmp(&kind_rank(&b.kind))
            .then_with(|| a.display_iface.cmp(&b.display_iface))
            .then_with(|| a.cidr.cmp(&b.cidr))
    });
    results
}

#[cfg(all(unix, not(target_os = "ios")))]
fn supplement_unix_ifaddrs(results: &mut Vec<DetectedIfaceNetwork>) {
    use hbb_common::libc;
    use std::ffi::CStr;

    #[derive(Default)]
    struct RawUnixIface {
        v4: Vec<(Ipv4Addr, u8)>,
        v6: Vec<Ipv6Addr>,
    }

    let mut raw_map: HashMap<String, RawUnixIface> = HashMap::new();
    unsafe {
        let mut ifap: *mut libc::ifaddrs = std::ptr::null_mut();
        if libc::getifaddrs(&mut ifap) != 0 || ifap.is_null() {
            return;
        }
        let mut cur = ifap;
        while !cur.is_null() {
            let ifa = &*cur;
            cur = ifa.ifa_next;
            let flags = ifa.ifa_flags as i32;
            if (flags & libc::IFF_UP) == 0 || (flags & libc::IFF_LOOPBACK) != 0 {
                continue;
            }
            if ifa.ifa_name.is_null() || ifa.ifa_addr.is_null() {
                continue;
            }
            let Ok(name_str) = CStr::from_ptr(ifa.ifa_name).to_str() else {
                continue;
            };
            if is_container_bridge_name(name_str) {
                continue;
            }
            let family = (*ifa.ifa_addr).sa_family as i32;
            if family == libc::AF_INET {
                let sin = &*(ifa.ifa_addr as *const libc::sockaddr_in);
                let ip4 = Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr));
                if ip4.is_loopback() || ip4.is_unspecified() || ip4.is_link_local() {
                    continue;
                }
                let prefix = if !ifa.ifa_netmask.is_null()
                    && (*ifa.ifa_netmask).sa_family as i32 == libc::AF_INET
                {
                    let mask_sin = &*(ifa.ifa_netmask as *const libc::sockaddr_in);
                    let p = u32::from_be(mask_sin.sin_addr.s_addr).leading_ones() as u8;
                    if p == 0 || p > 32 { 32 } else { p }
                } else {
                    32
                };
                raw_map
                    .entry(name_str.to_owned())
                    .or_default()
                    .v4
                    .push((ip4, prefix));
            } else if family == libc::AF_INET6 {
                let sin6 = &*(ifa.ifa_addr as *const libc::sockaddr_in6);
                let ip6 = Ipv6Addr::from(sin6.sin6_addr.s6_addr);
                if ip6.is_loopback() || ip6.is_unspecified() || is_ipv6_link_local(ip6) {
                    continue;
                }
                raw_map.entry(name_str.to_owned()).or_default().v6.push(ip6);
            }
        }
        libc::freeifaddrs(ifap);
    }

    for (raw_name, info) in raw_map {
        let iface_id = sanitize_iface_token(&raw_name);
        if iface_id.is_empty() {
            continue;
        }
        let name_l = raw_name.to_ascii_lowercase();
        let has_ts = info.v4.iter().any(|(ip, _)| is_tailscale_ip(IpAddr::V4(*ip)))
            || info.v6.iter().any(|ip| is_tailscale_ip(IpAddr::V6(*ip)))
            || name_l.contains("tailscale");

        if has_ts {
            let already_has_ts_iface = results.iter().any(|r| {
                r.kind == "tailscale"
                    && (r.iface.eq_ignore_ascii_case(&iface_id)
                        || info
                            .v4
                            .iter()
                            .any(|(ip4, _)| r.ips.contains(&IpAddr::V4(*ip4))))
            });
            if already_has_ts_iface {
                continue;
            }
            let mut display_ips: Vec<IpAddr> = info
                .v4
                .iter()
                .filter(|(ip4, _)| is_tailscale_ip(IpAddr::V4(*ip4)))
                .map(|(ip4, _)| IpAddr::V4(*ip4))
                .collect();
            if display_ips.is_empty() {
                for ip6 in &info.v6 {
                    if is_tailscale_ip(IpAddr::V6(*ip6)) {
                        display_ips.push(IpAddr::V6(*ip6));
                    }
                }
            }
            if display_ips.is_empty() {
                continue;
            }
            let mut all_local_ips = display_ips.clone();
            for ip6 in &info.v6 {
                let addr = IpAddr::V6(*ip6);
                if !all_local_ips.contains(&addr) {
                    all_local_ips.push(addr);
                }
            }
            let ts_subnet = IpSubnet::parse_cidr(TAILSCALE_V4_CIDR).unwrap();
            let mut companions = Vec::new();
            if let Some(ts6) = IpSubnet::parse_cidr(TAILSCALE_V6_CIDR) {
                companions.push(ts6);
            }
            let rule = format!("{}@{}", iface_id, TAILSCALE_V4_CIDR);
            results.push(DetectedIfaceNetwork {
                iface: iface_id,
                display_iface: raw_name,
                kind: "tailscale".to_owned(),
                primary_subnet: ts_subnet,
                cidr: TAILSCALE_V4_CIDR.to_owned(),
                rule,
                ips: display_ips,
                all_local_ips,
                companion_subnets: companions,
            });
        } else {
            for (ip4, prefix) in info.v4 {
                let addr = IpAddr::V4(ip4);
                if results.iter().any(|r| r.all_local_ips.contains(&addr)) {
                    continue;
                }
                let kind = if name_l.starts_with("utun")
                    || name_l.starts_with("tun")
                    || name_l.starts_with("wg")
                    || name_l.starts_with("ppp")
                    || name_l.starts_with("zt")
                {
                    "vpn"
                } else if name_l.starts_with("wl") || name_l.contains("wifi") {
                    "wifi"
                } else if name_l.starts_with("en") || name_l.starts_with("eth") {
                    "ethernet"
                } else {
                    "other"
                };
                let sub = IpSubnet::from_v4(ip4, prefix);
                let cidr = sub.canonical_cidr();
                let rule = format!("{}@{}", iface_id, cidr);
                results.push(DetectedIfaceNetwork {
                    iface: iface_id.clone(),
                    display_iface: raw_name.clone(),
                    kind: kind.to_owned(),
                    primary_subnet: sub,
                    cidr,
                    rule,
                    ips: vec![addr],
                    all_local_ips: vec![addr],
                    companion_subnets: Vec::new(),
                });
            }
        }
    }
}

#[cfg(target_os = "ios")]
pub fn collect_live_iface_networks() -> Vec<DetectedIfaceNetwork> {
    Vec::new()
}

fn kind_rank(kind: &str) -> u8 {
    match kind {
        "ethernet" => 0,
        "wifi" => 1,
        "tailscale" => 2,
        "vpn" => 3,
        "other" => 4,
        _ => 5,
    }
}

fn is_detected_entry_blocked(entry: &DetectedIfaceNetwork, rules: &[BlockedNetworkRule]) -> bool {
    rules.iter().any(|r| {
        let subnet_matches = if r.subnet.is_tailscale() && entry.primary_subnet.is_tailscale() {
            true
        } else {
            r.subnet == entry.primary_subnet
                || entry.companion_subnets.contains(&r.subnet)
                || entry.ips.iter().any(|ip| r.matches_ip_or_tailscale_pair(*ip))
        };
        if !subnet_matches {
            return false;
        }
        match &r.iface {
            Some(ri) => ri.eq_ignore_ascii_case(&entry.iface),
            None => true,
        }
    })
}

pub fn build_network_access_entries(
    live: &[DetectedIfaceNetwork],
    blocked_csv: &str,
) -> Vec<NetworkAccessEntry> {
    let rules = parse_blocked_rules(blocked_csv);
    let mut kind_totals: HashMap<&str, usize> = HashMap::new();
    for item in live {
        *kind_totals.entry(item.kind.as_str()).or_insert(0) += 1;
    }
    let mut kind_seen: HashMap<&str, usize> = HashMap::new();
    let mut entries = Vec::with_capacity(live.len() + rules.len());

    for item in live {
        let total = kind_totals.get(item.kind.as_str()).copied().unwrap_or(1);
        let slot = if total > 1 {
            let idx = kind_seen.entry(item.kind.as_str()).or_insert(0);
            *idx += 1;
            *idx
        } else {
            0
        };
        entries.push(NetworkAccessEntry {
            rule: item.rule.clone(),
            cidr: item.cidr.clone(),
            kind: item.kind.clone(),
            iface: item.iface.clone(),
            display_iface: item.display_iface.clone(),
            slot,
            ips: item.ips.iter().map(ToString::to_string).collect(),
            online: true,
            blocked: is_detected_entry_blocked(item, &rules),
        });
    }

    // Preserve any saved blacklist rule whose network/interface is currently disconnected
    // so the user can always view and unblock offline rules in Settings.
    for r in &rules {
        let covered_by_live = live.iter().any(|item| match &r.iface {
            Some(ri) => {
                ri.eq_ignore_ascii_case(&item.iface)
                    && (r.subnet == item.primary_subnet
                        || (r.subnet.is_tailscale() && item.primary_subnet.is_tailscale()))
            }
            None => {
                r.subnet == item.primary_subnet
                    || (r.subnet.is_tailscale() && item.primary_subnet.is_tailscale())
            }
        });
        if covered_by_live {
            continue;
        }
        let cidr = if r.subnet.is_tailscale() {
            TAILSCALE_V4_CIDR.to_owned()
        } else {
            r.subnet.canonical_cidr()
        };
        let iface = r.iface.clone().unwrap_or_default();
        let kind = if r.subnet.is_tailscale() || iface.to_ascii_lowercase().contains("tailscale") {
            "tailscale".to_owned()
        } else {
            "offline".to_owned()
        };
        entries.push(NetworkAccessEntry {
            rule: r.canonical_token(),
            cidr,
            kind,
            display_iface: iface.clone(),
            iface,
            slot: 0,
            ips: Vec::new(),
            online: false,
            blocked: true,
        });
    }

    entries
}

pub fn detect_connected_networks_json(blocked_csv: &str) -> String {
    let live = collect_live_iface_networks();
    let entries = build_network_access_entries(&live, blocked_csv);
    serde_json::to_string(&entries).unwrap_or_else(|_| "[]".to_owned())
}

pub fn toggle_blocked_network_with_live(
    current_csv: &str,
    target_rule_token: &str,
    make_blocked: bool,
    live: &[DetectedIfaceNetwork],
) -> String {
    let Some(target) = BlockedNetworkRule::parse(target_rule_token) else {
        return current_csv.trim().to_owned();
    };
    let mut rules = parse_blocked_rules(current_csv);
    let target_canonical = target.canonical_token();

    if make_blocked {
        let already = rules
            .iter()
            .any(|r| r.canonical_token().eq_ignore_ascii_case(&target_canonical));
        if !already {
            rules.push(target);
        }
    } else {
        let mut expanded_siblings: Vec<BlockedNetworkRule> = Vec::new();
        rules.retain(|r| {
            if r.canonical_token().eq_ignore_ascii_case(&target_canonical) {
                return false;
            }
            if let Some(target_iface) = &target.iface {
                let same_subnet = r.subnet == target.subnet
                    || (r.subnet.is_tailscale() && target.subnet.is_tailscale());
                if r.iface.is_none() && same_subnet {
                    // A bare subnet rule covered multiple interfaces; keep sibling interfaces blocked
                    // while unblocking only the requested interface.
                    for item in live {
                        let item_same = item.primary_subnet == target.subnet
                            || (item.primary_subnet.is_tailscale() && target.subnet.is_tailscale());
                        if item_same && !item.iface.eq_ignore_ascii_case(target_iface) {
                            if let Some(sib) = BlockedNetworkRule::parse(&item.rule) {
                                expanded_siblings.push(sib);
                            }
                        }
                    }
                    return false;
                }
            }
            true
        });
        for sib in expanded_siblings {
            let tok = sib.canonical_token();
            if !rules
                .iter()
                .any(|r| r.canonical_token().eq_ignore_ascii_case(&tok))
            {
                rules.push(sib);
            }
        }
    }

    rules
        .iter()
        .map(BlockedNetworkRule::canonical_token)
        .collect::<Vec<_>>()
        .join(",")
}

pub fn toggle_blocked_network_csv(
    current_csv: &str,
    target_rule_token: &str,
    make_blocked: bool,
) -> String {
    let live = collect_live_iface_networks();
    toggle_blocked_network_with_live(current_csv, target_rule_token, make_blocked, &live)
}

lazy_static! {
    static ref LIVE_IFACE_CACHE: Mutex<Option<(Instant, Vec<DetectedIfaceNetwork>)>> =
        Mutex::new(None);
}

fn cached_live_iface_networks() -> Vec<DetectedIfaceNetwork> {
    let mut guard = LIVE_IFACE_CACHE.lock().unwrap();
    if let Some((ts, cached)) = guard.as_ref() {
        if ts.elapsed() < IFACE_CACHE_TTL {
            return cached.clone();
        }
    }
    let fresh = collect_live_iface_networks();
    *guard = Some((Instant::now(), fresh.clone()));
    fresh
}

pub fn evaluate_network_access_blocked(
    peer_ip: IpAddr,
    local_ip: Option<IpAddr>,
    blocked_csv: &str,
    live: &[DetectedIfaceNetwork],
) -> bool {
    if blocked_csv.trim().is_empty() {
        return false;
    }
    let peer_ip = normalize_ip(peer_ip);
    let local_ip = local_ip
        .map(normalize_ip)
        .filter(|ip| !ip.is_unspecified());

    // Local loopback (`127.0.0.1` / `::1`) is never blocked by network-interface blacklisting.
    if peer_ip.is_loopback() && local_ip.map_or(true, |ip| ip.is_loopback()) {
        return false;
    }

    let rules = parse_blocked_rules(blocked_csv);
    if rules.is_empty() {
        return false;
    }

    // Check which interface owns `local_ip`, if known.
    let local_owner_iface: Option<&DetectedIfaceNetwork> = local_ip.and_then(|lip| {
        if lip.is_loopback() {
            None
        } else {
            live.iter().find(|item| item.all_local_ips.contains(&lip))
        }
    });

    // If `local_ip` belongs to a known live interface, that interface's own blocked state is
    // authoritative (including when two NICs share the same `/22` or `/24` LAN subnet, or when
    // traffic enters via IPv6 or via an upstream router onto that NIC).
    if let Some(owner) = local_owner_iface {
        if is_detected_entry_blocked(owner, &rules) {
            return true;
        }
    }

    for rule in &rules {
        match &rule.iface {
            None => {
                // Bare CIDR rule: unconditionally blocks matching peer_ip or local_ip.
                if rule.matches_ip_or_tailscale_pair(peer_ip) {
                    return true;
                }
                if let Some(lip) = local_ip {
                    if !lip.is_loopback() && rule.matches_ip_or_tailscale_pair(lip) {
                        return true;
                    }
                }
            }
            Some(rule_iface) => {
                // Interface-scoped rule (`iface@cidr`):
                // 1) If `local_ip` is directly on `rule_iface`, already caught above (or match here if offline).
                if let Some(lip) = local_ip {
                    if !lip.is_loopback()
                        && local_owner_iface.is_none()
                        && rule.matches_ip_or_tailscale_pair(lip)
                    {
                        return true;
                    }
                }
                // 2) Does any OTHER online, non-blocked interface share this same subnet?
                //    - If YES (e.g. Wired `enp3s0` and Wi-Fi `wlan0` on the same `/22`, and only
                //      `wlan0` is blocked): allow `peer_ip` when connecting to the allowed NIC's
                //      `local_ip` (`local_owner_iface == Some(enp3s0)`).
                //    - If NO (single NIC on that subnet, or ALL NICs on that subnet are blocked,
                //      or `local_ip` is unknown like UDP broadcast): block `peer_ip` in `rule.subnet`!
                let has_allowed_sibling_on_same_subnet = live.iter().any(|item| {
                    !item.iface.eq_ignore_ascii_case(rule_iface)
                        && (item.primary_subnet == rule.subnet
                            || (item.primary_subnet.is_tailscale() && rule.subnet.is_tailscale()))
                        && !is_detected_entry_blocked(item, &rules)
                });

                if !has_allowed_sibling_on_same_subnet {
                    if rule.matches_ip_or_tailscale_pair(peer_ip) {
                        return true;
                    }
                    // Also check companion IPv6 subnets of the blocked interface.
                    if let Some(blocked_item) = live
                        .iter()
                        .find(|item| item.iface.eq_ignore_ascii_case(rule_iface))
                    {
                        if blocked_item
                            .companion_subnets
                            .iter()
                            .any(|sub| sub.contains(peer_ip))
                        {
                            return true;
                        }
                    }
                }
            }
        }
    }

    false
}

pub fn is_network_access_blocked(
    peer_ip: IpAddr,
    local_ip: Option<IpAddr>,
    blocked_csv: &str,
) -> bool {
    if blocked_csv.trim().is_empty() {
        return false;
    }
    let live = cached_live_iface_networks();
    evaluate_network_access_blocked(peer_ip, local_ip, blocked_csv, &live)
}

pub fn is_tailscale_blocked(blocked_csv: &str) -> bool {
    if blocked_csv.trim().is_empty() {
        return false;
    }
    parse_blocked_rules(blocked_csv)
        .iter()
        .any(|r| r.subnet.is_tailscale())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_multi_nic_topology() -> Vec<DetectedIfaceNetwork> {
        let lan_sub = IpSubnet::parse_cidr("172.26.228.0/22").unwrap();
        let lan2_sub = IpSubnet::parse_cidr("192.168.50.0/24").unwrap();
        let ts_sub = IpSubnet::parse_cidr(TAILSCALE_V4_CIDR).unwrap();
        let ts6_sub = IpSubnet::parse_cidr(TAILSCALE_V6_CIDR).unwrap();
        let lan_v6_sub = IpSubnet::parse_cidr("fd12:3456:789a::/64").unwrap();

        vec![
            DetectedIfaceNetwork {
                iface: "enp3s0".to_owned(),
                display_iface: "enp3s0".to_owned(),
                kind: "ethernet".to_owned(),
                primary_subnet: lan_sub,
                cidr: "172.26.228.0/22".to_owned(),
                rule: "enp3s0@172.26.228.0/22".to_owned(),
                ips: vec!["172.26.229.204".parse().unwrap()],
                all_local_ips: vec![
                    "172.26.229.204".parse().unwrap(),
                    "fd12:3456:789a::204".parse().unwrap(),
                ],
                companion_subnets: vec![lan_v6_sub],
            },
            DetectedIfaceNetwork {
                iface: "enp4s0".to_owned(),
                display_iface: "enp4s0".to_owned(),
                kind: "ethernet".to_owned(),
                primary_subnet: lan2_sub,
                cidr: "192.168.50.0/24".to_owned(),
                rule: "enp4s0@192.168.50.0/24".to_owned(),
                ips: vec!["192.168.50.10".parse().unwrap()],
                all_local_ips: vec!["192.168.50.10".parse().unwrap()],
                companion_subnets: vec![],
            },
            DetectedIfaceNetwork {
                iface: "wlan0".to_owned(),
                display_iface: "wlan0".to_owned(),
                kind: "wifi".to_owned(),
                primary_subnet: lan_sub,
                cidr: "172.26.228.0/22".to_owned(),
                rule: "wlan0@172.26.228.0/22".to_owned(),
                ips: vec!["172.26.230.190".parse().unwrap()],
                all_local_ips: vec!["172.26.230.190".parse().unwrap()],
                companion_subnets: vec![],
            },
            DetectedIfaceNetwork {
                iface: "tailscale0".to_owned(),
                display_iface: "tailscale0".to_owned(),
                kind: "tailscale".to_owned(),
                primary_subnet: ts_sub,
                cidr: TAILSCALE_V4_CIDR.to_owned(),
                rule: "tailscale0@100.64.0.0/10".to_owned(),
                ips: vec!["100.96.167.41".parse().unwrap()],
                all_local_ips: vec![
                    "100.96.167.41".parse().unwrap(),
                    "fd7a:115c:a1e0::5446:a72a".parse().unwrap(),
                ],
                companion_subnets: vec![ts6_sub],
            },
        ]
    }

    #[test]
    fn default_empty_allows_all_networks() {
        let live = sample_multi_nic_topology();
        assert!(!evaluate_network_access_blocked(
            "172.26.229.15".parse().unwrap(),
            Some("172.26.229.204".parse().unwrap()),
            "",
            &live,
        ));
        assert!(!evaluate_network_access_blocked(
            "100.101.55.9".parse().unwrap(),
            Some("100.96.167.41".parse().unwrap()),
            "   ",
            &live,
        ));
        let entries = build_network_access_entries(&live, "");
        assert_eq!(entries.len(), 4);
        assert!(entries.iter().all(|e| !e.blocked && e.online));
        // Two wired NICs get numbered slots 1 and 2; single Wi-Fi and single Tailscale get slot 0.
        assert_eq!(entries[0].slot, 1);
        assert_eq!(entries[1].slot, 2);
        assert_eq!(entries[2].slot, 0);
        assert_eq!(entries[3].slot, 0);
    }

    #[test]
    fn tailscale_block_covers_cgnat_v4_and_ula_v6_while_keeping_lans_open() {
        let live = sample_multi_nic_topology();
        let blocked = "tailscale0@100.64.0.0/10";

        // Tailscale IPv4 peer & local IP blocked
        assert!(evaluate_network_access_blocked(
            "100.115.92.8".parse().unwrap(),
            Some("100.96.167.41".parse().unwrap()),
            blocked,
            &live,
        ));
        // Tailscale IPv6 peer blocked atomically
        assert!(evaluate_network_access_blocked(
            "fd7a:115c:a1e0::1234:5678".parse().unwrap(),
            None,
            blocked,
            &live,
        ));
        // LAN 1, LAN 2, and Wi-Fi remain open
        assert!(!evaluate_network_access_blocked(
            "172.26.229.88".parse().unwrap(),
            Some("172.26.229.204".parse().unwrap()),
            blocked,
            &live,
        ));
        assert!(!evaluate_network_access_blocked(
            "192.168.50.99".parse().unwrap(),
            Some("192.168.50.10".parse().unwrap()),
            blocked,
            &live,
        ));
        assert!(is_tailscale_blocked(blocked));
    }

    #[test]
    fn shared_subnet_wifi_block_keeps_wired_lan_open_until_both_blocked() {
        let live = sample_multi_nic_topology();

        // Only Wi-Fi (`wlan0`) is blacklisted on the shared 172.26.228.0/22 subnet:
        let only_wifi_blocked = "wlan0@172.26.228.0/22";
        // Incoming traffic to Wi-Fi IP 172.26.230.190 is blocked:
        assert!(evaluate_network_access_blocked(
            "172.26.228.55".parse().unwrap(),
            Some("172.26.230.190".parse().unwrap()),
            only_wifi_blocked,
            &live,
        ));
        // Incoming traffic to Wired LAN 1 IP 172.26.229.204 remains allowed!
        assert!(!evaluate_network_access_blocked(
            "172.26.228.55".parse().unwrap(),
            Some("172.26.229.204".parse().unwrap()),
            only_wifi_blocked,
            &live,
        ));

        // Once BOTH `wlan0` and `enp3s0` are blacklisted, the entire 172.26.228.0/22 subnet
        // (including companion IPv6 and unknown-local-ip UDP discovery) is blocked:
        let both_blocked = "wlan0@172.26.228.0/22,enp3s0@172.26.228.0/22";
        assert!(evaluate_network_access_blocked(
            "172.26.228.55".parse().unwrap(),
            Some("172.26.229.204".parse().unwrap()),
            both_blocked,
            &live,
        ));
        assert!(evaluate_network_access_blocked(
            "172.26.228.55".parse().unwrap(),
            None,
            both_blocked,
            &live,
        ));
        assert!(evaluate_network_access_blocked(
            "fd12:3456:789a::999".parse().unwrap(),
            None,
            both_blocked,
            &live,
        ));
    }

    #[test]
    fn routed_external_source_entering_blocked_lan2_nic_is_blocked() {
        let live = sample_multi_nic_topology();
        let blocked = "enp4s0@192.168.50.0/24";

        // Peer from routed subnet 10.200.1.5 arriving on enp4s0's local IP 192.168.50.10:
        assert!(evaluate_network_access_blocked(
            "10.200.1.5".parse().unwrap(),
            Some("192.168.50.10".parse().unwrap()),
            blocked,
            &live,
        ));
        // Local loopback 127.0.0.1 -> 127.0.0.1 is never locked out:
        assert!(!evaluate_network_access_blocked(
            "127.0.0.1".parse().unwrap(),
            Some("127.0.0.1".parse().unwrap()),
            blocked,
            &live,
        ));
    }

    #[test]
    fn toggle_and_offline_rule_retention_work_cleanly() {
        let live = sample_multi_nic_topology();

        // Start with bare subnet rule "172.26.228.0/22" + offline subnet "10.99.0.0/24"
        let csv0 = "172.26.228.0/22,eth9@10.99.0.0/24";
        let entries0 = build_network_access_entries(&live, csv0);
        assert_eq!(entries0.len(), 5);
        assert!(entries0.iter().find(|e| e.iface == "enp3s0").unwrap().blocked);
        assert!(entries0.iter().find(|e| e.iface == "wlan0").unwrap().blocked);
        let offline = entries0.iter().find(|e| e.iface == "eth9").unwrap();
        assert!(!offline.online && offline.blocked);

        // Unblock only `enp3s0`: `wlan0` and `eth9@10.99.0.0/24` stay blocked!
        let csv1 = toggle_blocked_network_with_live(csv0, "enp3s0@172.26.228.0/22", false, &live);
        let entries1 = build_network_access_entries(&live, &csv1);
        assert!(!entries1.iter().find(|e| e.iface == "enp3s0").unwrap().blocked);
        assert!(entries1.iter().find(|e| e.iface == "wlan0").unwrap().blocked);
        assert!(entries1.iter().any(|e| e.iface == "eth9" && e.blocked));

        // Remove offline rule too:
        let csv2 = toggle_blocked_network_with_live(&csv1, "eth9@10.99.0.0/24", false, &live);
        assert_eq!(csv2, "wlan0@172.26.228.0/22");
    }
}
