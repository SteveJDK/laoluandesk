import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:flutter_hbb/common.dart';
import 'package:flutter_hbb/consts.dart';
import 'package:flutter_hbb/models/platform_model.dart';

class DetectedNetworkEntry {
  final String rule;
  final String cidr;
  final String kind;
  final String iface;
  final String displayIface;
  final int slot;
  final List<String> ips;
  final bool online;
  final bool blocked;

  const DetectedNetworkEntry({
    required this.rule,
    required this.cidr,
    required this.kind,
    required this.iface,
    required this.displayIface,
    required this.slot,
    required this.ips,
    required this.online,
    required this.blocked,
  });

  factory DetectedNetworkEntry.fromJson(Map<String, dynamic> m) {
    final rawIps = m['ips'];
    final ipsList = rawIps is List
        ? rawIps.map((e) => e.toString()).where((s) => s.isNotEmpty).toList()
        : <String>[];
    return DetectedNetworkEntry(
      rule: (m['rule'] ?? '').toString(),
      cidr: (m['cidr'] ?? '').toString(),
      kind: (m['kind'] ?? 'other').toString(),
      iface: (m['iface'] ?? '').toString(),
      displayIface: (m['display_iface'] ?? m['iface'] ?? '').toString(),
      slot: (m['slot'] is int)
          ? (m['slot'] as int)
          : (int.tryParse('${m['slot'] ?? 0}') ?? 0),
      ips: ipsList,
      online: m['online'] != false,
      blocked: m['blocked'] == true,
    );
  }
}

int countBlockedNetworkRulesSync() {
  final raw = bind.mainGetOptionSync(key: kOptionBlockedNetworks).trim();
  if (raw.isEmpty) return 0;
  return raw
      .split(RegExp(r'[,;\n]'))
      .map((s) => s.trim())
      .where((s) => s.isNotEmpty)
      .toSet()
      .length;
}

Future<void> showNetworkAccessControlDialog(
  BuildContext context, {
  required bool enabled,
  VoidCallback? onChanged,
}) async {
  await showDialog<void>(
    context: context,
    builder: (ctx) {
      return AlertDialog(
        titlePadding: const EdgeInsets.fromLTRB(20, 16, 12, 0),
        contentPadding: const EdgeInsets.fromLTRB(16, 10, 16, 8),
        title: Row(
          children: [
            Expanded(
              child: Text(
                translate('Network access control'),
                style: const TextStyle(fontSize: 17, fontWeight: FontWeight.w600),
              ),
            ),
            IconButton(
              icon: const Icon(Icons.close, size: 20),
              onPressed: () => Navigator.of(ctx).pop(),
            ),
          ],
        ),
        content: SizedBox(
          width: 460,
          child: SingleChildScrollView(
            child: NetworkAccessControlPanel(
              enabled: enabled,
              compact: true,
              showHeaderTitle: false,
              onChanged: onChanged,
            ),
          ),
        ),
        actions: [
          TextButton(
            onPressed: () => Navigator.of(ctx).pop(),
            child: Text(translate('Close')),
          ),
        ],
      );
    },
  );
}

class NetworkAccessControlPanel extends StatefulWidget {
  final bool enabled;
  final bool compact;
  final bool showHeaderTitle;
  final VoidCallback? onChanged;

  const NetworkAccessControlPanel({
    Key? key,
    this.enabled = true,
    this.compact = false,
    this.showHeaderTitle = true,
    this.onChanged,
  }) : super(key: key);

  @override
  State<NetworkAccessControlPanel> createState() =>
      _NetworkAccessControlPanelState();
}

class _NetworkAccessControlPanelState extends State<NetworkAccessControlPanel> {
  List<DetectedNetworkEntry> _entries = const [];
  bool _loading = true;
  bool _saving = false;

  @override
  void initState() {
    super.initState();
    _reloadNetworks();
  }

  Future<void> _reloadNetworks() async {
    if (mounted) {
      setState(() => _loading = true);
    }
    List<DetectedNetworkEntry> parsed = [];
    try {
      final raw = await bind.mainGetCommon(key: 'detected-networks-json');
      if (raw.trim().isNotEmpty) {
        final decoded = jsonDecode(raw);
        if (decoded is List) {
          parsed = decoded
              .whereType<Map>()
              .map((m) =>
                  DetectedNetworkEntry.fromJson(Map<String, dynamic>.from(m)))
              .toList();
        }
      }
    } catch (_) {}
    if (!mounted) return;
    setState(() {
      _entries = parsed;
      _loading = false;
    });
  }

  Future<void> _setEntryAllowed(DetectedNetworkEntry entry, bool allow) async {
    if (!widget.enabled || _saving) return;
    setState(() => _saving = true);
    try {
      final reqJson = jsonEncode({
        'rule': entry.rule,
        'blocked': !allow,
      });
      final nextCsv = await bind.mainGetCommon(
        key: 'toggle-blocked-network:$reqJson',
      );
      await bind.mainSetOption(
        key: kOptionBlockedNetworks,
        value: nextCsv,
      );
      await _reloadNetworks();
      widget.onChanged?.call();
    } finally {
      if (mounted) {
        setState(() => _saving = false);
      }
    }
  }

  Future<void> _allowAllNetworks() async {
    if (!widget.enabled || _saving) return;
    setState(() => _saving = true);
    try {
      await bind.mainSetOption(key: kOptionBlockedNetworks, value: '');
      await _reloadNetworks();
      widget.onChanged?.call();
    } finally {
      if (mounted) {
        setState(() => _saving = false);
      }
    }
  }

  IconData _iconForKind(DetectedNetworkEntry e) {
    if (!e.online) return Icons.block_outlined;
    switch (e.kind) {
      case 'ethernet':
        return Icons.settings_ethernet_rounded;
      case 'wifi':
        return Icons.wifi_rounded;
      case 'tailscale':
        return Icons.hub_outlined;
      case 'vpn':
        return Icons.vpn_lock_outlined;
      default:
        return Icons.lan_outlined;
    }
  }

  String _titleForEntry(DetectedNetworkEntry e) {
    String baseLabel;
    if (!e.online && e.kind == 'offline') {
      baseLabel = translate('Saved Blacklisted Subnet (Offline)');
    } else {
      switch (e.kind) {
        case 'ethernet':
          baseLabel = translate('Wired LAN');
          break;
        case 'wifi':
          baseLabel = translate('Wi-Fi Network');
          break;
        case 'tailscale':
          baseLabel = translate('Tailscale Network');
          break;
        case 'vpn':
          baseLabel = translate('VPN / Virtual Network');
          break;
        default:
          baseLabel = translate('Network');
          break;
      }
    }
    final slotPart = e.slot > 0 ? ' ${e.slot}' : '';
    final ifacePart =
        e.displayIface.trim().isNotEmpty ? ' (${e.displayIface.trim()})' : '';
    return '$baseLabel$slotPart$ifacePart';
  }

  String _subtitleForEntry(DetectedNetworkEntry e) {
    final subnetText = '${translate('Subnet')}: ${e.cidr}';
    if (e.ips.isEmpty) {
      return subnetText;
    }
    return '$subnetText  ·  IP: ${e.ips.join(', ')}';
  }

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final isDark = theme.brightness == Brightness.dark;
    final hasBlocked = _entries.any((e) => e.blocked);
    final borderColor = isDark
        ? Colors.white.withOpacity(0.12)
        : Colors.black.withOpacity(0.10);
    final cardBg = isDark
        ? Colors.white.withOpacity(0.03)
        : Colors.black.withOpacity(0.02);

    return Container(
      decoration: BoxDecoration(
        color: cardBg,
        borderRadius: BorderRadius.circular(8),
        border: Border.all(color: borderColor),
      ),
      padding: EdgeInsets.symmetric(
        horizontal: widget.compact ? 10 : 14,
        vertical: widget.compact ? 10 : 12,
      ),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Row(
            children: [
              if (widget.showHeaderTitle) ...[
                Icon(
                  Icons.lan_outlined,
                  size: 18,
                  color: widget.enabled
                      ? theme.colorScheme.primary
                      : theme.disabledColor,
                ),
                const SizedBox(width: 8),
                Expanded(
                  child: Text(
                    translate('Network access control'),
                    style: TextStyle(
                      fontSize: 14.5,
                      fontWeight: FontWeight.w600,
                      color: widget.enabled ? null : theme.disabledColor,
                    ),
                  ),
                ),
              ] else
                const Spacer(),
              if (hasBlocked)
                Padding(
                  padding: const EdgeInsets.only(right: 4),
                  child: TextButton.icon(
                    onPressed:
                        widget.enabled && !_saving ? _allowAllNetworks : null,
                    icon: const Icon(Icons.check_circle_outline, size: 16),
                    label: Text(
                      translate('Allow all networks'),
                      style: const TextStyle(fontSize: 12.5),
                    ),
                    style: TextButton.styleFrom(
                      visualDensity: VisualDensity.compact,
                      padding: const EdgeInsets.symmetric(
                          horizontal: 8, vertical: 4),
                    ),
                  ),
                ),
              IconButton(
                tooltip: translate('Refresh'),
                visualDensity: VisualDensity.compact,
                iconSize: 18,
                onPressed: _loading || _saving ? null : _reloadNetworks,
                icon: const Icon(Icons.refresh_rounded),
              ),
            ],
          ),
          Padding(
            padding: const EdgeInsets.only(top: 2, bottom: 8),
            child: Text(
              translate('network_access_control_tip'),
              style: theme.textTheme.bodySmall?.copyWith(
                fontSize: 12,
                height: 1.35,
              ),
            ),
          ),
          if (_loading && _entries.isEmpty)
            const Padding(
              padding: EdgeInsets.symmetric(vertical: 12),
              child: Center(
                child: SizedBox(
                  width: 18,
                  height: 18,
                  child: CircularProgressIndicator(strokeWidth: 2),
                ),
              ),
            )
          else if (_entries.isEmpty)
            Padding(
              padding: const EdgeInsets.symmetric(vertical: 8),
              child: Text(
                translate('No active network interfaces detected'),
                style: theme.textTheme.bodySmall,
              ),
            )
          else
            Column(
              children: [
                for (int i = 0; i < _entries.length; i++) ...[
                  if (i > 0)
                    Divider(
                      height: 1,
                      thickness: 1,
                      color: borderColor,
                    ),
                  _buildEntryRow(context, _entries[i], isDark),
                ],
              ],
            ),
        ],
      ),
    );
  }

  Widget _buildEntryRow(
    BuildContext context,
    DetectedNetworkEntry entry,
    bool isDark,
  ) {
    final theme = Theme.of(context);
    final allowed = !entry.blocked;
    final badgeBg = allowed
        ? (isDark
            ? const Color(0xFF1B5E20).withOpacity(0.35)
            : const Color(0xFFE8F5E9))
        : (isDark
            ? const Color(0xFFB71C1C).withOpacity(0.35)
            : const Color(0xFFFFEBEE));
    final badgeFg = allowed
        ? (isDark ? const Color(0xFF81C784) : const Color(0xFF2E7D32))
        : (isDark ? const Color(0xFFEF9A9A) : const Color(0xFFC62828));

    return Padding(
      padding: const EdgeInsets.symmetric(vertical: 7),
      child: Row(
        crossAxisAlignment: CrossAxisAlignment.center,
        children: [
          Icon(
            _iconForKind(entry),
            size: 20,
            color: !widget.enabled
                ? theme.disabledColor
                : (allowed ? theme.colorScheme.primary : badgeFg),
          ),
          const SizedBox(width: 10),
          Expanded(
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                Text(
                  _titleForEntry(entry),
                  style: TextStyle(
                    fontSize: 13.5,
                    fontWeight: FontWeight.w500,
                    color: widget.enabled ? null : theme.disabledColor,
                  ),
                ),
                const SizedBox(height: 2),
                SelectableText(
                  _subtitleForEntry(entry),
                  style: theme.textTheme.bodySmall?.copyWith(
                    fontSize: 11.8,
                    fontFamily: 'monospace',
                  ),
                ),
              ],
            ),
          ),
          const SizedBox(width: 8),
          Container(
            padding: const EdgeInsets.symmetric(horizontal: 8, vertical: 3),
            decoration: BoxDecoration(
              color: badgeBg,
              borderRadius: BorderRadius.circular(12),
            ),
            child: Text(
              translate(
                allowed
                    ? 'Allowed for remote control'
                    : 'Blacklisted (Disabled)',
              ),
              style: TextStyle(
                fontSize: 11.5,
                fontWeight: FontWeight.w600,
                color: badgeFg,
              ),
            ),
          ),
          const SizedBox(width: 4),
          Switch.adaptive(
            value: allowed,
            onChanged: widget.enabled && !_saving
                ? (nextAllowed) => _setEntryAllowed(entry, nextAllowed)
                : null,
          ),
        ],
      ),
    );
  }
}
