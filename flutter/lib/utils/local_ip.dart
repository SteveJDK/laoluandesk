import 'dart:io';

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

  try {
    final interfaces = await NetworkInterface.list(
      type: InternetAddressType.IPv4,
      includeLoopback: false,
      includeLinkLocal: false,
    );
    for (final iface in interfaces) {
      if (_isVirtualBridgeInterface(iface.name)) continue;
      for (final addr in iface.addresses) {
        final ip = addr.address.trim();
        if (ip.isEmpty || ip.startsWith('127.') || ip.startsWith('169.254.')) {
          continue;
        }
        if (!seen.add(ip)) continue;
        final isTs = _isTailscaleCgnat(ip) ||
            iface.name.toLowerCase().contains('tailscale');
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
    }
  } catch (_) {}

  return [...tailscale, ...lan];
}
