import 'dart:async';
import 'dart:convert';

import 'package:dio/dio.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/auth/auth_state.dart';
import 'package:netmonitor_app/core/auth/area_access.dart';
import 'package:netmonitor_app/core/network/api_client.dart';
import 'package:netmonitor_app/features/vpn/data/vpn_repository.dart';
import 'package:netmonitor_app/features/vpn/models/vpn_models.dart';
import 'package:netmonitor_app/features/vpn/pages/vpn_devices_page.dart';
import 'package:netmonitor_app/features/vpn/pages/vpn_server_page.dart';
import 'package:netmonitor_app/features/vpn/providers/vpn_provider.dart';
import 'package:netmonitor_app/features/vpn/widgets/vpn_script_viewer.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

class _RoleAuth extends AuthNotifier {
  _RoleAuth(this._role);

  final UserRole _role;

  @override
  AuthState build() => AuthState(
    token: 'test-token',
    initialized: true,
    user: AuthUser(
      id: 1,
      email: 'pessoa@netmonitor.local',
      fullName: 'Pessoa',
      role: _role,
    ),
  );
}

typedef _Reply = ({int status, Object? body});

/// Uma central de mentira: responde por `MÉTODO caminho` e guarda o que
/// recebeu. Rota sem resposta combinada é uma falha 500.
class _FakeCentral {
  final Map<String, _Reply> replies = <String, _Reply>{};
  final List<RequestOptions> requests = <RequestOptions>[];

  /// O cliente monta a URL inteira; aqui vale só o que vem depois de `/api`.
  static String _route(RequestOptions options) =>
      '${options.method} ${options.uri.path.replaceFirst('/api', '')}';

  void ok(String route, Object? body) =>
      replies[route] = (status: 200, body: body);

  void fail(String route, String message, {int status = 500}) =>
      replies[route] = (
        status: status,
        body: <String, dynamic>{'message': message},
      );

  int count(String route) => requests.where((r) => _route(r) == route).length;

  Map<String, dynamic> lastBody(String route) =>
      requests.lastWhere((r) => _route(r) == route).data
          as Map<String, dynamic>;

  ApiClient client() {
    final dio = Dio()
      ..interceptors.add(
        InterceptorsWrapper(
          onRequest: (options, handler) {
            requests.add(options);
            final reply =
                replies[_route(options)] ??
                (
                  status: 500,
                  body: <String, dynamic>{'message': 'sem resposta combinada'},
                );
            final response = Response<dynamic>(
              requestOptions: options,
              statusCode: reply.status,
              data: jsonDecode(jsonEncode(reply.body)),
            );
            if (reply.status < 400) {
              handler.resolve(response);
            } else {
              handler.reject(
                DioException(
                  requestOptions: options,
                  response: response,
                  type: DioExceptionType.badResponse,
                ),
              );
            }
          },
        ),
      );
    return ApiClient(
      baseUrlProvider: () => 'http://central.invalid/api',
      tokenProvider: () => 'jwt',
      onUnauthorized: () {},
      dio: dio,
    );
  }
}

Map<String, dynamic> _serverJson({bool active = true, bool? interfaceUp}) =>
    <String, dynamic>{
      'configured': true,
      'server': <String, dynamic>{
        'id': 1,
        'networkId': 1,
        'interfaceName': 'wg0',
        'listenPort': 51820,
        'publicEndpoint': 'vpn.exemplo.com.br',
        'publicKey': 'PUB',
        'allowPeerToPeer': false,
        'mtu': 1420,
        'dnsServers': '1.1.1.1',
        'active': active,
      },
      'cidr': '10.8.0.0/24',
      'serverAddress': '10.8.0.1',
      'peersTotal': 1,
      'peersConnected': 0,
      'bytesRx': 0,
      'bytesTx': 0,
      'interfaceUp': interfaceUp,
      'persistentKeepalive': 25,
      'profiles': <dynamic>[],
    };

final Map<String, dynamic> _peerJson = <String, dynamic>{
  'id': 10,
  'vpnServerId': 1,
  'deviceId': 5,
  'publicKey': 'PEER',
  'deviceProfile': 'linux',
  'persistentKeepalive': 25,
  'bytesRx': 0,
  'bytesTx': 0,
  'enabled': true,
  'connectionStatus': 'connected',
  'needsFirewallHint': true,
  'device': <String, dynamic>{
    'id': 5,
    'name': 'Filial 01',
    'ipAddress': '10.8.0.2',
    'snmpEnabled': false,
    'status': 'up',
  },
};

Map<String, dynamic> _artifactJson({List<String>? allow}) => <String, dynamic>{
  'peerId': 10,
  'profile': 'linux',
  'label': 'Linux',
  'delivery': 'download',
  'fileName': 'nm-filial-01.conf',
  'language': 'ini',
  'content': '[Interface]\nPrivateKey = SEGREDO',
  'supportsQrCode': false,
  if (allow != null)
    'agentInstall': <String, dynamic>{
      'enrollCode': 'nma_x',
      'policy': <String, dynamic>{'allow': allow, 'databaseTargets': ''},
    },
};

Widget _app(
  _FakeCentral central,
  Widget child, {
  UserRole role = UserRole.admin,
}) {
  return ProviderScope(
    overrides: [
      apiClientProvider.overrideWithValue(central.client()),
      authProvider.overrideWith(() => _RoleAuth(role)),
    ],
    child: MaterialApp(
      theme: AppTheme.light(),
      home: Scaffold(
        body: Padding(padding: const EdgeInsets.all(12), child: child),
      ),
    ),
  );
}

void _phone(WidgetTester tester) {
  tester.view.physicalSize = const Size(360, 800);
  tester.view.devicePixelRatio = 1;
  addTearDown(tester.view.reset);
}

ProviderContainer _container(_FakeCentral central) {
  final container = ProviderContainer(
    overrides: [apiClientProvider.overrideWithValue(central.client())],
  );
  addTearDown(container.dispose);
  return container;
}

void main() {
  group('contrato com a central', () {
    test('campo em branco vai como texto vazio, que apaga o gravado', () async {
      final central = _FakeCentral()
        ..ok('PUT /vpn/server', <String, dynamic>{});
      await VpnRepository(central.client()).saveServer(
        publicEndpoint: ' ',
        listenPort: 51820,
        cidr: '10.8.0.0/24',
        mtu: 1420,
        dnsServers: '',
        allowPeerToPeer: false,
      );
      final body = central.lastBody('PUT /vpn/server');
      expect(body['publicEndpoint'], '');
      expect(body['dnsServers'], '');
    });

    test('lê os endereços da central no formato que a API devolve', () async {
      final central = _FakeCentral()
        ..ok('GET /server-addresses', <String, dynamic>{
          'data': <dynamic>[
            <String, dynamic>{
              'id': 'lan',
              'kind': 'lan',
              'label': 'Rede local',
              'value': '192.168.0.10',
            },
            <String, dynamic>{
              'id': 'domain',
              'kind': 'domain',
              'label': 'Domínio',
              'value': 'monitor.exemplo.com.br:8443',
            },
            <String, dynamic>{
              'id': 'public',
              'kind': 'public',
              'label': 'Internet',
              'value': null,
            },
          ],
          'preferredId': null,
          'domainHttps': false,
        });
      final hints = await VpnRepository(
        central.client(),
      ).fetchServerAddresses();
      expect(hints.map((h) => h.address), <String>[
        '192.168.0.10',
        'monitor.exemplo.com.br',
      ]);
      expect(
        hints.where((h) => h.reachableFromOutside).map((h) => h.id),
        <String>['domain'],
      );
    });

    test('o endpoint é só o endereço e o DNS só aceita IP', () {
      expect(vpnEndpointError('vpn.exemplo.com.br'), isNull);
      expect(vpnEndpointError(''), isNull);
      expect(vpnEndpointError('[2001:db8::1]'), isNull);
      expect(vpnEndpointError('https://vpn.exemplo.com.br'), isNotNull);
      expect(vpnEndpointError('vpn.exemplo.com.br:51820'), isNotNull);

      expect(vpnDnsServersError('1.1.1.1, 2606:4700::1111'), isNull);
      expect(vpnDnsServersError(''), isNull);
      expect(vpnDnsServersError('1.1.1.1, dns.google'), contains('dns.google'));
    });
  });

  group('provider', () {
    test('falha ao reler a lista não custa a chave recém-criada', () async {
      final central = _FakeCentral()
        ..ok('POST /vpn/peers', <String, dynamic>{'artifact': _artifactJson()})
        ..fail('GET /vpn/peers', 'fora do ar');
      final container = _container(central);

      final artifact = await container
          .read(vpnProvider.notifier)
          .createPeer(const CreateVpnPeerPayload(name: 'x', profile: 'linux'));

      expect(artifact?.hasPrivateKey, isTrue);
      expect(container.read(vpnProvider).saving, isFalse);
    });

    test('a volta do SSE relê só o que alguma tela já carregou', () async {
      final central = _FakeCentral()
        ..ok('GET /vpn/server', _serverJson())
        ..ok('GET /vpn/peers', <dynamic>[_peerJson]);
      final container = _container(central);
      final notifier = container.read(vpnProvider.notifier);

      await notifier.refreshIfLoaded();
      expect(central.requests, isEmpty);

      await notifier.fetchServer();
      await notifier.fetchPeers();
      central.ok('GET /vpn/peers', <dynamic>[]);
      await notifier.refreshIfLoaded();
      expect(container.read(vpnProvider).peers, isEmpty);
    });
  });

  Map<String, dynamic> peerWith(Map<String, dynamic> changes) =>
      <String, dynamic>{..._peerJson, 'needsFirewallHint': false, ...changes};

  test('quadro sem os desativados não relê a lista a cada ciclo', () async {
    final central = _FakeCentral()
      ..ok('GET /vpn/peers', <dynamic>[
        peerWith(const <String, dynamic>{}),
        peerWith(<String, dynamic>{
          'id': 11,
          'deviceId': 6,
          'enabled': false,
          'access': 'disabled',
        }),
      ]);
    final container = _container(central);
    final notifier = container.read(vpnProvider.notifier);
    await notifier.fetchPeers();
    notifier.applyRealtimePeers(<String, dynamic>{
      'vpnServerId': 1,
      'peers': <dynamic>[
        <String, dynamic>{
          'id': 10,
          'deviceId': 5,
          'connectionStatus': 'unstable',
        },
      ],
    });
    await Future<void>.delayed(Duration.zero);

    expect(central.count('GET /vpn/peers'), 1);
    final peers = container.read(vpnProvider).peers;
    expect(peers.first.connectionStatus, VpnConnectionStatus.unstable);
    expect(peers.last.access, VpnPeerAccess.disabled);
  });

  group('telas', () {
    testWidgets('desativar avisa do agente e a volta vem pelo mesmo botão', (
      tester,
    ) async {
      _phone(tester);
      final central = _FakeCentral()
        ..ok('GET /vpn/server', _serverJson())
        ..ok('GET /vpn/peers', <dynamic>[
          peerWith(<String, dynamic>{'agentName': 'srv-filial'}),
        ])
        ..ok(
          'PATCH /vpn/peers/10/access',
          peerWith(<String, dynamic>{
            'enabled': false,
            'access': 'disabled',
            'connectionStatus': 'disconnected',
            'suspendedAt': '2026-12-23T12:00:00Z',
          }),
        );
      await tester.pumpWidget(_app(central, const VpnDevicesPage()));
      await tester.pumpAndSettle();

      await tester.ensureVisible(find.text('Desativar'));
      await tester.tap(find.text('Desativar'));
      await tester.pumpAndSettle();
      expect(find.textContaining('agente "srv-filial"'), findsOneWidget);
      expect(central.count('PATCH /vpn/peers/10/access'), 0);
      await tester.tap(find.widgetWithText(FilledButton, 'Desativar'));
      await tester.pumpAndSettle();

      expect(central.lastBody('PATCH /vpn/peers/10/access'), <String, dynamic>{
        'enabled': false,
      });
      expect(find.text('Desativado'), findsOneWidget);
      // Desligado de propósito não aparece como queda.
      expect(find.widgetWithText(SemanticChip, 'Desconectado'), findsNothing);
      expect(find.textContaining('monitores que usam o túnel'), findsOneWidget);
      expect(find.text('Reativar'), findsOneWidget);
      expect(tester.takeException(), isNull);
    });

    testWidgets('reativar um vencido pede a nova validade', (tester) async {
      _phone(tester);
      final central = _FakeCentral()
        ..ok('GET /vpn/server', _serverJson())
        ..ok('GET /vpn/peers', <dynamic>[
          peerWith(<String, dynamic>{
            'access': 'expired',
            'expiresAt': '2026-01-01T12:00:00Z',
          }),
        ])
        ..ok(
          'PATCH /vpn/peers/10/access',
          peerWith(<String, dynamic>{'access': 'active'}),
        );
      await tester.pumpWidget(_app(central, const VpnDevicesPage()));
      await tester.pumpAndSettle();
      expect(find.text('Vencido'), findsOneWidget);
      expect(find.text('Validade'), findsNothing);

      await tester.ensureVisible(find.text('Reativar'));
      await tester.tap(find.text('Reativar'));
      await tester.pumpAndSettle();
      await tester.tap(find.text('7 dias'));
      await tester.pumpAndSettle();
      await tester.tap(find.widgetWithText(FilledButton, 'Reativar'));
      await tester.pumpAndSettle();

      final body = central.lastBody('PATCH /vpn/peers/10/access');
      expect(body['enabled'], isTrue);
      final expiresAt = DateTime.parse(body['expiresAt'] as String);
      expect(expiresAt.isUtc, isTrue);
      expect(
        expiresAt.difference(DateTime.now()).inHours,
        inInclusiveRange(166, 168),
      );
      expect(find.text('Vencido'), findsNothing);
      expect(tester.takeException(), isNull);
    });

    testWidgets('prazo aparece na lista e "sem prazo" o remove', (
      tester,
    ) async {
      _phone(tester);
      final central = _FakeCentral()
        ..ok('GET /vpn/server', _serverJson())
        ..ok('GET /vpn/peers', <dynamic>[
          peerWith(<String, dynamic>{
            'expiresAt': DateTime.now()
                .add(const Duration(days: 3, hours: 1))
                .toUtc()
                .toIso8601String(),
          }),
        ])
        ..ok(
          'PATCH /vpn/peers/10/access',
          peerWith(<String, dynamic>{'expiresAt': null}),
        );
      await tester.pumpWidget(_app(central, const VpnDevicesPage()));
      await tester.pumpAndSettle();
      expect(find.text('Vence em 3 dias'), findsOneWidget);
      expect(find.text('Conectado'), findsWidgets);

      await tester.ensureVisible(find.text('Validade'));
      await tester.tap(find.text('Validade'));
      await tester.pumpAndSettle();
      await tester.tap(find.text('Sem prazo'));
      await tester.pumpAndSettle();
      await tester.tap(find.text('Salvar'));
      await tester.pumpAndSettle();

      final body = central.lastBody('PATCH /vpn/peers/10/access');
      expect(body.containsKey('expiresAt'), isTrue);
      expect(body['expiresAt'], isNull);
      expect(body.containsKey('enabled'), isFalse);
      expect(find.textContaining('Vence em'), findsNothing);
      expect(tester.takeException(), isNull);
    });

    testWidgets('lista que não carregou mostra o erro, não "nenhum"', (
      tester,
    ) async {
      _phone(tester);
      final central = _FakeCentral()
        ..ok('GET /vpn/server', _serverJson())
        ..fail('GET /vpn/peers', 'Banco indisponível');
      await tester.pumpWidget(_app(central, const VpnDevicesPage()));
      await tester.pumpAndSettle();

      expect(find.text('Banco indisponível'), findsOneWidget);
      expect(find.text('Nenhum dispositivo na VPN'), findsNothing);
      expect(
        find.textContaining('Configure o servidor VPN antes'),
        findsNothing,
      );

      central.ok('GET /vpn/peers', <dynamic>[_peerJson]);
      await tester.tap(find.text('Tentar novamente'));
      await tester.pumpAndSettle();
      expect(find.text('Filial 01'), findsOneWidget);
      expect(tester.takeException(), isNull);
    });

    testWidgets('revogar avisa que exclui o dispositivo e mostra a falha', (
      tester,
    ) async {
      _phone(tester);
      final central = _FakeCentral()
        ..ok('GET /vpn/server', _serverJson())
        ..ok('GET /vpn/peers', <dynamic>[_peerJson])
        ..fail('DELETE /vpn/peers/10', 'Não foi possível revogar');
      await tester.pumpWidget(_app(central, const VpnDevicesPage()));
      await tester.pumpAndSettle();

      await tester.ensureVisible(find.text('Revogar'));
      await tester.tap(find.text('Revogar'));
      await tester.pumpAndSettle();
      expect(find.textContaining('sai do inventário'), findsOneWidget);
      await tester.tap(find.text('Revogar e excluir'));
      await tester.pumpAndSettle();

      expect(find.text('Não foi possível revogar'), findsOneWidget);
      expect(find.text('Filial 01'), findsOneWidget);
      expect(tester.takeException(), isNull);
    });

    testWidgets('quem só consulta não vê a configuração com a chave', (
      tester,
    ) async {
      _phone(tester);
      final central = _FakeCentral()
        ..ok('GET /vpn/server', _serverJson())
        ..ok('GET /vpn/peers', <dynamic>[_peerJson]);
      await tester.pumpWidget(
        _app(central, const VpnDevicesPage(), role: UserRole.viewer),
      );
      await tester.pumpAndSettle();

      expect(find.text('Filial 01'), findsOneWidget);
      expect(find.text('Config'), findsNothing);
      expect(find.text('Ver regras de firewall'), findsNothing);
    });

    testWidgets('IP fora da faixa diz onde corrigir', (tester) async {
      _phone(tester);
      final central = _FakeCentral()
        ..ok('GET /vpn/server', _serverJson())
        ..ok('GET /vpn/peers', <dynamic>[
          <String, dynamic>{..._peerJson, 'addressMisplaced': true},
        ]);
      await tester.pumpWidget(_app(central, const VpnDevicesPage()));
      await tester.pumpAndSettle();

      expect(
        find.text(
          'IP do cadastro fora da faixa da VPN: corrija no dispositivo.',
        ),
        findsOneWidget,
      );
      expect(tester.takeException(), isNull);
    });

    testWidgets('serviço fora do ar aparece em vez de "aguardando"', (
      tester,
    ) async {
      _phone(tester);
      final central = _FakeCentral()
        ..ok('GET /vpn/server', _serverJson(interfaceUp: false));
      await tester.pumpWidget(_app(central, const VpnServerPage()));
      await tester.pumpAndSettle();

      expect(find.text('FORA DO AR'), findsOneWidget);
      expect(
        find.text('O serviço WireGuard não está respondendo'),
        findsOneWidget,
      );
      central.ok('GET /vpn/server', _serverJson(interfaceUp: true));
      await tester.tap(find.text('Verificar de novo'));
      await tester.pumpAndSettle();
      expect(find.text('FORA DO AR'), findsNothing);
      expect(tester.takeException(), isNull);
    });

    testWidgets('o servidor se desativa pela tela, com confirmação', (
      tester,
    ) async {
      _phone(tester);
      final central = _FakeCentral()
        ..ok('GET /vpn/server', _serverJson(interfaceUp: true))
        ..ok('PUT /vpn/server', <String, dynamic>{});
      await tester.pumpWidget(_app(central, const VpnServerPage()));
      await tester.pumpAndSettle();

      await tester.ensureVisible(find.text('Servidor ativo'));
      await tester.pumpAndSettle();
      await tester.tap(find.text('Servidor ativo'));
      await tester.pumpAndSettle();
      expect(central.count('PUT /vpn/server'), 0);

      central.ok('GET /vpn/server', _serverJson(active: false));
      await tester.tap(find.text('Desativar'));
      await tester.pumpAndSettle();

      expect(central.lastBody('PUT /vpn/server'), <String, dynamic>{
        'active': false,
      });
      expect(find.text('DESATIVADO'), findsOneWidget);
      expect(find.text('Servidor VPN desativado'), findsOneWidget);
    });

    testWidgets('central fora do ar não abre o formulário com os padrões', (
      tester,
    ) async {
      _phone(tester);
      final central = _FakeCentral()
        ..fail('GET /vpn/server', 'Central indisponível');
      await tester.pumpWidget(_app(central, const VpnServerPage()));
      await tester.pumpAndSettle();

      expect(find.text('Central indisponível'), findsOneWidget);
      expect(find.text('Ativar servidor VPN'), findsNothing);
    });

    testWidgets('novas chaves trazem as permissões gravadas do agente', (
      tester,
    ) async {
      tester.view.physicalSize = const Size(900, 2400);
      tester.view.devicePixelRatio = 1;
      addTearDown(tester.view.reset);
      final central = _FakeCentral()
        ..ok('GET /vpn/peers', <dynamic>[_peerJson])
        ..fail('POST /vpn/peers/10/rotate', 'Volume cheio');
      const consumed = VpnArtifact(
        peerId: 10,
        profile: 'linux',
        label: 'Linux',
        delivery: 'download',
        fileName: 'nm-filial-01.conf',
        language: 'ini',
        content: 'PrivateKey = CHAVE-PRIVADA-INDISPONIVEL',
        supportsQrCode: false,
      );
      await tester.pumpWidget(
        _app(
          central,
          Consumer(
            builder: (context, ref, _) => TextButton(
              onPressed: () => unawaited(
                showVpnScriptViewer(
                  context: context,
                  ref: ref,
                  artifact: consumed,
                ),
              ),
              child: const Text('abrir'),
            ),
          ),
        ),
      );
      await tester.tap(find.text('abrir'));
      await tester.pumpAndSettle();

      Future<void> rotate() async {
        await tester.tap(find.text('Gerar novas chaves'));
        await tester.pumpAndSettle();
        await tester.tap(find.text('Gerar novas chaves').last);
        await tester.pumpAndSettle();
      }

      await rotate();
      expect(find.text('Volume cheio'), findsOneWidget);

      central.ok('POST /vpn/peers/10/rotate', <String, dynamic>{
        'artifact': _artifactJson(allow: <String>['read', 'lifecycle']),
      });
      await rotate();
      final selected = tester
          .widgetList<FilterChip>(find.byType(FilterChip))
          .where((chip) => chip.selected);
      expect(selected, hasLength(2));
    });
  });
}
