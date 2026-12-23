import 'dart:async';

import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_riverpod/misc.dart' show Override;
import 'package:flutter_test/flutter_test.dart';
import 'package:netmonitor_app/core/network/api_client.dart';
import 'package:netmonitor_app/core/navigation/nav_models.dart';
import 'package:netmonitor_app/areas/area_contribution.dart';
import 'package:netmonitor_app/features/plugins/data/plugins_repository.dart';
import 'package:netmonitor_app/features/plugins/models/plugin_models.dart';
import 'package:netmonitor_app/features/plugins/providers/plugin_apps_provider.dart';
import 'package:netmonitor_app/features/plugins/providers/plugins_provider.dart';

/// Execuções e lotes pelo SSE: ordem trocada, resposta HTTP atrasada e fim
/// perdido durante uma queda da conexão.

Map<String, dynamic> _run(int id, String status) => <String, dynamic>{
  'id': id,
  'pluginId': 3,
  'deviceId': 7,
  'action': 'status',
  'status': status,
  if (status != 'running') 'finishedAt': '2026-01-01T00:00:00Z',
};

Map<String, dynamic> _batch(int id, String status) => <String, dynamic>{
  'id': id,
  'pluginId': 3,
  'action': 'status',
  'title': 'Estado',
  'status': status,
  if (status != 'running') 'finishedAt': '2026-01-01T00:00:00Z',
};

FleetView _fleet(List<Map<String, dynamic>> batches) =>
    FleetView.fromJson(<String, dynamic>{
      'plugin': <String, dynamic>{'id': 3, 'slug': 'x', 'name': 'X'},
      'members': <dynamic>[],
      'candidates': <dynamic>[],
      'batches': batches,
    });

DevicePluginsView _device(List<Map<String, dynamic>> runs) =>
    DevicePluginsView.fromJson(<String, dynamic>{'deviceId': 7, 'runs': runs});

class _FakeRepo implements PluginsRepository {
  Future<PluginRunView> Function(int id)? onRun;
  Future<DevicePluginsView> Function()? onDevice;
  Future<FleetView> Function()? onFleet;
  Future<List<PluginApp>> Function()? onApps;
  Object? approvalError;

  @override
  Future<PluginRunView> fetchRun(int runId) => onRun!(runId);

  @override
  Future<DevicePluginsView> fetchDevicePlugins(int deviceId) => onDevice!();

  @override
  Future<FleetView> fetchFleet(int pluginId) => onFleet!();

  @override
  Future<List<PluginApp>> fetchApps() => onApps!();

  @override
  Future<void> respondApproval(String key, {required bool approved}) async {
    final error = approvalError;
    if (error != null) throw error;
  }

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

void main() {
  late _FakeRepo repo;
  late ProviderContainer container;

  setUp(() {
    repo = _FakeRepo();
    container = ProviderContainer(
      overrides: <Override>[pluginsRepositoryProvider.overrideWithValue(repo)],
    );
    addTearDown(container.dispose);
  });

  PluginsNotifier plugins() => container.read(pluginsProvider.notifier);
  PluginAppsNotifier apps() => container.read(pluginAppsProvider.notifier);
  String? runStatus(int id) =>
      container.read(pluginsProvider).runById(7, id)?.status;

  test('resposta atrasada da aba não devolve a execução a "rodando"', () async {
    repo.onDevice = () async => _device(<Map<String, dynamic>>[]);
    await plugins().loadDevice(7);
    final late = Completer<DevicePluginsView>();
    repo.onDevice = () => late.future;
    final reload = plugins().loadDevice(7);
    plugins().applyRunFinished(<String, dynamic>{'run': _run(5, 'succeeded')});
    late.complete(_device(<Map<String, dynamic>>[_run(5, 'running')]));
    await reload;
    expect(runStatus(5), 'succeeded');

    // O aviso de início que chega depois do fim também não regride.
    plugins().applyRunStarted(<String, dynamic>{'run': _run(5, 'running')});
    expect(runStatus(5), 'succeeded');
  });

  test('fim perdido na queda do SSE é buscado uma vez ao reconectar', () async {
    var reads = 0;
    repo
      ..onDevice = (() async =>
          _device(<Map<String, dynamic>>[_run(5, 'running')]))
      ..onRun = (id) async {
        reads++;
        return PluginRunView.fromJson(_run(id, 'running'));
      };
    await plugins().loadDevice(7);
    final waiting = plugins().waitForRun(9);
    await pumpEventQueue();
    expect(reads, 1);

    repo.onRun = (id) async {
      reads++;
      return PluginRunView.fromJson(_run(id, 'failed'));
    };
    plugins().resetApprovals();
    final settled = await waiting.timeout(const Duration(seconds: 2));
    expect(settled.status, 'failed');
    await pumpEventQueue();
    expect(runStatus(5), 'failed');
    expect(reads, 3, reason: 'uma leitura por execução pendente');

    plugins().resetApprovals();
    await pumpEventQueue();
    expect(reads, 3, reason: 'sem pendência não consulta de novo');
  });

  test(
    'falha ao esperar uma execução não deixa quem espera pendurado',
    () async {
      repo.onRun = (_) async =>
          throw const ApiException(message: 'fora do ar', statusCode: 503);
      await expectLater(plugins().waitForRun(4), throwsA(isA<ApiException>()));
    },
  );

  test('aprovação só sai da fila quando o servidor a recebeu', () async {
    plugins().applyApprovalRequired(<String, dynamic>{
      'key': '1:1',
      'runId': 1,
      'request': <String, dynamic>{'summary': 'uptime'},
    });
    repo.approvalError = const ApiException(
      message: 'sem rede',
      statusCode: 503,
    );
    await expectLater(
      plugins().respondApproval('1:1', approved: true),
      throwsA(isA<ApiException>()),
    );
    expect(container.read(pluginsProvider).pendingApprovals, hasLength(1));

    repo.approvalError = const ApiException(
      message: 'não pendente',
      statusCode: 404,
    );
    await expectLater(
      plugins().respondApproval('1:1', approved: true),
      throwsA(isA<ApiException>()),
    );
    expect(container.read(pluginsProvider).pendingApprovals, isEmpty);
  });

  test('lote terminado não volta a "em andamento"', () async {
    repo.onFleet = () async => _fleet(<Map<String, dynamic>>[]);
    await apps().loadFleet(3);
    final late = Completer<FleetView>();
    repo.onFleet = () => late.future;
    final reload = apps().loadFleet(3);
    apps().applyBatchUpdated(<String, dynamic>{'batch': _batch(8, 'partial')});
    late.complete(_fleet(<Map<String, dynamic>>[_batch(8, 'running')]));
    await reload;
    String? status() =>
        container.read(pluginAppsProvider).batchById(3, 8)?.status;
    expect(status(), 'partial');
    apps().applyBatchUpdated(<String, dynamic>{'batch': _batch(8, 'running')});
    expect(status(), 'partial');
  });

  test('lote que terminou com o SSE fora é relido ao reconectar', () async {
    repo.onFleet = () async =>
        _fleet(<Map<String, dynamic>>[_batch(8, 'running')]);
    await apps().loadFleet(3);
    repo.onFleet = () async =>
        _fleet(<Map<String, dynamic>>[_batch(8, 'succeeded')]);
    plugins().resetApprovals();
    await pumpEventQueue();
    expect(
      container.read(pluginAppsProvider).batchById(3, 8)?.status,
      'succeeded',
    );
  });

  test('falha ao reler os aplicativos não os tira do menu', () async {
    repo.onApps = () async => <PluginApp>[
      PluginApp.fromJson(<String, dynamic>{'id': 3, 'title': 'Wi-Fi'}),
    ];
    await apps().fetchApps();
    repo.onApps = () async =>
        throw const ApiException(message: 'fora do ar', statusCode: 503);
    await apps().fetchApps();
    expect(container.read(pluginAppsProvider).apps, hasLength(1));
    final List<NavApp> menu = container.read(pluginAppsNavProvider);
    expect(menu, hasLength(1));
  });
}
