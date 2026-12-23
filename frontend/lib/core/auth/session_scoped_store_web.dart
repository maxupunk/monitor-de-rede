import 'dart:js_interop';

import 'package:web/web.dart' as web;

/// Chave de `AuthStorage` como o `shared_preferences` a grava na Web.
const String _tokenEntry = 'flutter.netmonitor_auth_token';

String? platformSessionRead(String key) {
  try {
    return web.window.sessionStorage.getItem(key);
  } catch (_) {
    return null;
  }
}

void platformSessionWrite(String key, String value) {
  try {
    web.window.sessionStorage.setItem(key, value);
  } catch (_) {
    // Sem sessionStorage (modo privado restrito) a sessão não sobrevive ao F5.
  }
}

/// O evento `storage` só chega às **outras** abas da mesma origem.
void Function() platformOnPersistentSessionCleared(void Function() listener) {
  final handler = ((web.StorageEvent event) {
    if (event.key != _tokenEntry || event.newValue != null) return;
    listener();
  }).toJS;
  web.window.addEventListener('storage', handler);
  return () => web.window.removeEventListener('storage', handler);
}

void platformSessionRemove(String key) {
  try {
    web.window.sessionStorage.removeItem(key);
  } catch (_) {}
}
