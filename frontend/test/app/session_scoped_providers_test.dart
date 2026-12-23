import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:netmonitor_app/app/app.dart';
import 'package:netmonitor_app/app/session_scoped_providers.dart';
import 'package:netmonitor_app/core/config/server_config.dart';
import 'package:netmonitor_app/core/network/api_client.dart';
import 'package:netmonitor_app/features/network/models/device_models.dart';
import 'package:netmonitor_app/features/network/providers/devices_provider.dart';
import 'package:shared_preferences/shared_preferences.dart';

import '../features/core/support/fake_core_api.dart';

void main() {
  testWidgets('outra sessão não vê o que a anterior carregou', (tester) async {
    SharedPreferences.setMockInitialValues(<String, Object>{});
    final sessionProviders = SessionScopedProviders();
    final api = FakeCoreApi(<String, Object? Function(FakeCall)>{
      'GET /devices': (_) => <Object>[
        <String, dynamic>{'id': 7, 'name': 'Switch da central A'},
      ],
      'GET /auth/setup': (_) => <String, dynamic>{'needsSetup': false},
    });
    await tester.pumpWidget(
      ProviderScope(
        observers: <ProviderObserver>[sessionProviders],
        overrides: [apiClientProvider.overrideWithValue(api.client())],
        child: NetMonitorApp(sessionProviders: sessionProviders),
      ),
    );
    await tester.pump(const Duration(milliseconds: 100));
    final container = ProviderScope.containerOf(
      tester.element(find.byType(NetMonitorApp)),
    );
    final token = container.read(sessionTokenProvider.notifier);
    List<DeviceModel> devices() => container.read(devicesProvider).items;

    await container
        .read(serverConfigProvider.notifier)
        .setServerUrl('http://10.0.0.5:3333');
    token.state = 'sessao-a';
    // O Dio usa temporizador de verdade: no relógio falso a espera não acaba.
    await tester.runAsync(
      () => container.read(devicesProvider.notifier).fetchDevices(),
    );
    expect(devices(), hasLength(1));

    // Token renovado na mesma sessão: nada se perde.
    token.state = 'sessao-a-renovada';
    await tester.pump();
    expect(devices(), hasLength(1));

    token.state = null;
    await tester.pump();
    token.state = 'sessao-b';
    await tester.pump();
    expect(devices(), isEmpty);
    expect(
      container.read(serverConfigProvider).baseUrl,
      'http://10.0.0.5:3333',
      reason: 'o que é do aplicativo atravessa a troca',
    );
    await tester.pump(const Duration(seconds: 1));
  });
}
