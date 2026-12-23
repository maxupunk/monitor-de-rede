import 'dart:async';
import 'dart:convert';
import 'dart:io';

import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:http/http.dart' as http;
import 'package:http/testing.dart';
import 'package:netmonitor_app/core/config/server_config.dart';

ServerConfigNotifier _notifier() {
  final container = ProviderContainer();
  addTearDown(container.dispose);
  return container.read(serverConfigProvider.notifier);
}

Future<String?> _errorFor(Object thrown) async {
  final result = await _notifier().probeServer(
    'https://central.local',
    client: MockClient((_) async => throw thrown),
  );
  expect(result.ok, isFalse);
  return result.error;
}

void main() {
  test('normaliza o que se digita ou cola no celular', () {
    expect(
      normalizeServerUrl('Https://central.local/'),
      'https://central.local',
    );
    expect(normalizeServerUrl('HTTP://10.0.0.5:3333'), 'http://10.0.0.5:3333');
    expect(normalizeServerUrl('10.0.0.5:3333/api/'), 'http://10.0.0.5:3333');
    expect(
      normalizeServerUrl('https://central.local/login?redirect=%2Fdevices'),
      'https://central.local',
    );
    expect(normalizeServerUrl('https://h/monitor/'), 'https://h/monitor');
    expect(normalizeServerUrl('  '), '');
  });

  test('guarda o endereço para onde o proxy redirecionou', () async {
    final central = await HttpServer.bind(InternetAddress.loopbackIPv4, 0);
    final proxy = await HttpServer.bind(InternetAddress.loopbackIPv4, 0);
    addTearDown(() => central.close(force: true));
    addTearDown(() => proxy.close(force: true));
    central.listen((request) {
      request.response
        ..headers.contentType = ContentType.json
        ..write(jsonEncode(<String, dynamic>{'needsSetup': false}))
        ..close();
    });
    proxy.listen((request) {
      request.response.redirect(
        Uri.parse('http://127.0.0.1:${central.port}${request.uri.path}'),
        status: HttpStatus.movedPermanently,
      );
    });

    final result = await _notifier().probeServer(
      'http://127.0.0.1:${proxy.port}',
    );
    expect(result.ok, isTrue);
    expect(result.normalizedUrl, 'http://127.0.0.1:${central.port}');
  });

  test('a falha diz o que conferir', () async {
    expect(
      await _errorFor(
        const HandshakeException('CERTIFICATE_VERIFY_FAILED: self signed'),
      ),
      contains('certificado'),
    );
    expect(
      await _errorFor(const HandshakeException('WRONG_VERSION_NUMBER')),
      contains('http://'),
    );
    expect(
      await _errorFor(http.ClientException("Failed host lookup: 'x'")),
      contains('Nome do servidor não encontrado'),
    );

    final result = await _notifier().probeServer(
      'http://10.0.0.5',
      timeout: const Duration(milliseconds: 20),
      client: MockClient((_) => Completer<http.Response>().future),
    );
    expect(result.error, contains('não respondeu'));
  });
}
