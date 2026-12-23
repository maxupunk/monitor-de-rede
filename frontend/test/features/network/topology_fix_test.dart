import 'dart:async';

import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:go_router/go_router.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/auth/auth_state.dart';
import 'package:netmonitor_app/core/network/sse_client.dart';
import 'package:netmonitor_app/core/realtime/sse_service.dart';
import 'package:netmonitor_app/features/network/models/link_test_models.dart';
import 'package:netmonitor_app/features/network/models/topology_models.dart';
import 'package:netmonitor_app/features/network/pages/topology_page.dart';
import 'package:netmonitor_app/features/network/providers/topology_provider.dart';
import 'package:netmonitor_app/features/network/topology/canvas/topology_canvas.dart';
import 'package:netmonitor_app/features/network/topology/engine/topology_engine.dart';
import 'package:netmonitor_app/features/network/topology/widgets/topology_widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';
import 'package:shared_preferences/shared_preferences.dart';

import 'support/fake_api.dart';

Map<String, dynamic> _node(int id, {String status = 'online'}) =>
    <String, dynamic>{
      'id': id,
      'name': 'Equip-$id',
      'type': 'switch',
      'status': status,
      'ipAddress': '10.0.0.$id',
    };

Map<String, dynamic> _edge({
  String status = 'up',
  Map<String, dynamic> extra = const <String, dynamic>{},
}) => <String, dynamic>{
  'id': 7,
  'sourceDeviceId': 1,
  'targetDeviceId': 2,
  'sourceInterfaceId': 11,
  'sourceInterfaceName': 'ether1',
  'sourceInterfaceStatus': 'up',
  'linkType': 'ethernet',
  'discoveryMethod': 'lldp',
  'status': status,
  'speedBps': 1000000000,
  'inBps': 5000000,
  'outBps': 3000000,
  ...extra,
};

Map<String, dynamic> _graph({
  List<Map<String, dynamic>>? nodes,
  List<Map<String, dynamic>>? edges,
}) => <String, dynamic>{
  'nodes': nodes ?? <Map<String, dynamic>>[_node(1), _node(2)],
  'edges': edges ?? <Map<String, dynamic>>[_edge()],
};

const Map<String, dynamic> _layout = <String, dynamic>{
  'nodes': <Map<String, dynamic>>[
    <String, dynamic>{'deviceId': 1, 'x': 100, 'y': 100},
    <String, dynamic>{'deviceId': 2, 'x': 500, 'y': 300},
  ],
};

FakeApi _api([
  Map<String, FakeHandler> extra = const <String, FakeHandler>{},
]) => FakeApi(<String, FakeHandler>{
  'GET /topology': (_) => _graph(),
  'GET /topology/layout': (_) => _layout,
  'PATCH /topology/layout': (_) => <String, dynamic>{'success': true},
  'GET /plugins/topology-actions': (_) => <String, dynamic>{},
  'GET /sites': (_) => <String, dynamic>{
    'data': <Map<String, dynamic>>[
      <String, dynamic>{'id': 3, 'name': 'Filial'},
    ],
    'meta': <String, dynamic>{'total': 1},
  },
  ...extra,
});

Future<void> _menu(WidgetTester tester, String item) async {
  await tester.tap(find.byTooltip('Mais ações da topologia'));
  await _pump(tester);
  await tester.tap(find.text(item));
  await _pump(tester);
}

/// O fluxo de tráfego anima sem parar: `pumpAndSettle` nunca terminaria.
Future<void> _pump(WidgetTester tester) async {
  for (var i = 0; i < 10; i++) {
    await tester.pump(const Duration(milliseconds: 100));
  }
}

Future<ProviderContainer> _open(
  WidgetTester tester,
  FakeApi api, {
  Size size = const Size(1280, 900),
}) async {
  final c = await pumpWithApi(
    tester,
    api,
    const TopologyPage(),
    size: size,
    settle: false,
  );
  await _pump(tester);
  return c;
}

void _dragCommit(WidgetTester tester, int id, Offset to) => tester
    .widget<TopologyCanvasView>(find.byType(TopologyCanvasView))
    .onNodeDragEnd!(id, to);

class _ManualSse extends SseService {
  @override
  RealtimeState build() =>
      const RealtimeState(connectionState: SseConnectionState.connected);

  void to(SseConnectionState next) =>
      state = state.copyWith(connectionState: next);
}

void main() {
  setUp(() => SharedPreferences.setMockInitialValues(<String, Object>{}));

  group('provider', () {
    test('resposta atrasada do site anterior não vence a nova', () async {
      final slow = Completer<Object?>();
      final api = _api(<String, FakeHandler>{
        'GET /topology': (call) => call.query['siteId'] == '1'
            ? slow.future
            : _graph(
                nodes: <Map<String, dynamic>>[_node(9)],
                edges: const <Map<String, dynamic>>[],
              ),
      });
      final c = containerWithApi(api);
      final n = c.read(topologyProvider.notifier);
      final first = n.fetchTopology(siteId: 1, updateSiteFilter: true);
      await n.fetchTopology(siteId: 2, updateSiteFilter: true);
      slow.complete(_graph());
      await first;
      expect(c.read(topologyProvider).siteId, 2);
      expect(c.read(topologyProvider).nodes.single.id, 9);
    });

    test(
      'falha ao ler o layout guarda as posições e recusa salvar tudo',
      () async {
        var fail = false;
        final api = _api(<String, FakeHandler>{
          'GET /topology/layout': (_) => fail
              ? const FakeFailure(500, <String, dynamic>{'message': 'falhou'})
              : _layout,
        });
        final c = containerWithApi(api);
        final n = c.read(topologyProvider.notifier);
        await n.fetchTopology();
        fail = true;
        await n.fetchTopology();
        final pos = c.read(topologyProvider).positions[2]!;
        expect((pos.x, pos.y), (500, 300));
        expect(c.read(topologyProvider).layoutError, isNotNull);

        expect(await n.saveLayout(), isFalse);
        expect(api.callsTo('PATCH /topology/layout'), isEmpty);
        expect(c.read(topologyProvider).actionError, isNotNull);
        // O que a pessoa moveu continua podendo ser salvo.
        expect(await n.saveLayout(onlyNodeIds: <int>[1]), isTrue);
      },
    );

    test('falha no caminho alternativo de salvar não prende o botão', () async {
      final api = _api(<String, FakeHandler>{
        'PATCH /topology/layout': (_) =>
            const FakeFailure(404, <String, dynamic>{'message': 'não há'}),
        'PUT /topology/layout': (_) =>
            const FakeFailure(500, <String, dynamic>{'message': 'quebrou'}),
      });
      final c = containerWithApi(api);
      final n = c.read(topologyProvider.notifier);
      await n.fetchTopology();
      expect(await n.saveLayout(), isFalse);
      expect(c.read(topologyProvider).savingLayout, isFalse);
      expect(c.read(topologyProvider).actionError, isNotNull);
    });

    test('nó movido durante o salvamento continua pendente', () async {
      final gate = Completer<Object?>();
      final api = _api(<String, FakeHandler>{
        'PATCH /topology/layout': (_) => gate.future,
      });
      final c = containerWithApi(api);
      final n = c.read(topologyProvider.notifier);
      await n.fetchTopology();
      n.moveNode(1, const TopologyPosition(10, 10));
      final saving = n.saveLayout(onlyNodeIds: <int>[1]);
      await Future<void>.delayed(Duration.zero);
      n.moveNode(1, const TopologyPosition(77, 88));
      gate.complete(<String, dynamic>{'success': true});
      await saving;
      await n.fetchTopology(showLoading: false, preserveUnsavedPositions: true);
      final pos = c.read(topologyProvider).positions[1]!;
      expect((pos.x, pos.y), (77, 88));
    });

    test(
      'o aviso do próprio salvamento não vira "outra pessoa mudou"',
      () async {
        final c = containerWithApi(_api());
        final n = c.read(topologyProvider.notifier);
        await n.fetchTopology();
        await n.saveLayout();
        n.applyLayoutUpdated(<String, dynamic>{'siteId': null});
        expect(c.read(topologyProvider).remoteLayoutRevision, 0);
        // O segundo aviso já é de outra pessoa.
        n.applyLayoutUpdated(<String, dynamic>{'siteId': null});
        expect(c.read(topologyProvider).remoteLayoutRevision, 1);
      },
    );

    test('equipamento fora do ar derruba o enlace e apaga o tráfego', () async {
      final c = containerWithApi(_api());
      final n = c.read(topologyProvider.notifier);
      await n.fetchTopology();
      n.applyRealtimeStatus(<String, dynamic>{'id': 2, 'status': 'offline'});
      var edge = c.read(topologyProvider).edges.single;
      expect(edge.status, 'down');
      expect(edge.hasLiveTraffic, isFalse);
      expect(edge.utilization, isNull);

      // Leitura da outra ponta não reergue o enlace: o destino continua fora.
      n.applyRealtimeTraffic(<String, dynamic>{
        'deviceId': 1,
        'interfaces': <Map<String, dynamic>>[
          <String, dynamic>{
            'id': 11,
            'operStatus': 'up',
            'inBps': 0,
            'outBps': 0,
          },
        ],
      });
      expect(c.read(topologyProvider).edges.single.status, 'down');

      n.applyRealtimeStatus(<String, dynamic>{'id': 2, 'status': 'online'});
      edge = c.read(topologyProvider).edges.single;
      expect(edge.status, 'up');
    });

    test('caminho fechado não volta quando a resposta chega', () async {
      final gate = Completer<Object?>();
      final c = containerWithApi(
        _api(<String, FakeHandler>{'GET /topology/path': (_) => gate.future}),
      );
      final n = c.read(topologyProvider.notifier);
      final pending = n.fetchPath(1, 2);
      await Future<void>.delayed(Duration.zero);
      n.clearHighlightedPath();
      gate.complete(<String, dynamic>{
        'deviceIds': <int>[1, 2],
        'edgeIds': <int>[7],
      });
      await pending;
      expect(c.read(topologyProvider).highlightedPath, isNull);
    });
  });

  test('teste concluído e parcial têm cor e nome certos no mapa', () {
    TopologyLinkTestEdgeOverlay overlay(String status) =>
        buildTopologyLinkTestOverlays(
          edges: <TopologyEdgeModel>[TopologyEdgeModel.fromJson(_edge())],
          tests: <LinkTestModel>[
            LinkTestModel.tryFromJson(<String, dynamic>{
              'id': 1,
              'kind': 'link',
              'linkId': 7,
              'status': status,
              'origin': 'manual',
              'spec': <String, dynamic>{},
              'legs': <Map<String, dynamic>>[],
              'createdAt': '2026-01-01T00:00:00Z',
            })!,
          ],
        )[7]!;
    expect(overlay('succeeded').tone, SemanticTone.success);
    expect(overlay('succeeded').label, 'Concluído');
    expect(overlay('partial').tone, SemanticTone.warning);
    expect(overlay('failed').label, 'Falhou');
  });

  group('página', () {
    testWidgets('salvar pelo menu sem ter movido nada avisa que salvou', (
      tester,
    ) async {
      final api = _api();
      await _open(tester, api);
      await _menu(tester, 'Salvar layout');
      expect(tester.takeException(), isNull);
      expect(find.text('Posições da topologia salvas.'), findsOneWidget);
    });

    testWidgets('nó movido durante o salvamento segue como não salvo', (
      tester,
    ) async {
      final gate = Completer<Object?>();
      await _open(
        tester,
        _api(<String, FakeHandler>{
          'PATCH /topology/layout': (_) => gate.future,
        }),
      );
      tester.widget<TopologyHud>(find.byType(TopologyHud)).onToggleEditLayout();
      await _pump(tester);
      _dragCommit(tester, 1, const Offset(10, 10));
      await _pump(tester);
      await tester.tap(find.text('Salvar'));
      await tester.pump();
      _dragCommit(tester, 2, const Offset(900, 900));
      await tester.pump();
      gate.complete(<String, dynamic>{'success': true});
      await _pump(tester);
      final canvas = tester.widget<TopologyCanvasView>(
        find.byType(TopologyCanvasView),
      );
      expect(canvas.positions[2], const Offset(900, 900));
      expect(find.text('Salvar'), findsOneWidget);
    });

    testWidgets('trocar o desenho e mover um nó salva o desenho todo', (
      tester,
    ) async {
      final api = _api();
      await _open(tester, api);
      tester
          .widget<TopologyHud>(find.byType(TopologyHud))
          .onLayoutChanged(TopologyLayoutKind.values.last);
      tester.widget<TopologyHud>(find.byType(TopologyHud)).onToggleEditLayout();
      await _pump(tester);
      _dragCommit(tester, 1, const Offset(10, 10));
      await _pump(tester);
      await tester.tap(find.text('Salvar'));
      await _pump(tester);
      final sent =
          api.callsTo('PATCH /topology/layout').single.json['nodes'] as List;
      expect(sent, hasLength(2));
    });

    testWidgets('site sem equipamentos oferece ver todos os sites', (
      tester,
    ) async {
      SharedPreferences.setMockInitialValues(<String, Object>{
        'netmonitor.topology.prefs.v3': '{"siteId":3}',
      });
      final api = _api(<String, FakeHandler>{
        'GET /topology': (call) => call.query.containsKey('siteId')
            ? _graph(
                nodes: const <Map<String, dynamic>>[],
                edges: const <Map<String, dynamic>>[],
              )
            : _graph(),
      });
      await _open(tester, api, size: const Size(360, 800));
      expect(find.text('Nenhum equipamento neste site'), findsOneWidget);
      await tester.tap(find.text('Ver todos os sites'));
      await _pump(tester);
      expect(find.byType(TopologyCanvasView), findsOneWidget);
    });

    testWidgets('mapa vazio leva à descoberta', (tester) async {
      await _open(
        tester,
        _api(<String, FakeHandler>{
          'GET /topology': (_) => _graph(
            nodes: const <Map<String, dynamic>>[],
            edges: const <Map<String, dynamic>>[],
          ),
        }),
        size: const Size(360, 800),
      );
      expect(find.text('Descobrir na rede'), findsOneWidget);
      expect(tester.takeException(), isNull);
    });

    testWidgets('filtro que esconde tudo explica e oferece limpar', (
      tester,
    ) async {
      SharedPreferences.setMockInitialValues(<String, Object>{
        'netmonitor.topology.prefs.v3': '{"hideIsolated":true}',
      });
      await _open(
        tester,
        _api(<String, FakeHandler>{
          'GET /topology': (_) => _graph(edges: const <Map<String, dynamic>>[]),
        }),
      );
      expect(find.text('Nenhum equipamento com estes filtros'), findsOneWidget);
      await tester.tap(find.text('Limpar filtros'));
      await _pump(tester);
      expect(find.byType(TopologyCanvasView), findsOneWidget);
    });

    testWidgets('falha ao atualizar com o mapa aberto fica visível', (
      tester,
    ) async {
      var fail = false;
      await _open(
        tester,
        _api(<String, FakeHandler>{
          'GET /topology': (_) => fail
              ? const FakeFailure(500, <String, dynamic>{
                  'message': 'Banco fora do ar',
                })
              : _graph(),
        }),
        size: const Size(360, 800),
      );
      fail = true;
      await _menu(tester, 'Atualizar');
      expect(
        find.textContaining('mapa pode estar desatualizado'),
        findsOneWidget,
      );
      fail = false;
      await tester.tap(find.text('Tentar novamente'));
      await _pump(tester);
      expect(
        find.textContaining('mapa pode estar desatualizado'),
        findsNothing,
      );
      expect(tester.takeException(), isNull);
    });

    testWidgets('falha do layout salvo fica visível no mapa', (tester) async {
      await _open(
        tester,
        _api(<String, FakeHandler>{
          'GET /topology/layout': (_) =>
              const FakeFailure(500, <String, dynamic>{'message': 'x'}),
        }),
      );
      expect(find.textContaining('posições salvas'), findsOneWidget);
    });

    testWidgets('recalcular conta quantos enlaces e avisa que terminou', (
      tester,
    ) async {
      await _open(
        tester,
        _api(<String, FakeHandler>{
          'POST /topology/recalculate': (_) => <String, dynamic>{
            'message': 'ok',
            'inferredCount': 3,
          },
        }),
      );
      await _menu(tester, 'Recalcular LLDP/CDP/ARP');
      expect(find.textContaining('Topologia recalculada'), findsOneWidget);
    });

    testWidgets('trocar de site fecha o caminho do site anterior', (
      tester,
    ) async {
      final api = _api(<String, FakeHandler>{
        'GET /topology/path': (_) => <String, dynamic>{
          'deviceIds': <int>[1, 2],
          'edgeIds': <int>[7],
        },
      });
      final c = await _open(tester, api);
      unawaited(c.read(topologyProvider.notifier).fetchPath(1, 2));
      await _pump(tester);
      expect(find.textContaining('Caminho:'), findsOneWidget);
      tester.widget<TopologyHud>(find.byType(TopologyHud)).onSiteChanged(3);
      await _pump(tester);
      expect(find.textContaining('Caminho:'), findsNothing);
    });
  });

  group('sair sem salvar', () {
    Future<GoRouter> openRouted(WidgetTester tester, FakeApi api) async {
      final router = GoRouter(
        initialLocation: '/topology',
        routes: <RouteBase>[
          GoRoute(
            path: '/topology',
            builder: (_, _) => const Scaffold(body: TopologyPage()),
          ),
          GoRoute(
            path: '/devices',
            builder: (_, _) => const Scaffold(body: Text('Lista')),
          ),
        ],
      );
      addTearDown(router.dispose);
      tester.view.physicalSize = const Size(1280, 900);
      tester.view.devicePixelRatio = 1;
      addTearDown(tester.view.reset);
      await tester.pumpWidget(
        ProviderScope(
          overrides: [
            api.apiOverride,
            authProvider.overrideWith(FakeAuthNotifier.new),
          ],
          child: MaterialApp.router(
            theme: AppTheme.light(),
            routerConfig: router,
          ),
        ),
      );
      await _pump(tester);
      return router;
    }

    Future<void> move(WidgetTester tester) async {
      tester.widget<TopologyHud>(find.byType(TopologyHud)).onToggleEditLayout();
      await _pump(tester);
      _dragCommit(tester, 1, const Offset(10, 10));
      await _pump(tester);
    }

    TopologyCanvasView canvas(WidgetTester tester) =>
        tester.widget<TopologyCanvasView>(find.byType(TopologyCanvasView));

    testWidgets('avisa, e a volta traz o que foi movido para salvar', (
      tester,
    ) async {
      final api = _api();
      final router = await openRouted(tester, api);
      await move(tester);
      router.go('/devices');
      await _pump(tester);
      expect(find.text('Lista'), findsOneWidget);
      expect(find.textContaining('ainda não foram salvas'), findsOneWidget);
      await tester.tap(find.text('Voltar ao mapa'));
      await _pump(tester);
      expect(canvas(tester).positions[1], const Offset(10, 10));
      await tester.tap(find.text('Salvar'));
      await _pump(tester);
      final sent =
          api.callsTo('PATCH /topology/layout').single.json['nodes'] as List;
      expect(sent.single, <String, dynamic>{
        'deviceId': 1,
        'x': 10.0,
        'y': 10.0,
      });
    });

    testWidgets('sem nada movido, sai calado', (tester) async {
      final router = await openRouted(tester, _api());
      router.go('/devices');
      await _pump(tester);
      expect(find.byType(SnackBar), findsNothing);
    });

    testWidgets('equipamento excluído no intervalo sai do rascunho', (
      tester,
    ) async {
      var nodes = <Map<String, dynamic>>[_node(1), _node(2)];
      final router = await openRouted(
        tester,
        _api(<String, FakeHandler>{
          'GET /topology': (_) => _graph(nodes: nodes, edges: const []),
        }),
      );
      await move(tester);
      router.go('/devices');
      await _pump(tester);
      nodes = <Map<String, dynamic>>[_node(2)];
      router.go('/topology');
      await _pump(tester);
      expect(find.text('Salvar'), findsNothing);
      expect(tester.takeException(), isNull);
    });

    testWidgets('trocar de site e voltar mantém o que foi movido', (
      tester,
    ) async {
      await _open(tester, _api());
      await move(tester);
      TopologyHud hud() => tester.widget<TopologyHud>(find.byType(TopologyHud));
      hud().onSiteChanged(3);
      await _pump(tester);
      expect(find.text('Salvar'), findsNothing);
      expect(find.textContaining('ficou guardado'), findsOneWidget);
      hud().onSiteChanged(null);
      await _pump(tester);
      expect(canvas(tester).positions[1], const Offset(10, 10));
      expect(find.text('Salvar'), findsOneWidget);
    });

    testWidgets('atualizar e trocar o desenho perguntam antes', (tester) async {
      final api = _api();
      await _open(tester, api);
      await move(tester);
      await _menu(tester, 'Atualizar');
      expect(find.text('Descartar o que foi movido?'), findsOneWidget);
      await tester.tap(find.text('Manter'));
      await _pump(tester);
      expect(canvas(tester).positions[1], const Offset(10, 10));
      expect(api.callsTo('GET /topology'), hasLength(1));

      tester
          .widget<TopologyHud>(find.byType(TopologyHud))
          .onLayoutChanged(TopologyLayoutKind.values.last);
      await _pump(tester);
      await tester.tap(find.widgetWithText(FilledButton, 'Descartar'));
      await _pump(tester);
      expect(canvas(tester).positions[1], isNot(const Offset(10, 10)));
      expect(find.text('Salvar'), findsNothing);
    });
  });

  test('arrastar com filtro não desloca os nós escondidos', () {
    final nodes = <TopologyNodeModel>[
      for (final id in const <int>[1, 2, 3])
        TopologyNodeModel.fromJson(_node(id)),
    ];
    final output = resolveTopologyLayoutState(
      visibleNodes: nodes,
      visibleEdges: const <TopologyEdgeModel>[],
      layoutMode: TopologyLayoutKind.values.first,
      providerPositions: const <int, TopologyPosition>{
        1: TopologyPosition(100, 100),
        2: TopologyPosition(500, 300),
        3: TopologyPosition(900, 700),
      },
      layoutOverridePositions: const <int, Offset>{1: Offset(10, 10)},
    );
    expect(output.positions[1], const Offset(10, 10));
    expect(output.positions[2], const Offset(500, 300));
    expect(output.positions[3], const Offset(900, 700));
  });

  testWidgets('ao reconectar o mapa busca o que mudou durante a queda', (
    tester,
  ) async {
    late _ManualSse sse;
    final api = _api();
    final c = await pumpWithApi(
      tester,
      api,
      const TopologyPage(),
      settle: false,
      overrides: [sseServiceProvider.overrideWith(() => sse = _ManualSse())],
    );
    c.read(sseServiceProvider);
    await _pump(tester);
    sse.to(SseConnectionState.reconnecting);
    await _pump(tester);
    expect(api.callsTo('GET /topology'), hasLength(1));
    sse.to(SseConnectionState.connected);
    await _pump(tester);
    expect(api.callsTo('GET /topology'), hasLength(2));
  });

  group('formulários', () {
    Future<void> openMenuSheet(WidgetTester tester, FakeApi api, String item) =>
        _open(
          tester,
          api,
          size: const Size(360, 900),
        ).then((_) => _menu(tester, item));

    testWidgets('switch: nome e portas inválidos são apontados', (
      tester,
    ) async {
      final api = _api();
      await openMenuSheet(tester, api, 'Switch não gerenciado');
      await tester.enterText(find.widgetWithText(TextField, '8'), '200');
      await tester.tap(find.text('Adicionar switch'));
      await _pump(tester);
      expect(find.text('Informe o nome do switch.'), findsOneWidget);
      expect(find.text('Use de 1 a 128 portas.'), findsOneWidget);
      expect(api.callsTo('POST /topology/unmanaged-switch'), isEmpty);
    });

    testWidgets('switch: a recusa do servidor aparece no formulário', (
      tester,
    ) async {
      final api = _api(<String, FakeHandler>{
        'POST /topology/unmanaged-switch': (_) => const FakeFailure(
          422,
          <String, dynamic>{'message': 'O site informado não existe'},
        ),
      });
      await openMenuSheet(tester, api, 'Switch não gerenciado');
      await tester.enterText(find.byType(TextField).first, 'SW-1');
      await tester.tap(find.text('Adicionar switch'));
      await _pump(tester);
      expect(
        find.textContaining('O site informado não existe'),
        findsOneWidget,
      );
    });

    testWidgets('enlace: a recusa do servidor aparece no formulário', (
      tester,
    ) async {
      final api = _api(<String, FakeHandler>{
        'POST /topology/links': (_) => const FakeFailure(422, <String, dynamic>{
          'message': 'A interface escolhida não pertence ao dispositivo',
        }),
      });
      await openMenuSheet(tester, api, 'Novo link');
      await tester.ensureVisible(find.text('Criar enlace'));
      await _pump(tester);
      await tester.tap(find.text('Criar enlace'));
      await _pump(tester);
      expect(
        find.textContaining('A interface escolhida não pertence'),
        findsOneWidget,
      );
    });

    testWidgets('enlace: falha ao listar portas não some em silêncio', (
      tester,
    ) async {
      await openMenuSheet(tester, _api(), 'Novo link');
      await _pump(tester);
      expect(
        find.textContaining('Não foi possível listar as portas'),
        findsWidgets,
      );
    });
  });

  group('inspetor', () {
    Widget body(Map<String, dynamic> extra) => TopologyEdgeInspectorBody(
      edge: TopologyEdgeModel.fromJson(_edge(extra: extra)),
      allNodes: const <TopologyNodeModel>[],
      canWrite: true,
      onFocusNode: (_) {},
      onStartLinkTest: () {},
      onConfirmLink: () {},
      onEditLink: () {},
      onDeleteLink: () {},
    );

    testWidgets('sentido sem leitura não vira zero', (tester) async {
      await pumpWithApi(
        tester,
        _api(),
        body(<String, dynamic>{'outBps': null}),
        scroll: true,
      );
      expect(find.text('Sem leitura'), findsOneWidget);
    });

    testWidgets('painel do celular acompanha o equipamento que caiu', (
      tester,
    ) async {
      final c = await _open(tester, _api(), size: const Size(400, 900));
      tester
          .widget<TopologyCanvasView>(find.byType(TopologyCanvasView))
          .onTapEdge!(c.read(topologyProvider).edges.single);
      await _pump(tester);
      c.read(topologyProvider.notifier).applyRealtimeStatus(<String, dynamic>{
        'id': 2,
        'status': 'offline',
      });
      await _pump(tester);
      expect(find.text(TopologyEdgeStatus.down.label), findsOneWidget);
      expect(find.textContaining(TopologyEdgeStatus.up.label), findsNothing);
    });
  });
}
