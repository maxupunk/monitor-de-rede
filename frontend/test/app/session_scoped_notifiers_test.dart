import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:netmonitor_app/app/session_scoped_providers.dart';
import 'package:netmonitor_app/core/network/api_client.dart';
import 'package:netmonitor_app/features/core/providers/dashboard_provider.dart';
import 'package:netmonitor_app/features/network/providers/devices_provider.dart';
import 'package:shared_preferences/shared_preferences.dart';

import '../features/core/support/fake_core_api.dart';

/// O Riverpod reaproveita a instância do `Notifier`: o que mora nos campos dela
/// precisa recomeçar junto com o `state`.
void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  late FakeCoreApi api;
  late SessionScopedProviders sessions;
  late ProviderContainer container;

  setUp(() {
    SharedPreferences.setMockInitialValues(<String, Object>{});
    api = FakeCoreApi(<String, Object? Function(FakeCall)>{
      'GET /dashboard/catalog': (_) => <String, dynamic>{
        'widgets': <Object>[],
        'defaultLayout': <Object>[],
      },
      'GET /dashboard/layout': (_) => <String, dynamic>{'layout': null},
    });
    sessions = SessionScopedProviders();
    container = ProviderContainer(
      observers: <ProviderObserver>[sessions],
      overrides: [apiClientProvider.overrideWithValue(api.client())],
    );
    addTearDown(container.dispose);
  });

  test('o painel carrega de novo o catálogo depois de sair e entrar', () async {
    await container.read(dashboardProvider.notifier).initialize();
    expect(container.read(dashboardProvider).catalog, isNotNull);

    sessions.reset(container);
    expect(container.read(dashboardProvider).ready, isFalse);
    await container.read(dashboardProvider.notifier).initialize();

    expect(container.read(dashboardProvider).ready, isTrue);
    expect(container.read(dashboardProvider).catalog, isNotNull);
    expect(api.to('GET /dashboard/catalog'), hasLength(2));
  });

  test('a lista de sistemas operacionais é da central atual', () async {
    await container.read(operatingSystemsProvider.notifier).fetchAll();
    await container.read(operatingSystemsProvider.notifier).fetchAll();
    expect(api.to('GET /devices/systems'), hasLength(1));

    sessions.reset(container);
    await container.read(operatingSystemsProvider.notifier).fetchAll();
    expect(api.to('GET /devices/systems'), hasLength(2));
  });
}
