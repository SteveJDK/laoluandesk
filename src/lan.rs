#[cfg(not(target_os = "ios"))]
use hbb_common::whoami;
use hbb_common::{
    allow_err,
    anyhow::bail,
    config::Config,
    config::{self, RENDEZVOUS_PORT},
    lazy_static::lazy_static,
    log,
    protobuf::Message as _,
    rendezvous_proto::*,
    tokio::{
        self,
        sync::mpsc::{channel, Receiver},
        time::Instant,
    },
    ResultType,
};

use std::{
    collections::HashMap,
    net::{IpAddr, Ipv4Addr, SocketAddr, ToSocketAddrs, UdpSocket},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
};

mod discovery;

type Message = RendezvousMessage;

lazy_static! {
    static ref LAN_PEERS_LOCK: Mutex<()> = Mutex::new(());
    static ref RECENT_PASSIVE_PEERS: Mutex<HashMap<String, (std::time::Instant, config::DiscoveryPeer)>> =
        Mutex::new(HashMap::new());
}

static LISTENER_STARTED: AtomicBool = AtomicBool::new(false);
static SERVER_ACTIVE: AtomicBool =
    AtomicBool::new(!cfg!(any(target_os = "android", target_os = "ios")));
const PASSIVE_PEER_TTL: std::time::Duration = std::time::Duration::from_secs(20);

pub(crate) fn set_server_active(active: bool) {
    SERVER_ACTIVE.store(active, Ordering::SeqCst);
}

#[inline]
fn is_server_active() -> bool {
    SERVER_ACTIVE.load(Ordering::SeqCst)
        && !config::option2bool("stop-service", &Config::get_option("stop-service"))
}

#[inline]
fn is_discovery_enabled() -> bool {
    config::option2bool(
        "enable-lan-discovery",
        &Config::get_option("enable-lan-discovery"),
    )
}

pub(crate) fn forget_passive_peer(id: &str) {
    RECENT_PASSIVE_PEERS.lock().unwrap().remove(id);
}

#[inline]
fn normalize_ip(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => {
            if let [0, 0, 0, 0, 0, 0xffff, hi, lo] = v6.segments() {
                IpAddr::V4(Ipv4Addr::new(
                    (hi >> 8) as u8,
                    hi as u8,
                    (lo >> 8) as u8,
                    lo as u8,
                ))
            } else {
                IpAddr::V6(v6)
            }
        }
        IpAddr::V4(v4) => IpAddr::V4(v4),
    }
}

fn bind_only_v6_udp(port: u16) -> ResultType<std::net::UdpSocket> {
    use hbb_common::socket2::{Domain, Socket, Type};
    let sock = Socket::new(Domain::ipv6(), Type::dgram(), None)?;
    sock.set_only_v6(true)?;
    sock.bind(&SocketAddr::from(([0u16; 8], port)).into())?;
    Ok(sock.into_udp_socket())
}

pub(crate) fn ensure_listening() {
    if LISTENER_STARTED
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_ok()
    {
        std::thread::spawn(move || {
            if let Err(err) = start_listening() {
                LISTENER_STARTED.store(false, Ordering::SeqCst);
                log::error!("Failed to start LAN/Tailscale discovery listener: {err}");
            }
        });
    }
}

pub(super) fn start_listening() -> ResultType<()> {
    let port = get_broadcast_port();
    let v4_res = std::net::UdpSocket::bind(SocketAddr::from(([0, 0, 0, 0], port)));
    if let Ok(v6_sock) = bind_only_v6_udp(port) {
        let _ = v6_sock.set_read_timeout(Some(std::time::Duration::from_millis(1000)));
        std::thread::spawn(move || {
            let _ = listen_loop(v6_sock);
        });
    } else if v4_res.is_err() {
        if let Ok(v6_dual) = std::net::UdpSocket::bind(SocketAddr::from(([0u16; 8], port))) {
            v6_dual.set_read_timeout(Some(std::time::Duration::from_millis(1000)))?;
            log::info!(
                "lan & tailscale discovery dual-stack listener started on port {}",
                port
            );
            return listen_loop(v6_dual);
        }
    }
    let socket = v4_res?;
    socket.set_read_timeout(Some(std::time::Duration::from_millis(1000)))?;
    log::info!("lan & tailscale discovery listener started on port {}", port);
    listen_loop(socket)
}

pub(crate) fn local_discovery_node_key() -> String {
    use hbb_common::sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(hbb_common::get_uuid());
    hasher.update(b":");
    hasher.update(crate::whoami_hostname().as_bytes());
    let digest = hasher.finalize();
    format!("node-{}", hex::encode(&digest[..8]))
}

pub(crate) fn preferred_discovery_peer_address(peer: &config::DiscoveryPeer) -> String {
    #[cfg(not(target_os = "ios"))]
    let local_v4_nets: Vec<(u32, u32)> = default_net::get_interfaces()
        .into_iter()
        .flat_map(|iface| iface.ipv4)
        .filter_map(|net| {
            let mask = u32::from(net.netmask);
            if mask != 0 && !net.addr.is_loopback() {
                Some((u32::from(net.addr) & mask, mask))
            } else {
                None
            }
        })
        .collect();
    #[cfg(target_os = "ios")]
    let local_v4_nets: Vec<(u32, u32)> = Vec::new();

    let ip_rank = |ip_str: &str| -> u8 {
        match ip_str.parse::<IpAddr>() {
            Ok(IpAddr::V4(v4)) => {
                if matches!(v4.octets(), [100, 64..=127, ..]) {
                    1
                } else {
                    let addr_u32 = u32::from(v4);
                    let same_subnet = local_v4_nets
                        .iter()
                        .any(|(net, mask)| (addr_u32 & *mask) == *net);
                    if same_subnet || (cfg!(target_os = "ios") && v4.is_private()) {
                        0
                    } else {
                        2
                    }
                }
            }
            Ok(IpAddr::V6(_)) => 3,
            Err(_) => 4,
        }
    };

    let mut ips: Vec<String> = peer
        .ip_mac
        .keys()
        .filter(|s| !s.trim().is_empty())
        .cloned()
        .collect();
    ips.sort_by(|a, b| ip_rank(a).cmp(&ip_rank(b)).then_with(|| a.cmp(b)));
    ips.into_iter().next().unwrap_or_else(|| {
        if !peer.hostname.trim().is_empty() && peer.hostname != "unknown" {
            peer.hostname.trim().to_owned()
        } else {
            String::new()
        }
    })
}

fn build_self_peer_discovery(cmd: &str, peer_addr: Option<&SocketAddr>) -> PeerDiscovery {
    #[cfg(not(target_os = "ios"))]
    let self_mac = peer_addr
        .and_then(|addr| get_ipaddr_by_peer(addr))
        .map(|self_addr| get_mac(&self_addr))
        .unwrap_or_default();
    #[cfg(target_os = "ios")]
    let self_mac = {
        let _ = peer_addr;
        String::new()
    };
    let mut hostname = crate::whoami_hostname();
    if hostname == "localhost" {
        hostname = "unknown".to_owned();
    }
    #[cfg(not(target_os = "ios"))]
    let platform = whoami::platform().to_string();
    #[cfg(target_os = "ios")]
    let platform = "iOS".to_owned();
    PeerDiscovery {
        cmd: cmd.to_owned(),
        mac: self_mac,
        id: local_discovery_node_key(),
        hostname,
        username: crate::platform::get_active_username(),
        platform,
        ..Default::default()
    }
}

#[inline]
fn is_local_or_tailscale_sender(sender_ip: IpAddr) -> bool {
    #[cfg(not(target_os = "ios"))]
    {
        is_local_ping(sender_ip, default_net::get_interfaces)
    }
    #[cfg(target_os = "ios")]
    {
        match normalize_ip(sender_ip) {
            IpAddr::V4(ip) => {
                ip.is_private()
                    || ip.is_link_local()
                    || ip.is_loopback()
                    || matches!(ip.octets(), [100, 64..=127, ..])
            }
            IpAddr::V6(v6) => {
                let seg0 = v6.segments()[0];
                v6.is_loopback() || (seg0 & 0xfe00) == 0xfc00 || (seg0 & 0xffc0) == 0xfe80
            }
        }
    }
}

fn listen_loop(socket: std::net::UdpSocket) -> ResultType<()> {
    loop {
        let mut buf = [0; 2048];
        if let Ok((len, addr)) = socket.recv_from(&mut buf) {
            let sender_ip = normalize_ip(addr.ip());
            if !is_local_or_tailscale_sender(sender_ip) {
                continue;
            }
            if let Ok(msg_in) = Message::parse_from_bytes(&buf[0..len]) {
                if let Some(rendezvous_message::Union::PeerDiscovery(p)) = msg_in.union {
                    let self_key = local_discovery_node_key();
                    if !p.id.is_empty() && (p.id == self_key || p.id == Config::get_id()) {
                        continue;
                    }
                    match p.cmd.as_str() {
                        "announce" => {
                            upsert_discovered_peer(sender_ip, &p);
                            if is_discovery_enabled() && is_server_active() {
                                let peer_addr = SocketAddr::new(sender_ip, get_broadcast_port());
                                let local_ip = get_ipaddr_by_peer(&peer_addr);
                                let blocked_nets =
                                    Config::get_option(base::config::keys::OPTION_BLOCKED_NETWORKS);
                                if !crate::network_access::is_network_access_blocked(
                                    sender_ip,
                                    local_ip,
                                    &blocked_nets,
                                ) {
                                    let mut msg_out = Message::new();
                                    msg_out.set_peer_discovery(build_self_peer_discovery(
                                        "pong",
                                        Some(&peer_addr),
                                    ));
                                    if let Ok(bytes) = msg_out.write_to_bytes() {
                                        let reply_dst = if addr.is_ipv6() && peer_addr.is_ipv4() {
                                            SocketAddr::new(addr.ip(), get_broadcast_port())
                                        } else {
                                            peer_addr
                                        };
                                        let _ = socket.send_to(&bytes, reply_dst);
                                    }
                                }
                            }
                        }
                        "pong" => {
                            upsert_discovered_peer(sender_ip, &p);
                        }
                        "ping" => {
                            if is_discovery_enabled() && is_server_active() {
                                let peer_addr = SocketAddr::new(sender_ip, addr.port());
                                let local_ip = get_ipaddr_by_peer(&peer_addr);
                                let blocked_nets =
                                    Config::get_option(base::config::keys::OPTION_BLOCKED_NETWORKS);
                                if !crate::network_access::is_network_access_blocked(
                                    sender_ip,
                                    local_ip,
                                    &blocked_nets,
                                ) {
                                    let mut msg_out = Message::new();
                                    msg_out.set_peer_discovery(build_self_peer_discovery(
                                        "pong",
                                        Some(&peer_addr),
                                    ));
                                    if let Ok(bytes) = msg_out.write_to_bytes() {
                                        let _ = socket.send_to(&bytes, addr);
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
    }
}

fn is_tailscale_ip(ip: IpAddr) -> bool {
    match normalize_ip(ip) {
        IpAddr::V4(v4) => matches!(v4.octets(), [100, 64..=127, ..]),
        IpAddr::V6(v6) => {
            let seg = v6.segments();
            seg[0] == 0xfd7a && seg[1] == 0x115c && seg[2] == 0xa1e0
        }
    }
}

fn upsert_discovered_peer(sender_ip: IpAddr, p: &PeerDiscovery) {
    let sender_ip = normalize_ip(sender_ip);
    if !discovery::valid_peer(p) {
        return;
    }
    let ip_str = sender_ip.to_string();
    let incoming = config::DiscoveryPeer {
        id: p.id.clone(),
        ip_mac: HashMap::from([(ip_str.clone(), p.mac.clone())]),
        username: p.username.clone(),
        hostname: p.hostname.clone(),
        platform: p.platform.clone(),
        online: true,
    };

    {
        let mut recent = RECENT_PASSIVE_PEERS.lock().unwrap();
        let now = std::time::Instant::now();
        recent.retain(|_, (seen, _)| now.saturating_duration_since(*seen) <= PASSIVE_PEER_TTL);
        let prev_passive = recent.remove(&p.id).map(|(_, mut peer)| {
            peer.online = true;
            peer
        });
        if let Some(merged) = discovery::merge(incoming.clone(), prev_passive, 0) {
            recent.insert(p.id.clone(), (now, merged));
        }
    }

    let changed = {
        let _guard = LAN_PEERS_LOCK.lock().unwrap();
        let mut peers = config::LanPeers::load().peers;
        let prev_idx = peers
            .iter()
            .position(|existing| existing.is_same_peer(&incoming) || existing.id == incoming.id);
        let already_up_to_date = prev_idx
            .and_then(|idx| peers.get(idx))
            .map(|existing| {
                existing.online
                    && existing.ip_mac.contains_key(&ip_str)
                    && existing.hostname == incoming.hostname
                    && existing.username == incoming.username
                    && existing.platform == incoming.platform
            })
            .unwrap_or(false);
        if already_up_to_date {
            false
        } else {
            let previous = prev_idx.map(|idx| {
                let mut old = peers.remove(idx);
                old.online = true;
                old
            });
            if let Some(merged) = discovery::merge(incoming, previous, peers.len()) {
                peers.insert(0, merged);
                config::LanPeers::store(&peers);
                true
            } else {
                false
            }
        }
    };

    if changed {
        #[cfg(feature = "flutter")]
        crate::flutter_ffi::main_load_lan_peers();
    }
}

#[cfg(not(target_os = "ios"))]
pub(crate) fn send_tailscale_announcements() {
    if !is_discovery_enabled() || !is_server_active() {
        return;
    }
    if crate::network_access::is_tailscale_blocked(&Config::get_option(
        base::config::keys::OPTION_BLOCKED_NETWORKS,
    )) {
        return;
    }
    let mut local_ips = std::collections::HashSet::new();
    for iface in default_net::get_interfaces() {
        for v4 in iface.ipv4 {
            local_ips.insert(IpAddr::V4(v4.addr));
        }
        for v6 in iface.ipv6 {
            local_ips.insert(IpAddr::V6(v6.addr));
        }
    }
    let mut targets = std::collections::HashSet::new();
    for ip in query_tailscale_peer_ips() {
        let ip = normalize_ip(ip);
        if !local_ips.contains(&ip) {
            targets.insert(ip);
        }
    }
    let cached_peers = {
        let _guard = LAN_PEERS_LOCK.lock().unwrap();
        config::LanPeers::load().peers
    };
    for peer in &cached_peers {
        for ip_str in peer.ip_mac.keys() {
            if let Ok(ip) = ip_str.parse::<IpAddr>() {
                let ip = normalize_ip(ip);
                if is_tailscale_ip(ip) && !local_ips.contains(&ip) {
                    targets.insert(ip);
                }
            }
        }
    }
    if targets.is_empty() {
        return;
    }
    let mut msg_out = Message::new();
    msg_out.set_peer_discovery(build_self_peer_discovery("announce", None));
    let Ok(out) = msg_out.write_to_bytes() else {
        return;
    };
    let port = get_broadcast_port();
    let sock_v4 = UdpSocket::bind(SocketAddr::from(([0, 0, 0, 0], 0))).ok();
    let sock_v6 = bind_only_v6_udp(0)
        .or_else(|_| UdpSocket::bind(SocketAddr::from(([0u16; 8], 0))))
        .ok();
    for ip in targets {
        let dst = SocketAddr::new(ip, port);
        match ip {
            IpAddr::V4(_) => {
                if let Some(ref s) = sock_v4 {
                    let _ = s.send_to(&out, dst);
                }
            }
            IpAddr::V6(_) => {
                if let Some(ref s) = sock_v6 {
                    let _ = s.send_to(&out, dst);
                }
            }
        }
    }
}

#[cfg(target_os = "ios")]
pub(crate) fn send_tailscale_announcements() {}

#[cfg(any(not(target_os = "ios"), test))]
fn is_local_ping(ip: IpAddr, interfaces: impl FnOnce() -> Vec<default_net::Interface>) -> bool {
    match normalize_ip(ip) {
        IpAddr::V4(ip) => {
            if ip.is_private()
                || ip.is_link_local()
                || ip.is_loopback()
                || matches!(ip.octets(), [100, 64..=127, ..])
            {
                return true;
            }
            // LANs can use public addresses (#4663). A missing netmask would match every sender.
            interfaces()
                .into_iter()
                .flat_map(|iface| iface.ipv4)
                .any(|net| {
                    let mask = u32::from(net.netmask);
                    mask != 0 && (u32::from(ip) & mask) == (u32::from(net.addr) & mask)
                })
        }
        IpAddr::V6(v6) => {
            let seg0 = v6.segments()[0];
            v6.is_loopback()
                || (seg0 & 0xfe00) == 0xfc00 // Unique Local (includes Tailscale fd7a:115c:a1e0::/48)
                || (seg0 & 0xffc0) == 0xfe80 // Link-Local
        }
    }
}

#[tokio::main(flavor = "current_thread")]
pub async fn discover() -> ResultType<()> {
    discover_async().await
}

pub async fn discover_async() -> ResultType<()> {
    let sockets = create_broadcast_sockets();
    let peers = {
        let _guard = LAN_PEERS_LOCK.lock().unwrap();
        config::LanPeers::load().peers
    };
    send_query(&sockets, &peers)?;
    let deadline = Instant::now() + discovery::SCAN_DURATION;
    let rx = spawn_wait_responses(sockets, deadline);
    handle_received_peers(rx, deadline, peers).await?;

    log::info!("discover ping done");
    Ok(())
}

pub fn send_wol(id: String) {
    #[cfg(not(target_os = "ios"))]
    let interfaces = default_net::get_interfaces();
    for peer in &config::LanPeers::load().peers {
        if peer.id == id
            || peer.ip_mac.contains_key(&id)
            || preferred_discovery_peer_address(peer) == id
            || (!peer.hostname.is_empty() && peer.hostname.eq_ignore_ascii_case(&id))
        {
            for (_, mac) in peer.ip_mac.iter() {
                if let Ok(mac_addr) = mac.parse() {
                    #[cfg(not(target_os = "ios"))]
                    for interface in &interfaces {
                        for ipv4 in &interface.ipv4 {
                            // remove below mask check to avoid unexpected bug
                            // if (u32::from(ipv4.addr) & u32::from(ipv4.netmask)) == (u32::from(peer_ip) & u32::from(ipv4.netmask))
                            log::info!("Send wol to {mac_addr} of {}", ipv4.addr);
                            allow_err!(wol::send_wol(mac_addr, None, Some(IpAddr::V4(ipv4.addr))));
                        }
                    }
                    #[cfg(target_os = "ios")]
                    {
                        log::info!("Send wol broadcast to {mac_addr}");
                        allow_err!(wol::send_wol(mac_addr, None, None));
                    }
                }
            }
            break;
        }
    }
}

#[inline]
pub(crate) fn get_broadcast_port() -> u16 {
    (RENDEZVOUS_PORT + 3) as _
}

#[cfg(not(target_os = "ios"))]
fn get_mac(ip: &IpAddr) -> String {
    get_mac_by_ip(ip).unwrap_or_default()
}

#[cfg(not(target_os = "ios"))]
fn get_mac_by_ip(ip: &IpAddr) -> ResultType<String> {
    for interface in default_net::get_interfaces() {
        match ip {
            IpAddr::V4(local_ipv4) => {
                if interface.ipv4.iter().any(|x| x.addr == *local_ipv4) {
                    if let Some(mac_addr) = interface.mac_addr {
                        return Ok(mac_addr.address());
                    }
                }
            }
            IpAddr::V6(local_ipv6) => {
                if interface.ipv6.iter().any(|x| x.addr == *local_ipv6) {
                    if let Some(mac_addr) = interface.mac_addr {
                        return Ok(mac_addr.address());
                    }
                }
            }
        }
    }
    bail!("No interface found for ip: {:?}", ip);
}

// Mainly from https://github.com/shellrow/default-net/blob/cf7ca24e7e6e8e566ed32346c9cfddab3f47e2d6/src/interface/shared.rs#L4
fn get_ipaddr_by_peer<A: ToSocketAddrs>(peer: A) -> Option<IpAddr> {
    let target = peer.to_socket_addrs().ok()?.next()?;
    let norm_ip = normalize_ip(target.ip());
    let bind_addr = if norm_ip.is_ipv4() {
        "0.0.0.0:0"
    } else {
        "[::]:0"
    };
    let socket = UdpSocket::bind(bind_addr).ok()?;
    socket.connect(SocketAddr::new(norm_ip, target.port())).ok()?;
    socket.local_addr().ok().map(|addr| normalize_ip(addr.ip()))
}

#[derive(Default)]
struct BroadcastSockets {
    sockets: Vec<UdpSocket>,
    local_macs: HashMap<IpAddr, String>,
}

fn create_broadcast_sockets() -> BroadcastSockets {
    let mut broadcast = BroadcastSockets::default();
    let mut ipv4s = Vec::new();
    // TODO: maybe we should use a better way to get ipv4 addresses.
    // But currently, it's ok to use `[Ipv4Addr::UNSPECIFIED]` for discovery.
    // `default_net::get_interfaces()` causes undefined symbols error when `flutter build` on iOS simulator x86_64
    #[cfg(not(any(target_os = "ios")))]
    for interface in default_net::get_interfaces() {
        for ipv4 in &interface.ipv4 {
            ipv4s.push(ipv4.addr.clone());
            if let Some(mac) = interface.mac_addr {
                broadcast
                    .local_macs
                    .entry(IpAddr::V4(ipv4.addr))
                    .or_insert_with(|| mac.address());
            }
        }
    }
    ipv4s.push(Ipv4Addr::UNSPECIFIED); // for robustness
    for v4_addr in ipv4s {
        // removing v4_addr.is_private() check, https://github.com/rustdesk/rustdesk/issues/4663
        if let Ok(s) = UdpSocket::bind(SocketAddr::from((v4_addr, 0))) {
            if s.set_broadcast(true).is_ok() {
                broadcast.sockets.push(s);
            }
        }
    }
    if let Ok(v6_sock) =
        bind_only_v6_udp(0).or_else(|_| UdpSocket::bind(SocketAddr::from(([0u16; 8], 0))))
    {
        broadcast.sockets.push(v6_sock);
    }
    broadcast
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn run_tailscale_status_json_with_timeout(
    mut cmd: std::process::Command,
    timeout: std::time::Duration,
) -> Option<Vec<u8>> {
    use std::io::Read;
    use std::process::Stdio;

    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = cmd.spawn().ok()?;
    let mut stdout_pipe = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout_pipe.read_to_end(&mut buf);
        buf
    });

    let deadline = std::time::Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let out = reader.join().ok()?;
                return if status.success() { Some(out) } else { None };
            }
            Ok(None) => {
                if std::time::Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn query_tailscale_peer_ips() -> Vec<IpAddr> {
    use std::path::PathBuf;
    let mut candidates: Vec<PathBuf> = Vec::new();
    #[cfg(target_os = "macos")]
    {
        candidates.push(PathBuf::from("/opt/homebrew/bin/tailscale"));
        candidates.push(PathBuf::from("/").join("usr").join("local").join("bin").join("tailscale"));
        candidates.push(PathBuf::from("tailscale"));
        // Only invoke /Applications/Tailscale.app/Contents/MacOS/Tailscale on Standalone builds;
        // App Store / System Extension builds (`io.tailscale.ipn.macsys`) launch the Cocoa GUI runloop and block.
        let app_plist = std::fs::read_to_string("/Applications/Tailscale.app/Contents/Info.plist")
            .unwrap_or_default();
        if !app_plist.contains("io.tailscale.ipn.macsys") {
            candidates.push(PathBuf::from("/Applications/Tailscale.app/Contents/MacOS/Tailscale"));
        }
    }
    #[cfg(target_os = "linux")]
    {
        candidates.push(PathBuf::from("tailscale"));
        candidates.push(PathBuf::from("/").join("usr").join("bin").join("tailscale"));
        candidates.push(PathBuf::from("/").join("usr").join("local").join("bin").join("tailscale"));
    }
    #[cfg(target_os = "windows")]
    {
        candidates.push(PathBuf::from("tailscale"));
        candidates.push(PathBuf::from(r"C:\Program Files\Tailscale\tailscale.exe"));
    }

    for bin in candidates {
        let mut cmd = std::process::Command::new(&bin);
        cmd.args(["status", "--json"]);
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        let Some(stdout) =
            run_tailscale_status_json_with_timeout(cmd, std::time::Duration::from_millis(1500))
        else {
            continue;
        };
        let Ok(val) = serde_json::from_slice::<serde_json::Value>(&stdout) else {
            continue;
        };
        let mut ips = Vec::new();
        if let Some(peers) = val.get("Peer").and_then(|p| p.as_object()) {
            for (_key, peer_obj) in peers {
                let online = peer_obj
                    .get("Online")
                    .and_then(|o| o.as_bool())
                    .unwrap_or(true);
                if !online {
                    continue;
                }
                if let Some(ts_ips) = peer_obj.get("TailscaleIPs").and_then(|a| a.as_array()) {
                    for ip_val in ts_ips {
                        if let Some(ip_str) = ip_val.as_str() {
                            if let Ok(ip) = ip_str.parse::<IpAddr>() {
                                ips.push(ip);
                            }
                        }
                    }
                }
            }
        }
        return ips;
    }
    Vec::new()
}

#[cfg(any(target_os = "android", target_os = "ios"))]
fn query_tailscale_peer_ips() -> Vec<IpAddr> {
    Vec::new()
}

fn collect_unicast_discovery_targets(cached: &[config::DiscoveryPeer]) -> Vec<IpAddr> {
    let mut local_ips: std::collections::HashSet<IpAddr> = std::collections::HashSet::new();
    #[cfg(not(target_os = "ios"))]
    for iface in default_net::get_interfaces() {
        for v4 in iface.ipv4 {
            local_ips.insert(IpAddr::V4(v4.addr));
        }
        for v6 in iface.ipv6 {
            local_ips.insert(IpAddr::V6(v6.addr));
        }
    }

    let mut targets = std::collections::HashSet::new();
    for ip in query_tailscale_peer_ips() {
        if !local_ips.contains(&ip) {
            targets.insert(ip);
        }
    }
    for peer in cached {
        for ip_str in peer.ip_mac.keys() {
            if let Ok(ip) = ip_str.parse::<IpAddr>() {
                if !local_ips.contains(&ip) {
                    targets.insert(ip);
                }
            }
        }
    }
    for (recent_id, _, _) in config::PeerConfig::peers(None) {
        let host_part = recent_id
            .strip_prefix('[')
            .and_then(|s| s.split(']').next())
            .unwrap_or_else(|| recent_id.split(':').next().unwrap_or(&recent_id));
        if let Ok(ip) = host_part.parse::<IpAddr>() {
            if !local_ips.contains(&ip) {
                targets.insert(ip);
            }
        }
    }
    targets.into_iter().collect()
}

fn send_query(broadcast: &BroadcastSockets, cached: &[config::DiscoveryPeer]) -> ResultType<()> {
    if broadcast.sockets.is_empty() {
        bail!("Found no bindable discovery sockets");
    }

    let mut msg_out = Message::new();
    let id = local_discovery_node_key();
    let mut hostname = crate::whoami_hostname();
    if hostname == "localhost" {
        hostname = "unknown".to_owned();
    }
    #[cfg(not(target_os = "ios"))]
    let platform = whoami::platform().to_string();
    #[cfg(target_os = "ios")]
    let platform = "iOS".to_owned();
    let peer = PeerDiscovery {
        cmd: "ping".to_owned(),
        id,
        hostname,
        username: crate::platform::get_active_username(),
        platform,
        ..Default::default()
    };
    msg_out.set_peer_discovery(peer);
    let out = msg_out.write_to_bytes()?;
    let port = get_broadcast_port();
    let maddr = SocketAddr::from(([255, 255, 255, 255], port));
    let mut unicast_v4: Option<&UdpSocket> = None;
    let mut unicast_v6: Option<&UdpSocket> = None;
    for socket in &broadcast.sockets {
        if let Ok(local) = socket.local_addr() {
            if local.is_ipv4() {
                allow_err!(socket.send_to(&out, maddr));
                if local.ip().is_unspecified() || unicast_v4.is_none() {
                    unicast_v4 = Some(socket);
                }
            } else if local.is_ipv6() {
                unicast_v6 = Some(socket);
            }
        }
    }
    for ip in collect_unicast_discovery_targets(cached) {
        let dst = SocketAddr::new(ip, port);
        match ip {
            IpAddr::V4(_) => {
                if let Some(sock) = unicast_v4 {
                    let _ = sock.send_to(&out, dst);
                }
            }
            IpAddr::V6(_) => {
                if let Some(sock) = unicast_v6 {
                    let _ = sock.send_to(&out, dst);
                }
            }
        }
    }
    log::info!("discover ping sent (LAN broadcast + Tailscale unicast)");
    Ok(())
}

fn wait_response(
    socket: UdpSocket,
    timeout: Option<std::time::Duration>,
    scan: Arc<discovery::Scan>,
) -> ResultType<()> {
    let local_ip = socket
        .local_addr()
        .ok()
        .map(|addr| normalize_ip(addr.ip()))
        .filter(|ip| !ip.is_unspecified());
    let self_key = local_discovery_node_key();
    let legacy_self_id = Config::get_id();

    socket.set_read_timeout(timeout)?;
    while scan.is_open() {
        let mut buf = [0; 2048];
        if let Some((len, addr)) = scan.accept(socket.recv_from(&mut buf))? {
            if let Ok(msg_in) = Message::parse_from_bytes(&buf[0..len]) {
                match msg_in.union {
                    Some(rendezvous_message::Union::PeerDiscovery(p)) => {
                        if p.cmd == "pong" || p.cmd == "announce" {
                            if !discovery::valid_peer(&p) {
                                continue;
                            }
                            if !p.id.is_empty() && (p.id == self_key || p.id == legacy_self_id) {
                                continue;
                            }
                            let sender_ip = normalize_ip(addr.ip());
                            let peer_sock = SocketAddr::new(sender_ip, addr.port());
                            let local_mac = local_ip
                                .or_else(|| get_ipaddr_by_peer(&peer_sock))
                                .and_then(|ip| scan.local_macs.get(&ip));
                            if p.mac.is_empty() || local_mac != Some(&p.mac) {
                                scan.submit(config::DiscoveryPeer {
                                    id: p.id.clone(),
                                    ip_mac: HashMap::from([(sender_ip.to_string(), p.mac.clone())]),
                                    username: p.username.clone(),
                                    hostname: p.hostname.clone(),
                                    platform: p.platform.clone(),
                                    online: true,
                                });
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    Ok(())
}

fn spawn_wait_responses(
    broadcast: BroadcastSockets,
    deadline: Instant,
) -> Receiver<config::DiscoveryPeer> {
    let (tx, rx) = channel(discovery::MAX_PEERS);
    let tx = Arc::new(discovery::Scan::new(deadline, tx, broadcast.local_macs));
    for socket in broadcast.sockets {
        let tx_clone = tx.clone();
        std::thread::spawn(move || {
            allow_err!(wait_response(
                socket,
                Some(std::time::Duration::from_millis(10)),
                tx_clone
            ));
        });
    }
    rx
}

fn merge_recent_passive_peers(peers: &mut Vec<config::DiscoveryPeer>) {
    let passive: Vec<config::DiscoveryPeer> = {
        let mut recent = RECENT_PASSIVE_PEERS.lock().unwrap();
        let now = std::time::Instant::now();
        recent.retain(|_, (seen, _)| now.saturating_duration_since(*seen) <= PASSIVE_PEER_TTL);
        recent.values().map(|(_, p)| p.clone()).collect()
    };
    for p in passive {
        let previous = peers
            .iter()
            .position(|existing| existing.is_same_peer(&p) || existing.id == p.id)
            .map(|i| peers.remove(i));
        if let Some(merged) = discovery::merge(p, previous, peers.len()) {
            peers.insert(0, merged);
        }
    }
}

async fn handle_received_peers(
    mut rx: Receiver<config::DiscoveryPeer>,
    deadline: Instant,
    cached: Vec<config::DiscoveryPeer>,
) -> ResultType<()> {
    let mut peers = cached;
    peers.iter_mut().for_each(|peer| {
        peer.online = false;
    });

    let incremental = discovery::incremental_saves(&peers);
    let mut last_write_time: Option<Instant> = None;
    loop {
        tokio::select! {
            _ = tokio::time::sleep_until(deadline) => break,
            data = rx.recv() => match data {
                Some(peer) if Instant::now() < deadline => {
                    let previous = peers.iter().position(|p| p.is_same_peer(&peer))
                        .or_else(|| peers.iter().position(|p| p.id == peer.id))
                        .map(|i| peers.remove(i));
                    let Some(peer) = discovery::merge(peer, previous, peers.len()) else {
                        continue;
                    };
                    peers.insert(0, peer);
                    if incremental && last_write_time.map(|t| t.elapsed().as_millis() > 300).unwrap_or(true) {
                        merge_recent_passive_peers(&mut peers);
                        {
                            let _guard = LAN_PEERS_LOCK.lock().unwrap();
                            config::LanPeers::store(&peers);
                        }
                        #[cfg(feature = "flutter")]
                        crate::flutter_ffi::main_load_lan_peers();
                        last_write_time = Some(Instant::now());
                    }
                }
                _ => {
                    break
                }
            }
        }
    }

    merge_recent_passive_peers(&mut peers);
    {
        let _guard = LAN_PEERS_LOCK.lock().unwrap();
        config::LanPeers::store(&peers);
    }
    #[cfg(feature = "flutter")]
    crate::flutter_ffi::main_load_lan_peers();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::is_local_ping;
    use default_net::{ip::Ipv4Net, Interface};
    use std::net::{IpAddr, Ipv6Addr};

    #[test]
    fn answers_only_local_pings() {
        let interfaces = || {
            let mut iface = Interface::dummy();
            iface.ipv4.push(Ipv4Net::new([203, 0, 113, 10].into(), 24));
            vec![iface]
        };
        assert!(!is_local_ping([198, 51, 100, 20].into(), interfaces));
        for ip in [
            [203, 0, 113, 20],
            [10, 77, 2, 20],
            [172, 16, 0, 1],
            [192, 168, 0, 1],
            [169, 254, 1, 2],
            [100, 64, 0, 1],
            [127, 0, 0, 1],
        ] {
            assert!(is_local_ping(ip.into(), interfaces), "{ip:?}");
        }
        // Dual-stack IPv6 sockets deliver IPv4 packets as ::ffff:a.b.c.d
        let mapped_ts = IpAddr::V6(Ipv6Addr::new(0, 0, 0, 0, 0, 0xffff, 0x6468, 0x673e));
        let mapped_lan = IpAddr::V6(Ipv6Addr::new(0, 0, 0, 0, 0, 0xffff, 0xac1a, 0xe7bf));
        let mapped_pub = IpAddr::V6(Ipv6Addr::new(0, 0, 0, 0, 0, 0xffff, 0xc633, 0x6414));
        assert!(is_local_ping(mapped_ts, interfaces));
        assert!(is_local_ping(mapped_lan, interfaces));
        assert!(!is_local_ping(mapped_pub, interfaces));
    }
}
