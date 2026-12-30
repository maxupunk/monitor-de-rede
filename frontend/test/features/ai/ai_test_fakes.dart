import 'dart:async';

import 'package:flutter/foundation.dart';
import 'package:netmonitor_app/core/auth/area_access.dart';
import 'package:netmonitor_app/core/auth/auth_state.dart';
import 'package:netmonitor_app/core/network/api_client.dart';
import 'package:netmonitor_app/features/ai/data/ai_repository.dart';
import 'package:netmonitor_app/features/ai/models/ai_models.dart';

/// Sessão falsa, com troca de usuário na mesma aba.
class FakeAuth extends AuthNotifier {
  FakeAuth({this.role = UserRole.admin});

  final UserRole role;

  static AuthState session(int id, UserRole role) => AuthState(
    token: 'token-$id',
    initialized: true,
    user: AuthUser(
      id: id,
      email: 'u$id@netmonitor.local',
      fullName: 'Pessoa $id',
      role: role,
    ),
  );

  @override
  AuthState build() => session(1, role);

  void switchTo(int id) => state = session(id, role);
}

/// Central falsa: guarda as conversas em memória e deixa o teste decidir
/// quando cada resposta chega.
class FakeAiRepository implements AiRepository {
  final Map<String, List<AiDisplayMessage>> stored =
      <String, List<AiDisplayMessage>>{};
  final Map<String, String> titles = <String, String>{};
  final List<Map<String, dynamic>> asked = <Map<String, dynamic>>[];
  final List<StreamController<Map<String, dynamic>>> streams =
      <StreamController<Map<String, dynamic>>>[];

  /// Portões opcionais: a chamada só responde quando o teste os completa.
  Completer<void>? createGate;
  final Map<String, Completer<void>> readGates = <String, Completer<void>>{};
  Completer<({Map<String, dynamic> result, AiChart? chart})>? toolGate;
  Object? writeError;
  Object? readError;
  Object? listError;
  Object? deleteError;
  Object? dismissError;
  Object? autoAcceptError;
  AutoAcceptState autoAccept = const AutoAcceptState(active: false);
  AiSettings settings = const AiSettings(enabled: true);
  AiSettings? saved;
  Object? settingsError;
  int creates = 0;

  StreamController<Map<String, dynamic>> get stream => streams.last;

  AiConversationSummary _summary(String id) => AiConversationSummary(
    id: id,
    title: titles[id] ?? '',
    updatedAt: '2026-12-20T12:00:00Z',
    messageCount: stored[id]?.length ?? 0,
  );

  void seed(String id, List<AiDisplayMessage> messages, {String? title}) {
    stored[id] = messages;
    titles[id] = title ?? 'Conversa $id';
  }

  @override
  Stream<Map<String, dynamic>> streamChat({
    required Map<String, dynamic> body,
    void Function(VoidCallback cancel)? onCancelAvailable,
  }) {
    asked.add(body);
    final controller = StreamController<Map<String, dynamic>>();
    streams.add(controller);
    onCancelAvailable?.call(() {
      if (!controller.isClosed) controller.close();
    });
    return controller.stream;
  }

  @override
  Future<List<AiConversationSummary>> fetchConversations() async {
    if (listError != null) throw listError!;
    return stored.keys.map(_summary).toList(growable: false);
  }

  @override
  Future<AiConversationDetail> fetchConversation(String id) async {
    await readGates[id]?.future;
    if (readError != null) throw readError!;
    if (!stored.containsKey(id)) {
      throw const ApiException(
        message: 'Conversa não encontrada',
        statusCode: 404,
      );
    }
    return AiConversationDetail(
      id: id,
      title: titles[id]!,
      updatedAt: '2026-12-20T12:00:00Z',
      messages: stored[id]!,
    );
  }

  @override
  Future<AiConversationSummary> createConversation({
    required String title,
    required List<AiDisplayMessage> messages,
  }) async {
    creates++;
    await createGate?.future;
    if (writeError != null) throw writeError!;
    final id = 'nova-$creates';
    seed(id, messages, title: title);
    return _summary(id);
  }

  @override
  Future<AiConversationSummary> updateConversation({
    required String id,
    required String title,
    required List<AiDisplayMessage> messages,
  }) async {
    if (writeError != null) throw writeError!;
    if (!stored.containsKey(id)) {
      throw const ApiException(
        message: 'Conversa não encontrada',
        statusCode: 404,
      );
    }
    seed(id, messages, title: title);
    return _summary(id);
  }

  @override
  Future<void> deleteConversation(String id) async {
    if (deleteError != null) throw deleteError!;
    stored.remove(id);
  }

  @override
  Future<({Map<String, dynamic> result, AiChart? chart})> executeTool({
    required String name,
    required Map<String, dynamic> arguments,
    required String conversationKey,
    required String callId,
  }) => (toolGate ??= Completer()).future;

  @override
  Future<({Map<String, dynamic> result, AiChart? chart})> confirmApproval(
    String callId,
  ) => (toolGate ??= Completer()).future;

  @override
  Future<void> dismissApproval(String callId) async {
    if (dismissError != null) throw dismissError!;
  }

  @override
  Future<AutoAcceptState> fetchAutoAccept({
    required String conversationKey,
    required int deviceId,
  }) async => autoAccept;

  @override
  Future<AutoAcceptState> enableAutoAccept({
    required String conversationKey,
    required int deviceId,
  }) async {
    if (autoAcceptError != null) throw autoAcceptError!;
    return autoAccept = const AutoAcceptState(active: true);
  }

  @override
  Future<AutoAcceptState> disableAutoAccept({
    required String conversationKey,
    required int deviceId,
  }) async {
    if (autoAcceptError != null) throw autoAcceptError!;
    return autoAccept = const AutoAcceptState(active: false);
  }

  @override
  Future<void> cancelRunningDeviceRuns(int deviceId) async {}

  @override
  Future<List<AiMention>> fetchMentions(String query) async =>
      const <AiMention>[];

  @override
  Future<AiSettings> fetchSettings() async {
    if (settingsError != null) throw settingsError!;
    return settings;
  }

  @override
  Future<AiSettings> saveSettings(AiSettings next) async => saved = next;

  @override
  Future<AiProviderModelsCatalog> fetchOllamaModels({String? baseUrl}) async =>
      const AiProviderModelsCatalog(isOnline: true);

  /// Só esta chave do Google é aceita.
  static const String goodGoogleKey = 'chave-boa';
  final List<String?> googleKeys = <String?>[];

  @override
  Future<AiProviderModelsCatalog> fetchGoogleModels({String? apiKey}) async {
    googleKeys.add(apiKey);
    const recommended = AiProviderModelItem(
      id: 'gemini-3.5-flash-lite',
      name: 'Gemini 3.5 Flash-Lite',
      isFree: true,
      recommended: true,
    );
    final accepted = apiKey?.trim() == goodGoogleKey;
    return AiProviderModelsCatalog(
      models: const <AiProviderModelItem>[recommended],
      isOnline: accepted,
      errorMessage: accepted ? null : 'O Google não aceitou esta chave.',
    );
  }

  @override
  Future<AiProviderModelsCatalog> fetchOpenRouterModels() async =>
      const AiProviderModelsCatalog(isOnline: true);

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}
