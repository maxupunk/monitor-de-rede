import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/features/core/models/monitor_models.dart';
import 'package:netmonitor_app/features/core/presentation/monitors/monitor_form_sheet.dart';

import 'support/fake_core_api.dart';

Map<String, dynamic> _monitor(
  String type,
  Map<String, dynamic> configuration, {
  int? deviceId,
  int? probeId,
  String target = '127.0.0.1',
  int? retryCount = 2,
}) => <String, dynamic>{
  'id': 5,
  'name': 'Meu monitor',
  'type': type,
  'target': target,
  'deviceId': deviceId,
  'probeId': probeId,
  'configuration': configuration,
  'intervalSeconds': 60,
  'retryCount': retryCount,
  'status': 'up',
  'enabled': true,
};

FakeCoreApi _api({Object? Function(FakeCall)? interfaces}) => FakeCoreApi(
  <String, Object? Function(FakeCall)>{
    'GET /devices': (_) => <Object>[
      <String, dynamic>{'id': 2, 'name': 'Roteador', 'ipAddress': '127.0.0.2'},
    ],
    'GET /probes': (_) => <Object>[
      <String, dynamic>{'id': 7, 'name': 'Agente A', 'status': 'online'},
    ],
    'GET /devices/2/interfaces': interfaces ?? (_) => <Object>[],
    'POST /monitors': (call) => _monitor('ping', const <String, dynamic>{}),
    'PUT /monitors/5': (call) => _monitor('ping', const <String, dynamic>{}),
  },
);

Future<void> _open(
  WidgetTester tester,
  FakeCoreApi api, {
  Map<String, dynamic>? existing,
  Size size = const Size(1280, 1800),
}) async {
  await pumpCore(
    tester,
    coreContainer(api),
    Consumer(
      builder: (context, ref, _) => FilledButton(
        onPressed: () => showMonitorFormSheet(
          context: context,
          ref: ref,
          existing: existing == null ? null : MonitorModel.fromJson(existing),
        ),
        child: const Text('Abrir'),
      ),
    ),
    size: size,
  );
  await tester.tap(find.text('Abrir'));
  await tester.pumpAndSettle();
}

Future<void> _pick(WidgetTester tester, String current, String next) async {
  await tester.tap(find.text(current).last);
  await tester.pumpAndSettle();
  await tester.tap(find.text(next).last);
  await tester.pumpAndSettle();
}

Future<void> _type(WidgetTester tester, String label, String text) async {
  await tester.enterText(find.widgetWithText(TextFormField, label), text);
  await tester.pumpAndSettle();
}

Map<String, dynamic> _config(Map<dynamic, dynamic> body) =>
    (body['configuration'] as Map).cast<String, dynamic>();

void main() {
  testWidgets('não oferece tipos que a central não sabe executar', (
    tester,
  ) async {
    await _open(tester, _api());
    await tester.tap(find.text('Ping (ICMP)'));
    await tester.pumpAndSettle();
    expect(find.text('SSL / Certificado'), findsNothing);
    expect(find.text('Varredura de Portas'), findsNothing);
    expect(find.text('Recursos do Host'), findsWidgets);
  });

  testWidgets('novo monitor usa os padrões da central', (tester) async {
    final api = _api();
    await _open(tester, api);
    await _type(tester, 'Nome do monitor', 'Roteador');
    await _type(tester, 'Alvo (IP ou hostname)', '127.0.0.1');
    await tester.tap(find.text('Criar monitor'));
    await tester.pumpAndSettle();
    final body = api.to('POST /monitors').single.body! as Map;
    expect(body.containsKey('intervalSeconds'), isFalse);
    expect(body.containsKey('timeoutSeconds'), isFalse);
    expect(body['retryCount'], 3);
  });

  testWidgets('SNMP por OID envia a medida que a central conhece', (
    tester,
  ) async {
    final api = _api();
    await _open(tester, api);
    await _type(tester, 'Nome do monitor', 'Sensor');
    await _type(tester, 'Alvo (IP ou hostname)', '127.0.0.1');
    await _pick(tester, 'Ping (ICMP)', 'SNMP');
    await _pick(tester, 'Tempo ligado (uptime)', 'Valor de um OID');
    await tester.tap(find.text('Criar monitor'));
    await tester.pumpAndSettle();
    expect(api.to('POST /monitors'), isEmpty, reason: 'OID é obrigatório');
    await _type(tester, 'OID SNMP', '1.3.6.1.2.1.1.3.0');
    await tester.tap(find.text('Criar monitor'));
    await tester.pumpAndSettle();
    final config = _config(api.to('POST /monitors').single.body! as Map);
    expect(config['metric'], 'sensor');
    expect(config['oid'], '1.3.6.1.2.1.1.3.0');
  });

  testWidgets('SNMP do dispositivo segue o intervalo dele', (tester) async {
    final api = _api();
    await _open(
      tester,
      api,
      existing: _monitor('snmp', <String, dynamic>{
        'metric': 'cpu_usage',
        'host': '127.0.0.2',
      }, deviceId: 2),
    );
    expect(find.text('Intervalo (s)'), findsNothing);
    await tester.tap(find.text('Salvar alterações'));
    await tester.pumpAndSettle();
    final body = api.to('PUT /monitors/5').single.body! as Map;
    expect(body.containsKey('intervalSeconds'), isFalse);
  });

  testWidgets('interface salva continua escolhida se a lista não vier', (
    tester,
  ) async {
    final api = _api(interfaces: (_) => const FakeFailure('SNMP não responde'));
    await _open(
      tester,
      api,
      existing: _monitor('snmp', <String, dynamic>{
        'mode': 'interface',
        'ifIndex': 3,
        'ifName': 'ether3',
        'host': '127.0.0.2',
      }, deviceId: 2),
    );
    expect(find.text('ether3'), findsWidgets);
    expect(find.textContaining('SNMP não responde'), findsOneWidget);
    await tester.tap(find.text('Salvar alterações'));
    await tester.pumpAndSettle();
    final config = _config(api.to('PUT /monitors/5').single.body! as Map);
    expect(config['metric'], 'interface_status');
    expect(config['ifIndex'], 3);
    expect(config['ifName'], 'ether3');
  });

  testWidgets('estado de interface sem interface escolhida não salva', (
    tester,
  ) async {
    final api = _api();
    await _open(
      tester,
      api,
      existing: _monitor('snmp', <String, dynamic>{
        'metric': 'interface_status',
        'host': '127.0.0.2',
      }, deviceId: 2),
    );
    await tester.tap(find.text('Salvar alterações'));
    await tester.pumpAndSettle();
    expect(api.to('PUT /monitors/5'), isEmpty);
    expect(find.text('Escolha a interface.'), findsOneWidget);
  });

  testWidgets('HTTP: os códigos aceitos são os que a central confere', (
    tester,
  ) async {
    final api = _api();
    await _open(
      tester,
      api,
      existing: _monitor('http', <String, dynamic>{
        'url': 'http://127.0.0.1/',
        'expectedStatus': 401,
      }, target: 'http://127.0.0.1/'),
    );
    await _type(tester, 'Códigos HTTP aceitos', '200, abc');
    await tester.tap(find.text('Salvar alterações'));
    await tester.pumpAndSettle();
    expect(api.to('PUT /monitors/5'), isEmpty);
    await _type(tester, 'Códigos HTTP aceitos', '200, 401');
    await tester.tap(find.text('Salvar alterações'));
    await tester.pumpAndSettle();
    final config = _config(api.to('PUT /monitors/5').single.body! as Map);
    expect(config['acceptedStatusCodes'], <int>[200, 401]);
    expect(config.containsKey('expectedStatus'), isFalse);
  });

  testWidgets('HTTP: salvar sem mexer mantém o código esperado', (
    tester,
  ) async {
    final api = _api();
    await _open(
      tester,
      api,
      existing: _monitor('http', <String, dynamic>{
        'url': 'http://127.0.0.1/',
        'expectedStatus': 401,
      }, target: 'http://127.0.0.1/'),
    );
    await tester.tap(find.text('Salvar alterações'));
    await tester.pumpAndSettle();
    final config = _config(api.to('PUT /monitors/5').single.body! as Map);
    expect(config['acceptedStatusCodes'], <int>[401]);
  });

  testWidgets('tentativas acima do teto da central voltam para ele', (
    tester,
  ) async {
    final api = _api();
    await _open(
      tester,
      api,
      existing: _monitor('ping', <String, dynamic>{
        'host': '127.0.0.2',
      }, retryCount: 9),
    );
    await tester.tap(find.text('Salvar alterações'));
    await tester.pumpAndSettle();
    expect((api.to('PUT /monitors/5').single.body! as Map)['retryCount'], 5);
  });

  testWidgets('trocar o tipo não carrega o alvo do tipo antigo', (
    tester,
  ) async {
    final api = _api();
    await _open(
      tester,
      api,
      existing: _monitor('http', <String, dynamic>{
        'url': 'http://127.0.0.1/saude',
      }, target: 'http://127.0.0.1/saude'),
    );
    await _pick(tester, 'HTTP', 'TCP (Porta)');
    await _type(tester, 'Alvo (IP ou hostname)', '127.0.0.9');
    await tester.tap(find.text('Salvar alterações'));
    await tester.pumpAndSettle();
    expect(api.to('PUT /monitors/5'), isEmpty, reason: 'TCP exige a porta');
    await _type(tester, 'Porta', '22');
    await tester.tap(find.text('Salvar alterações'));
    await tester.pumpAndSettle();
    final config = _config(api.to('PUT /monitors/5').single.body! as Map);
    expect(config, <String, dynamic>{'host': '127.0.0.9', 'port': 22});
  });

  testWidgets('DNS consulta o domínio digitado, não google.com', (
    tester,
  ) async {
    final api = _api();
    await _open(tester, api);
    await _type(tester, 'Nome do monitor', 'DNS');
    await _pick(tester, 'Ping (ICMP)', 'DNS');
    await _type(tester, 'Domínio a consultar', 'interno.local');
    await _type(tester, 'Servidor DNS (opcional)', '127.0.0.1');
    await tester.tap(find.text('Criar monitor'));
    await tester.pumpAndSettle();
    final config = _config(api.to('POST /monitors').single.body! as Map);
    expect(config['domain'], 'interno.local');
    expect(config['dnsServer'], '127.0.0.1');
  });

  testWidgets('recursos do host não pede alvo e envia os limites', (
    tester,
  ) async {
    final api = _api();
    await _open(tester, api);
    await _type(tester, 'Nome do monitor', 'Servidor');
    await _pick(tester, 'Ping (ICMP)', 'Recursos do Host');
    expect(find.text('Alvo (IP ou hostname)'), findsNothing);
    await _type(tester, 'CPU', '80,5');
    await tester.tap(find.text('Criar monitor'));
    await tester.pumpAndSettle();
    final config = _config(api.to('POST /monitors').single.body! as Map);
    expect(config['cpuMaxPercent'], 80.5);
    expect(config['memoryMaxPercent'], 90);
  });

  testWidgets('monitor da central só deixa mudar o intervalo', (tester) async {
    final api = _api();
    await _open(
      tester,
      api,
      existing: _monitor(
        'system_health',
        const <String, dynamic>{},
        target: '',
        retryCount: 0,
      ),
    );
    expect(find.text('Alvo (IP ou hostname)'), findsNothing);
    await _type(tester, 'Intervalo (s)', '120');
    await tester.tap(find.text('Salvar alterações'));
    await tester.pumpAndSettle();
    expect(api.to('PUT /monitors/5').single.body, <String, dynamic>{
      'intervalSeconds': 120,
    });
  });

  testWidgets('editar pode desvincular o dispositivo e voltar à central', (
    tester,
  ) async {
    final api = _api();
    await _open(
      tester,
      api,
      existing: _monitor(
        'ping',
        <String, dynamic>{'host': '127.0.0.2'},
        deviceId: 2,
        probeId: 7,
      ),
    );
    await _pick(tester, 'Roteador (127.0.0.2)', 'Sem vínculo');
    await _pick(tester, 'Agente A', 'Central (execução local)');
    await tester.tap(find.text('Salvar alterações'));
    await tester.pumpAndSettle();
    final body = api.to('PUT /monitors/5').single.body! as Map;
    // O nulo explícito é o que desvincula na central.
    expect(body.containsKey('deviceId'), isTrue);
    expect(body['deviceId'], isNull);
    expect(body.containsKey('probeId'), isTrue);
    expect(body['probeId'], isNull);
  });

  testWidgets('cabe em 360 px com os campos de SNMP', (tester) async {
    await _open(
      tester,
      _api(),
      size: const Size(360, 800),
      existing: _monitor('snmp', <String, dynamic>{
        'metric': 'interface_traffic',
        'ifIndex': 3,
        'ifName': 'ether3-uplink-com-um-nome-bem-comprido',
        'host': '127.0.0.2',
      }, deviceId: 2),
    );
    expect(tester.takeException(), isNull);
  });
}
