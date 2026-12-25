//! Headless CLI & AI Agent interface (`laoluandesk cli ...`).
//!
//! 100% reuses existing serverless P2P ports (`28118/tcp` direct encrypted P2P connection and
//! `28119/udp` LAN + Tailscale discovery) with ZERO extra ports and ZERO GUI / X11 / Wayland
//! requirements.
//!
//! Subcommands:
//! - `laoluandesk cli discover [--timeout-ms <ms>] [--json]`
//! - `laoluandesk cli status   <target> [auth] [--json]`
//! - `laoluandesk cli exec     <target> [auth] [--cwd <dir>] [--env K=V]... [--timeout <s>] [--stdin | --stdin-text <s>] [--raw-argv] [--json] [--] <cmd...>`
//! - `laoluandesk cli shell    <target> [auth] [--rows <r>] [--cols <c>] [--cmd <init>]`
//! - `laoluandesk cli screenshot <target> [auth] [-o <path> | --stdout] [--display <n>] [--format <jpeg|png>] [--quality <10-100>] [--max-width <w>] [--max-height <h>] [--json]`
//! - `laoluandesk cli record   <target> [auth] [-o <path.webm|path.mp4>] [-d|--duration <s>] [--display <n>] [--codec <auto|vp9|av1|h265|h264>] [--fps <1-60>] [--quality <balanced|best|low|10-100>] [--json]`

use crate::common::check_port;
use base::message_proto::{
    option_message::BoolOption, supported_decoding::PreferCodec, terminal_response, Auth2FA,
    CaptureDisplays, CloseTerminal, ExecTerminal, Hash, ImageQuality, LoginRequest, Message, Misc,
    OpenTerminal, OptionMessage, PeerInfo, PublicKey, ResizeTerminal, ScreenshotFormat,
    ScreenshotRequest, SupportedDecoding, SwitchDisplay, Terminal, TerminalAction, TerminalData,
};
use bytes::Bytes;
use hbb_common::{
    anyhow, bail, compress,
    config::{self, Config, PeerConfig, CONNECT_TIMEOUT, READ_TIMEOUT},
    protobuf::{Message as _, MessageField},
    rendezvous_proto::{ConnType, IdPk},
    serde_json::{self, json},
    sha2::{Digest, Sha256},
    socket_client::connect_tcp_local,
    sodiumoxide::crypto::{box_, secretbox, sign},
    tcp, timeout, tokio, ResultType, Stream,
};
use scrap::record::DirectStreamRecorder;
use std::{
    collections::HashMap,
    io::{self, IsTerminal, Read, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

const ENV_PASSWORD: &str = "LAOLUANDESK_PASSWORD";
const ENV_2FA: &str = "LAOLUANDESK_2FA";

#[derive(Clone, Default)]
struct CliAuthOpts {
    target: String,
    port_override: Option<i32>,
    password: Option<String>,
    password_stdin: bool,
    totp_code: Option<String>,
    os_username: String,
    os_password: String,
}

pub fn is_cli_invocation(first_arg: &str) -> bool {
    matches!(first_arg, "cli" | "--cli")
}

#[cfg(windows)]
fn attach_parent_console_on_windows() {
    const ATTACH_PARENT_PROCESS: u32 = 0xFFFF_FFFF;
    #[link(name = "kernel32")]
    extern "system" {
        fn AttachConsole(dwProcessId: u32) -> i32;
    }
    unsafe {
        let _ = AttachConsole(ATTACH_PARENT_PROCESS);
    }
}

pub fn run_cli_and_exit(args: &[String]) -> ! {
    #[cfg(windows)]
    attach_parent_console_on_windows();

    let code = match dispatch_cli(args) {
        Ok(c) => c,
        Err(err) => {
            if args.iter().any(|a| a == "--json") {
                let payload = json!({
                    "ok": false,
                    "error": format!("{:#}", err),
                });
                let _ = writeln!(io::stdout(), "{}", payload);
            } else {
                let _ = writeln!(io::stderr(), "Error: {:#}", err);
            }
            1
        }
    };
    let _ = io::stdout().flush();
    let _ = io::stderr().flush();
    std::process::exit(code);
}

fn print_cli_help() {
    println!(
        "\
laoluandesk {ver} — Headless P2P CLI & AI Agent Interface (reuses 28118/tcp & 28119/udp, zero extra ports)

USAGE:
  laoluandesk cli <SUBCOMMAND> [OPTIONS]

SUBCOMMANDS:
  discover     Discover online LAN & Tailscale hosts via UDP 28119
  status       Probe a host over TCP 28118 (OS, version, displays, terminal capability)
  exec         Run a non-interactive command for AI Agents / scripts (clean stdout/stderr/exit_code)
  shell        Open an interactive or piped PTY terminal session over TCP 28118
  screenshot   Capture a bandwidth-optimized single frame (server-side JPEG/PNG + proportional resize)
  record       Record a duration-bounded screen video (.webm/.mp4) via zero-re-encode delta stream copy

COMMON AUTH OPTIONS (for status / exec / shell / screenshot / record):
  -p, --password <PW>       Access password (or set env {env_pw})
      --password-stdin      Read access password from first line of stdin
      --2fa <CODE>          6-digit 2FA TOTP code (or set env {env_2fa})
      --port <PORT>         Override remote direct P2P TCP port (default: 28118)
      --json                Emit machine-readable JSON on stdout

EXAMPLES:
  # 1. Discover LAN & Tailscale hosts as JSON
  laoluandesk cli discover --json

  # 2. Run a non-interactive command (AI-friendly clean stdout/stderr & exit code)
  {env_pw}=secret laoluandesk cli exec cachyos-t3 --cwd /var/log --timeout 30 -- uname -a
  {env_pw}=secret laoluandesk cli exec 100.96.167.41 --json -- \"git status -sb\"

  # 3. Bandwidth-saving screenshot (~90% smaller than raw PNG)
  {env_pw}=secret laoluandesk cli screenshot cachyos-t3 -o screen.jpg --quality 80 --max-width 1920

  # 4. Record 10s of remote screen directly into WebM (VP9/AV1 delta frames, zero re-encoding)
  {env_pw}=secret laoluandesk cli record cachyos-t3 --duration 10 -o demo.webm --fps 15
",
        ver = crate::VERSION,
        env_pw = ENV_PASSWORD,
        env_2fa = ENV_2FA
    );
}

pub fn dispatch_cli(args: &[String]) -> ResultType<i32> {
    if args.is_empty() || matches!(args[0].as_str(), "-h" | "--help" | "help") {
        print_cli_help();
        return Ok(0);
    }

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .worker_threads(2)
        .build()?;

    let sub = args[0].as_str();
    let rest = &args[1..];
    match sub {
        "discover" => rt.block_on(cmd_discover(rest)),
        "status" => rt.block_on(cmd_status(rest)),
        "exec" => rt.block_on(cmd_exec(rest)),
        "shell" => rt.block_on(cmd_shell(rest)),
        "screenshot" | "shot" => rt.block_on(cmd_screenshot(rest)),
        "record" | "rec" => rt.block_on(cmd_record(rest)),
        other => bail!("Unknown cli subcommand '{}'. Run `laoluandesk cli --help`.", other),
    }
}

fn next_opt_val<'a>(args: &'a [String], idx: &mut usize, flag: &str) -> ResultType<&'a str> {
    *idx += 1;
    let Some(v) = args.get(*idx) else {
        bail!("Option '{}' requires a value", flag);
    };
    Ok(v.as_str())
}

fn try_consume_common_auth_flag(
    args: &[String],
    idx: &mut usize,
    auth: &mut CliAuthOpts,
) -> ResultType<bool> {
    match args[*idx].as_str() {
        "-p" | "--password" => {
            auth.password = Some(next_opt_val(args, idx, "--password")?.to_owned());
            Ok(true)
        }
        "--password-stdin" => {
            auth.password_stdin = true;
            Ok(true)
        }
        "--2fa" | "--totp" => {
            auth.totp_code = Some(next_opt_val(args, idx, "--2fa")?.to_owned());
            Ok(true)
        }
        "--port" => {
            let p: i32 = next_opt_val(args, idx, "--port")?
                .parse()
                .map_err(|_| anyhow::anyhow!("Invalid --port number"))?;
            if !(1..=65535).contains(&p) {
                bail!("--port must be in 1..=65535");
            }
            auth.port_override = Some(p);
            Ok(true)
        }
        "--os-user" => {
            auth.os_username = next_opt_val(args, idx, "--os-user")?.to_owned();
            Ok(true)
        }
        "--os-password" => {
            auth.os_password = next_opt_val(args, idx, "--os-password")?.to_owned();
            Ok(true)
        }
        _ => Ok(false),
    }
}

fn resolve_plaintext_password(auth: &CliAuthOpts) -> ResultType<Option<String>> {
    if auth.password_stdin {
        let mut line = String::new();
        io::stdin().read_line(&mut line)?;
        let trimmed = line.trim_end_matches(&['\r', '\n'][..]).to_owned();
        return Ok(Some(trimmed));
    }
    if let Some(ref p) = auth.password {
        return Ok(Some(p.clone()));
    }
    if let Ok(env_p) = std::env::var(ENV_PASSWORD) {
        if !env_p.is_empty() {
            return Ok(Some(env_p));
        }
    }
    Ok(None)
}

fn resolve_totp_code(auth: &CliAuthOpts) -> Option<String> {
    if let Some(ref c) = auth.totp_code {
        if !c.trim().is_empty() {
            return Some(c.trim().to_owned());
        }
    }
    std::env::var(ENV_2FA)
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

// =========================================================================
// 1. DISCOVER (Reuses UDP 28119 LAN Broadcast + Tailscale Unicast Discovery)
// =========================================================================

async fn cmd_discover(args: &[String]) -> ResultType<i32> {
    let mut timeout_ms = 1200u64;
    let mut as_json = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                println!("Usage: laoluandesk cli discover [--timeout-ms <ms>] [--json]");
                return Ok(0);
            }
            "--json" => as_json = true,
            "--timeout-ms" => {
                timeout_ms = next_opt_val(args, &mut i, "--timeout-ms")?
                    .parse::<u64>()
                    .map_err(|_| anyhow::anyhow!("Invalid --timeout-ms"))?
                    .clamp(150, 15_000);
            }
            other => bail!("Unknown option '{}' for `cli discover`", other),
        }
        i += 1;
    }

    // Spawn a short listener if local --server isn't already holding UDP 28119,
    // and send active broadcast + Tailscale unicast discovery pings.
    std::thread::spawn(|| {
        let _ = crate::lan::start_listening();
    });
    tokio::time::sleep(Duration::from_millis(60)).await;
    let _ = crate::lan::discover_async().await;
    if timeout_ms > 150 {
        tokio::time::sleep(Duration::from_millis(timeout_ms.min(500))).await;
    }

    let peers = config::LanPeers::load().peers;
    let items: Vec<serde_json::Value> = peers
        .iter()
        .map(|p| {
            let mut ips: Vec<String> = p.ip_mac.keys().cloned().collect();
            ips.sort();
            json!({
                "hostname": p.hostname,
                "username": p.username,
                "platform": p.platform,
                "ips": ips,
            })
        })
        .collect();

    if as_json {
        println!(
            "{}",
            serde_json::to_string(&json!({
                "ok": true,
                "count": items.len(),
                "peers": items,
            }))?
        );
    } else if items.is_empty() {
        println!("No online LAN or Tailscale hosts discovered.");
    } else {
        println!("{:<24} {:<12} {:<16} {}", "HOSTNAME", "PLATFORM", "USER", "IPS");
        for p in &peers {
            let mut ips: Vec<String> = p.ip_mac.keys().cloned().collect();
            ips.sort();
            println!(
                "{:<24} {:<12} {:<16} {}",
                p.hostname,
                p.platform,
                p.username,
                ips.join(",")
            );
        }
    }
    Ok(0)
}

// =========================================================================
// Shared 28118/tcp P2P Direct Connection & Challenge-Response Authenticator
// =========================================================================

fn lookup_discovered_peer_ips(query: &str) -> Vec<String> {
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

    let ip_rank = |ip_str: &str| -> u8 {
        match ip_str.parse::<std::net::IpAddr>() {
            Ok(std::net::IpAddr::V4(v4)) => {
                if matches!(v4.octets(), [100, 64..=127, ..]) {
                    1
                } else {
                    let addr_u32 = u32::from(v4);
                    if local_v4_nets.iter().any(|(net, mask)| (addr_u32 & *mask) == *net) {
                        0
                    } else {
                        2
                    }
                }
            }
            Ok(std::net::IpAddr::V6(_)) => 3,
            Err(_) => 4,
        }
    };

    let mut ips: Vec<String> = config::LanPeers::load()
        .peers
        .into_iter()
        .filter(|p| {
            p.ip_mac.contains_key(query)
                || (!p.hostname.is_empty() && p.hostname.eq_ignore_ascii_case(query))
        })
        .flat_map(|p| p.ip_mac.into_keys())
        .collect();
    ips.sort_by(|a, b| ip_rank(a).cmp(&ip_rank(b)).then_with(|| a.cmp(b)));
    ips.dedup();
    ips
}

async fn open_direct_p2p_stream(target: &str, port_override: Option<i32>) -> ResultType<(Stream, String)> {
    let trimmed = target.trim();
    if trimmed.is_empty() {
        bail!("Missing target host or IP");
    }
    if trimmed.chars().all(|c| c.is_ascii_digit()) {
        bail!("Direct P2P connections require an IP address or hostname");
    }
    let port = port_override.unwrap_or_else(crate::get_direct_port);

    if hbb_common::is_ip_str(trimmed) {
        let ep = if port_override.is_some() && !trimmed.contains(':') {
            format!("{}:{}", trimmed, port)
        } else {
            check_port(trimmed, port)
        };
        let s = connect_tcp_local(ep.as_str(), None, CONNECT_TIMEOUT).await?;
        return Ok((s, ep));
    }

    if hbb_common::is_domain_port_str(trimmed) {
        let s = connect_tcp_local(trimmed, None, CONNECT_TIMEOUT).await?;
        return Ok((s, trimmed.to_owned()));
    }

    let candidates = lookup_discovered_peer_ips(trimmed);
    let mut last_err = None;
    for ip in &candidates {
        let ep = check_port(ip, port);
        match connect_tcp_local(ep.as_str(), None, CONNECT_TIMEOUT).await {
            Ok(s) => return Ok((s, ep)),
            Err(e) => last_err = Some(e),
        }
    }

    let ep = check_port(trimmed, port);
    match connect_tcp_local(ep.as_str(), None, CONNECT_TIMEOUT).await {
        Ok(s) => Ok((s, ep)),
        Err(e) => {
            if let Some(prev) = last_err {
                Err(prev)
            } else {
                Err(e)
            }
        }
    }
}

fn compute_login_password_proof(
    target: &str,
    plain_pw: Option<&str>,
    hash: &Hash,
) -> Vec<u8> {
    if let Some(pw) = plain_pw {
        if !pw.is_empty() {
            let mut h1 = Sha256::new();
            h1.update(pw.as_bytes());
            h1.update(hash.salt.as_bytes());
            let salted = h1.finalize();

            let mut h2 = Sha256::new();
            h2.update(&salted);
            h2.update(hash.challenge.as_bytes());
            return h2.finalize()[..].to_vec();
        }
    }

    let peer_cfg = PeerConfig::load(target);
    if !peer_cfg.password.is_empty() {
        let mut h2 = Sha256::new();
        h2.update(&peer_cfg.password);
        h2.update(hash.challenge.as_bytes());
        return h2.finalize()[..].to_vec();
    }

    let default_pw = Config::get_option("default-connect-password");
    if !default_pw.is_empty() {
        let mut h1 = Sha256::new();
        h1.update(default_pw.as_bytes());
        h1.update(hash.salt.as_bytes());
        let salted = h1.finalize();

        let mut h2 = Sha256::new();
        h2.update(&salted);
        h2.update(hash.challenge.as_bytes());
        return h2.finalize()[..].to_vec();
    }

    Vec::new()
}

fn negotiate_signed_id_if_offered(stream: &mut Stream, signed_id_bytes: &[u8]) -> ResultType<Option<Message>> {
    // libsodium attached signature carries 64-byte Ed25519 sig followed by serialized IdPk
    if signed_id_bytes.len() > sign::SIGNATUREBYTES {
        if let Ok(id_pk) = IdPk::parse_from_bytes(&signed_id_bytes[sign::SIGNATUREBYTES..]) {
            if id_pk.pk.len() == box_::PUBLICKEYBYTES {
                let mut their_pk_arr = [0u8; box_::PUBLICKEYBYTES];
                their_pk_arr.copy_from_slice(&id_pk.pk);
                let their_pk = box_::PublicKey(their_pk_arr);
                let (our_pk, our_sk) = box_::gen_keypair();
                let sym_key = secretbox::gen_key();
                let nonce = box_::Nonce([0u8; box_::NONCEBYTES]);
                let sealed_key = box_::seal(&sym_key.0, &nonce, &their_pk, &our_sk);
                let picked = tcp::kx_version_for(id_pk.kx_version);

                let mut pk_msg = Message::new();
                pk_msg.set_public_key(PublicKey {
                    asymmetric_value: Bytes::from(our_pk.0.to_vec()),
                    symmetric_value: Bytes::from(sealed_key),
                    kx_version: picked,
                    ..Default::default()
                });
                // Caller sends pk_msg BEFORE activating negotiated key on stream
                stream.set_negotiated_key(
                    sym_key,
                    true,
                    &tcp::KxTranscript {
                        initiator_pk: &our_pk.0,
                        responder_pk: &their_pk_arr,
                        advertised: id_pk.kx_version,
                        picked,
                    },
                )?;
                return Ok(Some(pk_msg));
            }
        }
    }
    let mut fallback = Message::new();
    fallback.set_public_key(PublicKey::new());
    Ok(Some(fallback))
}

async fn connect_and_authenticate_p2p(
    auth: &CliAuthOpts,
    conn_type: ConnType,
    option_msg: OptionMessage,
    plain_pw: Option<&str>,
) -> ResultType<(Stream, PeerInfo, String)> {
    let (mut stream, resolved_ep) =
        open_direct_p2p_stream(&auth.target, auth.port_override).await?;
    let totp = resolve_totp_code(auth);
    let mut sent_2fa = false;

    loop {
        let Some(frame_res) = timeout(READ_TIMEOUT, stream.next())
            .await
            .map_err(|_| anyhow::anyhow!("Timed out during P2P handshake with {}", resolved_ep))?
        else {
            bail!("Connection closed by remote host {} during handshake", resolved_ep);
        };
        let bytes = frame_res?;
        let Ok(msg_in) = Message::parse_from_bytes(&bytes) else {
            continue;
        };

        match msg_in.union {
            Some(base::message_proto::message::Union::SignedId(si)) => {
                // Note: send PublicKey in cleartext BEFORE enabling symmetric encryption on stream
                if si.id.len() > sign::SIGNATUREBYTES {
                    if let Ok(id_pk) = IdPk::parse_from_bytes(&si.id[sign::SIGNATUREBYTES..]) {
                        if id_pk.pk.len() == box_::PUBLICKEYBYTES {
                            let mut their_pk_arr = [0u8; box_::PUBLICKEYBYTES];
                            their_pk_arr.copy_from_slice(&id_pk.pk);
                            let their_pk = box_::PublicKey(their_pk_arr);
                            let (our_pk, our_sk) = box_::gen_keypair();
                            let sym_key = secretbox::gen_key();
                            let nonce = box_::Nonce([0u8; box_::NONCEBYTES]);
                            let sealed_key = box_::seal(&sym_key.0, &nonce, &their_pk, &our_sk);
                            let picked = tcp::kx_version_for(id_pk.kx_version);

                            let mut pk_msg = Message::new();
                            pk_msg.set_public_key(PublicKey {
                                asymmetric_value: Bytes::from(our_pk.0.to_vec()),
                                symmetric_value: Bytes::from(sealed_key),
                                kx_version: picked,
                                ..Default::default()
                            });
                            timeout(CONNECT_TIMEOUT, stream.send(&pk_msg)).await??;
                            stream.set_negotiated_key(
                                sym_key,
                                true,
                                &tcp::KxTranscript {
                                    initiator_pk: &our_pk.0,
                                    responder_pk: &their_pk_arr,
                                    advertised: id_pk.kx_version,
                                    picked,
                                },
                            )?;
                            continue;
                        }
                    }
                }
                if let Some(fb) = negotiate_signed_id_if_offered(&mut stream, &[])? {
                    timeout(CONNECT_TIMEOUT, stream.send(&fb)).await??;
                }
            }
            Some(base::message_proto::message::Union::Hash(hash)) => {
                let proof = compute_login_password_proof(&auth.target, plain_pw, &hash);
                if proof.is_empty() {
                    bail!(
                        "Access password required for '{}' (pass --password <PW> or set {})",
                        auth.target,
                        ENV_PASSWORD
                    );
                }
                let os_login = if conn_type == ConnType::TERMINAL
                    && (!auth.os_username.is_empty() || !auth.os_password.is_empty())
                {
                    MessageField::some(base::message_proto::OSLogin {
                        username: auth.os_username.clone(),
                        password: auth.os_password.clone(),
                        ..Default::default()
                    })
                } else {
                    MessageField::none()
                };
                let mut lr = LoginRequest {
                    username: auth.target.clone(),
                    password: Bytes::from(proof),
                    my_id: crate::common::whoami_hostname(),
                    my_name: format!("{}-cli", crate::common::whoami_hostname()),
                    my_platform: hbb_common::whoami::platform().to_string(),
                    option: MessageField::some(option_msg.clone()),
                    session_id: hbb_common::rand::random::<u64>(),
                    version: crate::VERSION.to_owned(),
                    os_login,
                    ..Default::default()
                };
                if conn_type == ConnType::TERMINAL {
                    let mut term = Terminal::new();
                    term.service_id = String::new();
                    lr.set_terminal(term);
                }
                let mut out = Message::new();
                out.set_login_request(lr);
                timeout(CONNECT_TIMEOUT, stream.send(&out)).await??;
            }
            Some(base::message_proto::message::Union::LoginResponse(resp)) => {
                match resp.union {
                    Some(base::message_proto::login_response::Union::Error(err)) => {
                        if err == crate::client::REQUIRE_2FA && !sent_2fa {
                            let Some(ref code) = totp else {
                                bail!(
                                    "Remote host requires 2FA verification code (pass --2fa <CODE> or set {})",
                                    ENV_2FA
                                );
                            };
                            sent_2fa = true;
                            let mut tfa = Auth2FA::new();
                            tfa.code = code.clone();
                            let mut out = Message::new();
                            out.set_auth_2fa(tfa);
                            timeout(CONNECT_TIMEOUT, stream.send(&out)).await??;
                        } else {
                            bail!("Authentication rejected by {}: {}", resolved_ep, err);
                        }
                    }
                    Some(base::message_proto::login_response::Union::PeerInfo(pi)) => {
                        return Ok((stream, pi, resolved_ep));
                    }
                    _ => {}
                }
            }
            Some(base::message_proto::message::Union::Misc(misc)) => {
                if let Some(base::message_proto::misc::Union::CloseReason(reason)) = misc.union {
                    if !reason.is_empty() {
                        bail!("Remote host closed connection: {}", reason);
                    }
                }
            }
            _ => {}
        }
    }
}

async fn send_graceful_close(stream: &mut Stream) {
    let mut misc = Misc::new();
    misc.set_close_reason(String::new());
    let mut msg = Message::new();
    msg.set_misc(misc);
    let _ = timeout(1000, stream.send(&msg)).await;
}

// =========================================================================
// 2. STATUS (Quick Host Probe over TCP 28118)
// =========================================================================

async fn cmd_status(args: &[String]) -> ResultType<i32> {
    let mut auth = CliAuthOpts::default();
    let mut as_json = false;
    let mut i = 0;
    while i < args.len() {
        if matches!(args[i].as_str(), "-h" | "--help") {
            println!("Usage: laoluandesk cli status <target> [-p <pw>] [--2fa <code>] [--port <port>] [--json]");
            return Ok(0);
        }
        if args[i] == "--json" {
            as_json = true;
        } else if try_consume_common_auth_flag(args, &mut i, &mut auth)? {
            // handled
        } else if !args[i].starts_with('-') && auth.target.is_empty() {
            auth.target = args[i].clone();
        } else {
            bail!("Unknown option '{}' for `cli status`", args[i]);
        }
        i += 1;
    }
    if auth.target.is_empty() {
        bail!("Missing <target> for `cli status`");
    }

    let plain_pw = resolve_plaintext_password(&auth)?;
    let mut opt = OptionMessage::new();
    opt.disable_audio = BoolOption::Yes.into();
    opt.disable_clipboard = BoolOption::Yes.into();
    opt.disable_keyboard = BoolOption::Yes.into();
    opt.custom_fps = 1;

    let started = Instant::now();
    let (mut stream, pi, ep) =
        connect_and_authenticate_p2p(&auth, ConnType::DEFAULT_CONN, opt, plain_pw.as_deref())
            .await?;
    let latency_ms = started.elapsed().as_millis() as u64;
    send_graceful_close(&mut stream).await;

    let displays: Vec<serde_json::Value> = pi
        .displays
        .iter()
        .enumerate()
        .map(|(idx, d)| {
            json!({
                "index": idx,
                "name": d.name,
                "width": d.width,
                "height": d.height,
                "x": d.x,
                "y": d.y,
                "online": d.online,
                "primary": idx == pi.current_display as usize,
            })
        })
        .collect();
    let support_terminal = pi.features.as_ref().map(|f| f.terminal).unwrap_or(false);

    if as_json {
        println!(
            "{}",
            serde_json::to_string(&json!({
                "ok": true,
                "endpoint": ep,
                "hostname": pi.hostname,
                "username": pi.username,
                "platform": pi.platform,
                "version": pi.version,
                "current_display": pi.current_display,
                "displays": displays,
                "support_terminal": support_terminal,
                "handshake_ms": latency_ms,
            }))?
        );
    } else {
        println!("Endpoint:  {}", ep);
        println!("Hostname:  {} (user: {})", pi.hostname, pi.username);
        println!("System:    {} (laoluandesk v{})", pi.platform, pi.version);
        println!("Terminal:  {}", if support_terminal { "supported" } else { "disabled/unsupported" });
        println!("Displays:  {} online (primary #{})", pi.displays.len(), pi.current_display);
        for (idx, d) in pi.displays.iter().enumerate() {
            println!("  [{}] {} {}x{} @ ({},{})", idx, d.name, d.width, d.height, d.x, d.y);
        }
    }
    Ok(0)
}

// =========================================================================
// 3. EXEC (AI-Optimized Non-Interactive Command Execution over TCP 28118)
// =========================================================================

struct ParsedExecArgs {
    auth: CliAuthOpts,
    cwd: String,
    env: HashMap<String, String>,
    timeout_secs: u32,
    max_output_bytes: u32,
    read_stdin: bool,
    stdin_text: Option<String>,
    raw_argv: bool,
    as_json: bool,
    cmd_tokens: Vec<String>,
}

fn parse_exec_args(args: &[String]) -> ResultType<Option<ParsedExecArgs>> {
    let mut out = ParsedExecArgs {
        auth: CliAuthOpts::default(),
        cwd: String::new(),
        env: HashMap::new(),
        timeout_secs: 120,
        max_output_bytes: 4 * 1024 * 1024,
        read_stdin: false,
        stdin_text: None,
        raw_argv: false,
        as_json: false,
        cmd_tokens: Vec::new(),
    };
    let mut i = 0;
    let mut after_double_dash = false;
    while i < args.len() {
        if after_double_dash {
            out.cmd_tokens.push(args[i].clone());
            i += 1;
            continue;
        }
        match args[i].as_str() {
            "-h" | "--help" if out.cmd_tokens.is_empty() => {
                println!(
                    "Usage: laoluandesk cli exec <target> [-p <pw>] [--cwd <dir>] [--env K=V]... [--timeout <s>] [--stdin | --stdin-text <s>] [--raw-argv] [--json] [--] <command> [args...]"
                );
                return Ok(None);
            }
            "--" => {
                after_double_dash = true;
            }
            "--json" if out.cmd_tokens.is_empty() => out.as_json = true,
            "--raw-argv" if out.cmd_tokens.is_empty() => out.raw_argv = true,
            "--stdin" if out.cmd_tokens.is_empty() => out.read_stdin = true,
            "--stdin-text" if out.cmd_tokens.is_empty() => {
                out.stdin_text = Some(next_opt_val(args, &mut i, "--stdin-text")?.to_owned());
            }
            "--cwd" if out.cmd_tokens.is_empty() => {
                out.cwd = next_opt_val(args, &mut i, "--cwd")?.to_owned();
            }
            "--env" | "-e" if out.cmd_tokens.is_empty() => {
                let kv = next_opt_val(args, &mut i, "--env")?;
                let Some((k, v)) = kv.split_once('=') else {
                    bail!("--env expects KEY=VALUE, got '{}'", kv);
                };
                out.env.insert(k.trim().to_owned(), v.to_owned());
            }
            "--timeout" if out.cmd_tokens.is_empty() => {
                out.timeout_secs = next_opt_val(args, &mut i, "--timeout")?
                    .parse::<u32>()
                    .map_err(|_| anyhow::anyhow!("Invalid --timeout seconds"))?
                    .clamp(1, 3600);
            }
            "--max-output" if out.cmd_tokens.is_empty() => {
                out.max_output_bytes = next_opt_val(args, &mut i, "--max-output")?
                    .parse::<u32>()
                    .map_err(|_| anyhow::anyhow!("Invalid --max-output bytes"))?
                    .clamp(4096, 32 * 1024 * 1024);
            }
            _ if out.cmd_tokens.is_empty()
                && try_consume_common_auth_flag(args, &mut i, &mut out.auth)? => {}
            token => {
                if out.auth.target.is_empty() && !token.starts_with('-') {
                    out.auth.target = token.to_owned();
                } else if out.cmd_tokens.is_empty() && token.starts_with('-') {
                    bail!("Unknown option '{}' for `cli exec` (use `--` before command flags)", token);
                } else {
                    out.cmd_tokens.push(token.to_owned());
                }
            }
        }
        i += 1;
    }

    if out.auth.target.is_empty() {
        bail!("Missing <target> for `cli exec`");
    }
    if out.cmd_tokens.is_empty() {
        bail!("Missing remote <command> for `cli exec`");
    }
    if out.auth.password_stdin && out.read_stdin {
        bail!("Cannot combine --password-stdin and --stdin");
    }
    Ok(Some(out))
}

async fn cmd_exec(args: &[String]) -> ResultType<i32> {
    let Some(parsed) = parse_exec_args(args)? else {
        return Ok(0);
    };

    let plain_pw = resolve_plaintext_password(&parsed.auth)?;
    let stdin_payload: Vec<u8> = if let Some(ref s) = parsed.stdin_text {
        s.as_bytes().to_vec()
    } else if parsed.read_stdin {
        let mut buf = Vec::new();
        io::stdin().read_to_end(&mut buf)?;
        buf
    } else {
        Vec::new()
    };

    // ConnType::TERMINAL strictly scopes LoginRequest.option to terminal_persistent only
    let mut opt = OptionMessage::new();
    opt.terminal_persistent = BoolOption::No.into();

    let (mut stream, pi, ep) = connect_and_authenticate_p2p(
        &parsed.auth,
        ConnType::TERMINAL,
        opt,
        plain_pw.as_deref(),
    )
    .await?;

    let req_id = format!("exec_{}", hbb_common::rand::random::<u64>());
    let mut exec_req = ExecTerminal::new();
    exec_req.request_id = req_id.clone();
    if parsed.raw_argv {
        exec_req.command = parsed.cmd_tokens[0].clone();
        exec_req.args = parsed.cmd_tokens[1..].to_vec();
    } else if parsed.cmd_tokens.len() == 1 {
        exec_req.command = parsed.cmd_tokens[0].clone();
    } else {
        exec_req.command = parsed.cmd_tokens.join(" ");
    }
    exec_req.cwd = parsed.cwd;
    exec_req.env = parsed.env;
    exec_req.stdin_data = Bytes::from(stdin_payload);
    exec_req.timeout_secs = parsed.timeout_secs;
    exec_req.max_output_bytes = parsed.max_output_bytes;

    let mut act = TerminalAction::new();
    act.set_exec(exec_req);
    let mut out_msg = Message::new();
    out_msg.set_terminal_action(act);
    timeout(CONNECT_TIMEOUT, stream.send(&out_msg)).await??;

    let wait_ms = (parsed.timeout_secs as u64).saturating_add(15) * 1000;
    let deadline = tokio::time::Instant::now() + Duration::from_millis(wait_ms);

    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            send_graceful_close(&mut stream).await;
            bail!("Timed out waiting for remote exec response");
        }
        let Some(frame_res) = tokio::time::timeout(remaining, stream.next())
            .await
            .map_err(|_| anyhow::anyhow!("Timed out waiting for remote exec response"))?
        else {
            bail!("Connection closed before command result arrived");
        };
        let bytes = frame_res?;
        let Ok(msg_in) = Message::parse_from_bytes(&bytes) else {
            continue;
        };

        match msg_in.union {
            Some(base::message_proto::message::Union::TerminalResponse(tr)) => match tr.union {
                Some(terminal_response::Union::ExecResult(res))
                    if res.request_id.is_empty() || res.request_id == req_id =>
                {
                    send_graceful_close(&mut stream).await;
                    if !res.error.is_empty() {
                        if parsed.as_json {
                            println!(
                                "{}",
                                serde_json::to_string(&json!({
                                    "ok": false,
                                    "endpoint": ep,
                                    "peer_hostname": pi.hostname,
                                    "peer_platform": pi.platform,
                                    "exit_code": res.exit_code,
                                    "timed_out": res.timed_out,
                                    "truncated": res.truncated,
                                    "duration_ms": res.duration_ms,
                                    "error": res.error,
                                    "stdout": String::from_utf8_lossy(&res.stdout_data),
                                    "stderr": String::from_utf8_lossy(&res.stderr_data),
                                }))?
                            );
                            return Ok(1);
                        }
                        bail!("Remote execution error: {}", res.error);
                    }

                    if parsed.as_json {
                        println!(
                            "{}",
                            serde_json::to_string(&json!({
                                "ok": res.exit_code == 0 && !res.timed_out,
                                "endpoint": ep,
                                "peer_hostname": pi.hostname,
                                "peer_platform": pi.platform,
                                "exit_code": res.exit_code,
                                "timed_out": res.timed_out,
                                "truncated": res.truncated,
                                "duration_ms": res.duration_ms,
                                "stdout": String::from_utf8_lossy(&res.stdout_data),
                                "stderr": String::from_utf8_lossy(&res.stderr_data),
                            }))?
                        );
                    } else {
                        if !res.stdout_data.is_empty() {
                            io::stdout().write_all(&res.stdout_data)?;
                            io::stdout().flush()?;
                        }
                        if !res.stderr_data.is_empty() {
                            io::stderr().write_all(&res.stderr_data)?;
                            io::stderr().flush()?;
                        }
                    }
                    let normalized = if res.exit_code == 0 {
                        0
                    } else if (1..=255).contains(&res.exit_code) {
                        res.exit_code
                    } else {
                        1
                    };
                    return Ok(normalized);
                }
                Some(terminal_response::Union::Error(e)) => {
                    send_graceful_close(&mut stream).await;
                    bail!("Remote terminal error: {}", e.message);
                }
                _ => {}
            },
            Some(base::message_proto::message::Union::TestDelay(t)) if !t.from_client => {
                let mut reply = Message::new();
                reply.set_test_delay(t);
                let _ = stream.send(&reply).await;
            }
            Some(base::message_proto::message::Union::Misc(misc)) => {
                if let Some(base::message_proto::misc::Union::CloseReason(r)) = misc.union {
                    bail!("Remote host closed terminal session: {}", r);
                }
            }
            _ => {}
        }
    }
}

// =========================================================================
// 4. SHELL (Interactive / Streaming PTY Terminal over TCP 28118)
// =========================================================================

#[cfg(unix)]
struct UnixRawTtyGuard {
    fd: i32,
    orig: hbb_common::libc::termios,
    active: bool,
}

#[cfg(unix)]
impl UnixRawTtyGuard {
    fn try_enter() -> Option<Self> {
        use hbb_common::libc;
        if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
            return None;
        }
        unsafe {
            let fd = libc::STDIN_FILENO;
            let mut orig: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(fd, &mut orig) != 0 {
                return None;
            }
            let mut raw = orig;
            libc::cfmakeraw(&mut raw);
            if libc::tcsetattr(fd, libc::TCSANOW, &raw) != 0 {
                return None;
            }
            Some(Self {
                fd,
                orig,
                active: true,
            })
        }
    }
}

#[cfg(unix)]
impl Drop for UnixRawTtyGuard {
    fn drop(&mut self) {
        if self.active {
            unsafe {
                let _ = hbb_common::libc::tcsetattr(
                    self.fd,
                    hbb_common::libc::TCSANOW,
                    &self.orig,
                );
            }
        }
    }
}

fn detect_local_tty_size(default_rows: u32, default_cols: u32) -> (u32, u32) {
    #[cfg(unix)]
    unsafe {
        use hbb_common::libc;
        let mut ws: libc::winsize = std::mem::zeroed();
        if libc::ioctl(libc::STDOUT_FILENO, libc::TIOCGWINSZ, &mut ws) == 0
            && ws.ws_row > 0
            && ws.ws_col > 0
        {
            return (ws.ws_row as u32, ws.ws_col as u32);
        }
    }
    (default_rows, default_cols)
}

async fn cmd_shell(args: &[String]) -> ResultType<i32> {
    let mut auth = CliAuthOpts::default();
    let (auto_rows, auto_cols) = detect_local_tty_size(30, 100);
    let mut rows = auto_rows;
    let mut cols = auto_cols;
    let mut init_cmd: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                println!("Usage: laoluandesk cli shell <target> [-p <pw>] [--rows <r>] [--cols <c>] [--cmd <init_cmd>]");
                return Ok(0);
            }
            "--rows" => {
                rows = next_opt_val(args, &mut i, "--rows")?
                    .parse::<u32>()
                    .map_err(|_| anyhow::anyhow!("Invalid --rows"))?
                    .clamp(6, 300);
            }
            "--cols" => {
                cols = next_opt_val(args, &mut i, "--cols")?
                    .parse::<u32>()
                    .map_err(|_| anyhow::anyhow!("Invalid --cols"))?
                    .clamp(20, 500);
            }
            "--cmd" => {
                init_cmd = Some(next_opt_val(args, &mut i, "--cmd")?.to_owned());
            }
            _ if try_consume_common_auth_flag(args, &mut i, &mut auth)? => {}
            token if auth.target.is_empty() && !token.starts_with('-') => {
                auth.target = token.to_owned();
            }
            other => bail!("Unknown option '{}' for `cli shell`", other),
        }
        i += 1;
    }
    if auth.target.is_empty() {
        bail!("Missing <target> for `cli shell`");
    }

    let plain_pw = resolve_plaintext_password(&auth)?;
    let mut opt = OptionMessage::new();
    opt.terminal_persistent = BoolOption::No.into();

    let (mut stream, _pi, _ep) =
        connect_and_authenticate_p2p(&auth, ConnType::TERMINAL, opt, plain_pw.as_deref()).await?;

    let mut open = OpenTerminal::new();
    open.terminal_id = 0;
    open.rows = rows;
    open.cols = cols;
    let mut open_act = TerminalAction::new();
    open_act.set_open(open);
    let mut open_msg = Message::new();
    open_msg.set_terminal_action(open_act);
    timeout(CONNECT_TIMEOUT, stream.send(&open_msg)).await??;

    #[cfg(unix)]
    let _raw_guard = UnixRawTtyGuard::try_enter();

    let (tx_stdin, mut rx_stdin) = tokio::sync::mpsc::channel::<Vec<u8>>(32);
    std::thread::spawn(move || {
        let mut stdin = io::stdin();
        let mut buf = [0u8; 4096];
        loop {
            match stdin.read(&mut buf) {
                Ok(0) => {
                    let _ = tx_stdin.blocking_send(Vec::new());
                    break;
                }
                Ok(n) => {
                    if tx_stdin.blocking_send(buf[..n].to_vec()).is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    });

    if let Some(cmd_line) = init_cmd {
        let mut td = TerminalData::new();
        td.terminal_id = 0;
        td.data = Bytes::from(format!("{}\n", cmd_line));
        let mut act = TerminalAction::new();
        act.set_data(td);
        let mut m = Message::new();
        m.set_terminal_action(act);
        stream.send(&m).await?;
    }

    let mut last_dims = (rows, cols);
    let mut size_ticker = tokio::time::interval(Duration::from_millis(500));
    let mut exit_code = 0i32;

    loop {
        tokio::select! {
            _ = size_ticker.tick() => {
                let cur = detect_local_tty_size(last_dims.0, last_dims.1);
                if cur != last_dims {
                    last_dims = cur;
                    let mut rs = ResizeTerminal::new();
                    rs.terminal_id = 0;
                    rs.rows = cur.0;
                    rs.cols = cur.1;
                    let mut act = TerminalAction::new();
                    act.set_resize(rs);
                    let mut m = Message::new();
                    m.set_terminal_action(act);
                    let _ = stream.send(&m).await;
                }
            }
            maybe_in = rx_stdin.recv() => {
                match maybe_in {
                    Some(chunk) if !chunk.is_empty() => {
                        let mut td = TerminalData::new();
                        td.terminal_id = 0;
                        td.data = Bytes::from(chunk);
                        let mut act = TerminalAction::new();
                        act.set_data(td);
                        let mut m = Message::new();
                        m.set_terminal_action(act);
                        if stream.send(&m).await.is_err() {
                            break;
                        }
                    }
                    _ => {
                        // Piped stdin reached EOF -> send Ctrl-D (\x04) so non-interactive shell exits cleanly
                        if !io::stdin().is_terminal() {
                            let mut td = TerminalData::new();
                            td.terminal_id = 0;
                            td.data = Bytes::from_static(b"\x04");
                            let mut act = TerminalAction::new();
                            act.set_data(td);
                            let mut m = Message::new();
                            m.set_terminal_action(act);
                            let _ = stream.send(&m).await;
                        }
                    }
                }
            }
            peer_item = stream.next() => {
                let Some(Ok(bytes)) = peer_item else {
                    break;
                };
                let Ok(msg_in) = Message::parse_from_bytes(&bytes) else {
                    continue;
                };
                match msg_in.union {
                    Some(base::message_proto::message::Union::TerminalResponse(tr)) => match tr.union {
                        Some(terminal_response::Union::Data(d)) => {
                            let raw = if d.compressed {
                                compress::decompress(&d.data)
                            } else {
                                d.data.to_vec()
                            };
                            io::stdout().write_all(&raw)?;
                            io::stdout().flush()?;
                        }
                        Some(terminal_response::Union::Closed(c)) => {
                            exit_code = c.exit_code;
                            break;
                        }
                        Some(terminal_response::Union::Error(e)) => {
                            bail!("Remote terminal error: {}", e.message);
                        }
                        _ => {}
                    },
                    Some(base::message_proto::message::Union::TestDelay(t)) if !t.from_client => {
                        let mut reply = Message::new();
                        reply.set_test_delay(t);
                        let _ = stream.send(&reply).await;
                    }
                    _ => {}
                }
            }
        }
    }

    let mut cl = CloseTerminal::new();
    cl.terminal_id = 0;
    let mut close_act = TerminalAction::new();
    close_act.set_close(cl);
    let mut close_msg = Message::new();
    close_msg.set_terminal_action(close_act);
    let _ = timeout(500, stream.send(&close_msg)).await;
    send_graceful_close(&mut stream).await;
    Ok(exit_code.clamp(0, 255))
}

// =========================================================================
// 5. SCREENSHOT (Bandwidth-Optimized Single-Frame Capture over TCP 28118)
// =========================================================================

fn infer_screenshot_format(explicit_fmt: Option<&str>, output_path: Option<&Path>) -> ResultType<ScreenshotFormat> {
    if let Some(f) = explicit_fmt {
        return match f.to_ascii_lowercase().as_str() {
            "jpg" | "jpeg" => Ok(ScreenshotFormat::SCREENSHOT_JPEG),
            "png" => Ok(ScreenshotFormat::SCREENSHOT_PNG),
            other => bail!("Unsupported --format '{}' (use 'jpeg' or 'png')", other),
        };
    }
    if let Some(p) = output_path {
        if let Some(ext) = p.extension().and_then(|e| e.to_str()) {
            if ext.eq_ignore_ascii_case("png") {
                return Ok(ScreenshotFormat::SCREENSHOT_PNG);
            }
        }
    }
    // Default to high-ratio JPEG to minimize network bandwidth (~90% smaller than raw PNG)
    Ok(ScreenshotFormat::SCREENSHOT_JPEG)
}

async fn cmd_screenshot(args: &[String]) -> ResultType<i32> {
    let mut auth = CliAuthOpts::default();
    let mut output_path: Option<PathBuf> = None;
    let mut to_stdout = false;
    let mut display_opt: Option<usize> = None;
    let mut explicit_fmt: Option<String> = None;
    let mut quality: u32 = 80;
    let mut max_width: u32 = 0;
    let mut max_height: u32 = 0;
    let mut timeout_secs: u64 = 15;
    let mut as_json = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                println!(
                    "Usage: laoluandesk cli screenshot <target> [-p <pw>] [-o <file.jpg|file.png> | --stdout] [--display <idx>] [--format <jpeg|png>] [--quality <10-100>] [--max-width <px>] [--max-height <px>] [--json]"
                );
                return Ok(0);
            }
            "-o" | "--output" => {
                output_path = Some(PathBuf::from(next_opt_val(args, &mut i, "--output")?));
            }
            "--stdout" => to_stdout = true,
            "--json" => as_json = true,
            "--display" => {
                display_opt = Some(
                    next_opt_val(args, &mut i, "--display")?
                        .parse::<usize>()
                        .map_err(|_| anyhow::anyhow!("Invalid --display index"))?,
                );
            }
            "--format" => {
                explicit_fmt = Some(next_opt_val(args, &mut i, "--format")?.to_owned());
            }
            "--quality" | "-q" => {
                quality = next_opt_val(args, &mut i, "--quality")?
                    .parse::<u32>()
                    .map_err(|_| anyhow::anyhow!("Invalid --quality (10..100)"))?
                    .clamp(10, 100);
            }
            "--max-width" => {
                max_width = next_opt_val(args, &mut i, "--max-width")?
                    .parse::<u32>()
                    .map_err(|_| anyhow::anyhow!("Invalid --max-width"))?;
            }
            "--max-height" => {
                max_height = next_opt_val(args, &mut i, "--max-height")?
                    .parse::<u32>()
                    .map_err(|_| anyhow::anyhow!("Invalid --max-height"))?;
            }
            "--timeout" => {
                timeout_secs = next_opt_val(args, &mut i, "--timeout")?
                    .parse::<u64>()
                    .map_err(|_| anyhow::anyhow!("Invalid --timeout"))?
                    .clamp(2, 120);
            }
            _ if try_consume_common_auth_flag(args, &mut i, &mut auth)? => {}
            token if auth.target.is_empty() && !token.starts_with('-') => {
                auth.target = token.to_owned();
            }
            other => bail!("Unknown option '{}' for `cli screenshot`", other),
        }
        i += 1;
    }

    if auth.target.is_empty() {
        bail!("Missing <target> for `cli screenshot`");
    }
    if to_stdout && as_json {
        bail!("Cannot combine --stdout (raw binary image) with --json");
    }
    let fmt = infer_screenshot_format(explicit_fmt.as_deref(), output_path.as_deref())?;
    if !to_stdout && output_path.is_none() {
        let ext = if fmt == ScreenshotFormat::SCREENSHOT_PNG {
            "png"
        } else {
            "jpg"
        };
        output_path = Some(PathBuf::from(format!("screenshot.{}", ext)));
    }

    let plain_pw = resolve_plaintext_password(&auth)?;
    let mut opt = OptionMessage::new();
    opt.disable_audio = BoolOption::Yes.into();
    opt.disable_clipboard = BoolOption::Yes.into();
    opt.disable_keyboard = BoolOption::Yes.into();
    opt.image_quality = ImageQuality::Low.into();
    opt.custom_fps = 1;

    let started = Instant::now();
    let (mut stream, pi, ep) =
        connect_and_authenticate_p2p(&auth, ConnType::DEFAULT_CONN, opt, plain_pw.as_deref())
            .await?;

    if pi.displays.is_empty() {
        send_graceful_close(&mut stream).await;
        bail!("Remote host '{}' has no active displays to capture", pi.hostname);
    }
    let display_idx = display_opt.unwrap_or_else(|| {
        let cur = pi.current_display.max(0) as usize;
        if cur < pi.displays.len() { cur } else { 0 }
    });
    if display_idx >= pi.displays.len() {
        send_graceful_close(&mut stream).await;
        bail!(
            "Display index {} out of range (remote host has {} display(s): 0..{})",
            display_idx,
            pi.displays.len(),
            pi.displays.len() - 1
        );
    }

    if display_idx != pi.current_display.max(0) as usize {
        let mut sw = SwitchDisplay::new();
        sw.display = display_idx as i32;
        let mut misc = Misc::new();
        misc.set_switch_display(sw);
        let mut m = Message::new();
        m.set_misc(misc);
        stream.send(&m).await?;
    }

    let sid = format!("cli_shot_{}", hbb_common::rand::random::<u64>());
    let mut sreq = ScreenshotRequest::new();
    sreq.display = display_idx as i32;
    sreq.sid = sid.clone();
    sreq.format = fmt.into();
    sreq.quality = quality;
    sreq.max_width = max_width;
    sreq.max_height = max_height;
    let mut smsg = Message::new();
    smsg.set_screenshot_request(sreq);
    stream.send(&smsg).await?;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(timeout_secs);
    loop {
        let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
        if rem.is_zero() {
            send_graceful_close(&mut stream).await;
            bail!("Timed out waiting for screenshot frame from {}", ep);
        }
        let Some(frame_res) = tokio::time::timeout(rem, stream.next())
            .await
            .map_err(|_| anyhow::anyhow!("Timed out waiting for screenshot frame from {}", ep))?
        else {
            bail!("Connection closed before screenshot arrived");
        };
        let bytes = frame_res?;
        let Ok(msg_in) = Message::parse_from_bytes(&bytes) else {
            continue;
        };

        match msg_in.union {
            Some(base::message_proto::message::Union::ScreenshotResponse(resp))
                if resp.sid.is_empty() || resp.sid == sid =>
            {
                send_graceful_close(&mut stream).await;
                if !resp.msg.is_empty() || resp.data.is_empty() {
                    bail!(
                        "Remote screenshot failed: {}",
                        if resp.msg.is_empty() { "empty image buffer" } else { &resp.msg }
                    );
                }
                let src_disp = &pi.displays[display_idx];
                let out_w = if resp.width > 0 { resp.width } else { src_disp.width as u32 };
                let out_h = if resp.height > 0 { resp.height } else { src_disp.height as u32 };
                let actual_fmt = resp.format.enum_value().unwrap_or(fmt);
                let fmt_name = match actual_fmt {
                    ScreenshotFormat::SCREENSHOT_JPEG => "jpeg",
                    ScreenshotFormat::SCREENSHOT_PNG => "png",
                };
                let byte_len = resp.data.len();
                let elapsed_ms = started.elapsed().as_millis() as u64;

                if to_stdout {
                    io::stdout().write_all(&resp.data)?;
                    io::stdout().flush()?;
                } else if let Some(ref path) = output_path {
                    if let Some(parent) = path.parent() {
                        if !parent.as_os_str().is_empty() && !parent.exists() {
                            std::fs::create_dir_all(parent)?;
                        }
                    }
                    std::fs::write(path, &resp.data)?;
                    if as_json {
                        println!(
                            "{}",
                            serde_json::to_string(&json!({
                                "ok": true,
                                "endpoint": ep,
                                "peer_hostname": pi.hostname,
                                "display": display_idx,
                                "source_width": src_disp.width,
                                "source_height": src_disp.height,
                                "width": out_w,
                                "height": out_h,
                                "format": fmt_name,
                                "bytes": byte_len,
                                "output": path.to_string_lossy(),
                                "duration_ms": elapsed_ms,
                            }))?
                        );
                    } else {
                        println!(
                            "Saved {} ({}x{}, {}, {} bytes, {} ms)",
                            path.display(),
                            out_w,
                            out_h,
                            fmt_name.to_uppercase(),
                            byte_len,
                            elapsed_ms
                        );
                    }
                }
                return Ok(0);
            }
            Some(base::message_proto::message::Union::TestDelay(t)) if !t.from_client => {
                let mut reply = Message::new();
                reply.set_test_delay(t);
                let _ = stream.send(&reply).await;
            }
            _ => {}
        }
    }
}

// =========================================================================
// 6. RECORD (Zero-Re-Encode Inter-Frame Delta Screen Recording over TCP 28118)
// =========================================================================

fn build_recording_decoding_preference(
    codec_arg: &str,
    output_path: &Path,
) -> ResultType<SupportedDecoding> {
    let ext = output_path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("webm")
        .to_ascii_lowercase();
    let mut sd = SupportedDecoding::new();
    match codec_arg.to_ascii_lowercase().as_str() {
        "auto" => {
            if ext == "mp4" {
                sd.ability_h265 = 1;
                sd.ability_h264 = 1;
                sd.prefer = PreferCodec::H265.into();
            } else {
                sd.ability_vp9 = 1;
                sd.ability_av1 = 1;
                sd.prefer = PreferCodec::VP9.into();
            }
        }
        "vp9" => {
            if ext == "mp4" {
                bail!("VP9 requires a .webm output file (got {})", output_path.display());
            }
            sd.ability_vp9 = 1;
            sd.prefer = PreferCodec::VP9.into();
        }
        "av1" => {
            if ext == "mp4" {
                bail!("AV1 direct stream muxer uses .webm container (got {})", output_path.display());
            }
            sd.ability_av1 = 1;
            sd.ability_vp9 = 1; // Safe fallback if remote lacks AV1 encoder
            sd.prefer = PreferCodec::AV1.into();
        }
        "h265" | "hevc" => {
            if ext == "webm" {
                bail!("H.265 requires an .mp4 output file (got {})", output_path.display());
            }
            sd.ability_h265 = 1;
            sd.ability_h264 = 1;
            sd.prefer = PreferCodec::H265.into();
        }
        "h264" | "avc" => {
            if ext == "webm" {
                bail!("H.264 requires an .mp4 output file (got {})", output_path.display());
            }
            sd.ability_h264 = 1;
            sd.prefer = PreferCodec::H264.into();
        }
        other => bail!("Unsupported --codec '{}' (use auto, vp9, av1, h265, or h264)", other),
    }
    Ok(sd)
}

async fn cmd_record(args: &[String]) -> ResultType<i32> {
    let mut auth = CliAuthOpts::default();
    let mut output_path = PathBuf::from("recording.webm");
    let mut duration_secs: f64 = 10.0;
    let mut display_opt: Option<usize> = None;
    let mut codec_arg = "auto".to_owned();
    let mut fps: i32 = 15;
    let mut quality_arg = "balanced".to_owned();
    let mut as_json = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                println!(
                    "Usage: laoluandesk cli record <target> [-p <pw>] [-d|--duration <secs>] [-o <file.webm|file.mp4>] [--display <idx>] [--codec <auto|vp9|av1|h265|h264>] [--fps <1-60>] [--quality <balanced|best|low|10-100>] [--json]"
                );
                return Ok(0);
            }
            "-o" | "--output" => {
                output_path = PathBuf::from(next_opt_val(args, &mut i, "--output")?);
            }
            "-d" | "--duration" => {
                let raw = next_opt_val(args, &mut i, "--duration")?.trim_end_matches('s');
                duration_secs = raw
                    .parse::<f64>()
                    .map_err(|_| anyhow::anyhow!("Invalid --duration seconds"))?;
                if !(0.5..=3600.0).contains(&duration_secs) {
                    bail!("--duration must be between 0.5 and 3600 seconds");
                }
            }
            "--display" => {
                display_opt = Some(
                    next_opt_val(args, &mut i, "--display")?
                        .parse::<usize>()
                        .map_err(|_| anyhow::anyhow!("Invalid --display index"))?,
                );
            }
            "--codec" => {
                codec_arg = next_opt_val(args, &mut i, "--codec")?.to_owned();
            }
            "--fps" => {
                fps = next_opt_val(args, &mut i, "--fps")?
                    .parse::<i32>()
                    .map_err(|_| anyhow::anyhow!("Invalid --fps (1..60)"))?
                    .clamp(1, 60);
            }
            "--quality" | "-q" => {
                quality_arg = next_opt_val(args, &mut i, "--quality")?.to_owned();
            }
            "--json" => as_json = true,
            _ if try_consume_common_auth_flag(args, &mut i, &mut auth)? => {}
            token if auth.target.is_empty() && !token.starts_with('-') => {
                auth.target = token.to_owned();
            }
            other => bail!("Unknown option '{}' for `cli record`", other),
        }
        i += 1;
    }

    if auth.target.is_empty() {
        bail!("Missing <target> for `cli record`");
    }

    let decoding = build_recording_decoding_preference(&codec_arg, &output_path)?;
    let plain_pw = resolve_plaintext_password(&auth)?;

    let mut opt = OptionMessage::new();
    opt.disable_audio = BoolOption::Yes.into();
    opt.disable_clipboard = BoolOption::Yes.into();
    opt.disable_keyboard = BoolOption::Yes.into();
    opt.custom_fps = fps;
    opt.supported_decoding = MessageField::some(decoding.clone());
    match quality_arg.to_ascii_lowercase().as_str() {
        "balanced" => opt.image_quality = ImageQuality::Balanced.into(),
        "best" | "high" | "good" => opt.image_quality = ImageQuality::Best.into(),
        "low" => opt.image_quality = ImageQuality::Low.into(),
        num_str => {
            let q = num_str
                .parse::<i32>()
                .map_err(|_| anyhow::anyhow!("Invalid --quality '{}' (use balanced, best, low, or 10..100)", num_str))?
                .clamp(10, 100);
            opt.custom_image_quality = q;
        }
    }

    let (mut stream, pi, ep) =
        connect_and_authenticate_p2p(&auth, ConnType::DEFAULT_CONN, opt.clone(), plain_pw.as_deref())
            .await?;

    if pi.displays.is_empty() {
        send_graceful_close(&mut stream).await;
        bail!("Remote host '{}' has no active displays to record", pi.hostname);
    }
    let display_idx = display_opt.unwrap_or_else(|| {
        let cur = pi.current_display.max(0) as usize;
        if cur < pi.displays.len() { cur } else { 0 }
    });
    if display_idx >= pi.displays.len() {
        send_graceful_close(&mut stream).await;
        bail!(
            "Display index {} out of range (remote host has {} display(s))",
            display_idx,
            pi.displays.len()
        );
    }

    let mut disp_w = pi.displays[display_idx].width.max(2) as usize;
    let mut disp_h = pi.displays[display_idx].height.max(2) as usize;

    // Re-assert SupportedDecoding + target display + request immediate keyframe
    {
        let mut misc_opt = Misc::new();
        misc_opt.set_option(opt);
        let mut m_opt = Message::new();
        m_opt.set_misc(misc_opt);
        stream.send(&m_opt).await?;
    }
    if display_idx != pi.current_display.max(0) as usize {
        let mut sw = SwitchDisplay::new();
        sw.display = display_idx as i32;
        let mut misc_sw = Misc::new();
        misc_sw.set_switch_display(sw);
        let mut m_sw = Message::new();
        m_sw.set_misc(misc_sw);
        stream.send(&m_sw).await?;

        let mut cap = CaptureDisplays::new();
        cap.set = vec![display_idx as i32];
        let mut misc_cap = Misc::new();
        misc_cap.set_capture_displays(cap);
        let mut m_cap = Message::new();
        m_cap.set_misc(misc_cap);
        stream.send(&m_cap).await?;
    }
    {
        let mut misc_ref = Misc::new();
        misc_ref.set_refresh_video_display(display_idx as i32);
        let mut m_ref = Message::new();
        m_ref.set_misc(misc_ref);
        stream.send(&m_ref).await?;
    }

    let target_duration_ms = (duration_secs * 1000.0).round() as u64;
    let mut recorder = DirectStreamRecorder::new(output_path.clone());
    let keyframe_wait_deadline = tokio::time::Instant::now() + Duration::from_secs(8);
    let mut record_window_start: Option<Instant> = None;
    let mut record_deadline: Option<tokio::time::Instant> = None;

    loop {
        let next_deadline = record_deadline.unwrap_or(keyframe_wait_deadline);
        let now = tokio::time::Instant::now();
        if now >= next_deadline {
            if !recorder.has_keyframe() {
                send_graceful_close(&mut stream).await;
                bail!("Timed out waiting for initial video keyframe from {}", ep);
            }
            break;
        }
        let wait_for = next_deadline.saturating_duration_since(now);
        let Ok(maybe_pkt) = tokio::time::timeout(wait_for, stream.next()).await else {
            if recorder.has_keyframe() {
                break;
            }
            send_graceful_close(&mut stream).await;
            bail!("Timed out waiting for initial video keyframe from {}", ep);
        };
        let Some(pkt_res) = maybe_pkt else {
            if recorder.has_keyframe() {
                break;
            }
            bail!("Connection closed before recording started");
        };
        let bytes = pkt_res?;
        let Ok(msg_in) = Message::parse_from_bytes(&bytes) else {
            continue;
        };

        match msg_in.union {
            Some(base::message_proto::message::Union::VideoFrame(vf)) => {
                // ACK frame immediately so video_qos maintains smooth delta delivery
                let mut ack_misc = Misc::new();
                ack_misc.set_video_received(true);
                let mut ack_msg = Message::new();
                ack_msg.set_misc(ack_misc);
                let _ = stream.send(&ack_msg).await;

                if vf.display as usize != display_idx && pi.displays.len() > 1 {
                    continue;
                }
                if let Some(ref frame_union) = vf.union {
                    let wrote = recorder.write_video_frame(frame_union, disp_w, disp_h)?;
                    if wrote > 0 && record_window_start.is_none() && recorder.has_keyframe() {
                        record_window_start = Some(Instant::now());
                        record_deadline =
                            Some(tokio::time::Instant::now() + Duration::from_millis(target_duration_ms));
                    }
                }
            }
            Some(base::message_proto::message::Union::Misc(misc)) => match misc.union {
                Some(base::message_proto::misc::Union::SwitchDisplay(s))
                    if s.display as usize == display_idx && s.width > 0 && s.height > 0 =>
                {
                    if !recorder.has_keyframe() {
                        disp_w = s.width as usize;
                        disp_h = s.height as usize;
                    }
                }
                Some(base::message_proto::misc::Union::CloseReason(r)) => {
                    if recorder.has_keyframe() {
                        break;
                    }
                    bail!("Remote host closed recording connection: {}", r);
                }
                _ => {}
            },
            Some(base::message_proto::message::Union::PeerInfo(new_pi)) => {
                if !recorder.has_keyframe() {
                    if let Some(d) = new_pi.displays.get(display_idx) {
                        if d.width > 0 && d.height > 0 {
                            disp_w = d.width as usize;
                            disp_h = d.height as usize;
                        }
                    }
                }
            }
            Some(base::message_proto::message::Union::TestDelay(t)) if !t.from_client => {
                let mut reply = Message::new();
                reply.set_test_delay(t);
                let _ = stream.send(&reply).await;
            }
            _ => {}
        }
    }

    let actual_duration_ms = record_window_start
        .map(|t| t.elapsed().as_millis() as u64)
        .unwrap_or(target_duration_ms)
        .max(target_duration_ms);
    let stats = recorder.finalize(Some(actual_duration_ms))?;
    send_graceful_close(&mut stream).await;

    let file_bytes = std::fs::metadata(&output_path)
        .map(|m| m.len())
        .unwrap_or(stats.video_payload_bytes);

    if as_json {
        println!(
            "{}",
            serde_json::to_string(&json!({
                "ok": true,
                "endpoint": ep,
                "peer_hostname": pi.hostname,
                "display": display_idx,
                "codec": stats.codec,
                "container": stats.container,
                "width": stats.width,
                "height": stats.height,
                "duration_ms": actual_duration_ms,
                "frames": stats.frames_written,
                "keyframes": stats.keyframes_written,
                "video_payload_bytes": stats.video_payload_bytes,
                "file_bytes": file_bytes,
                "output": output_path.to_string_lossy(),
            }))?
        );
    } else {
        println!(
            "Saved {} ({} {}x{}, {:.1}s, {} frames / {} keyframes, {} payload -> {} file)",
            output_path.display(),
            stats.codec,
            stats.width,
            stats.height,
            actual_duration_ms as f64 / 1000.0,
            stats.frames_written,
            stats.keyframes_written,
            file_bytes_human(stats.video_payload_bytes),
            file_bytes_human(file_bytes),
        );
    }
    Ok(0)
}

fn file_bytes_human(n: u64) -> String {
    if n < 1024 {
        format!("{} B", n)
    } else if n < 1024 * 1024 {
        format!("{:.1} KiB", n as f64 / 1024.0)
    } else {
        format!("{:.2} MiB", n as f64 / (1024.0 * 1024.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_exec_args_handles_double_dash_env_cwd_and_json() {
        let raw: Vec<String> = [
            "cachyos-t3",
            "--password",
            "pw123",
            "--cwd",
            "/tmp",
            "--env",
            "FOO=bar=baz",
            "--timeout",
            "25",
            "--json",
            "--",
            "git",
            "status",
            "-sb",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let parsed = parse_exec_args(&raw).unwrap().unwrap();
        assert_eq!(parsed.auth.target, "cachyos-t3");
        assert_eq!(parsed.auth.password.as_deref(), Some("pw123"));
        assert_eq!(parsed.cwd, "/tmp");
        assert_eq!(parsed.env.get("FOO").map(String::as_str), Some("bar=baz"));
        assert_eq!(parsed.timeout_secs, 25);
        assert!(parsed.as_json);
        assert_eq!(parsed.cmd_tokens, vec!["git", "status", "-sb"]);
    }

    #[test]
    fn infer_screenshot_format_and_recording_codec_rules() {
        assert_eq!(
            infer_screenshot_format(None, Some(Path::new("a.png"))).unwrap(),
            ScreenshotFormat::SCREENSHOT_PNG
        );
        assert_eq!(
            infer_screenshot_format(None, Some(Path::new("a.jpg"))).unwrap(),
            ScreenshotFormat::SCREENSHOT_JPEG
        );
        assert_eq!(
            infer_screenshot_format(None, None).unwrap(),
            ScreenshotFormat::SCREENSHOT_JPEG
        );

        let webm_sd = build_recording_decoding_preference("auto", Path::new("clip.webm")).unwrap();
        assert_eq!(webm_sd.ability_vp9, 1);
        assert_eq!(webm_sd.ability_av1, 1);
        assert_eq!(webm_sd.ability_h264, 0);

        let mp4_sd = build_recording_decoding_preference("auto", Path::new("clip.mp4")).unwrap();
        assert_eq!(mp4_sd.ability_h265, 1);
        assert_eq!(mp4_sd.ability_h264, 1);
        assert_eq!(mp4_sd.ability_vp9, 0);

        assert!(build_recording_decoding_preference("vp9", Path::new("bad.mp4")).is_err());
        assert!(build_recording_decoding_preference("h264", Path::new("bad.webm")).is_err());
    }
}
