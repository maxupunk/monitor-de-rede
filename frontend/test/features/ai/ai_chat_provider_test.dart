import 'dart:async';

import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:netmonitor_app/core/auth/auth_state.dart';
import 'package:netmonitor_app/core/network/api_client.dart';
import 'package:netmonitor_app/features/ai/data/ai_repository.dart';
import 'package:netmonitor_app/features/ai/models/ai_models.dart';
import 'package:netmonitor_app/features/ai/providers/ai_providers.dart';
import 'package:netmonitor_app/features/ai/utils/ai_chat_logic.dart';

import 'ai_test_fakes.dart';

const _question = AiDisplayMessage(id: 'u', role: 'user', content: 'Oi?');

AiDisplayMessage _proposal({
  String id = 'a',
  String callId = 'call_0',
  AiToolStatus status = AiToolStatus.awaiting,
}) => AiDisplayMessage(
  id: id,
  role: 'assistant',
  content: 'Posso reiniciar.',
  toolCalls: <AiToolCallState>[
    AiToolCallState(
      id: callId,
      name: 'docker_container_action',
      summary: 'Reiniciar o container web',
      risk: AiToolRisk.medium,
      status: status,
    ),
  ],
);

Future<void> _settle() async {
  for (var i = 0; i < 20; i++) {
    await Future<void>.delayed(Duration.zero);
  }
}

void main() {
  late FakeAiRepository repo;
  late ProviderContainer container;
  late AiChatNotifier chat;

  AiChatState state() => container.read(aiChatProvider);
  AiConversationsState conversations() =>
      container.read(aiConversationsProvider);

  setUp(() {
    repo = FakeAiRepository();
    container = ProviderContainer(
      overrides: [
        aiRepositoryProvider.overrideWithValue(repo),
        authProvider.overrideWith(FakeAuth.new),
      ],
    );
    addTearDown(container.dispose);
    chat = container.read(aiChatProvider.notifier);
  });

  Future<void> answer(String text) async {
    repo.stream
      ..add(<String, dynamic>{'type': 'textDelta', 'content': text})
      ..add(const <String, dynamic>{'type': 'done'});
    unawaited(repo.stream.close());
    await _settle();
  }

  group('troca de conversa', () {
    test(
      'conversa nova salva depois da troca não vira a conversa aberta',
      () async {
        repo.createGate = Completer<void>();
        unawaited(chat.sendMessage('primeira'));
        await _settle();
        await answer('resposta A');

        chat.newConversation();
        repo.createGate!.complete();
        await _settle();
        expect(conversations().activeId, isNull);

        unawaited(chat.sendMessage('segunda'));
        await _settle();
        await answer('resposta B');

        expect(repo.stored['nova-1']!.first.content, 'primeira');
        expect(repo.stored['nova-2']!.first.content, 'segunda');
      },
    );

    test('duas gravações seguidas de uma conversa nova criam uma só', () async {
      repo.createGate = Completer<void>();
      unawaited(chat.sendMessage('primeira'));
      await _settle();
      await answer('resposta');
      chat.rateMessage(state().messages.last.id, 'up');
      repo.createGate!.complete();
      await _settle();

      expect(repo.creates, 1);
      expect(repo.stored['nova-1']!.last.rating?.value, 'up');
    });

    test('a última conversa pedida vence, mesmo respondendo antes', () async {
      repo
        ..seed('A', const <AiDisplayMessage>[
          AiDisplayMessage(id: 'x', role: 'user', content: 'da A'),
        ])
        ..seed('B', const <AiDisplayMessage>[
          AiDisplayMessage(id: 'y', role: 'user', content: 'da B'),
        ]);
      repo.readGates['A'] = Completer<void>();
      final first = chat.openConversation('A');
      final second = chat.openConversation('B');
      repo.readGates['A']!.complete();
      await Future.wait(<Future<void>>[first, second]);

      expect(conversations().activeId, 'B');
      expect(state().messages.single.content, 'da B');
    });

    test(
      'falha ao abrir devolve o erro e mantém a resposta em curso',
      () async {
        unawaited(chat.sendMessage('pergunta'));
        await _settle();
        repo.readError = const NetworkException();

        expect(await chat.openConversation('A'), contains('conexão'));
        expect(state().isStreaming, isTrue);
        await answer('chegou');
        expect(state().messages.last.content, 'chegou');
      },
    );

    test('sair logo após o erro do provedor não perde a pergunta', () async {
      unawaited(chat.sendMessage('pergunta'));
      await _settle();
      // A central ainda mede a resposta antes de fechar a conexão.
      repo.stream.add(const <String, dynamic>{
        'type': 'error',
        'message': 'Chave inválida',
      });
      await _settle();
      chat.newConversation();
      await _settle();

      expect(repo.stored['nova-1']!.first.content, 'pergunta');
      expect(repo.stored['nova-1']!.last.error, 'Chave inválida');
    });
  });

  group('excluir', () {
    test('apagar a conversa durante a resposta não a recria', () async {
      repo.seed('A', const <AiDisplayMessage>[_question]);
      await chat.openConversation('A');
      unawaited(chat.sendMessage('mais uma'));
      await _settle();

      expect(await chat.deleteConversation('A'), isNull);
      await _settle();
      expect(repo.stored, isEmpty);
      expect(repo.creates, 0);
      expect(state().messages, isEmpty);
    });

    test('se a central recusar, a conversa continua na tela', () async {
      repo.seed('A', const <AiDisplayMessage>[_question]);
      await chat.openConversation('A');
      repo.deleteError = const NetworkException();

      expect(await chat.deleteConversation('A'), isNotNull);
      expect(conversations().activeId, 'A');
      expect(state().messages, hasLength(1));
    });
  });

  test(
    'sair e entrar com outro usuário não mostra a conversa anterior',
    () async {
      unawaited(chat.sendMessage('segredo'));
      await _settle();
      await answer('resposta');
      container.read(aiComposerDraftProvider).text = 'rascunho';

      (container.read(authProvider.notifier) as FakeAuth).switchTo(2);
      await _settle();

      expect(state().messages, isEmpty);
      expect(conversations().summaries, isEmpty);
      expect(conversations().activeId, isNull);
      expect(container.read(aiComposerDraftProvider).text, isEmpty);
    },
  );

  test('erro ao salvar aparece e some ao salvar de novo', () async {
    repo.writeError = const ApiException(
      message: 'Conversa grande demais',
      statusCode: 422,
    );
    unawaited(chat.sendMessage('pergunta'));
    await _settle();
    await answer('resposta');
    expect(conversations().saveError, 'Conversa grande demais');

    repo.writeError = null;
    await chat.retrySave();
    expect(conversations().saveError, isNull);
    expect(repo.stored, hasLength(1));
  });

  group('confirmação', () {
    test('o resultado chega à conversa que saiu da tela', () async {
      repo.seed('A', <AiDisplayMessage>[_question, _proposal()]);
      await chat.openConversation('A');
      final confirming = chat.confirmTool('a', 'call_0');
      chat.newConversation();
      repo.toolGate!.complete((
        result: <String, dynamic>{'ok': true},
        chart: null,
      ));
      await confirming;

      final tool = repo.stored['A']!.last.toolCalls.single;
      expect(tool.status, AiToolStatus.done);
      expect(tool.result, <String, dynamic>{'ok': true});
    });

    test('ação gravada como executando não gira para sempre', () async {
      repo.seed('A', <AiDisplayMessage>[
        _question,
        _proposal(status: AiToolStatus.running),
      ]);
      await chat.openConversation('A');
      final tool = state().messages.last.toolCalls.single;
      expect(tool.status, AiToolStatus.error);
      expect(tool.result?['error'], interruptedToolReason);
    });

    test(
      'decisão de outro usuário com o mesmo id não mexe no cartão',
      () async {
        repo.seed('A', <AiDisplayMessage>[_question, _proposal()]);
        await chat.openConversation('A');
        chat.applyApprovalDecision(const <String, dynamic>{
          'callId': 'call_0',
          'userId': 2,
          'decision': 'dismissed',
        });
        expect(
          state().messages.last.toolCalls.single.status,
          AiToolStatus.awaiting,
        );

        chat.applyApprovalDecision(const <String, dynamic>{
          'callId': 'call_0',
          'userId': 1,
          'decision': 'confirmed',
        });
        final tool = state().messages.last.toolCalls.single;
        expect(isDecidedElsewhere(tool), isTrue);
        expect(
          buildChatHistory(state().messages).messages.last['content'],
          contains('confirmada em outra tela'),
        );
      },
    );

    test(
      'cancelar sem a central devolve o cartão ao estado de espera',
      () async {
        repo
          ..seed('A', <AiDisplayMessage>[_question, _proposal()])
          ..dismissError = const NetworkException();
        await chat.openConversation('A');
        expect(await chat.cancelTool('a', 'call_0'), isNotNull);
        expect(
          state().messages.last.toolCalls.single.status,
          AiToolStatus.awaiting,
        );
      },
    );
  });

  group('pedidos pendentes (SSE)', () {
    Map<String, dynamic> pending(int user, String summary) => <String, dynamic>{
      'callId': 'call_0',
      'userId': user,
      'tool': 'docker_container_action',
      'summary': summary,
      'risk': 'high',
    };

    test('proposta nova com o mesmo id troca o resumo', () {
      final approvals = container.read(aiApprovalsProvider.notifier)
        ..applyPending(pending(1, 'Parar A'))
        ..applyPending(pending(1, 'Remover B'));
      expect(
        container.read(aiApprovalsProvider).pending.single.summary,
        'Remover B',
      );

      // O mesmo id, de outro usuário, é outro pedido.
      approvals
        ..applyPending(pending(2, 'De outra pessoa'))
        ..applyResolved(const <String, dynamic>{
          'callId': 'call_0',
          'userId': 2,
        });
      expect(container.read(aiApprovalsProvider).mine(1), hasLength(1));
    });

    test('confirmar fora do chat devolve a falha da ação', () async {
      final approvals = container.read(aiApprovalsProvider.notifier)
        ..applyPending(pending(1, 'Parar A'));
      final confirming = approvals.confirm('call_0');
      repo.toolGate!.completeError(
        const ApiException(message: 'Já decidida', statusCode: 409),
      );
      final outcome = await confirming;
      expect(outcome.error, 'Já decidida');
      expect(container.read(aiApprovalsProvider).pending, isEmpty);
      expect(container.read(aiApprovalsProvider).resolving, isEmpty);
    });
  });

  group('modo automático', () {
    test('falha ao desligar continua mostrando que está ativo', () async {
      repo.autoAccept = const AutoAcceptState(active: true);
      chat.newConversation(context: const AiChatContext(deviceId: 7));
      await _settle();
      expect(state().autoAccept?.active, isTrue);

      repo.autoAcceptError = const NetworkException();
      expect(await chat.disableAutoAccept(7), isNotNull);
      expect(state().autoAccept?.active, isTrue);

      repo.autoAcceptError = null;
      expect(await chat.disableAutoAccept(7), isNull);
      expect(state().autoAccept?.active, isFalse);
    });

    test('falha ao ligar devolve o motivo', () async {
      chat.newConversation(context: const AiChatContext(deviceId: 7));
      repo.autoAcceptError = const ApiException(
        message: 'Sem permissão',
        statusCode: 403,
      );
      expect(await chat.enableAutoAccept(7), 'Sem permissão');
    });
  });

  group('tentar de novo', () {
    test('repete a pergunta sem duplicá-la', () async {
      unawaited(chat.sendMessage('pergunta'));
      await _settle();
      repo.stream.add(const <String, dynamic>{
        'type': 'error',
        'message': 'Tempo esgotado',
      });
      unawaited(repo.stream.close());
      await _settle();

      unawaited(chat.retryAnswer(state().messages.last.id));
      await _settle();
      await answer('agora sim');
      expect(state().messages.map((m) => m.content), <String>[
        'pergunta',
        'agora sim',
      ]);
    });

    test('com ação já pedida, continua em vez de repetir', () async {
      repo.seed('A', <AiDisplayMessage>[
        _question,
        _proposal(status: AiToolStatus.done).copyWith(error: 'Caiu'),
      ]);
      await chat.openConversation('A');
      unawaited(chat.retryAnswer('a'));
      await _settle();
      expect(state().messages, hasLength(4));
      expect(state().messages[2].content, 'Continue de onde parou.');
    });

    test('parar marca a resposta e guarda a conversa', () async {
      unawaited(chat.sendMessage('pergunta'));
      await _settle();
      chat.stopStreaming();
      await _settle();
      expect(state().isStreaming, isFalse);
      expect(
        repo.stored['nova-1']!.last.notices.single.key,
        stoppedAnswerNotice.key,
      );
    });
  });

  test('o recurso e o filtro só acompanham a tela aberta', () async {
    const detail = AskedScreen(id: 'device-detail', label: 'Equipamento');
    const logs = AskedScreen(id: 'logs', label: 'Logs');
    container.read(aiScreenProvider.notifier)
      ..setRouteScreen(detail, entityId: 9)
      ..setDetail('aba Interfaces');
    unawaited(chat.sendMessage('como está?'));
    await _settle();
    expect(repo.asked.last['deviceId'], 9);
    expect((repo.asked.last['screen'] as Map)['detail'], 'aba Interfaces');
    await answer('ok');

    unawaited(chat.sendMessage('e isso?', chosenScreen: logs));
    await _settle();
    expect(repo.asked.last.containsKey('deviceId'), isFalse);
    expect((repo.asked.last['screen'] as Map)['detail'], isNull);
    await answer('ok');
  });
}
