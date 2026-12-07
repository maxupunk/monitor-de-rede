import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_riverpod/misc.dart' show Override;
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/features/plugins/models/plugin_models.dart';
import 'package:netmonitor_app/features/plugins/providers/plugins_provider.dart';
import 'package:netmonitor_app/features/plugins/utils/device_item_list_logic.dart';
import 'package:netmonitor_app/features/plugins/widgets/device_plugin_item_list_card.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

class _FakePluginsNotifier extends PluginsNotifier {
  _FakePluginsNotifier(this._initial);

  final PluginsState _initial;
  final List<
    ({
      int deviceId,
      int pluginId,
      String action,
      Map<String, dynamic> params,
      bool confirmWrite,
    })
  >
  calls =
      <
        ({
          int deviceId,
          int pluginId,
          String action,
          Map<String, dynamic> params,
          bool confirmWrite,
        })
      >[];

  @override
  PluginsState build() => _initial;

  @override
  Future<int> runAction({
    required int deviceId,
    required int pluginId,
    required String action,
    Map<String, dynamic> params = const <String, dynamic>{},
    bool confirmWrite = false,
  }) async {
    calls.add((
      deviceId: deviceId,
      pluginId: pluginId,
      action: action,
      params: Map<String, dynamic>.from(params),
      confirmWrite: confirmWrite,
    ));
    return 100 + calls.length;
  }

  void pushState(PluginsState next) {
    state = next;
  }
}

PluginSummary _dhcpPlugin() => PluginSummary.fromJson(<String, dynamic>{
  'id': 7,
  'slug': 'openwrt-dhcp',
  'name': 'DHCP e IPs fixos (OpenWrt)',
  'version': '1.0.0',
  'status': 'active',
  'surfaces': <String>['device', 'topology'],
  'actions': <Map<String, dynamic>>[
    <String, dynamic>{
      'id': 'status',
      'title': 'Resumo do servidor DHCP',
      'effect': 'read',
    },
    <String, dynamic>{
      'id': 'list_leases',
      'title': 'Listar endereços IP',
      'effect': 'read',
      'params': <String, dynamic>{
        'type': 'object',
        'properties': <String, dynamic>{
          'query': <String, dynamic>{'type': 'string', 'title': 'Buscar'},
          'filter': <String, dynamic>{
            'type': 'string',
            'title': 'Filtro',
            'enum': <String>['all', 'fixed', 'dynamic', 'online'],
            'enumTitles': <String>[
              'Todos os endereços',
              'Somente IPs fixos',
              'Somente IPs dinâmicos',
              'Somente ativos agora',
            ],
            'default': 'all',
          },
        },
      },
    },
    <String, dynamic>{
      'id': 'pin_ip',
      'title': 'Fixar IP',
      'effect': 'write',
      'params': <String, dynamic>{
        'type': 'object',
        'properties': <String, dynamic>{
          'ip': <String, dynamic>{
            'type': 'string',
            'title': 'Endereço IP',
            'widget': 'ip',
          },
          'mac': <String, dynamic>{
            'type': 'string',
            'title': 'Endereço MAC',
            'widget': 'mac',
          },
          'name': <String, dynamic>{
            'type': 'string',
            'title': 'Nome do dispositivo',
          },
        },
        'required': <String>['ip', 'mac'],
      },
    },
    <String, dynamic>{
      'id': 'unpin_ip',
      'title': 'Remover IP fixo',
      'effect': 'write',
      'params': <String, dynamic>{
        'type': 'object',
        'properties': <String, dynamic>{
          'mac': <String, dynamic>{
            'type': 'string',
            'title': 'Endereço MAC',
            'widget': 'mac',
          },
          'ip': <String, dynamic>{
            'type': 'string',
            'title': 'Endereço IP',
            'widget': 'ip',
          },
        },
      },
    },
  ],
  'list': <String, dynamic>{
    'title': 'Endereços IP (DHCP)',
    'itemName': 'IP fixo',
    'icon': 'mdi-ip-network-outline',
    'source': 'list_leases',
    'key': 'mac',
    'layout': 'table',
    'searchParam': 'query',
    'toolbar': <String>['status'],
    'add': 'pin_ip',
    'edit': <String, dynamic>{
      'action': 'pin_ip',
      'label': 'Editar IP fixo',
      'icon': 'mdi-pencil-outline',
      'params': <String, String>{'ip': 'ip', 'mac': 'mac', 'name': 'name'},
      'showWhen': 'fixed',
    },
    'columns': <Map<String, String>>[
      <String, String>{'key': 'ip', 'label': 'Endereço IP'},
      <String, String>{'key': 'name', 'label': 'Nome'},
      <String, String>{'key': 'mac', 'label': 'Endereço MAC'},
      <String, String>{'key': 'kind', 'label': 'Tipo'},
      <String, String>{'key': 'state', 'label': 'Estado'},
      <String, String>{'key': 'lease_time', 'label': 'Validade'},
    ],
    'rowActions': <Map<String, dynamic>>[
      <String, dynamic>{
        'action': 'pin_ip',
        'label': 'Fixar IP',
        'icon': 'mdi-pin-outline',
        'params': <String, String>{'ip': 'ip', 'mac': 'mac', 'name': 'name'},
        'hideWhen': 'fixed',
      },
      <String, dynamic>{
        'action': 'unpin_ip',
        'label': 'Remover fixação',
        'icon': 'mdi-pin-off-outline',
        'params': <String, String>{'mac': 'mac', 'ip': 'ip'},
        'showWhen': 'fixed',
      },
    ],
  },
});

final List<Map<String, dynamic>> _sampleRows = <Map<String, dynamic>>[
  <String, dynamic>{
    'ip': '10.0.0.120',
    'name': 'geral-casa',
    'mac': 'aa:bb:cc:dd:ee:01',
    'kind': 'fixo',
    'state': 'ativo',
    'lease_time': '3h 0m',
    'fixed': true,
  },
  <String, dynamic>{
    'ip': '10.0.0.142',
    'name': 'sala-entrada',
    'mac': 'aa:bb:cc:dd:ee:02',
    'kind': 'dinâmico',
    'state': 'ativo',
    'lease_time': '1h 15m',
    'fixed': false,
  },
  <String, dynamic>{
    'ip': '10.0.0.200',
    'name': '',
    'mac': 'aa:bb:cc:dd:ee:99',
    'kind': 'arp',
    'state': 'offline',
    'lease_time': '-',
    'fixed': false,
  },
];

PluginsState _stateWithLeases(List<Map<String, dynamic>> rows) {
  final run = PluginRunView(
    id: 50,
    pluginId: 7,
    deviceId: 2,
    action: 'list_leases',
    origin: 'user',
    status: 'succeeded',
    output: rows,
    createdAt: DateTime.now().toIso8601String(),
    finishedAt: DateTime.now().toIso8601String(),
  );
  return PluginsState(
    deviceViews: <int, DevicePluginsView>{
      2: DevicePluginsView(
        deviceId: 2,
        platform: 'openwrt',
        runs: <PluginRunView>[run],
      ),
    },
  );
}

void main() {
  group('device_item_list_logic', () {
    test('resume e filtra corretamente leases fixas, dinâmicas e ARP', () {
      final summary = summarizeDeviceListItems(_sampleRows);
      expect(summary.total, 3);
      expect(summary.activeCount, 2);
      expect(summary.fixedCount, 1);
      expect(summary.dynamicCount, 1);
      expect(summary.arpOnlyCount, 1);
      expect(summary.hasFixedDimension, isTrue);

      expect(filterDeviceListItems(_sampleRows, filter: 'fixed').length, 1);
      expect(filterDeviceListItems(_sampleRows, filter: 'dynamic').length, 1);
      expect(filterDeviceListItems(_sampleRows, filter: 'online').length, 2);
      expect(
        filterDeviceListItems(_sampleRows, query: '142').single['name'],
        'sala-entrada',
      );
    });

    test(
      'diferencia ação que abre formulário (pin_ip) de confirmação direta (unpin_ip)',
      () {
        final plugin = _dhcpPlugin();
        final spec = plugin.list!;
        final pinSpec = spec.rowActions[0];
        final unpinSpec = spec.rowActions[1];

        expect(
          shouldOpenFormForRowAction(
            spec: spec,
            itemAction: pinSpec,
            action: plugin.actionByName('pin_ip')!,
            mappedParams: <String, dynamic>{
              'ip': '10.0.0.142',
              'mac': 'aa:bb:cc:dd:ee:02',
              'name': 'sala-entrada',
            },
          ),
          isTrue,
        );
        expect(
          shouldOpenFormForRowAction(
            spec: spec,
            itemAction: unpinSpec,
            action: plugin.actionByName('unpin_ip')!,
            mappedParams: <String, dynamic>{
              'ip': '10.0.0.120',
              'mac': 'aa:bb:cc:dd:ee:01',
            },
          ),
          isFalse,
        );
        expect(editAppliesToItem(spec, _sampleRows[0]), isTrue);
        expect(editAppliesToItem(spec, _sampleRows[1]), isFalse);
      },
    );
  });

  group('DevicePluginItemListCard widget', () {
    testWidgets(
      'renderiza resumo, filtros, busca e ações condicionais por linha',
      (tester) async {
        tester.view.physicalSize = const Size(1280, 900);
        tester.view.devicePixelRatio = 1.0;
        addTearDown(tester.view.reset);

        final plugin = _dhcpPlugin();
        final fakeNotifier = _FakePluginsNotifier(
          _stateWithLeases(_sampleRows),
        );
        final opened =
            <({String action, Map<String, dynamic>? initialValues})>[];

        await tester.pumpWidget(
          ProviderScope(
            overrides: <Override>[
              pluginsProvider.overrideWith(() => fakeNotifier),
            ],
            child: MaterialApp(
              theme: AppTheme.light(),
              home: Scaffold(
                body: SingleChildScrollView(
                  child: DevicePluginItemListCard(
                    deviceId: 2,
                    plugin: plugin,
                    listSpec: plugin.list!,
                    isAdmin: true,
                    onOpenAction:
                        (p, action, {initialValues, titleOverride}) async {
                          opened.add((
                            action: action.name,
                            initialValues: initialValues,
                          ));
                        },
                    onActiveRunChanged: (_) {},
                    runPluginOp: (op, {successMessage}) => op(),
                  ),
                ),
              ),
            ),
          ),
        );
        await tester.pumpAndSettle();

        // KPI chips
        expect(find.text('Total: 3'), findsOneWidget);
        expect(find.text('Ativos: 2'), findsOneWidget);
        expect(find.text('Fixos: 1'), findsOneWidget);
        expect(find.text('Dinâmicos: 1'), findsOneWidget);
        expect(find.text('Somente ARP: 1'), findsOneWidget);

        // Ações condicionais: 1 linha fixa (Editar + Remover) e 2 não fixas (Fixar IP)
        expect(find.text('Editar'), findsOneWidget);
        expect(find.text('Remover'), findsOneWidget);
        expect(find.text('Fixar IP'), findsNWidgets(2));

        // Filtro rápido "Somente IPs fixos"
        await tester.tap(find.text('Somente IPs fixos'));
        await tester.pumpAndSettle();
        expect(find.text('10.0.0.120'), findsOneWidget);
        expect(find.text('10.0.0.142'), findsNothing);

        // Volta para Todos e testa busca
        await tester.tap(find.text('Todos os endereços'));
        await tester.pumpAndSettle();
        await tester.enterText(
          find.byKey(const ValueKey<String>('device-list-search-field')),
          'sala-entrada',
        );
        await tester.pumpAndSettle();
        expect(find.text('10.0.0.142'), findsOneWidget);
        expect(find.text('10.0.0.120'), findsNothing);

        // Tocar em "Fixar IP" abre o formulário pré-preenchido com IP/MAC/Nome
        await tester.tap(find.text('Fixar IP'));
        await tester.pumpAndSettle();
        expect(opened, hasLength(1));
        expect(opened.single.action, 'pin_ip');
        expect(opened.single.initialValues?['ip'], '10.0.0.142');
        expect(opened.single.initialValues?['mac'], 'aa:bb:cc:dd:ee:02');
        expect(opened.single.initialValues?['name'], 'sala-entrada');

        // Limpa busca e testa Remover fixação (confirmação direta -> runAction)
        await tester.tap(find.byTooltip('Limpar busca'));
        await tester.pumpAndSettle();
        await tester.tap(find.text('Remover'));
        await tester.pumpAndSettle();
        expect(find.textContaining('10.0.0.120 (geral-casa)'), findsOneWidget);
        await tester.tap(find.widgetWithText(FilledButton, 'Remover fixação'));
        await tester.pumpAndSettle();

        expect(fakeNotifier.calls, hasLength(1));
        expect(fakeNotifier.calls.single.action, 'unpin_ip');
        expect(fakeNotifier.calls.single.confirmWrite, isTrue);
        expect(fakeNotifier.calls.single.params['mac'], 'aa:bb:cc:dd:ee:01');
      },
    );

    testWidgets(
      'renderiza layout compacto em telas estreitas e recarrega após escrita SSE',
      (tester) async {
        tester.view.physicalSize = const Size(420, 900);
        tester.view.devicePixelRatio = 1.0;
        addTearDown(tester.view.reset);

        final plugin = _dhcpPlugin();
        final fakeNotifier = _FakePluginsNotifier(
          _stateWithLeases(_sampleRows),
        );

        await tester.pumpWidget(
          ProviderScope(
            overrides: <Override>[
              pluginsProvider.overrideWith(() => fakeNotifier),
            ],
            child: MaterialApp(
              theme: AppTheme.light(),
              home: Scaffold(
                body: SingleChildScrollView(
                  child: DevicePluginItemListCard(
                    deviceId: 2,
                    plugin: plugin,
                    listSpec: plugin.list!,
                    isAdmin: true,
                    onOpenAction:
                        (p, action, {initialValues, titleOverride}) async {},
                    onActiveRunChanged: (_) {},
                    runPluginOp: (op, {successMessage}) => op(),
                  ),
                ),
              ),
            ),
          ),
        );
        await tester.pumpAndSettle();

        expect(find.text('10.0.0.120'), findsOneWidget);
        expect(find.text('10.0.0.142'), findsOneWidget);

        // Simula escrita `pin_ip` entrando como running e finalizando via SSE -> auto-refresh
        final runningWrite = PluginRunView(
          id: 77,
          pluginId: 7,
          deviceId: 2,
          action: 'pin_ip',
          origin: 'user',
          status: 'running',
          createdAt: DateTime.now().toIso8601String(),
        );
        final currentView = fakeNotifier.state.deviceViews[2]!;
        fakeNotifier.pushState(
          fakeNotifier.state.copyWith(
            deviceViews: <int, DevicePluginsView>{
              2: currentView.copyWith(
                runs: <PluginRunView>[runningWrite, ...currentView.runs],
              ),
            },
          ),
        );
        await tester.pump();

        fakeNotifier.pushState(
          fakeNotifier.state.copyWith(
            deviceViews: <int, DevicePluginsView>{
              2: currentView.copyWith(
                runs: <PluginRunView>[
                  runningWrite.copyWith(status: 'succeeded'),
                  ...currentView.runs,
                ],
              ),
            },
          ),
        );
        await tester.pumpAndSettle();

        expect(
          fakeNotifier.calls.where((c) => c.action == 'list_leases'),
          hasLength(1),
        );
      },
    );
  });
}
