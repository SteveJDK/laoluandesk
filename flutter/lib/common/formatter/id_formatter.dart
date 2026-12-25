import 'package:flutter/material.dart';
import 'package:flutter/services.dart';

class IDTextEditingController extends TextEditingController {
  IDTextEditingController({String? text}) : super(text: text);

  String get id => trimID(value.text);

  set id(String newID) => text = formatID(newID);
}

class IDTextInputFormatter extends TextInputFormatter {
  @override
  TextEditingValue formatEditUpdate(
      TextEditingValue oldValue, TextEditingValue newValue) {
    if (newValue.text.isEmpty) {
      return newValue.copyWith(text: '');
    } else if (newValue.text.compareTo(oldValue.text) == 0) {
      return newValue;
    } else {
      int selectionIndexFromTheRight =
          newValue.text.length - newValue.selection.extentOffset;
      String cleaned = formatID(newValue.text);
      int offset = (cleaned.length - selectionIndexFromTheRight)
          .clamp(0, cleaned.length);
      return TextEditingValue(
        text: cleaned,
        selection: TextSelection.collapsed(offset: offset),
        composing: newValue.composing,
      );
    }
  }
}

final _whitespace = RegExp(r'\s');

String formatID(String id) {
  return id.replaceAll(_whitespace, '');
}

String trimID(String id) {
  return id.replaceAll(_whitespace, '');
}
