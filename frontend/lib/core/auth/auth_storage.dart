import 'dart:convert';

import 'package:flutter/foundation.dart';
import 'package:flutter_secure_storage/flutter_secure_storage.dart';
import 'package:netmonitor_app/core/auth/session_scoped_store.dart';
import 'package:netmonitor_app/core/auth/session_token.dart';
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

  /// Grava a sessão e devolve o token que ficou valendo.
  ///
  /// Outra aba pode ter gravado um token mais novo da mesma conta: ele fica, e
  /// quem chamou passa a usá-lo — o desta aba pode já não valer, se a senha foi
  /// trocada lá. Com [replace] (entrou agora, ou trocou a senha aqui), grava
  /// sem comparar.
  Future<String> save({
    required String token,
    required Map<String, dynamic> user,
    required bool rememberMe,
    bool replace = false,
  }) async {
    try {
      final encodedUser = jsonEncode(user);
      if (!rememberMe) {
        SessionScopedStore.write(_tokenKey, token);
        SessionScopedStore.write(_userKey, encodedUser);
        return token;
      }
      final prefs = await SharedPreferences.getInstance();
      SessionScopedStore.remove(_tokenKey);
      SessionScopedStore.remove(_userKey);
      await prefs.setString(_userKey, encodedUser);
      if (!replace) {
        final newer = await _newerThan(prefs, token);
        if (newer != null) return newer;
      }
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
    return token;
  }

  /// O token gravado agora. As preferências ficam em memória: sem reler, viria
  /// o que esta aba gravou por último.
  Future<String?> _rereadPersistentToken(SharedPreferences prefs) async {
    await prefs.reload();
    return _readPersistentToken(prefs);
  }

  Future<String?> _newerThan(SharedPreferences prefs, String token) async {
    final stored = await _rereadPersistentToken(prefs);
    return stored != null &&
            isSameAccount(stored, token) &&
            isOlderToken(token, stored)
        ? stored
        : null;
  }

  /// O token mais novo da mesma conta que outra aba gravou, se houver.
  Future<String?> newerThan(String token) async {
    try {
      return await _newerThan(await SharedPreferences.getInstance(), token);
    } catch (_) {
      return null;
    }
  }

  /// A sessão gravada ainda é a deste token?
  Future<bool> isPersisted(String token) async {
    try {
      final prefs = await SharedPreferences.getInstance();
      return await _rereadPersistentToken(prefs) == token;
    } catch (_) {
      return false;
    }
  }

  /// Apaga a sessão desta aba e, com [persistent], a gravada ("Permanecer
  /// logado"). Quem saiu de uma sessão só da aba não derruba a lembrada, que é
  /// de outra aba.
  ///
  /// Com [onlyToken], a gravada só sai se ainda for a dele: outra aba pode ter
  /// renovado a sessão, ou trocado a senha, e a dela continua valendo.
  Future<void> clear({required bool persistent, String? onlyToken}) async {
    SessionScopedStore.remove(_tokenKey);
    SessionScopedStore.remove(_userKey);
    if (!persistent) return;
    try {
      final prefs = await SharedPreferences.getInstance();
      if (onlyToken != null) {
        final stored = await _rereadPersistentToken(prefs);
        if (stored != null && stored != onlyToken) return;
      }
      await _clearPersistent(prefs);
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
