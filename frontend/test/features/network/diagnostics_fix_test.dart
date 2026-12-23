import 'dart:async';

import 'package:dio/dio.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/network/api_client.dart';
import 'package:netmonitor_app/features/network/providers/diagnostics_provider.dart';
import 'package:netmonitor_app/features/network/widgets/diagnostics_dialogs.dart';
import 'package:netmonitor_app/features/network/widgets/dns_widgets.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

import 'support/fake_api.dart';

typedef _Json = Map<String, dynamic>;

/// Serviço cujo stream o teste alimenta à mão.
class _StreamService extends DiagnosticsService {
  _StreamService()
    : super(
        ApiClient(
          baseUrlProvider: () => 'http://127.0.0.1:1',
          tokenProvider: () => null,
          onUnauthorized: () {},
          dio: Dio(),
        ),
      );

  late StreamController<_Json> events;
  List<int>? scannedPorts;

  Stream<_Json> _open(void Function(VoidCallback)? onCancel) {
    events = StreamController<_Json>();
    // Fechar o cliente HTTP derruba a leitura, como no aplicativo.
    onCancel?.call(() {
      events
        ..addError(const NetworkException())
        ..close();
    });
    return events.stream;
  }

  @override
  Stream<_Json> streamTraceroute({
    required String host,
    int maxHops = 30,
    int timeoutMs = 2000,
    int probesPerHop = 3,
    void Function(VoidCallback cancel)? onCancelAvailable,
  }) => _open(onCancelAvailable);

  @override
  Stream<_Json> streamPortScan({
    required String host,
    required String protocol,
    required List<int> ports,
    String profile = 'fast',
    int? timeoutMs,
    void Function(VoidCallback cancel)? onCancelAvailable,
  }) {
    scannedPorts = ports;
    return _open(onCancelAvailable);
  }

  @override
  Stream<_Json> streamWanSpeedTest({
    String mode = 'medium',
    void Function(VoidCallback cancel)? onCancelAvailable,
  }) => _open(onCancelAvailable);

  @override
  Stream<_Json> streamPlaybook({
    required String playbookType,
    String? target,
    int? deviceId,
    void Function(VoidCallback cancel)? onCancelAvailable,
  }) => _open(onCancelAvailable);
}

Future<ProviderContainer> _openDialog(
  WidgetTester tester,
  void Function(BuildContext) open, {
  _StreamService? service,
  FakeApi? api,
}) async {
  final container = await pumpWithApi(
    tester,
    api ?? FakeApi(<String, FakeHandler>{}),
    Builder(
      builder: (context) => FilledButton(
        onPressed: () => open(context),
        child: const Text('abrir'),
      ),
    ),
    size: const Size(1000, 1600),
    overrides: [
      if (service != null)
        diagnosticsServiceProvider.overrideWithValue(service),
    ],
  );
  await tester.tap(find.text('abrir'));
  await tester.pumpAndSettle();
  return container;
}

Future<void> _emit(WidgetTester tester, _StreamService s, _Json event) async {
  s.events.add(event);
  await tester.pump();
  await tester.pump(const Duration(milliseconds: 50));
}

const _Json _hop = <String, dynamic>{
  'type': 'hop',
  'hop': 1,
  'ip': null,
  'rttMs': <Object?>[null],
  'avgRttMs': null,
  'status': 'timeout',
};

void main() {
  group('traceroute', () {
    testWidgets('queda no meio não parece rota concluída', (tester) async {
      final s = _StreamService();
      await _openDialog(tester, showTracerouteDialog, service: s);
      await tester.tap(find.text('Iniciar Traceroute'));
      await tester.pump();
      await _emit(tester, s, _hop);
      unawaited(s.events.close());
      await tester.pumpAndSettle();
      expect(find.textContaining('antes do fim'), findsOneWidget);
      expect(find.text('Sem resposta'), findsOneWidget);
    });

    testWidgets('parar diz que foi interrompido, não erro de conexão', (
      tester,
    ) async {
      final s = _StreamService();
      await _openDialog(tester, showTracerouteDialog, service: s);
      await tester.tap(find.text('Iniciar Traceroute'));
      await tester.pump();
      await _emit(tester, s, _hop);
      await tester.tap(find.text('Parar'));
      await tester.pumpAndSettle();
      expect(find.textContaining('Interrompido por você'), findsOneWidget);
      expect(find.textContaining('conexão'), findsNothing);
      expect(find.text('Iniciar Traceroute'), findsOneWidget);
    });

    testWidgets('o resultado diz de qual destino é e pode ser copiado', (
      tester,
    ) async {
      final s = _StreamService();
      await _openDialog(
        tester,
        (c) => showTracerouteDialog(c, initialHost: '127.0.0.1'),
        service: s,
      );
      await tester.tap(find.text('Iniciar Traceroute'));
      await tester.pump();
      await _emit(tester, s, _hop);
      await _emit(tester, s, <String, dynamic>{
        ..._hop,
        'hop': 2,
        'ip': '127.0.0.9',
        'status': 'unreachable',
      });
      await _emit(tester, s, <String, dynamic>{'type': 'done'});
      unawaited(s.events.close());
      await tester.pumpAndSettle();
      await tester.enterText(find.byType(TextField).first, 'outro');
      await tester.pumpAndSettle();
      expect(find.text('Rota até 127.0.0.1'), findsOneWidget);
      expect(find.text('Inalcançável'), findsOneWidget);
      expect(find.text('Copiar resultado'), findsOneWidget);
      expect(find.textContaining('antes do fim'), findsNothing);
    });
  });

  group('portas', () {
    Future<_StreamService> open(WidgetTester tester, {String? host}) async {
      final s = _StreamService();
      await _openDialog(
        tester,
        (c) => showPortScanDialog(c, initialHost: host ?? '127.0.0.1'),
        service: s,
      );
      return s;
    }

    Finder ports() => find.byType(TextField).at(1);

    testWidgets('avisa a porta inválida em vez de descartar', (tester) async {
      final s = await open(tester);
      await tester.enterText(ports(), '80, 99999, abc');
      await tester.tap(find.text('Iniciar varredura'));
      await tester.pump();
      expect(find.textContaining('Não entendi: 99999, abc'), findsOneWidget);
      expect(s.scannedPorts, isNull);
    });

    testWidgets('faixa grande vai inteira', (tester) async {
      final s = await open(tester);
      await tester.enterText(ports(), '1-2000');
      await tester.tap(find.text('Iniciar varredura'));
      await tester.pump();
      expect(s.scannedPorts, hasLength(2000));
      unawaited(s.events.close());
      await tester.pumpAndSettle();
    });

    testWidgets('nome de host é recusado antes do envio', (tester) async {
      final s = await open(tester, host: 'servidor.local');
      await tester.tap(find.text('Iniciar varredura'));
      await tester.pump();
      expect(find.textContaining('endereço IP'), findsWidgets);
      expect(s.scannedPorts, isNull);
    });

    testWidgets('estado em português e "apenas abertas" vazio explica', (
      tester,
    ) async {
      final s = await open(tester);
      await tester.tap(find.text('Iniciar varredura'));
      await tester.pump();
      await _emit(tester, s, <String, dynamic>{
        'type': 'result',
        'port': 80,
        'protocol': 'tcp',
        'status': 'closed',
        'latencyMs': 1,
      });
      await _emit(tester, s, <String, dynamic>{'type': 'done'});
      unawaited(s.events.close());
      await tester.pumpAndSettle();
      expect(find.text('Fechada'), findsOneWidget);
      await tester.tap(find.textContaining('Apenas abertas'));
      await tester.pumpAndSettle();
      expect(find.textContaining('Nenhuma porta aberta'), findsOneWidget);
    });
  });

  group('velocidade', () {
    testWidgets('progresso final sem valores não apaga o que foi medido', (
      tester,
    ) async {
      final s = _StreamService();
      await _openDialog(tester, showSpeedTestDialog, service: s);
      expect(find.textContaining('usa a internet'), findsOneWidget);
      await tester.tap(find.text('Iniciar teste'));
      await tester.pump();
      await _emit(tester, s, <String, dynamic>{
        'type': 'progress',
        'phase': 'upload',
        'progressPct': 80,
        'downloadMbps': 90,
        'pingMs': 7,
      });
      expect(find.textContaining('Medindo envio'), findsOneWidget);
      await _emit(tester, s, <String, dynamic>{
        'type': 'error',
        'message': 'O envio falhou',
      });
      await _emit(tester, s, <String, dynamic>{
        'type': 'progress',
        'phase': 'done',
        'progressPct': 100,
      });
      unawaited(s.events.close());
      await tester.pumpAndSettle();
      final download = tester
          .widgetList<KpiCard>(find.byType(KpiCard))
          .firstWhere((k) => k.label == 'Download');
      expect(download.value, isNot('—'));
      expect(find.text('O envio falhou'), findsOneWidget);
    });

    testWidgets('trocar de internet para rede local limpa o resultado', (
      tester,
    ) async {
      final s = _StreamService();
      await _openDialog(tester, showSpeedTestDialog, service: s);
      await tester.tap(find.text('Iniciar teste'));
      await tester.pump();
      await _emit(tester, s, <String, dynamic>{
        'type': 'complete',
        'result': <String, dynamic>{
          'pingMs': 7,
          'jitterMs': 1,
          'downloadMbps': 90,
          'uploadMbps': 40,
        },
      });
      unawaited(s.events.close());
      await tester.pumpAndSettle();
      expect(find.byType(KpiCard), findsWidgets);
      await tester.tap(find.text('Rede Local (LAN)'));
      await tester.pumpAndSettle();
      expect(find.byType(KpiCard), findsNothing);
    });
  });

  group('playbook', () {
    testWidgets('trocar o tipo limpa o veredito anterior', (tester) async {
      final s = _StreamService();
      await _openDialog(tester, showDiagnosticPlaybookDialog, service: s);
      await tester.tap(find.text('Executar Playbook'));
      await tester.pump();
      await _emit(tester, s, <String, dynamic>{
        'type': 'summary',
        'summary': <String, dynamic>{
          'status': 'success',
          'diagnosis': 'Tudo certo',
        },
      });
      await _emit(tester, s, <String, dynamic>{'type': 'done'});
      unawaited(s.events.close());
      await tester.pumpAndSettle();
      expect(find.textContaining('Tudo certo'), findsOneWidget);
      expect(find.text('Copiar resultado'), findsOneWidget);
      await tester.tap(find.textContaining('Saúde da Internet'));
      await tester.pumpAndSettle();
      await tester.tap(find.textContaining('Alcance e Saúde').last);
      await tester.pumpAndSettle();
      expect(find.textContaining('Tudo certo'), findsNothing);
      await tester.enterText(find.byType(TextField).first, 'nome.local');
      await tester.tap(find.text('Executar Playbook'));
      await tester.pump();
      expect(find.textContaining('endereço IP válido'), findsOneWidget);
    });
  });

  testWidgets('ping sem nenhuma resposta aparece como falha', (tester) async {
    await _openDialog(
      tester,
      (c) => showQuickPingDialog(c, deviceId: 1, deviceName: 'x'),
      api: FakeApi(<String, FakeHandler>{
        'POST /diagnostics/quick-ping': (_) => <String, dynamic>{
          'target': '127.0.0.1',
          'sent': 4,
          'samples': 0,
          'lossPct': 100,
          'verdict': 'Sem resposta',
        },
      }),
    );
    final panel = tester.widget<NestedPanel>(
      find.ancestor(
        of: find.text('Sem resposta'),
        matching: find.byType(NestedPanel),
      ),
    );
    expect(panel.tone, SemanticTone.error);
  });

  group('SNMP', () {
    testWidgets('novo teste não deixa o resultado do alvo anterior', (
      tester,
    ) async {
      var fail = false;
      await _openDialog(
        tester,
        (c) => showSnmpTestDialog(c, initialHost: '127.0.0.1'),
        api: FakeApi(<String, FakeHandler>{
          'GET /snmp/credentials': (_) => <Object>[],
          'POST /snmp/test': (_) => fail
              ? const FakeOffline()
              : <String, dynamic>{
                  'success': true,
                  'system': <String, dynamic>{'sysName': 'alvo-antigo'},
                },
          'POST /snmp/interfaces-query': (_) => <Object>[],
        }),
      );
      await tester.tap(find.text('Testar SNMP'));
      await tester.pumpAndSettle();
      expect(find.text('alvo-antigo'), findsOneWidget);
      fail = true;
      await tester.tap(find.text('Testar SNMP'));
      await tester.pumpAndSettle();
      expect(find.text('alvo-antigo'), findsNothing);
    });

    testWidgets('falha ao aplicar monitores aparece no diálogo', (
      tester,
    ) async {
      await _openDialog(
        tester,
        (c) => showSnmpScanDialog(c, deviceId: 1, deviceName: 'x'),
        api: FakeApi(<String, FakeHandler>{
          'POST /devices/1/snmp/scan': (_) => <String, dynamic>{
            'snmpResponded': true,
            'interfaces': <Object>[],
            'sensors': <Object>[],
          },
          'POST /devices/1/snmp/apply-monitors': (_) => const FakeFailure(
            422,
            <String, dynamic>{'message': 'Sensor recusado'},
          ),
        }),
      );
      await tester.ensureVisible(find.text('Aplicar monitores SNMP'));
      await tester.tap(find.text('Aplicar monitores SNMP'));
      await tester.pumpAndSettle();
      expect(find.textContaining('Sensor recusado'), findsOneWidget);
    });

    testWidgets('perfil: falha mantém o que foi digitado; excluir confirma', (
      tester,
    ) async {
      final api = FakeApi(<String, FakeHandler>{
        'GET /snmp/profiles': (_) => <Object>[
          <String, dynamic>{
            'id': 'meu',
            'name': 'Meu perfil',
            'vendor': 'X',
            'isBuiltin': false,
          },
        ],
        'POST /snmp/profiles': (_) =>
            const FakeFailure(422, <String, dynamic>{'message': 'ID já usado'}),
        'DELETE /snmp/profiles/meu': (_) => const FakeFailure(
          409,
          <String, dynamic>{'message': 'Perfil em uso'},
        ),
      });
      await _openDialog(tester, showSnmpProfilesDialog, api: api);
      await tester.tap(find.text('Novo perfil'));
      await tester.pumpAndSettle();
      await tester.tap(find.text('Salvar perfil'));
      await tester.pumpAndSettle();
      expect(find.textContaining('Informe o ID e o nome'), findsOneWidget);
      await tester.enterText(find.byType(TextField).at(0), 'slug');
      await tester.enterText(find.byType(TextField).at(1), 'Nome novo');
      await tester.tap(find.text('Salvar perfil'));
      await tester.pumpAndSettle();
      expect(find.textContaining('ID já usado'), findsOneWidget);
      expect(find.text('Nome novo'), findsOneWidget);
      await tester.tap(find.byTooltip('Excluir perfil'));
      await tester.pumpAndSettle();
      expect(api.callsTo('DELETE /snmp/profiles/meu'), isEmpty);
      await tester.tap(find.widgetWithText(FilledButton, 'Excluir'));
      await tester.pumpAndSettle();
      expect(find.textContaining('Perfil em uso'), findsOneWidget);
    });
  });

  group('DNS', () {
    test('período antigo não vence o novo', () async {
      final slow = Completer<Object?>();
      final c = containerWithApi(
        FakeApi(<String, FakeHandler>{
          'GET /dns/performance': (call) => call.query['hours'] == '6'
              ? slow.future
              : <String, dynamic>{'windowHours': 168, 'monitorCount': 2},
        }),
      );
      final n = c.read(dnsPerformanceProvider.notifier);
      final old = n.fetchPerformance(hours: 6);
      await n.fetchPerformance(hours: 168);
      slow.complete(<String, dynamic>{'windowHours': 6, 'monitorCount': 9});
      await old;
      expect(c.read(dnsPerformanceProvider).windowHours, 168);
    });

    testWidgets('falha do benchmark aparece no cartão', (tester) async {
      await pumpWithApi(
        tester,
        FakeApi(<String, FakeHandler>{
          'GET /dns/performance': (_) => <String, dynamic>{},
          'POST /dns/benchmark': (_) => const FakeFailure(
            422,
            <String, dynamic>{'message': 'Sem servidor DNS'},
          ),
        }),
        const DnsLatencyCard(),
        scroll: true,
      );
      await tester.tap(find.byTooltip('Benchmark ao vivo'));
      await tester.pumpAndSettle();
      expect(find.textContaining('Sem servidor DNS'), findsOneWidget);
    });

    testWidgets('servidor DNS: erro ao salvar, campo vazio e exclusão', (
      tester,
    ) async {
      final api = FakeApi(<String, FakeHandler>{
        'GET /dns/servers': (_) => <Object>[
          <String, dynamic>{'id': 1, 'name': 'Um', 'address': '1.1.1.1'},
        ],
        'POST /dns/servers': (_) => const FakeFailure(422, <String, dynamic>{
          'message': 'Endereço repetido',
        }),
        'DELETE /dns/servers/1': (_) => <String, dynamic>{},
      });
      await _openDialog(tester, showDnsServersDialog, api: api);
      await tester.tap(find.text('Adicionar DNS'));
      await tester.pumpAndSettle();
      expect(
        find.textContaining('Informe o nome e o endereço'),
        findsOneWidget,
      );
      await tester.enterText(find.byType(TextField).at(0), 'Dois');
      await tester.enterText(find.byType(TextField).at(1), '1.1.1.1');
      await tester.tap(find.text('Adicionar DNS'));
      await tester.pumpAndSettle();
      expect(find.textContaining('Endereço repetido'), findsOneWidget);
      await tester.tap(find.byTooltip('Excluir'));
      await tester.pumpAndSettle();
      expect(api.callsTo('DELETE /dns/servers/1'), isEmpty);
      await tester.tap(find.widgetWithText(FilledButton, 'Excluir'));
      await tester.pumpAndSettle();
      expect(api.callsTo('DELETE /dns/servers/1'), hasLength(1));
    });

    testWidgets('lote: falha aparece no diálogo', (tester) async {
      await _openDialog(
        tester,
        showDnsBatchMonitorDialog,
        api: FakeApi(<String, FakeHandler>{
          'GET /dns/servers': (_) => <Object>[
            <String, dynamic>{'id': 1, 'name': 'Um', 'address': '1.1.1.1'},
          ],
          'POST /dns/provision': (_) => const FakeFailure(
            422,
            <String, dynamic>{'message': 'Domínio inválido'},
          ),
        }),
      );
      await tester.ensureVisible(find.text('Provisionar monitores'));
      await tester.tap(find.text('Provisionar monitores'));
      await tester.pumpAndSettle();
      expect(find.textContaining('Domínio inválido'), findsOneWidget);
    });
  });
}
