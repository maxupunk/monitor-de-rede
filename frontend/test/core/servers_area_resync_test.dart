import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:netmonitor_app/areas/servers_area.dart';
import 'package:netmonitor_app/core/areas/area_models.dart';
import 'package:netmonitor_app/core/realtime/sse_service.dart';
import 'package:netmonitor_app/features/servers/providers/databases_provider.dart';
import 'package:netmonitor_app/features/servers/providers/deploys_provider.dart';
import 'package:netmonitor_app/features/servers/providers/storages_provider.dart';

import '../features/core/support/fake_core_api.dart';

const List<String> _resyncEvents = <String>[
  'stream:connected',
  'stream:resync',
];

/// O container do Núcleo com as rotas SSE da área Servidores ligadas.
ProviderContainer _serversContainer(FakeCoreApi api) {
  final container = coreContainer(api);
  final ref = container.read(Provider<Ref>((ref) => ref));
  final sse = container.read(sseServiceProvider.notifier);
  addTearDown(sse.registerRoutes(serversArea.sseBuilder!(ref)));
  addTearDown(
    sse.registerRoutes(serversArea.extraSseBuilders[ProductArea.core]!(ref)),
  );
  return container;
}

/// Deixa passar a janela que agrupa os avisos. Com [route], espera antes a
/// consulta chegar: numa máquina ocupada o temporizador atrasa.
Future<void> _settle([FakeCoreApi? api, String? route]) async {
  const step = Duration(milliseconds: 50);
  if (api != null && route != null) {
    for (var i = 0; i < 200 && api.to(route).isEmpty; i++) {
      await Future<void>.delayed(step);
    }
  }
  await Future<void>.delayed(const Duration(milliseconds: 1000));
}

void main() {
  test('deploys: relidos uma vez, e só se alguma tela os abriu', () async {
    final api = FakeCoreApi(<String, Object? Function(FakeCall)>{
      'GET /deploys': (_) => <String, dynamic>{},
    });
    final container = _serversContainer(api);

    emitSse(container, 'stream:connected', <String, dynamic>{});
    await _settle();
    expect(api.to('GET /deploys'), isEmpty, reason: 'nenhuma tela abriu');

    await container.read(deploysProvider.notifier).fetchOverview();
    for (final type in _resyncEvents) {
      api.calls.clear();
      emitSse(container, type, <String, dynamic>{});
      emitSse(container, type, <String, dynamic>{});
      await _settle(api, 'GET /deploys');
      expect(api.to('GET /deploys'), hasLength(1), reason: type);
    }
  });

  test('bancos e destinos: uma consulta por aviso, sem repetir', () async {
    final api = FakeCoreApi(<String, Object? Function(FakeCall)>{});
    final container = _serversContainer(api);
    await container.read(databasesProvider.notifier).fetchConnections();
    await container.read(storagesProvider.notifier).fetchStorages();

    for (final type in _resyncEvents) {
      api.calls.clear();
      emitSse(container, type, <String, dynamic>{});
      await _settle(api, 'GET /databases');
      expect(api.to('GET /databases'), hasLength(1), reason: type);
      expect(api.to('GET /storages'), hasLength(1), reason: type);
    }
  });
}
