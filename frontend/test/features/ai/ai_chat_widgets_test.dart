import 'package:fl_chart/fl_chart.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:go_router/go_router.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/auth/area_access.dart';
import 'package:netmonitor_app/core/auth/auth_state.dart';
import 'package:netmonitor_app/core/network/api_client.dart';
import 'package:netmonitor_app/features/ai/data/ai_repository.dart';
import 'package:netmonitor_app/features/ai/models/ai_models.dart';
import 'package:netmonitor_app/features/ai/providers/ai_providers.dart';
import 'package:netmonitor_app/features/ai/widgets/ai_approval_notice.dart';
import 'package:netmonitor_app/features/ai/widgets/ai_chat_drawer.dart';
import 'package:netmonitor_app/features/ai/widgets/ai_chat_thread.dart';
import 'package:netmonitor_app/features/ai/widgets/ai_tool_chart.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

import 'ai_test_fakes.dart';

late FakeAiRepository repo;
late ProviderContainer container;

void _setUpContainer({UserRole role = UserRole.admin}) {
  repo = FakeAiRepository();
  container = ProviderContainer(
    overrides: [
      aiRepositoryProvider.overrideWithValue(repo),
      authProvider.overrideWith(() => FakeAuth(role: role)),
    ],
  );
  addTearDown(container.dispose);
}

Future<void> _pump(
  WidgetTester tester,
  Widget child, {
  Size size = const Size(360, 720),
}) async {
  tester.view.physicalSize = size;
  tester.view.devicePixelRatio = 1;
  addTearDown(tester.view.reset);
  await tester.pumpWidget(
    UncontrolledProviderScope(
      container: container,
      child: MaterialApp(
        theme: AppTheme.light(),
        home: Scaffold(body: child),
      ),
    ),
  );
  await tester.pumpAndSettle();
}

List<AiDisplayMessage> _long(String tag) => <AiDisplayMessage>[
  for (var i = 0; i < 40; i++)
    AiDisplayMessage(
      id: '$tag-$i',
      role: i.isEven ? 'user' : 'assistant',
      content: '$tag mensagem $i\n\n${'linha\n\n' * (i % 7)}',
    ),
];

void main() {
  testWidgets('quem só vê lê o motivo e não consegue perguntar', (
    tester,
  ) async {
    _setUpContainer(role: UserRole.viewer);
    await _pump(tester, const AiChatThread());
    expect(find.textContaining('somente leitura'), findsOneWidget);
    expect(tester.widget<TextField>(find.byType(TextField)).enabled, isFalse);
    await tester.tap(find.text('Saúde geral da rede'));
    await tester.pump();
    expect(repo.asked, isEmpty);
  });

  testWidgets('IA desligada: aviso com o caminho para o administrador', (
    tester,
  ) async {
    _setUpContainer();
    repo.settings = const AiSettings();
    await container.read(aiSettingsProvider.notifier).load();
    await _pump(tester, const AiChatThread());
    expect(find.textContaining('desativado'), findsOneWidget);
    expect(find.text('Configurar'), findsOneWidget);
  });

  testWidgets('erro do provedor oferece repetir e configurar, sem estourar em 360 px', (
    tester,
  ) async {
    _setUpContainer();
    repo.seed('A', const <AiDisplayMessage>[
      AiDisplayMessage(id: 'u', role: 'user', content: 'Oi'),
      AiDisplayMessage(
        id: 'a',
        role: 'assistant',
        content:
            '| Equipamento | Endereço | Situação | Latência |\n|---|---|---|---|\n'
            '| roteador-da-assistencia-tecnica | 10.10.10.10 | fora do ar | 1234 ms |\n\n'
            '```\nip address add address=10.0.0.1/24 interface=bridge-lan-principal comment="endereço da rede"\n```',
        error: 'Chave recusada pelo provedor',
        rating: AiRating(
          value: 'down',
          reason:
              'Um motivo bem comprido, escrito à mão, que não cabe numa linha só do celular',
        ),
        usage: AiUsageInfo(
          promptTokens: 1200,
          completionTokens: 300,
          durationMs: 5200,
          model:
              'hf.co/alguem/modelo-com-um-nome-realmente-muito-comprido-instruct-GGUF:Q4_K_M',
        ),
      ),
    ]);
    await container.read(aiChatProvider.notifier).openConversation('A');
    await _pump(tester, const AiChatThread(compact: true));
    expect(tester.takeException(), isNull);
    expect(find.text('Configurar IA'), findsOneWidget);
    await tester.ensureVisible(find.text('Tentar de novo'));
    await tester.tap(find.text('Tentar de novo'));
    await tester.pump();
    expect((repo.asked.single['messages'] as List), hasLength(1));
    container.read(aiChatProvider.notifier).stopStreaming();
    await tester.pumpAndSettle();
  });

  testWidgets('conversa longa abre no fim, também depois de rolar para cima', (
    tester,
  ) async {
    _setUpContainer();
    repo
      ..seed('A', _long('A'))
      ..seed('B', _long('B'));
    final chat = container.read(aiChatProvider.notifier);
    await chat.openConversation('A');
    await _pump(tester, const AiChatThread());
    expect(find.textContaining('A mensagem 39'), findsOneWidget);

    await tester.drag(find.byType(ListView), const Offset(0, 900));
    await tester.pumpAndSettle();
    const jump = 'Ir para a mensagem mais recente';
    expect(find.byTooltip(jump), findsOneWidget);

    await chat.openConversation('B');
    await tester.pumpAndSettle();
    expect(find.textContaining('B mensagem 39'), findsOneWidget);
    expect(find.byTooltip(jump), findsNothing);
  });

  testWidgets(
    'subir um pouco durante a resposta não é desfeito a cada trecho',
    (tester) async {
      _setUpContainer();
      repo.seed('A', _long('A'));
      final chat = container.read(aiChatProvider.notifier);
      await chat.openConversation('A');
      await _pump(tester, const AiChatThread());
      chat.sendMessage('e agora?').ignore();
      await tester.pump();
      await tester.pump(const Duration(milliseconds: 50));

      final position = tester
          .state<ScrollableState>(find.byType(Scrollable).first)
          .position;
      final gesture = await tester.startGesture(
        tester.getCenter(find.byType(ListView)),
      );
      await gesture.moveBy(const Offset(0, 25));
      await gesture.moveBy(const Offset(0, 25));
      await tester.pump();
      final before = position.pixels;
      expect(before, lessThan(position.maxScrollExtent));
      repo.stream.add(const <String, dynamic>{
        'type': 'textDelta',
        'content': 'mais texto\n\nmais texto',
      });
      await tester.pump();
      await tester.pump();
      expect(position.pixels, before);
      await gesture.up();
      chat.stopStreaming();
      await tester.pumpAndSettle();
    },
  );

  testWidgets(
    'fechar o painel guarda o rascunho e não traz de volta o antigo',
    (tester) async {
      _setUpContainer();
      repo.seed('A', const <AiDisplayMessage>[
        AiDisplayMessage(id: 'u', role: 'user', content: 'pergunta antiga'),
        AiDisplayMessage(id: 'a', role: 'assistant', content: 'resposta'),
      ]);
      final chat = container.read(aiChatProvider.notifier);
      await chat.openConversation('A');
      await _pump(tester, const AiChatThread());
      String typed() =>
          tester.widget<TextField>(find.byType(TextField)).controller!.text;

      await tester.tap(find.byTooltip('Desfazer até esta pergunta'));
      await tester.pumpAndSettle();
      expect(typed(), 'pergunta antiga');

      await tester.enterText(find.byType(TextField), 'texto novo');
      await _pump(tester, const SizedBox.shrink());
      await _pump(tester, const AiChatThread());
      expect(typed(), 'texto novo');
    },
  );

  testWidgets('editar a pergunta ambígua envia o texto editado', (
    tester,
  ) async {
    _setUpContainer();
    repo.seed('A', const <AiDisplayMessage>[
      AiDisplayMessage(
        id: 'u',
        role: 'user',
        content: 'ver alertas',
        screen: AskedScreen(id: 'alerts', label: 'Alertas'),
      ),
      AiDisplayMessage(id: 'a', role: 'assistant', content: 'ok'),
    ]);
    final chat = container.read(aiChatProvider.notifier);
    await chat.openConversation('A');
    container
        .read(aiScreenProvider.notifier)
        .setRouteScreen(const AskedScreen(id: 'logs', label: 'Logs'));
    await _pump(tester, const AiChatThread());
    await tester.enterText(find.byType(TextField), 'isso é grave?');
    await tester.tap(find.byTooltip('Enviar pergunta'));
    await tester.pump();
    expect(find.text('Sobre qual tela é a pergunta?'), findsOneWidget);

    await tester.enterText(find.byType(TextField), 'os logs são graves?');
    await tester.pump();
    expect(find.text('Sobre qual tela é a pergunta?'), findsNothing);
    await tester.tap(find.byTooltip('Enviar pergunta'));
    await tester.pump();
    expect(
      (repo.asked.single['messages'] as List).last['content'],
      'os logs são graves?',
    );
    chat.stopStreaming();
    await tester.pumpAndSettle();
  });

  testWidgets('o motivo da falha de uma ação e de salvar ficam à vista', (
    tester,
  ) async {
    _setUpContainer();
    repo.seed('A', const <AiDisplayMessage>[
      AiDisplayMessage(id: 'u', role: 'user', content: 'reinicie'),
      AiDisplayMessage(
        id: 'a',
        role: 'assistant',
        content: '',
        toolCalls: <AiToolCallState>[
          AiToolCallState(
            id: 'c',
            name: 'docker_container_action',
            summary: 'Reiniciar o container web',
            status: AiToolStatus.error,
            result: <String, dynamic>{'error': 'O agente está offline'},
          ),
        ],
      ),
    ]);
    final chat = container.read(aiChatProvider.notifier);
    await chat.openConversation('A');
    repo.writeError = const ApiException(
      message: 'Sem espaço',
      statusCode: 500,
    );
    await chat.retrySave();
    await _pump(tester, const AiChatThread());
    expect(find.text('O agente está offline'), findsOneWidget);
    expect(find.textContaining('não foi salva: Sem espaço'), findsOneWidget);
  });

  testWidgets('o painel pede confirmação antes de excluir e mostra a falha', (
    tester,
  ) async {
    _setUpContainer();
    repo.seed('A', const <AiDisplayMessage>[
      AiDisplayMessage(id: 'u', role: 'user', content: 'Oi'),
    ]);
    await _pump(tester, const AiChatDrawer());
    await tester.tap(find.byTooltip('Histórico'));
    await tester.pumpAndSettle();
    await tester.tap(find.byTooltip('Excluir'));
    await tester.pumpAndSettle();
    expect(find.text('Excluir conversa?'), findsOneWidget);
    expect(repo.stored, isNotEmpty);
    repo.deleteError = const ApiException(message: 'Recusado', statusCode: 500);
    await tester.tap(find.text('Excluir'));
    await tester.pumpAndSettle();
    expect(find.text('Recusado'), findsOneWidget);
    expect(repo.stored, isNotEmpty);
  });

  testWidgets('histórico que não carrega não parece vazio', (tester) async {
    _setUpContainer();
    repo.listError = const NetworkException();
    await _pump(tester, const AiChatDrawer());
    await tester.tap(find.byTooltip('Histórico'));
    await tester.pumpAndSettle();
    expect(find.text('Tentar novamente'), findsOneWidget);
    expect(find.text('Sem conversas salvas'), findsNothing);
  });

  testWidgets(
    'aviso em outra tela alerta sobre o equipamento e conta a falha',
    (tester) async {
      _setUpContainer();
      container
          .read(aiApprovalsProvider.notifier)
          .applyPending(<String, dynamic>{
            'callId': 'c1',
            'userId': 1,
            'tool': 'device_ssh_exec',
            'summary': 'ALTERA O EQUIPAMENTO: ${'/ip address add\n' * 60}',
            'risk': 'high',
          });
      await _pump(
        tester,
        const Stack(children: <Widget>[AiApprovalNoticeOverlay()]),
        size: const Size(360, 640),
      );
      expect(tester.takeException(), isNull);
      expect(find.textContaining('A IA pode errar'), findsOneWidget);
      await tester.tap(find.text('Confirmar'));
      await tester.pump();
      repo.toolGate!.complete((
        result: <String, dynamic>{'error': 'SSH recusado'},
        chart: null,
      ));
      await tester.pumpAndSettle();
      expect(find.text('A ação da IA falhou: SSH recusado'), findsOneWidget);
    },
  );

  testWidgets('o chat sabe em que tela a pessoa está', (tester) async {
    _setUpContainer();
    final router = GoRouter(
      initialLocation: '/logs',
      routes: <RouteBase>[
        ShellRoute(
          builder: (_, _, child) => Stack(
            children: <Widget>[child, const AiAndAppsShellBootstrapOverlay()],
          ),
          routes: <RouteBase>[
            for (final path in <String>['/logs', '/devices/:id', '/ai-chat'])
              GoRoute(path: path, builder: (_, _) => const SizedBox.shrink()),
          ],
        ),
      ],
    );
    addTearDown(router.dispose);
    await tester.pumpWidget(
      UncontrolledProviderScope(
        container: container,
        child: MaterialApp.router(routerConfig: router),
      ),
    );
    await tester.pumpAndSettle();
    AiScreenState screen() => container.read(aiScreenProvider);
    expect(screen().activeScreen?.id, 'logs');

    router.go('/devices/12');
    await tester.pumpAndSettle();
    expect(screen().activeScreen?.id, 'device-detail');
    expect(screen().entityId, 12);

    router.go('/ai-chat');
    await tester.pumpAndSettle();
    expect(screen().activeScreen, isNull);
  });

  testWidgets('as barras mostram todas as séries e cabem em 360 px', (
    tester,
  ) async {
    _setUpContainer();
    AiChartSeries series(String id) => AiChartSeries(
      id: id,
      label: id,
      points: <AiChartPoint>[
        for (var i = 0; i < 48; i++)
          AiChartPoint(
            time: '2026-12-20T${(i ~/ 2).toString().padLeft(2, '0')}:00:00Z',
            value: 1e6 * i,
          ),
      ],
    );
    await _pump(
      tester,
      AiToolChart(
        chart: AiChart(
          title: 'Tráfego',
          unit: 'bandwidth',
          series: <AiChartSeries>[series('inBps'), series('outBps')],
        ),
      ),
    );
    await tester.tap(find.byTooltip('Ver como barras'));
    await tester.pumpAndSettle();
    expect(tester.takeException(), isNull);
    final chart = tester.widget<BarChart>(find.byType(BarChart));
    final rods = chart.data.barGroups.first.barRods;
    expect(rods, hasLength(2));
    final total = chart.data.barGroups.length * 2 * rods.first.width;
    expect(total, lessThan(tester.getSize(find.byType(BarChart)).width));
  });
}
