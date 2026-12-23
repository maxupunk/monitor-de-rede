import 'dart:async';

import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_riverpod/misc.dart' show Override;
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/areas/area_contribution.dart';
import 'package:netmonitor_app/areas/composition_registries.dart';
import 'package:netmonitor_app/features/network/models/device_models.dart';
import 'package:netmonitor_app/features/network/pages/wifi_clients_page.dart';
import 'package:netmonitor_app/features/network/providers/wifi_provider.dart';
import 'package:netmonitor_app/features/network/widgets/device_detail/device_detail_tabs.dart';
import 'package:netmonitor_app/features/network/widgets/network_settings_cards.dart';
import 'package:netmonitor_app/features/network/widgets/wifi_qr_sheet.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';

import 'support/fake_api.dart';

const String _mac = 'aa:bb:cc:dd:ee:01';

final List<Override> _noSources = <Override>[
  wifiSourceProvidersProvider.overrideWithValue(
    const <WifiSourceProviderContribution>[],
  ),
];

Map<String, dynamic> _station({
  String mac = _mac,
  String name = 'Notebook',
  String grade = 'good',
  int signal = -60,
}) => <String, dynamic>{
  'mac': mac,
  'hostname': name,
  'ip': '192.0.2.10',
  'ssid': 'Casa',
  'band': '5g',
  'channel': 36,
  'signalDbm': signal,
  'signalGrade': grade,
  'health': 'healthy',
  'linkScore': 0.8,
};

Map<String, dynamic> _snapshot(
  int id,
  String name, {
  String status = 'ok',
  String? error,
  List<Map<String, dynamic>> stations = const <Map<String, dynamic>>[],
}) => <String, dynamic>{
  'deviceId': id,
  'deviceName': name,
  'status': status,
  'readAt': DateTime.now()
      .toUtc()
      .subtract(const Duration(minutes: 5))
      .toIso8601String(),
  'error': error,
  'canPing': true,
  'canSteer': true,
  'canDisconnect': true,
  'stations': stations,
};

Map<String, dynamic> _roam(int id, String to) => <String, dynamic>{
  'id': id,
  'mac': _mac,
  'fromDeviceName': 'AP-1',
  'toDeviceName': to,
  'occurredAt': '2026-12-20T10:00:00Z',
};

Future<ProviderContainer> _pumpHub(
  WidgetTester tester,
  FakeApi api,
  List<Map<String, dynamic>> snapshots, {
  List<Map<String, dynamic>> watched = const <Map<String, dynamic>>[],
  Size size = const Size(1280, 900),
}) async {
  final container = await pumpWithApi(
    tester,
    api,
    const WifiClientsPage(),
    overrides: _noSources,
    size: size,
  );
  final notifier = container.read(wifiClientsProvider.notifier);
  snapshots.forEach(notifier.applySnapshot);
  if (watched.isNotEmpty) {
    notifier.applyWatched(<String, dynamic>{'clients': watched});
  }
  await tester.pumpAndSettle();
  return container;
}

/// Abre o painel do aparelho sobre a Central.
Future<ProviderContainer> _pumpInspector(
  WidgetTester tester,
  FakeApi api, {
  List<Map<String, dynamic>> watched = const <Map<String, dynamic>>[],
}) async {
  final container = await _pumpHub(tester, api, <Map<String, dynamic>>[
    _snapshot(1, 'AP-1', stations: <Map<String, dynamic>>[_station()]),
  ], watched: watched);
  await tester.tap(find.text(watched.isEmpty ? 'Notebook' : 'Meu note').last);
  await tester.pumpAndSettle();
  expect(find.byType(WifiStationInspector), findsOneWidget);
  return container;
}

void main() {
  group('Central Wi-Fi: AP sem resposta x sem clientes', () {
    for (final width in <double>[360, 1280]) {
      testWidgets('avisa o AP que falhou, mesmo com outro ok ($width px)', (
        tester,
      ) async {
        await _pumpHub(
          tester,
          FakeApi(<String, FakeHandler>{}),
          <Map<String, dynamic>>[
            _snapshot(1, 'AP-1', stations: <Map<String, dynamic>>[_station()]),
            _snapshot(
              2,
              'AP-2',
              status: 'failed',
              error: 'O equipamento não respondeu.',
            ),
          ],
          size: Size(width, 800),
        );
        expect(find.textContaining('1 AP não respondeu'), findsOneWidget);
        expect(
          find.textContaining('AP-2: O equipamento não respondeu.'),
          findsOneWidget,
        );
        expect(find.textContaining('há 5'), findsOneWidget);
        expect(tester.takeException(), isNull);
      });
    }

    testWidgets('não conta o AP que falhou como online', (tester) async {
      await _pumpHub(
        tester,
        FakeApi(<String, FakeHandler>{}),
        <Map<String, dynamic>>[
          _snapshot(1, 'AP-1'),
          _snapshot(2, 'AP-2', status: 'failed', error: 'Sem resposta.'),
        ],
      );
      expect(find.text('2 APs online'), findsNothing);
      expect(find.text('1 AP online'), findsOneWidget);
    });

    testWidgets('mostra a falha de "Atualizar APs" e deixa repetir', (
      tester,
    ) async {
      final api = FakeApi(<String, FakeHandler>{
        'POST /wifi/refresh': (_) => const FakeFailure(500, <String, dynamic>{
          'message': 'Coletor parado.',
        }),
      });
      await _pumpHub(tester, api, <Map<String, dynamic>>[
        _snapshot(1, 'AP-1', stations: <Map<String, dynamic>>[_station()]),
      ]);
      await tester.tap(find.text('Atualizar APs'));
      await tester.pumpAndSettle();
      expect(find.textContaining('Coletor parado.'), findsOneWidget);
      await tester.tap(find.text('Tentar novamente'));
      await tester.pumpAndSettle();
      expect(api.callsTo('POST /wifi/refresh').length, 2);
    });

    testWidgets('aba Wi-Fi do dispositivo separa falha, espera e vazio', (
      tester,
    ) async {
      final container = await pumpWithApi(
        tester,
        FakeApi(<String, FakeHandler>{}),
        DeviceWifiTab(
          device: DeviceModel.fromJson(<String, dynamic>{
            'id': 1,
            'name': 'AP-1',
            'ipAddress': '192.0.2.1',
          }),
        ),
        scroll: true,
      );
      expect(
        find.text('Nenhum cliente Wi-Fi conectado neste AP'),
        findsNothing,
      );
      expect(find.text('Ainda sem leitura deste AP'), findsOneWidget);

      final notifier = container.read(wifiClientsProvider.notifier);
      notifier.applySnapshot(
        _snapshot(1, 'AP-1', status: 'failed', error: 'Senha recusada.'),
      );
      await tester.pumpAndSettle();
      expect(find.textContaining('Senha recusada.'), findsOneWidget);
      expect(
        find.text('Nenhum cliente Wi-Fi conectado neste AP'),
        findsNothing,
      );

      notifier.applySnapshot(_snapshot(1, 'AP-1'));
      await tester.pumpAndSettle();
      expect(
        find.text('Nenhum cliente Wi-Fi conectado neste AP'),
        findsOneWidget,
      );
    });
  });

  testWidgets('filtro de sinal tem "Crítico" e o rótulo é em português', (
    tester,
  ) async {
    await _pumpHub(
      tester,
      FakeApi(<String, FakeHandler>{}),
      <Map<String, dynamic>>[
        _snapshot(
          1,
          'AP-1',
          stations: <Map<String, dynamic>>[
            _station(),
            _station(
              mac: 'aa:bb:cc:dd:ee:02',
              name: 'Câmera',
              grade: 'critical',
              signal: -90,
            ),
          ],
        ),
      ],
    );
    await tester.tap(find.byIcon(Icons.tune).last);
    await tester.pumpAndSettle();
    await tester.tap(find.text('Todos').last);
    await tester.pumpAndSettle();
    await tester.tap(find.text('Crítico').last);
    await tester.pumpAndSettle();
    await tester.tapAt(const Offset(5, 5));
    await tester.pumpAndSettle();
    expect(find.text('Câmera'), findsOneWidget);
    expect(find.text('Notebook'), findsNothing);
    expect(find.textContaining('critical'), findsNothing);
  });

  testWidgets('vigiado que ainda não foi visto não aparece como erro', (
    tester,
  ) async {
    await _pumpHub(
      tester,
      FakeApi(<String, FakeHandler>{}),
      const <Map<String, dynamic>>[],
      watched: const <Map<String, dynamic>>[
        <String, dynamic>{
          'id': 1,
          'mac': _mac,
          'name': 'Celular',
          'state': 'pending',
        },
        <String, dynamic>{
          'id': 2,
          'mac': 'aa:bb:cc:dd:ee:02',
          'name': 'TV',
          'state': 'offline',
        },
      ],
    );
    SemanticChip chip(String name) => tester.widget<SemanticChip>(
      find.widgetWithText(SemanticChip, name).first,
    );
    expect(
      tester
          .widgetList<SemanticChip>(find.byType(SemanticChip))
          .where((c) => c.label.startsWith('Celular'))
          .single
          .label,
      'Celular · aguardando',
    );
    expect(chip('Celular · aguardando').tone.name, 'info');
    expect(chip('TV · fora do Wi-Fi').tone.name, 'error');
  });

  group('Painel do aparelho', () {
    testWidgets('AP que parou de responder não vira "saiu do Wi-Fi"', (
      tester,
    ) async {
      final container = await _pumpInspector(
        tester,
        FakeApi(<String, FakeHandler>{'GET /wifi/roaming': (_) => <Object?>[]}),
      );
      container
          .read(wifiClientsProvider.notifier)
          .applySnapshot(
            _snapshot(1, 'AP-1', status: 'failed', error: 'Tempo esgotado.'),
          );
      await tester.pumpAndSettle();
      expect(find.textContaining('ele saiu do Wi-Fi'), findsNothing);
      expect(
        find.descendant(
          of: find.byType(WifiStationInspector),
          matching: find.textContaining('AP-1 não respondeu à última leitura'),
        ),
        findsOneWidget,
      );
    });

    testWidgets('erro no histórico de trocas não vira "nenhuma troca"', (
      tester,
    ) async {
      var fail = true;
      final api = FakeApi(<String, FakeHandler>{
        'GET /wifi/roaming': (_) => fail
            ? const FakeFailure(500, <String, dynamic>{
                'message': 'Histórico fora do ar.',
              })
            : <Object?>[_roam(1, 'AP-2')],
      });
      await _pumpInspector(tester, api);
      expect(find.text('Nenhuma troca de AP registrada.'), findsNothing);
      expect(find.textContaining('Histórico fora do ar.'), findsOneWidget);
      fail = false;
      await tester.ensureVisible(find.text('Tentar novamente'));
      await tester.tap(find.text('Tentar novamente'));
      await tester.pumpAndSettle();
      expect(find.textContaining('AP-2'), findsOneWidget);
    });

    testWidgets('ping sem nenhuma resposta aparece como falha', (tester) async {
      await _pumpInspector(
        tester,
        FakeApi(<String, FakeHandler>{
          'GET /wifi/roaming': (_) => <Object?>[],
          'POST /wifi/ping': (_) => <String, dynamic>{
            'deviceId': 1,
            'target': '192.0.2.10',
            'sent': 5,
            'received': 0,
            'lossPct': 100,
            'avgMs': null,
            'grade': 'critical',
          },
        }),
      );
      await tester.ensureVisible(find.text('Ping pelo AP'));
      await tester.tap(find.text('Ping pelo AP'));
      await tester.pumpAndSettle();
      final text = find.textContaining('nenhuma resposta (0/5)');
      expect(text, findsOneWidget);
      final panel = tester.widget<NestedPanel>(
        find.ancestor(of: text, matching: find.byType(NestedPanel)).first,
      );
      expect(panel.tone?.name, 'error');
    });

    testWidgets('"Deixar de vigiar" que falha avisa e mantém aberto', (
      tester,
    ) async {
      await _pumpInspector(
        tester,
        FakeApi(<String, FakeHandler>{
          'GET /wifi/roaming': (_) => <Object?>[],
          'DELETE /wifi/watched/7': (_) => const FakeFailure(
            500,
            <String, dynamic>{'message': 'Não foi possível remover.'},
          ),
        }),
        watched: const <Map<String, dynamic>>[
          <String, dynamic>{
            'id': 7,
            'mac': _mac,
            'name': 'Meu note',
            'state': 'connected',
          },
        ],
      );
      await tester.ensureVisible(find.text('Vigiado (Meu note)'));
      await tester.tap(find.text('Vigiado (Meu note)'));
      await tester.pumpAndSettle();
      await tester.tap(find.text('Deixar de vigiar'));
      await tester.pumpAndSettle();
      expect(find.text('Deixar de vigiar'), findsOneWidget);
      expect(find.textContaining('Não foi possível remover.'), findsOneWidget);
    });

    testWidgets('vigiar sem apelido explica; falha ao salvar aparece', (
      tester,
    ) async {
      await _pumpInspector(
        tester,
        FakeApi(<String, FakeHandler>{
          'GET /wifi/roaming': (_) => <Object?>[],
          'POST /wifi/watched': (_) => const FakeFailure(422, <String, dynamic>{
            'message': 'Apelido já usado.',
          }),
        }),
      );
      await tester.ensureVisible(find.text('Vigiar aparelho'));
      await tester.tap(find.text('Vigiar aparelho'));
      await tester.pumpAndSettle();
      final field = find.widgetWithText(TextField, 'Apelido do aparelho');
      await tester.enterText(field, '  ');
      await tester.tap(find.text('Salvar'));
      await tester.pumpAndSettle();
      expect(find.text('Informe um apelido.'), findsOneWidget);
      await tester.enterText(field, 'Note');
      await tester.tap(find.text('Salvar'));
      await tester.pumpAndSettle();
      expect(find.textContaining('Apelido já usado.'), findsOneWidget);
    });
  });

  test('troca que chega durante a carga do histórico não se perde', () async {
    final gate = Completer<Object?>();
    final container = containerWithApi(
      FakeApi(<String, FakeHandler>{'GET /wifi/roaming': (_) => gate.future}),
    );
    final notifier = container.read(wifiClientsProvider.notifier);
    final loading = notifier.fetchRoaming(_mac);
    await Future<void>.delayed(Duration.zero);
    notifier.applyRoamed(_roam(2, 'AP-3'));
    gate.complete(<Object?>[_roam(1, 'AP-2')]);
    await loading;
    expect(
      container
          .read(wifiClientsProvider)
          .roamHistory[_mac]!
          .events
          .map((e) => e.id),
      <int>[2, 1],
    );
  });

  group('QR Wi-Fi', () {
    test('rede aberta não leva a senha; aspas são escapadas', () {
      expect(
        buildWifiQrPayload(
          ssid: 'Visita',
          password: 'segredo',
          security: 'nopass',
        ),
        'WIFI:T:nopass;S:Visita;P:;H:false;;',
      );
      expect(
        buildWifiQrPayload(ssid: 'A"B', password: '12345678'),
        r'WIFI:T:WPA;S:A\"B;P:12345678;H:false;;',
      );
    });

    testWidgets('rede com senha não gera QR de rede aberta', (tester) async {
      await pumpWithApi(
        tester,
        FakeApi(<String, FakeHandler>{}),
        Builder(
          builder: (context) => TextButton(
            onPressed: () => showWifiQrSheet(context, initialSsid: 'Casa'),
            child: const Text('abrir'),
          ),
        ),
      );
      await tester.tap(find.text('abrir'));
      await tester.pumpAndSettle();
      expect(find.byType(QrCodeCard), findsNothing);
      expect(
        find.text('Informe a senha da rede para gerar o QR Code'),
        findsOneWidget,
      );
      await tester.enterText(
        find.widgetWithText(TextField, 'Senha da rede'),
        '12345678',
      );
      await tester.pumpAndSettle();
      expect(find.byType(QrCodeCard), findsOneWidget);
    });

    testWidgets('equipamento que não devolve a senha avisa', (tester) async {
      await pumpWithApi(
        tester,
        FakeApi(<String, FakeHandler>{
          'POST /devices/1/plugins/2/reveal/senha': (_) => <String, dynamic>{
            'output': <String, dynamic>{},
          },
        }),
        Builder(
          builder: (context) => TextButton(
            onPressed: () => showWifiQrSheet(
              context,
              initialSsid: 'Casa',
              deviceId: 1,
              pluginId: 2,
              revealAction: 'senha',
            ),
            child: const Text('abrir'),
          ),
        ),
      );
      await tester.tap(find.text('abrir'));
      await tester.pumpAndSettle();
      await tester.tap(find.byIcon(Icons.key));
      await tester.pumpAndSettle();
      expect(
        find.textContaining('não devolveu a senha desta rede'),
        findsOneWidget,
      );
    });
  });

  group('Configurações Wi-Fi', () {
    const saved = <String, dynamic>{
      'liveIntervalS': 15,
      'backgroundIntervalS': 120,
      'environment': 'walls',
      'roamingRetentionDays': 90,
      'pingPongCount': 6,
      'pingPongWindowMin': 20,
      'apEnvironments': <Object?>[
        <String, dynamic>{'deviceId': 3, 'environment': 'open'},
      ],
    };

    testWidgets('sem carregar, não deixa salvar padrões por cima', (
      tester,
    ) async {
      var online = false;
      final api = FakeApi(<String, FakeHandler>{
        'GET /wifi/settings': (_) => online
            ? saved
            : const FakeFailure(500, <String, dynamic>{'message': 'Caiu.'}),
        'PUT /wifi/settings': (call) => call.json,
      });
      await pumpWithApi(tester, api, const WifiSettingsCard(), scroll: true);
      expect(find.text('Salvar configurações'), findsNothing);
      expect(find.textContaining('Caiu.'), findsOneWidget);
      online = true;
      await tester.tap(find.text('Tentar novamente'));
      await tester.pumpAndSettle();
      await tester.tap(find.text('Salvar configurações'));
      await tester.pumpAndSettle();
      expect(api.callsTo('PUT /wifi/settings').single.json, saved);
    });

    testWidgets('número inválido ou fora do limite é apontado no campo', (
      tester,
    ) async {
      final api = FakeApi(<String, FakeHandler>{
        'GET /wifi/settings': (_) => saved,
        'PUT /wifi/settings': (call) => call.json,
      });
      await pumpWithApi(tester, api, const WifiSettingsCard(), scroll: true);
      Finder field(String label) =>
          find.ancestor(of: find.text(label), matching: find.byType(TextField));
      await tester.enterText(field('Cadência ao vivo (s)').first, '');
      await tester.enterText(field('Segundo plano (s)').first, '10');
      await tester.tap(find.text('Salvar configurações'));
      await tester.pumpAndSettle();
      expect(api.callsTo('PUT /wifi/settings'), isEmpty);
      expect(find.text('Use de 5 a 300.'), findsOneWidget);
      expect(find.text('Use de 60 a 900.'), findsOneWidget);
    });
  });

  group('Base de fabricantes', () {
    testWidgets('mostra a falha de atualizar e a consulta sem resposta', (
      tester,
    ) async {
      final api = FakeApi(<String, FakeHandler>{
        'GET /vendors/status': (_) => <String, dynamic>{
          'entries': 10,
          'builtinEntries': 5,
          'stale': true,
          'sources': <Object?>[],
        },
        'POST /vendors/refresh': (_) => const FakeFailure(
          502,
          <String, dynamic>{'message': 'A IEEE não respondeu.'},
        ),
        'GET /vendors/lookup': (_) => const FakeFailure(500, <String, dynamic>{
          'message': 'Base indisponível.',
        }),
      });
      await pumpWithApi(tester, api, const VendorRegistryCard(), scroll: true);
      await tester.tap(find.text('Atualizar IEEE'));
      await tester.pumpAndSettle();
      expect(find.textContaining('A IEEE não respondeu.'), findsOneWidget);

      await tester.enterText(find.byType(TextField), 'dc:2c');
      await tester.tap(find.text('Consultar'));
      await tester.pumpAndSettle();
      expect(find.textContaining('pelo menos 6 dígitos'), findsOneWidget);

      await tester.enterText(find.byType(TextField), 'dc:2c:6e:00:00:01');
      await tester.tap(find.text('Consultar'));
      await tester.pumpAndSettle();
      expect(find.textContaining('Não foi possível consultar'), findsOneWidget);
      expect(find.textContaining('pelo menos 6 dígitos'), findsNothing);
    });

    testWidgets('sugestão de tipo aparece em português', (tester) async {
      await pumpWithApi(
        tester,
        FakeApi(<String, FakeHandler>{
          'GET /vendors/status': (_) => <String, dynamic>{'entries': 10},
          'GET /vendors/lookup': (_) => <String, dynamic>{
            'vendor': 'MikroTik',
            'source': 'ieee',
            'locallyAdministered': false,
            'hint': <String, dynamic>{'deviceType': 'router', 'confidence': 1},
          },
        }),
        const VendorRegistryCard(),
        scroll: true,
      );
      await tester.enterText(find.byType(TextField), 'dc:2c:6e:00:00:01');
      await tester.tap(find.text('Consultar'));
      await tester.pumpAndSettle();
      expect(find.textContaining('Sugestão de tipo: Roteador'), findsOneWidget);
    });
  });
}
