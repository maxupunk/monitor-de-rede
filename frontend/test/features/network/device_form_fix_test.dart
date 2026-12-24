import 'dart:async';

import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/features/core/models/log_models.dart';
import 'package:netmonitor_app/features/network/models/device_models.dart';
import 'package:netmonitor_app/features/network/widgets/device_form_sheet.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

import 'support/fake_api.dart';

Map<String, dynamic> _saved(FakeCall call) => <String, dynamic>{
  'id': 1,
  'name': 'Borda',
  'type': 'router',
  'status': 'online',
};

FakeApi _api([Map<String, FakeHandler> extra = const {}]) => FakeApi(
  <String, FakeHandler>{
    'GET /sites': (_) => <Object>[
      <String, dynamic>{'id': 3, 'name': 'Matriz'},
    ],
    'GET /networks': (_) => <Object>[
      <String, dynamic>{'id': 7, 'name': 'Escritório', 'cidr': '127.0.0.0/24'},
    ],
    'GET /devices': (_) => <Object>[
      <String, dynamic>{'id': 9, 'name': 'Núcleo', 'type': 'switch'},
    ],
    'GET /devices/systems': (_) => <Object>[],
    'GET /snmp/profiles': (_) => <Object>[],
    'GET /snmp/credentials': (_) => <Object>[],
    'PUT /devices/1': _saved,
    ...extra,
  },
);

const DeviceModel _device = DeviceModel(
  id: 1,
  name: 'Borda',
  type: 'router',
  status: 'online',
  siteId: 3,
  networkId: 7,
  parentId: 9,
  ipAddress: '127.0.0.1',
  vendor: 'MikroTik',
  model: 'RB',
  description: 'Rack 2',
  snmpEnabled: true,
  snmpPollIntervalSeconds: 30,
);

Future<void> _open(
  WidgetTester tester,
  FakeApi api, {
  DeviceModel? existing = _device,
}) async {
  await pumpWithApi(
    tester,
    api,
    Builder(
      builder: (context) => FilledButton(
        onPressed: () =>
            showDeviceFormSheet(context: context, existing: existing),
        child: const Text('abrir'),
      ),
    ),
    size: const Size(1000, 2400),
  );
  await tester.tap(find.text('abrir'));
  await tester.pumpAndSettle();
}

Finder _field(String label) => find.widgetWithText(TextFormField, label);

Future<void> _save(WidgetTester tester) async {
  await tester.ensureVisible(find.text('Salvar alterações'));
  await tester.tap(find.text('Salvar alterações'));
  await tester.pumpAndSettle();
}

void main() {
  testWidgets('apagar fabricante, modelo e observações grava vazio', (
    tester,
  ) async {
    final api = _api();
    await _open(tester, api);
    await tester.enterText(_field('Fabricante'), '');
    await tester.enterText(_field('Modelo'), '');
    await tester.enterText(_field('Observações'), '');
    await tester.pump(const Duration(seconds: 1));
    await _save(tester);
    final body = api.callsTo('PUT /devices/1').single.json;
    expect(body['vendor'], '');
    expect(body['model'], '');
    expect(body['description'], '');
  });

  testWidgets('não oferece campo que o servidor não guarda', (tester) async {
    await _open(tester, _api());
    expect(find.text('Localização física'), findsNothing);
  });

  testWidgets('IP: nome de host é recusado; apagar IP e MAC manda vazio', (
    tester,
  ) async {
    final api = _api();
    await _open(tester, api);
    await tester.enterText(_field('Endereço IP'), 'roteador.local');
    await tester.pump(const Duration(seconds: 1));
    await _save(tester);
    expect(find.textContaining('endereço IP válido'), findsOneWidget);
    expect(api.callsTo('PUT /devices/1'), isEmpty);
    await tester.enterText(_field('Endereço IP'), '');
    await tester.pump(const Duration(seconds: 1));
    await _save(tester);
    final body = api.callsTo('PUT /devices/1').single.json;
    expect(body['ipAddress'], '');
    expect(body['macAddress'], isA<String>());
  });

  testWidgets('intervalo SNMP inválido não vira 60 calado', (tester) async {
    final api = _api();
    await _open(tester, api);
    await tester.enterText(_field('Intervalo (s)'), '0');
    await _save(tester);
    expect(find.textContaining('número inteiro a partir de 1'), findsOneWidget);
    expect(api.callsTo('PUT /devices/1'), isEmpty);
  });

  testWidgets('tipo que esta versão não conhece é preservado', (tester) async {
    final api = _api();
    await _open(
      tester,
      api,
      existing: const DeviceModel(
        id: 1,
        name: 'Borda',
        type: 'balanceador',
        status: 'online',
      ),
    );
    await _save(tester);
    expect(api.callsTo('PUT /devices/1').single.json['type'], 'balanceador');
  });

  testWidgets('site, rede e pai aparecem mesmo chegando depois', (
    tester,
  ) async {
    await _open(tester, _api());
    expect(find.text('Matriz'), findsOneWidget);
    expect(find.textContaining('Escritório'), findsOneWidget);
    expect(find.text('Núcleo'), findsOneWidget);
  });

  testWidgets('identificação automática não prende o botão "Identificar"', (
    tester,
  ) async {
    final pending = <Completer<Object?>>[];
    final api = _api(<String, FakeHandler>{
      'POST /devices/identify': (_) {
        final c = Completer<Object?>();
        pending.add(c);
        return c.future;
      },
    });
    await _open(tester, api);
    await tester.tap(find.text('Identificar'));
    await tester.pump(const Duration(milliseconds: 50));
    await tester.enterText(_field('Modelo'), 'RB5009');
    await tester.pump(const Duration(seconds: 1));
    for (final c in pending) {
      c.complete(<String, dynamic>{});
    }
    await tester.pumpAndSettle();
    final button = tester.widget<OutlinedButton>(
      find.ancestor(
        of: find.text('Identificar'),
        matching: find.byWidgetPredicate((w) => w is OutlinedButton),
      ),
    );
    expect(button.onPressed, isNotNull);
  });

  testWidgets('fabricante do MAC anterior não vence o do novo', (tester) async {
    final first = Completer<Object?>();
    final api = _api(<String, FakeHandler>{
      'GET /vendors/lookup': (call) => call.query['mac'] == 'aaaaaa'
          ? first.future
          : <String, dynamic>{
              'mac': 'bbbbbb',
              'vendor': 'Novo',
              'source': 'ieee',
            },
    });
    await _open(
      tester,
      api,
      existing: const DeviceModel(
        id: 1,
        name: 'x',
        type: 'router',
        status: 'online',
      ),
    );
    await tester.enterText(_field('Endereço MAC'), 'aa:aa:aa');
    await tester.pump(const Duration(milliseconds: 20));
    await tester.enterText(_field('Endereço MAC'), 'bb:bb:bb');
    await tester.pump(const Duration(milliseconds: 20));
    first.complete(<String, dynamic>{
      'mac': 'aaaaaa',
      'vendor': 'Velho',
      'source': 'ieee',
    });
    await tester.pumpAndSettle();
    expect(find.textContaining('OUI: Novo'), findsOneWidget);
  });

  group('dispositivo da VPN', () {
    TextField ipField(WidgetTester tester) => tester.widget<TextField>(
      find.descendant(
        of: find.widgetWithText(TextFormField, 'Endereço IP'),
        matching: find.byType(TextField),
      ),
    );

    DeviceModel vpnDevice(String ip, {String? cidr = '127.8.0.0/24'}) =>
        DeviceModel.fromJson(<String, dynamic>{
          'id': 1,
          'name': 'Filial',
          'type': 'router',
          'status': 'online',
          'ipAddress': ip,
          'vpnPeer': <String, dynamic>{'id': 4, 'networkCidr': ?cidr},
        });

    testWidgets('o IP do túnel não pode ser trocado', (tester) async {
      // O estado ao vivo não pode soltar o campo.
      final device = vpnDevice('127.8.0.5').copyWith(status: 'offline');
      await _open(tester, _api(), existing: device);
      expect(ipField(tester).readOnly, isTrue);
      expect(find.text('IP fixo do túnel VPN'), findsOneWidget);
    });

    testWidgets('sem saber a faixa, o IP continua fixo', (tester) async {
      await _open(tester, _api(), existing: vpnDevice('127.0.0.1', cidr: null));
      expect(ipField(tester).readOnly, isTrue);
      expect(find.textContaining('Fora da faixa'), findsNothing);
    });

    testWidgets('IP de fora da faixa pode ser consertado', (tester) async {
      final api = _api();
      await _open(tester, api, existing: vpnDevice('127.0.0.1'));
      expect(ipField(tester).readOnly, isFalse);
      expect(
        find.textContaining('Fora da faixa da VPN: informe o IP do túnel'),
        findsOneWidget,
      );
      await tester.enterText(_field('Endereço IP'), '127.8.0.5');
      await tester.pumpAndSettle();
      expect(find.textContaining('Fora da faixa'), findsNothing);
      // Digitar o certo não trava o campo antes de salvar.
      expect(ipField(tester).readOnly, isFalse);
      await _save(tester);
      expect(
        api.callsTo('PUT /devices/1').single.json['ipAddress'],
        '127.8.0.5',
      );
    });

    testWidgets('a recusa do servidor aparece no formulário', (tester) async {
      const reason = 'O IP precisa estar na faixa da VPN.';
      await _open(
        tester,
        _api(<String, FakeHandler>{
          'PUT /devices/1': (_) =>
              const FakeFailure(422, <String, dynamic>{'message': reason}),
        }),
        existing: vpnDevice('127.0.0.1'),
      );
      await _save(tester);
      expect(find.text(reason), findsOneWidget);
      expect(find.text('Salvar alterações'), findsOneWidget);
    });

    testWidgets('sem túnel, o IP continua editável', (tester) async {
      await _open(tester, _api());
      expect(ipField(tester).readOnly, isFalse);
      expect(find.text('IP fixo do túnel VPN'), findsNothing);
    });
  });

  testWidgets('sem ser administrador, o Syslog só aceita o login na hora', (
    tester,
  ) async {
    await pumpWithApi(
      tester,
      _api(),
      DeviceSyslogSetupPanel(
        enabled: true,
        loading: false,
        accessMethod: SyslogAccessMethod.oneTimePassword,
        canUseSavedAccess: false,
        onToggle: (_) {},
      ),
      scroll: true,
    );
    expect(find.text('Chave SSH dedicada'), findsNothing);
    expect(find.textContaining('é só para o administrador'), findsOneWidget);
    expect(find.text('Protocolo'), findsOneWidget);
  });

  group('resultado do Syslog automático', () {
    Future<void> show(WidgetTester tester, {required bool confirmed}) =>
        pumpWithApi(
          tester,
          _api(),
          DeviceSyslogSetupPanel(
            enabled: true,
            loading: false,
            onToggle: (_) {},
            provisionResult: ProvisionLoggingResponse(confirmed: confirmed),
          ),
          scroll: true,
        );

    testWidgets('sem log recebido, avisa em vez de dar por certo', (
      tester,
    ) async {
      await show(tester, confirmed: false);
      final message = find.text(syslogNotConfirmedMessage);
      expect(message, findsOneWidget);
      final panel = tester.widget<NestedPanel>(
        find.ancestor(of: message, matching: find.byType(NestedPanel)).first,
      );
      expect(panel.tone, SemanticTone.warning);
    });

    testWidgets('com log recebido, confirma', (tester) async {
      await show(tester, confirmed: true);
      expect(find.text('Syslog configurado e confirmado!'), findsOneWidget);
      expect(find.text(syslogNotConfirmedMessage), findsNothing);
    });
  });
}
