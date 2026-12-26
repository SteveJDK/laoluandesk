import 'dart:io';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_hbb/common.dart';
import 'package:flutter_hbb/models/platform_model.dart';

const String kOptionEnableLocalExitLockHotkey =
    'enable-local-exit-lock-hotkey';
const String kOptionLocalExitLockHotkey = 'local-exit-lock-hotkey';
const String kDefaultLocalExitLockHotkey = 'Ctrl+Alt+Shift+L';

class LocalExitLockHotkeyPanel extends StatefulWidget {
  final bool enabled;
  const LocalExitLockHotkeyPanel({Key? key, this.enabled = true})
      : super(key: key);

  @override
  State<LocalExitLockHotkeyPanel> createState() =>
      _LocalExitLockHotkeyPanelState();
}

class _LocalExitLockHotkeyPanelState extends State<LocalExitLockHotkeyPanel> {
  final FocusNode _recordFocusNode = FocusNode();
  bool _hotkeyEnabled = true;
  String _hotkey = kDefaultLocalExitLockHotkey;
  bool _recording = false;
  bool _loading = true;

  @override
  void initState() {
    super.initState();
    _recordFocusNode.addListener(() {
      if (!_recordFocusNode.hasFocus && _recording && mounted) {
        setState(() => _recording = false);
      }
    });
    _loadSettings();
  }

  @override
  void dispose() {
    _recordFocusNode.dispose();
    super.dispose();
  }

  Future<void> _loadSettings() async {
    try {
      final rawEnabled =
          await bind.mainGetOption(key: kOptionEnableLocalExitLockHotkey);
      final rawHotkey =
          await bind.mainGetOption(key: kOptionLocalExitLockHotkey);
      if (!mounted) return;
      setState(() {
        _hotkeyEnabled =
            !(rawEnabled == 'N' || rawEnabled == 'false' || rawEnabled == '0');
        _hotkey = rawHotkey.trim().isNotEmpty
            ? rawHotkey.trim()
            : kDefaultLocalExitLockHotkey;
        _loading = false;
      });
    } catch (_) {
      if (!mounted) return;
      setState(() => _loading = false);
    }
  }

  Future<void> _setHotkeyEnabled(bool val) async {
    setState(() {
      _hotkeyEnabled = val;
      if (!val) _recording = false;
    });
    await bind.mainSetOption(
        key: kOptionEnableLocalExitLockHotkey, value: val ? 'Y' : 'N');
  }

  Future<void> _saveHotkey(String combo) async {
    setState(() {
      _hotkey = combo;
      _recording = false;
    });
    await bind.mainSetOption(key: kOptionLocalExitLockHotkey, value: combo);
    showToast(translate('Successful'));
  }

  String? _resolveMainKeyToken(LogicalKeyboardKey key) {
    final label = key.keyLabel.trim().toUpperCase();
    if (label.length == 1) {
      final code = label.codeUnitAt(0);
      if ((code >= 65 && code <= 90) || (code >= 48 && code <= 57)) {
        return label;
      }
    }
    final Map<LogicalKeyboardKey, String> special = {
      LogicalKeyboardKey.escape: 'Escape',
      LogicalKeyboardKey.space: 'Space',
      LogicalKeyboardKey.enter: 'Enter',
      LogicalKeyboardKey.numpadEnter: 'Enter',
      LogicalKeyboardKey.backspace: 'Backspace',
      LogicalKeyboardKey.tab: 'Tab',
      LogicalKeyboardKey.f1: 'F1',
      LogicalKeyboardKey.f2: 'F2',
      LogicalKeyboardKey.f3: 'F3',
      LogicalKeyboardKey.f4: 'F4',
      LogicalKeyboardKey.f5: 'F5',
      LogicalKeyboardKey.f6: 'F6',
      LogicalKeyboardKey.f7: 'F7',
      LogicalKeyboardKey.f8: 'F8',
      LogicalKeyboardKey.f9: 'F9',
      LogicalKeyboardKey.f10: 'F10',
      LogicalKeyboardKey.f11: 'F11',
      LogicalKeyboardKey.f12: 'F12',
    };
    return special[key];
  }

  bool _isModifierKey(LogicalKeyboardKey key) {
    return key == LogicalKeyboardKey.controlLeft ||
        key == LogicalKeyboardKey.controlRight ||
        key == LogicalKeyboardKey.control ||
        key == LogicalKeyboardKey.altLeft ||
        key == LogicalKeyboardKey.altRight ||
        key == LogicalKeyboardKey.alt ||
        key == LogicalKeyboardKey.shiftLeft ||
        key == LogicalKeyboardKey.shiftRight ||
        key == LogicalKeyboardKey.shift ||
        key == LogicalKeyboardKey.metaLeft ||
        key == LogicalKeyboardKey.metaRight ||
        key == LogicalKeyboardKey.meta ||
        key == LogicalKeyboardKey.superKey;
  }

  KeyEventResult _onKeyEvent(FocusNode node, KeyEvent event) {
    if (!_recording) return KeyEventResult.ignored;
    if (event is! KeyDownEvent) return KeyEventResult.handled;

    final logical = event.logicalKey;
    if (_isModifierKey(logical)) {
      return KeyEventResult.handled;
    }

    final pressed = HardwareKeyboard.instance.logicalKeysPressed;
    final ctrl = pressed.contains(LogicalKeyboardKey.controlLeft) ||
        pressed.contains(LogicalKeyboardKey.controlRight) ||
        pressed.contains(LogicalKeyboardKey.control);
    final alt = pressed.contains(LogicalKeyboardKey.altLeft) ||
        pressed.contains(LogicalKeyboardKey.altRight) ||
        pressed.contains(LogicalKeyboardKey.alt);
    final shift = pressed.contains(LogicalKeyboardKey.shiftLeft) ||
        pressed.contains(LogicalKeyboardKey.shiftRight) ||
        pressed.contains(LogicalKeyboardKey.shift);
    final meta = pressed.contains(LogicalKeyboardKey.metaLeft) ||
        pressed.contains(LogicalKeyboardKey.metaRight) ||
        pressed.contains(LogicalKeyboardKey.meta) ||
        pressed.contains(LogicalKeyboardKey.superKey);

    // Bare Escape cancels recording without changing saved shortcut
    if (logical == LogicalKeyboardKey.escape &&
        !ctrl &&
        !alt &&
        !shift &&
        !meta) {
      setState(() => _recording = false);
      return KeyEventResult.handled;
    }

    final mainToken = _resolveMainKeyToken(logical);
    if (mainToken == null || !(ctrl || alt || shift || meta)) {
      showToast(translate('local_exit_lock_hotkey_need_modifier_tip'));
      return KeyEventResult.handled;
    }

    final parts = <String>[
      if (ctrl) 'Ctrl',
      if (alt) 'Alt',
      if (shift) 'Shift',
      if (meta) 'Meta',
      mainToken,
    ];
    _saveHotkey(parts.join('+'));
    return KeyEventResult.handled;
  }

  String _displayHotkey(String raw) {
    if (Platform.isMacOS) {
      return raw
          .replaceAll('Meta', 'Cmd')
          .replaceAll('Alt', 'Option')
          .replaceAll('+', ' + ');
    }
    return raw.replaceAll('Meta', 'Super').replaceAll('+', ' + ');
  }

  @override
  Widget build(BuildContext context) {
    if (_loading) return const SizedBox.shrink();
    final theme = Theme.of(context);
    final canEdit = widget.enabled;

    return Focus(
      focusNode: _recordFocusNode,
      onKeyEvent: _onKeyEvent,
      child: Container(
        padding: const EdgeInsets.all(12),
        decoration: BoxDecoration(
          borderRadius: BorderRadius.circular(8),
          border: Border.all(
            color: _recording
                ? MyTheme.accent
                : theme.dividerColor.withOpacity(0.45),
            width: _recording ? 1.5 : 1.0,
          ),
        ),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            Row(
              children: [
                const Icon(Icons.lock_person_outlined, size: 18),
                const SizedBox(width: 8),
                Expanded(
                  child: Text(
                    translate('Local exit remote & lock screen shortcut'),
                    style: const TextStyle(
                        fontSize: 14, fontWeight: FontWeight.w600),
                  ),
                ),
                Switch(
                  value: _hotkeyEnabled,
                  onChanged: canEdit ? _setHotkeyEnabled : null,
                ),
              ],
            ),
            const SizedBox(height: 4),
            Text(
              translate('local_exit_lock_hotkey_tip'),
              style: TextStyle(
                fontSize: 12,
                color: theme.textTheme.bodySmall?.color?.withOpacity(0.8),
              ),
            ),
            const SizedBox(height: 10),
            Wrap(
              spacing: 10,
              runSpacing: 8,
              crossAxisAlignment: WrapCrossAlignment.center,
              children: [
                Container(
                  padding:
                      const EdgeInsets.symmetric(horizontal: 10, vertical: 6),
                  decoration: BoxDecoration(
                    color: _recording
                        ? MyTheme.accent.withOpacity(0.14)
                        : theme.dividerColor.withOpacity(0.18),
                    borderRadius: BorderRadius.circular(6),
                  ),
                  child: Text(
                    _recording
                        ? translate('Press shortcut keys now...')
                        : _displayHotkey(_hotkey),
                    style: TextStyle(
                      fontSize: 13,
                      fontFamily: 'monospace',
                      fontWeight: FontWeight.w600,
                      color: _recording ? MyTheme.accent : null,
                    ),
                  ),
                ),
                OutlinedButton.icon(
                  onPressed: (canEdit && _hotkeyEnabled)
                      ? () {
                          setState(() => _recording = !_recording);
                          if (_recording) {
                            _recordFocusNode.requestFocus();
                          }
                        }
                      : null,
                  icon: Icon(
                      _recording ? Icons.close : Icons.keyboard_alt_outlined,
                      size: 16),
                  label: Text(translate(
                      _recording ? 'Cancel' : 'Record shortcut')),
                ),
                if (_hotkey != kDefaultLocalExitLockHotkey)
                  TextButton(
                    onPressed: (canEdit && _hotkeyEnabled)
                        ? () => _saveHotkey(kDefaultLocalExitLockHotkey)
                        : null,
                    child: Text(translate('Reset to default')),
                  ),
              ],
            ),
          ],
        ),
      ),
    );
  }
}
