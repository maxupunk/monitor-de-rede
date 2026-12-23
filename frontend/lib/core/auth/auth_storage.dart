import 'dart:convert';

import 'package:flutter/foundation.dart';
import 'package:flutter_secure_storage/flutter_secure_storage.dart';
import 'package:netmonitor_app/core/auth/session_scoped_store.dart';
import 'package:shared_preferences/shared_preferences.dart';

const String _tokenKey = 'netmonitor_auth_token';
const String _userKey = 'netmonitor_auth_user';

/// Persistência segura de sessão:
/// - "Permanecer logado" marcado: Android usa `FlutterSecureStorage` para o
///   token + `SharedPreferences` para metadados; Web usa `SharedPreferences`
///   (localStorage), mantendo compatibilidade em PWA.
/// - Desmarcado: token e usuário vivem só na sessão (`sessionStorage` na Web,
///   memória do processo no Android) e nada fica gravado no disco.
class AuthStorage {
  AuthStorage({FlutterSecureStorage? secureStorage})
    : _secureStorage = secureStorage ?? const FlutterSecureStorage();

  final FlutterSecureStorage _secureStorage;

  Future<({String? token, Map<String, dynamic>? user, bool rememberMe})>
  load() async {
    try {
      final prefs = await SharedPreferences.getInstance();
      // A sessão só desta aba vem antes da gravada, que pode ser de outra aba:
      // as duas convivem no mesmo navegador.
      final own = SessionScopedStore.read(_tokenKey);
      if (own != null && own.isNotEmpty) {
        return (
          token: own,
          user: _decodeUser(SessionScopedStore.read(_userKey)),
          rememberMe: false,
        );
      }
      return (
        token: await _readPersistentToken(prefs),
        user: _decodeUser(prefs.getString(_userKey)),
        rememberMe: true,
      );
    } catch (_) {
      return (token: null, user: null, rememberMe: true);
    }
  }

  Future<void> save({
    required String token,
    required Map<String, dynamic> user,
    required bool rememberMe,
  }) async {
    try {
      final encodedUser = jsonEncode(user);
      if (!rememberMe) {
        SessionScopedStore.write(_tokenKey, token);
        SessionScopedStore.write(_userKey, encodedUser);
        return;
      }
      final prefs = await SharedPreferences.getInstance();
      SessionScopedStore.remove(_tokenKey);
      SessionScopedStore.remove(_userKey);
      await prefs.setString(_userKey, encodedUser);
      if (kIsWeb) {
        await prefs.setString(_tokenKey, token);
      } else {
        try {
          await _secureStorage.write(key: _tokenKey, value: token);
        } catch (_) {
          await prefs.setString(_tokenKey, token);
        }
      }
    } catch (_) {}
  }

  /// Apaga a sessão desta aba e, com [persistent], a gravada ("Permanecer
  /// logado"). Quem saiu de uma sessão só da aba não derruba a lembrada, que é
  /// de outra aba.
  Future<void> clear({required bool persistent}) async {
    SessionScopedStore.remove(_tokenKey);
    SessionScopedStore.remove(_userKey);
    if (!persistent) return;
    try {
      await _clearPersistent(await SharedPreferences.getInstance());
    } catch (_) {}
  }

  Future<String?> _readPersistentToken(SharedPreferences prefs) async {
    if (kIsWeb) return prefs.getString(_tokenKey);
    try {
      return await _secureStorage.read(key: _tokenKey) ??
          prefs.getString(_tokenKey);
    } catch (_) {
      return prefs.getString(_tokenKey);
    }
  }

  Future<void> _clearPersistent(SharedPreferences prefs) async {
    await prefs.remove(_tokenKey);
    await prefs.remove(_userKey);
    if (!kIsWeb) {
      try {
        await _secureStorage.delete(key: _tokenKey);
      } catch (_) {}
    }
  }

  Map<String, dynamic>? _decodeUser(String? rawUser) {
    if (rawUser == null || rawUser.isEmpty) return null;
    try {
      final decoded = jsonDecode(rawUser);
      return decoded is Map ? Map<String, dynamic>.from(decoded) : null;
    } catch (_) {
      return null;
    }
  }
}
