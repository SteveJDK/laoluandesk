import 'dart:convert';
import 'dart:io';

import 'package:flutter_hbb/models/platform_model.dart';

class DirectEndpoint {
  final String label; // 'Tailscale' or 'LAN'
  final String ip;
  final String addressWithPort;

  const DirectEndpoint({
    required this.label,
    required this.ip,
    required this.addressWithPort,
  });
}

bool _isTailscaleCgnat(String ip) {
  final parts = ip.split('.');
  if (parts.length != 4) return false;
  final a = int.tryParse(parts[0]) ?? -1;
  final b = int.tryParse(parts[1]) ?? -1;
  return a == 100 && b >= 64 && b <= 127;
}

bool _isVirtualBridgeInterface(String name) {
  final n = name.toLowerCase();
  return n.startsWith('docker') ||
      n.startsWith('br-') ||
      n.startsWith('veth') ||
      n.startsWith('virbr') ||
      n.startsWith('cni') ||
      n.startsWith('flannel') ||
      n.startsWith('cali');
}

/// Discover active local LAN and Tailscale IPv4 endpoints for Direct P2P (default port 28118).
Future<List<DirectEndpoint>> listDirectP2PEndpoints({String configuredPort = ''}) async {
  final port = configuredPort.trim().isEmpty ? '28118' : configuredPort.trim();
  final tailscale = <DirectEndpoint>[];
  final lan = <DirectEndpoint>[];
  final seen = <String>{};

  void addIp(String rawIp, {required bool forceTailscale}) {
    final ip = rawIp.trim();
    if (ip.isEmpty ||
        ip.contains(':') ||
        ip.startsWith('127.') ||
        ip.startsWith('169.254.')) {
      return;
    }
    if (!seen.add(ip)) return;
    final isTs = forceTailscale || _isTailscaleCgnat(ip);
    final ep = DirectEndpoint(
      label: isTs ? 'Tailscale' : 'LAN',
      ip: ip,
      addressWithPort: port == '28118' ? '$ip:28118' : '$ip:$port',
    );
    if (isTs) {
      tailscale.add(ep);
    } else {
      lan.add(ep);
    }
  }

  // Query Rust getifaddrs + default_net first so macOS POINTOPOINT `utun*` Tailscale
  // interfaces (omitted by Dart's `NetworkInterface.list()` on macOS) are always detected.
  try {
    final rawJson = await bind.mainGetCommon(key: 'detected-networks-json');
    if (rawJson.isNotEmpty) {
      final decoded = jsonDecode(rawJson);
      if (decoded is List) {
        for (final item in decoded) {
          if (item is! Map) continue;
          if (item['online'] != true) continue;
          final kind = (item['kind'] ?? '').toString().toLowerCase();
          final iface = (item['iface'] ?? '').toString();
          if (_isVirtualBridgeInterface(iface)) continue;
          final ips = item['ips'];
          if (ips is List) {
            for (final ipVal in ips) {
              addIp(
                ipVal.toString(),
                forceTailscale:
                    kind == 'tailscale' || iface.toLowerCase().contains('tailscale'),
              );
            }
          }
        }
      }
    }
  } catch (_) {}

  try {
    final interfaces = await NetworkInterface.list(
      type: InternetAddressType.IPv4,
      includeLoopback: false,
      includeLinkLocal: false,
    );
    for (final iface in interfaces) {
      if (_isVirtualBridgeInterface(iface.name)) continue;
      for (final addr in iface.addresses) {
        addIp(
          addr.address,
          forceTailscale: iface.name.toLowerCase().contains('tailscale'),
        );
      }
    }
  } catch (_) {}

  return [...tailscale, ...lan];
}
