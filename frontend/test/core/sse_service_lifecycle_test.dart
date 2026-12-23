import 'dart:io';

import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:netmonitor_app/core/config/server_config.dart';
import 'package:netmonitor_app/core/network/api_client.dart';
import 'package:netmonitor_app/core/realtime/sse_service.dart';

class _LocalServerConfig extends ServerConfigNotifier {
  _LocalServerConfig(this.url);

  final String url;

  @override
  ServerConfigState build() => ServerConfigState(
    baseUrl: url,
    recentServers: const <String>[],
    initialized: true,
  );
}

Future<void> _until(bool Function() done) async {
  for (var i = 0; i < 200 && !done(); i++) {
    await Future<void>.delayed(const Duration(milliseconds: 10));
  }
  expect(done(), isTrue);
}

void main() {
  late HttpServer server;
  late ProviderContainer container;
  late SseService service;
  var opened = 0;

  setUp(() async {
    opened = 0;
    server = await HttpServer.bind(InternetAddress.loopbackIPv4, 0);
    server.listen((request) {
      opened++;
      request.response
        ..headers.contentType = ContentType('text', 'event-stream')
        ..bufferOutput = false
        ..write(': ok\n\n');
    });
    container = ProviderContainer(
      overrides: [
        serverConfigProvider.overrideWith(
          () => _LocalServerConfig('http://127.0.0.1:${server.port}'),
        ),
      ],
    );
    container.read(sessionTokenProvider.notifier).state = 'jwt';
    service = container.read(sseServiceProvider.notifier);
    service.connect();
    await _until(() => container.read(sseServiceProvider).isConnected);
  });

  tearDown(() async {
    container.dispose();
    await server.close(force: true);
  });

  test(
    'Android: voltar depois de muito tempo troca a conexão parada',
    () async {
      final left = DateTime(2026, 12, 1, 10);
      service.onAppBackgrounded(left);
      service.onAppResumed(left.add(const Duration(minutes: 5)), isWeb: false);
      await _until(() => opened == 2);
      await _until(() => container.read(sseServiceProvider).losses == 1);
    },
  );

  test('trocar de tela reabre o stream, mas não é uma queda', () async {
    final states = <bool>[];
    container.listen(
      sseServiceProvider.select((s) => s.isConnected),
      (_, connected) => states.add(connected),
    );
    addTearDown(service.acquireInterest('docker'));
    await _until(() => opened == 2);
    await _until(() => states.isNotEmpty && states.last);
    expect(container.read(sseServiceProvider).losses, 0);
  });

  test(
    'ida rápida a outro app, ou aba do navegador, mantém a conexão',
    () async {
      final left = DateTime(2026, 12, 1, 10);
      service.onAppBackgrounded(left);
      service.onAppResumed(left.add(const Duration(seconds: 5)), isWeb: false);
      service.onAppBackgrounded(left);
      service.onAppResumed(left.add(const Duration(hours: 1)), isWeb: true);
      await Future<void>.delayed(const Duration(milliseconds: 100));
      expect(opened, 1);
      expect(container.read(sseServiceProvider).isConnected, isTrue);
    },
  );
}
