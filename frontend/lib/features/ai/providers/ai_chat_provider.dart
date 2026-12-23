import 'dart:async';
import 'dart:math' as math;

import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:netmonitor_app/areas/area_contribution.dart';
import 'package:netmonitor_app/core/auth/auth_state.dart';
import 'package:netmonitor_app/core/utils/error_utils.dart';
import 'package:netmonitor_app/core/utils/json_parsers.dart';
import 'package:netmonitor_app/features/ai/data/ai_repository.dart';
import 'package:netmonitor_app/features/ai/models/ai_models.dart';
import 'package:netmonitor_app/features/ai/providers/ai_conversations_provider.dart';
import 'package:netmonitor_app/features/ai/providers/ai_screen_provider.dart';
import 'package:netmonitor_app/features/ai/utils/ai_chat_logic.dart';

String _randomConversationKey() {
  final rng = math.Random.secure();
  String hex(int count) => List<String>.generate(
    count,
    (_) => rng.nextInt(16).toRadixString(16),
  ).join();
  return '${hex(8)}-${hex(4)}-4${hex(3)}-${(8 + rng.nextInt(4)).toRadixString(16)}${hex(3)}-${hex(12)}';
}

@immutable
class AiChatContext {
  const AiChatContext({
    this.deviceId,
    this.deviceName,
    this.monitorId,
    this.alertId,
    this.ruleId,
  });

  final int? deviceId;
  final String? deviceName;
  final int? monitorId;
  final int? alertId;
  final int? ruleId;
}

@immutable
class AiChatState {
  const AiChatState({
    required this.conversationKey,
    this.messages = const <AiDisplayMessage>[],
    this.isStreaming = false,
    this.compactNext = false,
    this.streamError,
    this.context = const AiChatContext(),
    this.autoAccept,
    this.draftText,
    this.draftMentions = const <AiMention>[],
    this.draftRevision = 0,
  });

  final String conversationKey;
  final List<AiDisplayMessage> messages;
  final bool isStreaming;
  final bool compactNext;
  final String? streamError;
  final AiChatContext context;
  final AutoAcceptState? autoAccept;
  final String? draftText;
  final List<AiMention> draftMentions;
  final int draftRevision;

  int? get deviceContextId => context.deviceId;

  /// A mensagem com o cartão [callId] ainda em aberto (esperando a decisão ou
  /// executando). A mais recente vence: há provedor que repete o id entre
  /// respostas (`call_0`).
  String? openToolMessageId(String callId) {
    for (final message in messages.reversed) {
      for (final tool in message.toolCalls) {
        if (tool.id != callId) continue;
        if (tool.status == AiToolStatus.awaiting ||
            tool.status == AiToolStatus.running) {
          return message.id;
        }
      }
    }
    return null;
  }

  AiChatState copyWith({
    String? conversationKey,
    List<AiDisplayMessage>? messages,
    bool? isStreaming,
    bool? compactNext,
    String? streamError,
    bool clearStreamError = false,
    AiChatContext? context,
    AutoAcceptState? autoAccept,
    bool clearAutoAccept = false,
    String? draftText,
    List<AiMention>? draftMentions,
    int? draftRevision,
  }) {
    return AiChatState(
      conversationKey: conversationKey ?? this.conversationKey,
      messages: messages ?? this.messages,
      isStreaming: isStreaming ?? this.isStreaming,
      compactNext: compactNext ?? this.compactNext,
      streamError: clearStreamError ? null : (streamError ?? this.streamError),
      context: context ?? this.context,
      autoAccept: clearAutoAccept ? null : (autoAccept ?? this.autoAccept),
      draftText: draftText ?? this.draftText,
      draftMentions: draftMentions ?? this.draftMentions,
      draftRevision: draftRevision ?? this.draftRevision,
    );
  }
}

/// O que está escrito e ainda não foi enviado. Fica fora do estado: fechar o
/// painel não perde o texto, e digitar não redesenha a conversa.
class AiComposerDraft {
  String text = '';
  List<AiMention> mentions = const <AiMention>[];

  void clear() {
    text = '';
    mentions = const <AiMention>[];
  }
}

final aiComposerDraftProvider = Provider<AiComposerDraft>(
  (ref) => AiComposerDraft(),
);

class AiChatNotifier extends Notifier<AiChatState> {
  VoidCallback? _cancelStream;
  // sessão: só cresce.
  int _idSeq = 0;

  /// A última abertura de conversa pedida: a resposta de uma anterior, que
  /// chegue depois, é ignorada.
  int _openRequest = 0;

  /// A resposta atual ainda não foi gravada.
  bool _turnUnsaved = false;

  /// Ações confirmadas aqui e ainda sem resultado (`mensagem:chamada`).
  final Set<String> _confirming = <String>{};

  @override
  AiChatState build() {
    _turnUnsaved = false;
    _confirming.clear();
    _openRequest++;
    ref.onDispose(_abortStream);
    // Sair ou trocar de usuário na mesma aba: a conversa é de quem saiu.
    ref.listen(authProvider.select((auth) => auth.user?.id), (previous, next) {
      if (previous == null || previous == next) return;
      _abortStream();
      _openRequest++;
      _turnUnsaved = false;
      ref.read(aiComposerDraftProvider).clear();
      state = AiChatState(conversationKey: _randomConversationKey());
    });
    return AiChatState(conversationKey: _randomConversationKey());
  }

  AiConversationsNotifier get _conversations =>
      ref.read(aiConversationsProvider.notifier);

  void _abortStream() {
    _cancelledGeneration = _streamGeneration;
    _cancelStream?.call();
    _cancelStream = null;
  }

  Future<void> _persist() {
    final key = state.conversationKey;
    _turnUnsaved = false;
    return _conversations.persistCurrent(
      state.messages,
      targetId: ref.read(aiConversationsProvider).activeId,
      conversationKey: key,
      isOpen: () => ref.mounted && state.conversationKey == key,
    );
  }

  /// Tenta gravar de novo a conversa que a central recusou.
  Future<void> retrySave() => _persist();

  AiRepository get _repo => ref.read(aiRepositoryProvider);

  String _nextId(String prefix) =>
      '$prefix-${DateTime.now().microsecondsSinceEpoch}-${++_idSeq}';

  Future<List<AiMention>> searchMentions(String query) =>
      _repo.fetchMentions(query);

  void toggleCompactNext() {
    state = state.copyWith(compactNext: !state.compactNext);
  }

  // sessão: só cresce.
  int _streamGeneration = 0;
  int _cancelledGeneration = 0;

  void stopStreaming() {
    _abortStream();
    if (state.isStreaming) {
      state = state.copyWith(
        messages: state.messages
            .map((m) {
              if (!m.isStreaming) return m;
              final stopped = interruptRunningTools(m);
              return stopped.copyWith(
                notices: <AiNotice>[...stopped.notices, stoppedAnswerNotice],
              );
            })
            .toList(growable: false),
        isStreaming: false,
      );
      _persist();
    } else if (_turnUnsaved) {
      // Já terminou, mas a conexão ainda não fechou: quem gravaria foi
      // cancelado acima.
      _persist();
    }
  }

  void newConversation({AiChatContext context = const AiChatContext()}) {
    stopStreaming();
    _openRequest++;
    _conversations.startNew();
    state = AiChatState(
      conversationKey: _randomConversationKey(),
      context: context,
    );
    if (context.deviceId != null) {
      refreshAutoAccept(context.deviceId!);
    }
  }

  /// Abre uma conversa gravada. A atual só sai da tela quando a outra chega.
  /// Devolve a mensagem de erro, ou nulo se deu certo.
  Future<String?> openConversation(String id) async {
    if (state.isStreaming && ref.read(aiConversationsProvider).activeId == id) {
      return null;
    }
    final request = ++_openRequest;
    final (:detail, :error) = await _conversations.read(id);
    if (!ref.mounted || request != _openRequest) return null;
    if (detail == null) return error;
    stopStreaming();
    final key = _randomConversationKey();
    _conversations.markOpen(detail.id, key);
    state = AiChatState(
      conversationKey: key,
      messages: detail.messages.map(_closeOrphanTools).toList(growable: false),
    );
    return null;
  }

  /// Uma ação gravada como "executando" que ninguém nesta aba espera (a página
  /// foi recarregada no meio) ficaria girando para sempre.
  AiDisplayMessage _closeOrphanTools(AiDisplayMessage message) {
    final orphan = message.toolCalls.any(
      (tool) =>
          tool.status == AiToolStatus.running &&
          !_confirming.contains('${message.id}:${tool.id}'),
    );
    return orphan ? interruptRunningTools(message) : message;
  }

  /// Exclui uma conversa. A aberta dá lugar a uma nova só se a central
  /// confirmar. Devolve a mensagem de erro, ou nulo se deu certo.
  Future<String?> deleteConversation(String id) async {
    final active = ref.read(aiConversationsProvider).activeId == id;
    final key = state.conversationKey;
    if (active) stopStreaming();
    final error = await _conversations.remove(id);
    if (error == null &&
        active &&
        ref.mounted &&
        state.conversationKey == key) {
      newConversation();
    }
    return error;
  }

  /// Abre o drawer da IA com uma pergunta pronta sobre um recurso (`AiAskButton`).
  Future<void> askAbout(
    String prompt, {
    AiChatContext context = const AiChatContext(),
  }) async {
    newConversation(context: context);
    ref.read(aiDrawerOpenProvider.notifier).state = true;
    await sendMessage(prompt);
  }

  Future<void> refreshAutoAccept(int deviceId) async {
    final key = state.conversationKey;
    try {
      final res = await _repo.fetchAutoAccept(
        conversationKey: key,
        deviceId: deviceId,
      );
      _applyAutoAccept(key, res);
    } catch (_) {
      // Sem permissão ou recurso indisponível.
    }
  }

  /// O aceite vale para uma conversa: a resposta que chega depois da troca não
  /// pode aparecer na outra.
  void _applyAutoAccept(String key, AutoAcceptState next) {
    if (!ref.mounted || state.conversationKey != key) return;
    state = state.copyWith(autoAccept: next);
  }

  /// Liga o modo automático. Devolve a mensagem de erro, ou nulo se ligou.
  Future<String?> enableAutoAccept(int deviceId) async {
    final key = state.conversationKey;
    const refused = 'A central não ativou o modo automático.';
    try {
      final res = await _repo.enableAutoAccept(
        conversationKey: key,
        deviceId: deviceId,
      );
      _applyAutoAccept(key, res);
      return res.active ? null : refused;
    } catch (err) {
      return describeError(err, fallback: refused);
    }
  }

  /// Desliga o modo automático e para o que está rodando no equipamento. Se a
  /// central não confirmar, a tela continua dizendo que está ativo.
  Future<String?> disableAutoAccept(int deviceId) async {
    final key = state.conversationKey;
    stopStreaming();
    String? error;
    try {
      final res = await _repo.disableAutoAccept(
        conversationKey: key,
        deviceId: deviceId,
      );
      _applyAutoAccept(key, res);
    } catch (err) {
      error = describeError(
        err,
        fallback: 'Não foi possível desligar o modo automático.',
      );
    }
    await _repo.cancelRunningDeviceRuns(deviceId);
    return error;
  }

  /// Após cadastrar credencial faltante a partir de um cartão de ferramenta.
  Future<void> continueAfterAccess({
    required String transport,
    required String deviceName,
  }) async {
    final upper = transport.toUpperCase();
    await sendMessage(
      'Cadastrei o acesso $upper de $deviceName; pode tentar de novo.',
    );
  }

  Future<void> sendMessage(
    String content, {
    List<AiMention> mentions = const <AiMention>[],
    AskedScreen? chosenScreen,
    String? screenDetail,
    int? overrideDeviceId,
    int? overrideMonitorId,
  }) async {
    final trimmed = content.trim();
    if (trimmed.isEmpty || state.isStreaming) return;

    final screenState = ref.read(aiScreenProvider);
    final effectiveScreen =
        chosenScreen ??
        (screenState.isAttached ? screenState.activeScreen : null);

    String? previousScreenId;
    if (effectiveScreen != null && chosenScreen == null) {
      for (var i = state.messages.length - 1; i >= 0; i--) {
        if (state.messages[i].role == 'user' &&
            state.messages[i].screen != null) {
          final prev = state.messages[i].screen!.id;
          if (prev != effectiveScreen.id) previousScreenId = prev;
          break;
        }
      }
    }

    final userMsg = AiDisplayMessage(
      id: _nextId('u'),
      role: 'user',
      content: trimmed,
      mentions: mentions,
      screen: effectiveScreen,
    );
    final assistantId = _nextId('a');
    final assistantMsg = AiDisplayMessage(
      id: assistantId,
      role: 'assistant',
      content: '',
      isStreaming: true,
    );

    final withUser = <AiDisplayMessage>[...state.messages, userMsg];
    final history = buildChatHistory(withUser);
    final compact = state.compactNext;

    state = state.copyWith(
      messages: <AiDisplayMessage>[...withUser, assistantMsg],
      isStreaming: true,
      compactNext: false,
      clearStreamError: true,
    );

    _turnUnsaved = true;

    // O filtro e o recurso da tela só valem para a tela aberta: ao responder
    // "é sobre a tela anterior", eles são de outro assunto.
    final onCurrentScreen =
        effectiveScreen != null &&
        effectiveScreen.id == screenState.activeScreen?.id;
    final screenEntity = onCurrentScreen ? screenState.entityId : null;
    final effectiveDeviceId =
        overrideDeviceId ??
        state.context.deviceId ??
        (effectiveScreen?.id == 'device-detail' ? screenEntity : null);
    final effectiveMonitorId =
        overrideMonitorId ??
        state.context.monitorId ??
        (effectiveScreen?.id == 'monitor-detail' ? screenEntity : null);

    final payload = <String, dynamic>{
      'messages': history.messages,
      'deviceId': ?effectiveDeviceId,
      'monitorId': ?effectiveMonitorId,
      if (state.context.alertId != null) 'alertId': state.context.alertId,
      if (state.context.ruleId != null) 'ruleId': state.context.ruleId,
      'mentions': mentions.map((m) => m.toJson()).toList(growable: false),
      if (effectiveScreen != null)
        'screen': <String, dynamic>{
          'id': effectiveScreen.id,
          'detail':
              (screenDetail ?? (onCurrentScreen ? screenState.detail : null))
                  ?.trim(),
          'previous': ?previousScreenId,
        },
      'summary': history.summary,
      'contextHint': history.contextHint,
      'compact': compact,
      'conversationKey': state.conversationKey,
    };

    final myGen = ++_streamGeneration;
    final myConversationKey = state.conversationKey;
    bool isStaleOrCancelled() =>
        _cancelledGeneration == myGen ||
        _streamGeneration != myGen ||
        state.conversationKey != myConversationKey;

    var streamEndedProperly = false;
    try {
      await for (final frame in _repo.streamChat(
        body: payload,
        onCancelAvailable: (cancel) {
          if (!isStaleOrCancelled()) {
            _cancelStream = cancel;
          } else {
            cancel();
          }
        },
      )) {
        if (isStaleOrCancelled()) break;
        final type = frame['type']?.toString();
        if (type == 'contextCompacted') {
          state = state.copyWith(
            messages: applyCompaction(state.messages, history.ids, frame),
          );
          continue;
        }
        if (type == 'done' || type == 'error') {
          streamEndedProperly = true;
        }
        final updated = state.messages
            .map((m) {
              if (m.id != assistantId) return m;
              return applyChatEvent(m, frame);
            })
            .toList(growable: false);

        state = state.copyWith(
          messages: updated,
          streamError: type == 'error'
              ? frame['message']?.toString()
              : state.streamError,
          isStreaming: type == 'done' || type == 'error'
              ? false
              : state.isStreaming,
        );
      }

      if (!streamEndedProperly && !isStaleOrCancelled()) {
        final interrupted = state.messages
            .map((m) {
              if (m.id != assistantId) return m;
              return interruptRunningTools(m).copyWith(
                error:
                    'A resposta foi interrompida antes de terminar. Tente de novo.',
                isStreaming: false,
              );
            })
            .toList(growable: false);
        state = state.copyWith(
          messages: interrupted,
          isStreaming: false,
          streamError:
              'A resposta foi interrompida antes de terminar. Tente de novo.',
        );
      }
    } catch (err) {
      if (!isStaleOrCancelled()) {
        final errMsg = describeError(
          err,
          fallback: 'Falha na comunicação com a IA.',
        );
        final failed = state.messages
            .map((m) {
              if (m.id != assistantId) return m;
              return interruptRunningTools(
                m,
              ).copyWith(error: errMsg, isStreaming: false);
            })
            .toList(growable: false);
        state = state.copyWith(
          messages: failed,
          isStreaming: false,
          streamError: errMsg,
        );
      }
    } finally {
      if (_streamGeneration == myGen) {
        _cancelStream = null;
      }
      if (!isStaleOrCancelled()) {
        if (state.isStreaming) {
          state = state.copyWith(isStreaming: false);
        }
        await _persist();
        final deviceId = ref.mounted ? state.context.deviceId : null;
        // O aceite pode ter vencido durante a resposta.
        if (deviceId != null && state.autoAccept?.active == true) {
          await refreshAutoAccept(deviceId);
        }
      }
    }
  }

  /// Repete a pergunta cuja resposta [assistantId] falhou ou foi interrompida.
  /// Se alguma ação já tinha sido pedida ou executada nela, a resposta fica no
  /// histórico e a IA continua dali, para não repetir a ação.
  Future<void> retryAnswer(String assistantId) async {
    if (state.isStreaming) return;
    final index = state.messages.indexWhere((m) => m.id == assistantId);
    if (index < 1 || index != state.messages.length - 1) return;
    final question = state.messages[index - 1];
    if (question.role != 'user') return;
    if (state.messages[index].toolCalls.any(isToolWithEffect)) {
      return sendMessage('Continue de onde parou.');
    }
    state = state.copyWith(messages: state.messages.sublist(0, index - 1));
    await sendMessage(
      question.content,
      mentions: question.mentions,
      chosenScreen: question.screen,
    );
  }

  /// Confirma uma ferramenta em estado `awaiting`.
  Future<void> confirmTool(String messageId, String callId) async {
    AiToolCallState? target;
    for (final msg in state.messages) {
      if (msg.id != messageId) continue;
      for (final tool in msg.toolCalls) {
        if (tool.id == callId) target = tool;
      }
    }
    if (target == null || target.status != AiToolStatus.awaiting) return;

    final key = state.conversationKey;
    final confirming = '$messageId:$callId';
    _confirming.add(confirming);
    _patchTool(
      messageId,
      callId,
      (t) => t.copyWith(status: AiToolStatus.running),
    );
    AiToolCallState Function(AiToolCallState) settle;
    try {
      final outcome = await _repo.executeTool(
        name: target.name,
        arguments: target.arguments,
        conversationKey: key,
        callId: callId,
      );
      settle = (t) => t.copyWith(
        result: outcome.result,
        chart: outcome.chart,
        status: outcome.result['error'] != null
            ? AiToolStatus.error
            : AiToolStatus.done,
      );
    } catch (err) {
      final message = describeError(
        err,
        fallback: 'Falha ao executar ferramenta.',
      );
      settle = (t) => t.copyWith(
        result: <String, dynamic>{'error': message},
        status: AiToolStatus.error,
      );
    } finally {
      _confirming.remove(confirming);
    }
    if (!ref.mounted) return;
    if (state.messages.any((m) => m.id == messageId)) {
      _patchTool(messageId, callId, settle);
      await _persist();
      return;
    }
    // A conversa saiu da tela enquanto a ação rodava: o resultado vai para a
    // gravada, senão o cartão dela continuaria pedindo confirmação.
    await _conversations.updateStored(
      key,
      (messages) => _withTool(messages, messageId, callId, settle),
    );
  }

  /// Cancela o pedido. Devolve a mensagem de erro, ou nulo se deu certo: sem a
  /// central, ele continua valendo e o cartão volta a esperar.
  Future<String?> cancelTool(String messageId, String callId) async {
    _patchTool(
      messageId,
      callId,
      (t) => t.copyWith(status: AiToolStatus.cancelled),
    );
    String? error;
    try {
      await _repo.dismissApproval(callId);
    } catch (err) {
      error = describeError(err, fallback: 'Falha ao cancelar o pedido.');
      if (!ref.mounted) return error;
      _patchTool(
        messageId,
        callId,
        (t) => t.copyWith(status: AiToolStatus.awaiting),
      );
    }
    if (ref.mounted && state.messages.any((m) => m.id == messageId)) {
      await _persist();
    }
    return error;
  }

  /// Sincroniza decisões de aprovação vindas do SSE (`ai:approval_resolved`).
  /// O evento chega a todos os usuários; vencida (`expired`), a proposta ainda
  /// pode ser confirmada pelo cartão.
  void applyApprovalDecision(Map<String, dynamic> data) {
    final callId = data['callId']?.toString();
    final decision = data['decision']?.toString();
    if (callId == null || decision == null || decision == 'expired') return;
    final owner = parseIntOrNull(data['userId']);
    final me = ref.read(authProvider).user?.id;
    if (owner != null && me != null && owner != me) return;
    final messageId = state.openToolMessageId(callId);
    if (messageId == null) return;
    _patchTool(
      messageId,
      callId,
      (t) => t.status == AiToolStatus.awaiting
          ? t.copyWith(
              status: decision == 'confirmed'
                  ? AiToolStatus.done
                  : AiToolStatus.cancelled,
            )
          : t,
    );
  }

  void rateMessage(String messageId, String value, [String? reason]) {
    final updated = state.messages
        .map((m) {
          if (m.id != messageId) return m;
          final next = toggleRating(m.rating, value, reason);
          return m.copyWith(rating: next, clearRating: next == null);
        })
        .toList(growable: false);
    state = state.copyWith(messages: updated);
    _persist();
  }

  void rewind(String userMessageId) {
    stopStreaming();
    final rewound = rewindTo(state.messages, userMessageId);
    if (rewound == null) return;
    state = state.copyWith(
      messages: rewound.kept,
      draftText: rewound.content,
      draftMentions: rewound.mentions,
      draftRevision: state.draftRevision + 1,
    );
    _persist();
  }

  static List<AiDisplayMessage> _withTool(
    List<AiDisplayMessage> messages,
    String messageId,
    String callId,
    AiToolCallState Function(AiToolCallState) transform,
  ) => messages
      .map((m) {
        if (m.id != messageId) return m;
        return m.copyWith(
          toolCalls: m.toolCalls
              .map((t) => t.id == callId ? transform(t) : t)
              .toList(growable: false),
        );
      })
      .toList(growable: false);

  void _patchTool(
    String messageId,
    String callId,
    AiToolCallState Function(AiToolCallState) transform,
  ) {
    state = state.copyWith(
      messages: _withTool(state.messages, messageId, callId, transform),
    );
  }
}

final aiChatProvider = NotifierProvider<AiChatNotifier, AiChatState>(
  AiChatNotifier.new,
);
