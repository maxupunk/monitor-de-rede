import 'dart:async';

import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_riverpod/legacy.dart';
import 'package:netmonitor_app/core/areas/area_models.dart';
import 'package:netmonitor_app/core/auth/area_access.dart';
import 'package:netmonitor_app/core/auth/auth_storage.dart';
import 'package:netmonitor_app/core/auth/session_scoped_store.dart';
import 'package:netmonitor_app/core/auth/session_token.dart';
import 'package:netmonitor_app/core/navigation/nav_models.dart';
import 'package:netmonitor_app/core/network/api_client.dart';
import 'package:netmonitor_app/core/utils/error_utils.dart';
import 'package:netmonitor_app/core/utils/json_parsers.dart';

/// Usuário autenticado na sessão atual.
@immutable
class AuthUser {
  const AuthUser({
    required this.id,
    required this.email,
    this.fullName,
    this.role,
    this.areaRoles = const <ProductArea, UserRole>{},
    this.menuPrefs = MenuPrefs.empty,
  });

  final int id;
  final String email;
  final String? fullName;
  final UserRole? role;
  final AreaRoles areaRoles;
  final MenuPrefs menuPrefs;

  String get displayName => (fullName != null && fullName!.trim().isNotEmpty)
      ? fullName!.trim()
      : email;

  AuthUser copyWith({
    int? id,
    String? email,
    String? fullName,
    UserRole? role,
    AreaRoles? areaRoles,
    MenuPrefs? menuPrefs,
  }) {
    return AuthUser(
      id: id ?? this.id,
      email: email ?? this.email,
      fullName: fullName ?? this.fullName,
      role: role ?? this.role,
      areaRoles: areaRoles ?? this.areaRoles,
      menuPrefs: menuPrefs ?? this.menuPrefs,
    );
  }

  Map<String, dynamic> toJson() => <String, dynamic>{
    'id': id,
    'email': email,
    if (fullName != null) 'fullName': fullName,
    if (role != null) 'role': role!.id,
    'areaRoles': <String, String>{
      for (final entry in areaRoles.entries) entry.key.id: entry.value.id,
    },
    'menuPrefs': menuPrefs.toJson(),
  };

  static AuthUser? tryFromJson(Object? raw) {
    if (raw is! Map) return null;
    final map = asJsonMap(raw);
    final inner = map['user'] is Map ? asJsonMap(map['user']) : map;
    final id = parseIntOrNull(inner['id']);
    final email = inner['email'];
    if (id == null || email is! String) return null;

    return AuthUser(
      id: id,
      email: email,
      fullName: (inner['fullName'] ?? inner['name']) as String?,
      role: UserRole.tryParse(inner['role']),
      areaRoles: parseAreaRoles(inner['areaRoles']),
      menuPrefs: MenuPrefs.tryParse(inner['menuPrefs']) ?? MenuPrefs.empty,
    );
  }
}

/// Estado global de autenticação e controle de acesso por área (ADR 019).
@immutable
class AuthState {
  const AuthState({
    this.token,
    this.user,
    this.rememberMe = true,
    this.loading = false,
    this.savingMenu = false,
    this.error,
    this.notice,
    this.needsSetup,
    this.currentArea = ProductArea.core,
    this.initialized = false,
  });

  final String? token;
  final AuthUser? user;
  final bool rememberMe;
  final bool loading;
  final bool savingMenu;
  final String? error;

  /// Por que a sessão acabou sem a pessoa pedir — a tela de login explica.
  final String? notice;
  final bool? needsSetup;
  final ProductArea currentArea;
  final bool initialized;

  bool get isAuthenticated => token != null && token!.isNotEmpty;
  bool get isAdmin => user?.role == UserRole.admin;
  bool get canManagePlugins => isAdmin;

  /// Entrar no equipamento com a credencial salva dele. Sem usuário carregado
  /// ainda, nada some da tela; a central recusa de qualquer jeito.
  bool get canUseSavedDeviceAccess => user == null || isAdmin;
  String get currentRoleLabel => roleLabel(user?.role);

  UserRole? roleIn(ProductArea area) =>
      roleInArea(user?.role, user?.areaRoles, area);

  /// Sem usuário carregado ainda, nada some da tela (`fetchMe` traz em seguida).
  bool hasAccess(ProductArea area) => user == null || roleIn(area) != null;

  /// Alias explícito para leitura da área (ADR 019).
  bool canRead(ProductArea area) => hasAccess(area);

  /// Pode alterar dados numa área específica?
  bool canWriteIn(ProductArea area) => roleCanWrite(roleIn(area));

  /// Pode alterar dados na área da tela atual?
  bool get canWrite => canWriteIn(currentArea);

  MenuPrefs get menuPrefs => user?.menuPrefs ?? MenuPrefs.empty;

  AuthState copyWith({
    String? token,
    bool clearToken = false,
    AuthUser? user,
    bool clearUser = false,
    bool? rememberMe,
    bool? loading,
    bool? savingMenu,
    String? error,
    bool clearError = false,
    String? notice,
    bool clearNotice = false,
    bool? needsSetup,
    bool clearNeedsSetup = false,
    ProductArea? currentArea,
    bool? initialized,
  }) {
    return AuthState(
      token: clearToken ? null : (token ?? this.token),
      user: clearUser ? null : (user ?? this.user),
      rememberMe: rememberMe ?? this.rememberMe,
      loading: loading ?? this.loading,
      savingMenu: savingMenu ?? this.savingMenu,
      error: clearError ? null : (error ?? this.error),
      notice: clearNotice ? null : (notice ?? this.notice),
      needsSetup: clearNeedsSetup ? null : (needsSetup ?? this.needsSetup),
      currentArea: currentArea ?? this.currentArea,
      initialized: initialized ?? this.initialized,
    );
  }
}

/// `role` do `user:access_updated` quando a central encerrou a sessão (conta
/// desativada, excluída ou senha trocada).
const String revokedRole = 'revoked';

/// Quanto o "Sair" espera a central e o navegador antes de sair assim mesmo.
const Duration _logoutNoticeTimeout = Duration(seconds: 3);

/// Quanto uma aba recusada (401) espera o token que outra aba pode estar
/// recebendo agora, na troca da senha.
const Duration _replacementGrace = Duration(seconds: 3);

const String _sessionExpiredNotice =
    'Sua sessão terminou. Entre novamente para voltar de onde parou.';

/// O motivo do fim da sessão que a central avisa pelo SSE.
String _revokedNotice(Object? reason) => switch (reason) {
  'password' => 'A senha deste usuário foi trocada. Entre com a senha nova.',
  'disabled' => 'Este usuário foi desativado. Procure um administrador.',
  'deleted' => 'Este usuário foi excluído. Procure um administrador.',
  _ => _sessionExpiredNotice,
};

class AuthNotifier extends Notifier<AuthState> {
  AuthNotifier({this.sharesSession = kIsWeb});

  /// Abas do mesmo navegador usam a mesma sessão gravada. No Android só há esta
  /// tela.
  final bool sharesSession;

  final AuthStorage _storage = AuthStorage();

  /// O que cada módulo desfaz neste aparelho quando a pessoa sai.
  final Set<Future<void> Function()> _signOutTasks =
      <Future<void> Function()>{};

  /// O fim de sessão que chegou durante a troca da senha: só a resposta dela
  /// diz se é o desta tela.
  Map<String, dynamic>? _pendingRevocation;

  /// O encerramento em curso por um 401: os seguintes esperam o mesmo.
  Future<void>? _expiring;

  /// Completa quando a sessão muda enquanto [_expiring] espera.
  Completer<void>? _sessionChanged;

  @override
  AuthState build() {
    _pendingRevocation = null;
    _expiring = null;
    _sessionChanged = null;
    ref.listen<int>(sessionExpiredSignalProvider, (prev, next) {
      if (prev != null && next != prev) _handleExpired();
    });
    // A central renovou a sessão em uso (ver `renewedTokenHeader`).
    ref.listen<String?>(sessionTokenProvider, (_, next) {
      if (next == null || next == state.token) return;
      if (isSameAccount(state.token, next)) _keepRenewedToken(next);
    });
    ref.onDispose(
      SessionScopedStore.onPersistentSessionChanged(
        handlePersistedSessionChanged,
      ),
    );
    return const AuthState();
  }

  /// Registra o que desfazer neste aparelho no "Sair", enquanto a sessão ainda
  /// vale. Devolve quem cancela o registro.
  VoidCallback onSigningOut(Future<void> Function() task) {
    _signOutTasks.add(task);
    return () => _signOutTasks.remove(task);
  }

  void _keepRenewedToken(String token) {
    final current = state.token;
    if (current != null && isOlderToken(token, current)) {
      ref.read(sessionTokenProvider.notifier).state = current;
      return;
    }
    state = state.copyWith(token: token);
    _saveSession();
  }

  /// Passa a usar o token que outra aba gravou.
  void _adoptToken(String token) {
    state = state.copyWith(token: token);
    ref.read(sessionTokenProvider.notifier).state = token;
    _wakeExpiring();
  }

  void _wakeExpiring() {
    final waiting = _sessionChanged;
    if (waiting != null && !waiting.isCompleted) waiting.complete();
  }

  /// A central recusou o token desta tela.
  Future<void> _handleExpired() =>
      _expiring ??= _expire().whenComplete(() => _expiring = null);

  Future<void> _expire() async {
    final token = state.token;
    if (token == null) return;
    if (sharesSession &&
        state.rememberMe &&
        !isExpiredToken(token, DateTime.now())) {
      // Recusado antes de vencer: outra aba pode ter trocado a senha, e o token
      // novo já estar gravado — ou chegar logo depois.
      final waiting = _sessionChanged = Completer<void>();
      var newer = await _storage.newerThan(token);
      if (newer == null) {
        await waiting.future.timeout(_replacementGrace, onTimeout: () {});
        newer = await _storage.newerThan(token);
      }
      _sessionChanged = null;
      if (!ref.mounted || state.token != token) return;
      if (newer != null) {
        _adoptToken(newer);
        return;
      }
    }
    await _clearLocalSession(notice: _sessionExpiredNotice);
  }

  /// Grava a sessão como está na memória; ver [AuthStorage.save].
  Future<void> _saveSession({bool replace = false}) async {
    final token = state.token;
    final user = state.user;
    if (token == null || user == null) return;
    final kept = await _storage.save(
      token: token,
      user: user.toJson(),
      rememberMe: state.rememberMe,
      replace: replace,
    );
    if (!ref.mounted || kept == token) return;
    if (state.token == token) _adoptToken(kept);
  }

  /// Outra aba do navegador mudou a sessão gravada. O token novo da mesma conta
  /// vale aqui também: com o antigo, esta aba cairia quando ele vencesse — ou já
  /// na próxima requisição, se a senha foi trocada lá.
  void handlePersistedSessionChanged(String? token) {
    if (token == null) {
      handleSignedOutElsewhere();
      return;
    }
    final current = state.token;
    if (!state.rememberMe || !isSameAccount(current, token)) return;
    if (current != token && isOlderToken(token, current!)) {
      // Uma aba que não compara (a de uma versão anterior) gravou o dela.
      _saveSession();
      return;
    }
    _adoptToken(token);
  }

  /// Restaura sessão armazenada localmente.
  Future<void> initialize() async {
    final loaded = await _storage.load();
    final parsedUser = AuthUser.tryFromJson(loaded.user);
    if (loaded.token != null && loaded.token!.isNotEmpty) {
      ref.read(sessionTokenProvider.notifier).state = loaded.token;
    }
    state = state.copyWith(
      token: loaded.token,
      user: parsedUser,
      rememberMe: loaded.rememberMe,
      initialized: true,
    );
  }

  /// Outra aba do navegador saiu da sessão gravada: esta sai junto. Sessão
  /// que vive só nesta aba ("Permanecer logado" desmarcado) não é afetada.
  Future<void> handleSignedOutElsewhere() async {
    final token = state.token;
    if (!state.isAuthenticated || !state.rememberMe) return;
    // A outra aba caiu pela troca de senha que esta está fazendo.
    if (ref.read(passwordChangingProvider)) return;
    // Ou caiu logo antes, e o aviso chegou depois de esta gravar a dela.
    final persisted = await _storage.isPersisted(token!);
    if (!ref.mounted || persisted || state.token != token) return;
    await _clearLocalSession(
      notice: 'A sessão foi encerrada em outra aba deste navegador.',
    );
  }

  void clearError() {
    state = state.copyWith(clearError: true);
  }

  void setCurrentArea(ProductArea area) {
    if (state.currentArea == area) return;
    state = state.copyWith(currentArea: area);
  }

  Future<bool> refreshSetupStatus() async {
    try {
      final response = await ref
          .read(apiClientProvider)
          .get<Map<String, dynamic>>('/auth/setup');
      final needs = response['needsSetup'] == true;
      state = state.copyWith(needsSetup: needs);
      return needs;
    } catch (_) {
      state = state.copyWith(needsSetup: false);
      return false;
    }
  }

  Future<bool> ensureSetupStatus() async {
    if (state.needsSetup != null) return state.needsSetup!;
    return refreshSetupStatus();
  }

  Future<bool> login(
    String email,
    String password, {
    bool rememberMe = true,
  }) async {
    state = state.copyWith(loading: true, clearError: true, clearNotice: true);
    try {
      final response = await ref
          .read(apiClientProvider)
          .post<Map<String, dynamic>>(
            '/auth/login',
            data: <String, dynamic>{
              'email': email.trim(),
              'password': password,
            },
          );
      final token = response['token'] as String?;
      final user = AuthUser.tryFromJson(response['user']);
      if (token == null || token.isEmpty || user == null) {
        state = state.copyWith(
          loading: false,
          error: 'Resposta inesperada do servidor de autenticação.',
        );
        return false;
      }
      await _persistSession(token: token, user: user, rememberMe: rememberMe);
      state = state.copyWith(
        token: token,
        user: user,
        rememberMe: rememberMe,
        needsSetup: false,
        loading: false,
        clearError: true,
      );
      return true;
    } catch (err) {
      state = state.copyWith(
        loading: false,
        error: _describeError(err, 'Falha na autenticação.'),
      );
      return false;
    }
  }

  Future<bool> completeSetup({
    required String name,
    required String email,
    required String password,
    required String token,
  }) async {
    state = state.copyWith(loading: true, clearError: true);
    try {
      final response = await ref
          .read(apiClientProvider)
          .post<Map<String, dynamic>>(
            '/auth/setup',
            data: <String, dynamic>{
              'name': name.trim(),
              'email': email.trim(),
              'password': password,
              'token': token.trim(),
            },
          );
      final sessionToken = response['token'] as String?;
      final user = AuthUser.tryFromJson(response['user']);
      if (sessionToken == null || sessionToken.isEmpty || user == null) {
        state = state.copyWith(
          loading: false,
          error: 'Resposta inesperada ao concluir a instalação.',
        );
        return false;
      }
      await _persistSession(token: sessionToken, user: user, rememberMe: true);
      state = state.copyWith(
        token: sessionToken,
        user: user,
        rememberMe: true,
        needsSetup: false,
        loading: false,
        clearError: true,
      );
      return true;
    } catch (err) {
      state = state.copyWith(
        loading: false,
        error: _describeError(err, 'Falha ao concluir a instalação.'),
        // Outra pessoa concluiu antes: sem isto o roteador prende em `/setup`,
        // e a mensagem manda para um login que não abre.
        needsSetup: err is ApiException && err.isConflict ? false : null,
      );
      return false;
    }
  }

  Future<void> fetchMe() async {
    final token = state.token;
    if (token == null || token.isEmpty) return;
    try {
      final response = await ref
          .read(apiClientProvider)
          .get<dynamic>('/auth/me');
      // Saiu (ou trocou de conta) enquanto a resposta vinha: gravá-la traria
      // de volta a sessão encerrada.
      final current = state.token;
      if (current == null || !isSameAccount(current, token)) return;
      final user = AuthUser.tryFromJson(response);
      if (user != null) {
        state = state.copyWith(user: user);
        await _saveSession();
      }
    } catch (err) {
      if (err is ApiException && err.isUnauthorized && state.token == token) {
        await _handleExpired();
      }
    }
  }

  /// Atualiza o acesso do usuário em tempo real via SSE (`user:access_updated`).
  void applyAccess(Map<String, dynamic> payload) {
    final current = state.user;
    if (current == null) return;
    final userId = payload['userId'];
    if (userId is! num || userId.toInt() != current.id) return;

    if (payload['role'] == revokedRole) {
      _handleRevocation(payload);
      return;
    }

    final nextRole = UserRole.tryParse(payload['role']) ?? current.role;
    final nextAreaRoles = parseAreaRoles(payload['areaRoles']);
    final updated = current.copyWith(role: nextRole, areaRoles: nextAreaRoles);
    state = state.copyWith(user: updated);
    _saveSession();
  }

  /// A central encerrou sessões desta conta.
  ///
  /// À que trocou a própria senha (`keptSession`) ela não manda este aviso, só
  /// fecha a conexão, que o `SseService` reabre com o token atual. O aviso ainda
  /// pode ser dela se a central não reconheceu a conexão: também continua.
  void _handleRevocation(Map<String, dynamic> payload) {
    if (ref.read(passwordChangingProvider)) {
      _pendingRevocation = payload;
      return;
    }
    final kept = payload['keptSession'];
    if (kept is String && kept == sessionIdOf(state.token)) return;
    _clearLocalSession(notice: _revokedNotice(payload['reason']));
  }

  /// Atualiza o menu pessoal via SSE (`user:menu_updated`).
  void applyMenuPrefs(Map<String, dynamic> payload) {
    final current = state.user;
    if (current == null) return;
    final userId = payload['userId'];
    if (userId is! num || userId.toInt() != current.id) return;
    final parsed = MenuPrefs.tryParse(payload);
    if (parsed == null) return;
    _updateMenuPrefs(parsed);
  }

  /// Salva preferências pessoais do menu (`PUT /api/me/menu`).
  Future<void> saveMenuPrefs(MenuPrefs prefs) async {
    state = state.copyWith(savingMenu: true);
    try {
      final response = await ref
          .read(apiClientProvider)
          .put<Map<String, dynamic>>('/me/menu', data: prefs.toJson());
      final saved = MenuPrefs.tryParse(response) ?? prefs;
      _updateMenuPrefs(saved);
    } finally {
      state = state.copyWith(savingMenu: false);
    }
  }

  void _updateMenuPrefs(MenuPrefs prefs) {
    final current = state.user;
    if (current == null) return;
    final updated = current.copyWith(menuPrefs: prefs);
    state = state.copyWith(user: updated);
    _saveSession();
  }

  /// Troca a própria senha. As outras sessões caem; esta segue com o token que
  /// a central devolve.
  Future<void> changePassword({
    required String currentPassword,
    required String newPassword,
  }) async {
    final before = state.token;
    final changing = ref.read(passwordChangingProvider.notifier);
    changing.state = true;
    try {
      final response = await ref
          .read(apiClientProvider)
          .put<Map<String, dynamic>>(
            '/auth/password',
            data: <String, dynamic>{
              'currentPassword': currentPassword,
              'newPassword': newPassword,
            },
          );
      final token = response['token'] as String?;
      final user = AuthUser.tryFromJson(response['user']) ?? state.user;
      // Saiu enquanto a resposta vinha: gravá-la traria a sessão de volta.
      if (!state.isAuthenticated) return;
      if (token == null || token.isEmpty || user == null) {
        throw const FormatException(
          'A senha foi trocada, mas a central não renovou esta sessão. '
          'Entre novamente com a senha nova.',
        );
      }
      state = state.copyWith(token: token, user: user);
      ref.read(sessionTokenProvider.notifier).state = token;
      await _saveSession(replace: true);
    } on ApiException catch (err) {
      if (err.isUnauthorized && state.token == before) {
        await _clearLocalSession(notice: _sessionExpiredNotice);
      }
      rethrow;
    } finally {
      changing.state = false;
      final revocation = _pendingRevocation;
      _pendingRevocation = null;
      if (revocation != null && state.isAuthenticated) {
        _handleRevocation(revocation);
      }
    }
  }

  /// Roda [action] sem deixar que falha ou demora segure a saída.
  Future<void> _bestEffort(Future<void> Function() action) async {
    try {
      await action().timeout(_logoutNoticeTimeout);
    } catch (_) {}
  }

  Future<void> logout({String? redirectTo}) async {
    final token = state.token;
    ref.read(postLogoutLocationProvider.notifier).state =
        redirectTo ?? '/login';
    if (token != null && token.isNotEmpty) {
      // Central fora do ar não segura a pessoa na sessão.
      await Future.wait<void>(<Future<void>>[
        for (final task in _signOutTasks.toList()) _bestEffort(task),
        // Só registra a saída na auditoria.
        _bestEffort(
          () => ref.read(apiClientProvider).post<dynamic>('/auth/logout'),
        ),
      ]);
    }
    await _clearLocalSession();
  }

  /// Limpa a sessão local ao trocar de servidor (sem tentar chamar `/auth/logout` no servidor novo).
  Future<void> clearSessionForServerSwitch({String? redirectTo}) async {
    ref.read(postLogoutLocationProvider.notifier).state = redirectTo;
    await _clearLocalSession();
    state = state.copyWith(clearNeedsSetup: true);
  }

  Future<void> _persistSession({
    required String token,
    required AuthUser user,
    required bool rememberMe,
  }) async {
    ref.read(sessionTokenProvider.notifier).state = token;
    await _storage.save(
      token: token,
      user: user.toJson(),
      rememberMe: rememberMe,
      replace: true,
    );
  }

  /// Com [notice], a sessão acabou sem a pessoa pedir.
  Future<void> _clearLocalSession({String? notice}) async {
    ref.read(sessionTokenProvider.notifier).state = null;
    _wakeExpiring();
    await _storage.clear(
      persistent: state.rememberMe,
      onlyToken: notice == null ? null : state.token,
    );
    state = state.copyWith(
      savingMenu: false,
      clearToken: true,
      clearUser: true,
      clearError: true,
      notice: notice,
      clearNotice: notice == null,
      currentArea: ProductArea.core,
    );
  }

  String _describeError(Object err, String fallback) =>
      describeError(err, fallback: fallback);
}

/// Destino explícito após logout manual (ex.: `/login` ou `/login?restaurado=1`)
/// para evitar corrida com o `refreshListenable` do `GoRouter` que anexaria
/// `?redirect=<rota_anterior>`.
final postLogoutLocationProvider = StateProvider<String?>((ref) => null);

final authProvider = NotifierProvider<AuthNotifier, AuthState>(
  AuthNotifier.new,
);
