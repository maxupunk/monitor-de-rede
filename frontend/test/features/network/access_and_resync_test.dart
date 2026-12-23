import 'dart:async';

import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/areas/area_models.dart';
import 'package:netmonitor_app/core/auth/area_access.dart';
import 'package:netmonitor_app/core/auth/auth_state.dart';
import 'package:netmonitor_app/core/network/sse_client.dart';
import 'package:netmonitor_app/core/realtime/sse_service.dart';
import 'package:netmonitor_app/features/network/pages/device_detail_page.dart';
import 'package:netmonitor_app/features/network/pages/devices_page.dart';
import 'package:netmonitor_app/features/network/pages/networks_page.dart';
import 'package:netmonitor_app/features/network/pages/probes_page.dart';
import 'package:netmonitor_app/features/network/providers/devices_provider.dart';
import 'package:netmonitor_app/features/network/providers/sites_networks_provider.dart';
import 'package:netmonitor_app/features/network/providers/wifi_provider.dart';
import 'package:netmonitor_app/features/network/widgets/diagnostics_dialogs.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';

import 'support/fake_api.dart';

const FakeFailure _denied = FakeFailure(403, <String, dynamic>{
  'message': 'Sem acesso à área Rede.',
});

Map<String, dynamic> _device({String status = 'online'}) => <String, dynamic>{
  'id': 1,
  'name': 'Borda',
  'type': 'router',
  'status': status,
  'ipAddress': '127.0.0.1',
  'snmpEnabled': true,
};

FakeApi _api([
  Map<String, FakeHandler> extra = const <String, FakeHandler>{},
]) => FakeApi(<String, FakeHandler>{
  'GET /devices': (_) => <Object>[_device()],
  'GET /devices/1': (_) => _device(),
  'GET /devices/1/interfaces': (_) => <Object>[],
  'GET /devices/1/monitors': (_) => <Object>[],
  'GET /devices/1/metrics': (_) => <Object>[],
  'GET /devices/1/events': (_) => <Object>[],
  'GET /devices/1/capabilities': (_) => <String, dynamic>{'deviceId': 1},
  'GET /networks': (_) => <Object>[],
  'GET /sites': (_) => <Object>[],
  ...extra,
});

/// Um papel no Núcleo e outro (ou nenhum) na área Rede.
class _Auth extends AuthNotifier {
  _Auth(this.core, [this.network]);

  final UserRole core;
  final UserRole? network;

  @override
  AuthState build() => AuthState(
    token: 'jwt',
    user: AuthUser(
      id: 2,
      email: 'b@local',
      role: core,
      areaRoles: <ProductArea, UserRole>{ProductArea.network: ?network},
    ),
  );
}

class _ManualSse extends SseService {
  @override
  RealtimeState build() =>
      const RealtimeState(connectionState: SseConnectionState.connected);

  void to(SseConnectionState next) =>
      state = state.copyWith(connectionState: next);
}

Future<ProviderContainer> _open(
  WidgetTester tester,
  FakeApi api,
  Widget child, {
  UserRole core = UserRole.viewer,
  UserRole? network,
  Size size = const Size(1280, 900),
}) => pumpWithApi(
  tester,
  api,
  child,
  size: size,
  auth: () => _Auth(core, network),
);

void main() {
  group('sem acesso à área Rede', () {
    testWidgets('o dispositivo abre sem aviso de falha nem aba recusada', (
      tester,
    ) async {
      final api = _api(<String, FakeHandler>{
        'GET /devices/1/interfaces': (_) => _denied,
        'GET /networks': (_) => _denied,
      });
      await _open(tester, api, const DeviceDetailPage(deviceId: 1));
      expect(find.text('Borda'), findsOneWidget);
      expect(find.byType(InlineErrorPanel), findsNothing);
      expect(find.textContaining('Interfaces'), findsNothing);
      expect(find.text('Credenciais'), findsNothing);
      expect(api.callsTo('GET /devices/1/interfaces'), isEmpty);
      expect(api.callsTo('GET /networks'), isEmpty);
    });

    testWidgets('operador só do Núcleo não vê SNMP nem portas', (tester) async {
      await _open(tester, _api(), const DevicesPage(), core: UserRole.operator);
      expect(find.byTooltip('Traceroute'), findsOneWidget);
      expect(find.byTooltip('Port Scan'), findsNothing);
      expect(find.text('Perfis SNMP'), findsNothing);
    });
  });

  group('quem só consulta', () {
    testWidgets('a lista não oferece diagnóstico que o servidor recusa', (
      tester,
    ) async {
      await _open(
        tester,
        _api(),
        const DevicesPage(),
        network: UserRole.viewer,
      );
      expect(find.text('Borda'), findsOneWidget);
      for (final action in const <String>[
        'Ping rápido',
        'Traceroute',
        'Port Scan',
        'Playbook de diagnóstico',
      ]) {
        expect(find.byTooltip(action), findsNothing, reason: action);
      }
    });

    testWidgets('o detalhe também não', (tester) async {
      await _open(
        tester,
        _api(),
        const DeviceDetailPage(deviceId: 1),
        network: UserRole.viewer,
      );
      for (final action in const <String>[
        'Traceroute',
        'Playbook',
        'Port Scan',
        'Escanear SNMP',
      ]) {
        expect(find.text(action), findsNothing, reason: action);
      }
    });

    testWidgets('perfis SNMP abrem sem botões de mudar', (tester) async {
      await _open(
        tester,
        _api(<String, FakeHandler>{
          'GET /snmp/profiles': (_) => <Object>[
            <String, dynamic>{'id': 'meu', 'name': 'Meu', 'isBuiltin': false},
          ],
        }),
        Builder(
          builder: (context) => TextButton(
            onPressed: () => showSnmpProfilesDialog(context),
            child: const Text('abrir'),
          ),
        ),
        network: UserRole.viewer,
      );
      await tester.tap(find.text('abrir'));
      await tester.pumpAndSettle();
      expect(find.text('Meu'), findsOneWidget);
      expect(find.text('Novo perfil'), findsNothing);
      expect(find.byTooltip('Excluir perfil'), findsNothing);
    });
  });

  group('volta do stream', () {
    Future<void> outage(WidgetTester tester, _ManualSse sse) async {
      sse.to(SseConnectionState.reconnecting);
      await tester.pumpAndSettle();
      sse.to(SseConnectionState.connected);
      await tester.pumpAndSettle();
    }

    testWidgets('a lista mostra quem caiu durante a queda', (tester) async {
      var status = 'online';
      final sse = _ManualSse();
      final api = _api(<String, FakeHandler>{
        'GET /devices': (_) => <Object>[_device(status: status)],
      });
      final c = await pumpWithApi(
        tester,
        api,
        const DevicesPage(),
        overrides: [sseServiceProvider.overrideWith(() => sse)],
      );
      status = 'offline';
      await outage(tester, sse);
      expect(c.read(devicesProvider).offlineCount, 1);
      expect(api.callsTo('GET /devices'), hasLength(2));
    });

    testWidgets('o detalhe também é relido', (tester) async {
      var status = 'online';
      final sse = _ManualSse();
      final c = await pumpWithApi(
        tester,
        _api(<String, FakeHandler>{
          'GET /devices/1': (_) => _device(status: status),
        }),
        const DeviceDetailPage(deviceId: 1),
        overrides: [sseServiceProvider.overrideWith(() => sse)],
      );
      status = 'offline';
      await outage(tester, sse);
      expect(c.read(deviceDetailProvider).device?.status, 'offline');
    });
  });

  testWidgets('pedido de leitura que falha não apaga os clientes do AP', (
    tester,
  ) async {
    final c = await _open(
      tester,
      _api(<String, FakeHandler>{
        'POST /wifi/refresh': (_) =>
            const FakeFailure(503, <String, dynamic>{'message': 'AP ocupado.'}),
      }),
      const DeviceDetailPage(deviceId: 1, initialTab: 'wifi'),
      core: UserRole.admin,
    );
    c.read(wifiClientsProvider.notifier).applySnapshot(<String, dynamic>{
      'deviceId': 1,
      'deviceName': 'Borda',
      'status': 'ok',
      'stations': <Object>[
        <String, dynamic>{'mac': 'aa:bb:cc:00:00:01', 'hostname': 'notebook'},
      ],
    });
    await tester.pumpAndSettle();
    expect(find.text('notebook'), findsOneWidget);
    // Esperar aqui travaria: a resposta só chega quando o relógio do teste anda.
    unawaited(c.read(wifiClientsProvider.notifier).refresh());
    await tester.pumpAndSettle();
    expect(find.text('notebook'), findsOneWidget);
    expect(find.textContaining('AP ocupado.'), findsOneWidget);
  });

  testWidgets('recusa ao criar a primeira rede não vira erro de carga', (
    tester,
  ) async {
    final c = await _open(
      tester,
      _api(<String, FakeHandler>{
        'POST /networks': (_) => const FakeFailure(422, <String, dynamic>{
          'message': 'Rede já existe.',
        }),
      }),
      const NetworksPage(),
      core: UserRole.admin,
    );
    unawaited(
      c.read(networksProvider.notifier).createNetwork(<String, dynamic>{
        'name': 'x',
      }),
    );
    await tester.pumpAndSettle();
    expect(c.read(networksProvider).error, 'Rede já existe.');
    expect(find.byType(ErrorStateView), findsNothing);
    expect(find.text('Nenhuma rede IP cadastrada'), findsOneWidget);
  });

  testWidgets('editar rede IPv6 mostra o site gravado e aceita o gateway', (
    tester,
  ) async {
    Object? sent;
    await _open(
      tester,
      _api(<String, FakeHandler>{
        'GET /networks': (_) => <Object>[
          <String, dynamic>{
            'id': 7,
            'name': 'Lab',
            'cidr': 'fd00::/120',
            'gateway': 'fd00::1',
            'siteId': 3,
          },
        ],
        // A lista chega com o formulário já aberto.
        'GET /sites': (_) async {
          await Future<void>.delayed(const Duration(seconds: 5));
          return <Object>[
            <String, dynamic>{'id': 3, 'name': 'Filial'},
          ];
        },
        'GET /probes': (_) => <Object>[],
        'PUT /networks/7': (call) {
          sent = call.json['gateway'];
          return <String, dynamic>{
            'id': 7,
            'name': 'Lab',
            'cidr': 'fd00::/120',
          };
        },
      }),
      const NetworksPage(),
      core: UserRole.admin,
    );
    await tester.tap(find.byTooltip('Editar rede'));
    await tester.pumpAndSettle();
    await tester.pump(const Duration(seconds: 6));
    await tester.pumpAndSettle();
    expect(
      find.descendant(of: find.byType(Dialog), matching: find.text('Filial')),
      findsOneWidget,
    );
    await tester.tap(find.text('Salvar'));
    await tester.pumpAndSettle();
    expect(sent, 'fd00::1');
  });

  group('sonda que é o agente de um servidor', () {
    FakeApi probes() => _api(<String, FakeHandler>{
      'GET /probes': (_) => <Object>[
        <String, dynamic>{
          'id': 1,
          'name': 'Servidor A',
          'status': 'online',
          'configuration': <String, dynamic>{'role': 'agent'},
        },
      ],
    });

    testWidgets('leva a Servidores remotos em vez de revogar', (tester) async {
      await _open(tester, probes(), const ProbesPage(), core: UserRole.admin);
      expect(find.text('Servidor A'), findsOneWidget);
      expect(find.text('Servidores remotos'), findsOneWidget);
      expect(find.text('Revogar'), findsNothing);
    });

    testWidgets('sem a área Servidores, não oferece o atalho', (tester) async {
      await _open(
        tester,
        probes(),
        const ProbesPage(),
        core: UserRole.operator,
      );
      expect(find.text('Testar'), findsOneWidget);
      expect(find.text('Servidores remotos'), findsNothing);
      expect(find.text('Revogar'), findsNothing);
    });

    testWidgets('sonda de rede continua podendo ser revogada', (tester) async {
      await _open(
        tester,
        _api(<String, FakeHandler>{
          'GET /probes': (_) => <Object>[
            <String, dynamic>{'id': 2, 'name': 'Filial', 'status': 'online'},
          ],
        }),
        const ProbesPage(),
        core: UserRole.admin,
      );
      expect(find.text('Revogar'), findsOneWidget);
    });
  });
}
