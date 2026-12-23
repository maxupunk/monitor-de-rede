import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/areas/vpn_area.dart';
import 'package:netmonitor_app/core/areas/area_models.dart';
import 'package:netmonitor_app/core/network/sse_client.dart';
import 'package:netmonitor_app/core/realtime/sse_service.dart';
import 'package:netmonitor_app/core/realtime/stream_resync.dart';
import 'package:netmonitor_app/features/ai/providers/ai_conversations_provider.dart';
import 'package:netmonitor_app/features/core/providers/monitors_provider.dart';
import 'package:netmonitor_app/features/plugins/providers/plugins_provider.dart';

import '../features/core/support/fake_core_api.dart';

class _ManualSse extends SseService {
  @override
  RealtimeState build() =>
      const RealtimeState(connectionState: SseConnectionState.connected);

  void to(SseConnectionState next) =>
      state = state.copyWith(connectionState: next);

  void resync() => dispatchForTest(
    const SseEvent(
      type: 'stream:resync',
      data: <String, dynamic>{'skipped': 12},
      timestamp: '2026-12-01T10:00:00Z',
    ),
  );
}

void main() {
  group('releitura', () {
    test('num provider: uma por volta e uma por lote perdido', () async {
      final sse = _ManualSse();
      var rereads = 0;
      final watcher = Provider<int>((ref) {
        onSseReconnected(ref, () => rereads++);
        return 0;
      });
      final container = ProviderContainer(
        overrides: [sseServiceProvider.overrideWith(() => sse)],
      );
      addTearDown(container.dispose);
      container.listen(watcher, (_, _) {});
      expect(rereads, 0);

      sse.to(SseConnectionState.reconnecting);
      await pumpEventQueue();
      expect(rereads, 0, reason: 'nada de consultar com ele caído');
      sse.to(SseConnectionState.connected);
      await pumpEventQueue();
      expect(rereads, 1);

      sse.resync();
      await pumpEventQueue();
      expect(rereads, 2);
      sse.resync();
      await pumpEventQueue();
      expect(rereads, 3);
    });

    testWidgets('numa tela, pela mesma regra', (tester) async {
      final sse = _ManualSse();
      var rereads = 0;
      await tester.pumpWidget(
        ProviderScope(
          overrides: [sseServiceProvider.overrideWith(() => sse)],
          child: Consumer(
            builder: (_, ref, _) {
              listenStreamReconnect(ref, () => rereads++);
              return const SizedBox();
            },
          ),
        ),
      );
      sse.to(SseConnectionState.reconnecting);
      await tester.pump();
      sse.to(SseConnectionState.connected);
      await tester.pump();
      expect(rereads, 1);
      sse.resync();
      await tester.pump();
      expect(rereads, 2);
    });
  });

  test('eventos perdidos recomeçam os pedidos de aprovação', () {
    final container = coreContainer(
      FakeCoreApi(<String, Object? Function(FakeCall)>{}),
    );
    final ref = container.read(Provider<Ref>((ref) => ref));
    final sse = container.read(sseServiceProvider.notifier);
    for (final area in <ProductArea>[ProductArea.core, ProductArea.network]) {
      addTearDown(sse.registerRoutes(vpnArea.extraSseBuilders[area]!(ref)));
    }
    void ask(String id) {
      emitSse(container, 'ai:approval_pending', <String, dynamic>{
        'callId': id,
        'userId': 1,
        'tool': 'docker_container_action',
        'summary': 'Parar $id',
      });
      emitSse(container, 'plugin:approval_required', <String, dynamic>{
        'key': '9:$id',
        'runId': 9,
        'request': <String, dynamic>{'summary': 'Reiniciar $id'},
      });
    }

    List<String> ai() => <String>[
      for (final item in container.read(aiApprovalsProvider).pending)
        item.callId,
    ];
    List<String> plugins() => <String>[
      for (final item in container.read(pluginsProvider).pendingApprovals)
        item.key,
    ];

    ask('a');
    ask('b');

    // Restauração: a central não reenvia os pedidos abertos.
    emitSse(container, 'stream:resync', <String, dynamic>{'restored': true});
    expect(ai(), <String>['a', 'b']);
    expect(plugins(), <String>['9:a', '9:b']);

    // A resposta ao "a" se perdeu; só o "b" volta como snapshot.
    emitSse(container, 'stream:resync', <String, dynamic>{'skipped': 40});
    ask('b');
    expect(ai(), <String>['b']);
    expect(plugins(), <String>['9:b']);
  });

  test('mudança nas janelas de manutenção relê os monitores abertos', () async {
    final api = FakeCoreApi(<String, Object? Function(FakeCall)>{});
    final container = coreContainer(api);

    emitSse(container, 'maintenance_windows:updated', <String, dynamic>{});
    await Future<void>.delayed(const Duration(milliseconds: 1000));
    expect(api.to('GET /monitors'), isEmpty, reason: 'nenhuma tela abriu');

    await container.read(monitorsProvider.notifier).fetchMonitors();
    api.calls.clear();
    emitSse(container, 'maintenance_windows:updated', <String, dynamic>{});
    await Future<void>.delayed(const Duration(milliseconds: 1000));
    expect(api.to('GET /monitors'), hasLength(1));
  });
}
