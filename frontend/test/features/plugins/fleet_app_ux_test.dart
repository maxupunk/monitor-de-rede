import 'package:material_ui/material_ui.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_riverpod/misc.dart' show Override;
import 'package:flutter_test/flutter_test.dart';
import 'package:netmonitor_app/core/auth/area_access.dart';
import 'package:netmonitor_app/core/auth/auth_state.dart';
import 'package:netmonitor_app/core/network/api_client.dart';
import 'package:netmonitor_app/features/plugins/models/plugin_models.dart';
import 'package:netmonitor_app/features/plugins/pages/plugin_app_page.dart';
import 'package:netmonitor_app/features/plugins/providers/plugin_apps_provider.dart';
import 'package:netmonitor_app/features/plugins/widgets/plugin_settings_form.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// `/apps/:id` com o manifesto do Wi-Fi OpenWrt (o essencial): as redes,
/// os rádios e as ferramentas, executados pelo id da ação de frota.

class _AdminAuth extends AuthNotifier {
  @override
  AuthState build() => const AuthState(
    token: 't',
    initialized: true,
    user: AuthUser(
      id: 1,
      email: 'admin@netmonitor.local',
      fullName: 'Admin',
      role: UserRole.admin,
    ),
  );
}

class _ViewerAuth extends AuthNotifier {
  @override
  AuthState build() => const AuthState(
    token: 't',
    initialized: true,
    user: AuthUser(
      id: 2,
      email: 'leitor@netmonitor.local',
      fullName: 'Leitor',
      role: UserRole.viewer,
    ),
  );
}

typedef _Run = ({
  String action,
  List<int> deviceIds,
  bool confirmWrite,
  Map<String, dynamic> params,
  Map<int, Map<String, dynamic>>? deviceParams,
});

const _schemaNetwork = <String, dynamic>{
  'type': 'object',
  'properties': <String, dynamic>{
    'ssid': <String, dynamic>{'type': 'string', 'title': 'Nome da rede'},
    'original_ssid': <String, dynamic>{
      'type': 'string',
      'title': 'Nome atual',
      'hidden': true,
    },
    'enabled': <String, dynamic>{
      'type': 'boolean',
      'title': 'Rede ligada',
      'default': true,
    },
  },
  'required': <String>['ssid'],
};

const _schemaRadio = <String, dynamic>{
  'type': 'object',
  'properties': <String, dynamic>{
    'radio_2g_channel': <String, dynamic>{
      'type': 'string',
      'title': 'Canal 2,4 GHz',
      'group': 'Rádio 2,4 GHz',
      'enum': <String>['', 'auto', '1', '6', '11'],
      'enumTitles': <String>['Manter como está', 'Automático', '1', '6', '11'],
      'default': '',
    },
    'radio_2g_htmode': <String, dynamic>{
      'type': 'string',
      'title': 'Largura do canal 2,4 GHz',
      'group': 'Rádio 2,4 GHz',
      'enum': <String>['', 'HE20', 'HE40'],
      'enumTitles': <String>[
        'Manter como está',
        '20 MHz (Wi-Fi 6)',
        '40 MHz (Wi-Fi 6)',
      ],
      'default': '',
    },
  },
};

PluginSummary _plugin() => PluginSummary.fromJson(<String, dynamic>{
  'id': 3,
  'slug': 'openwrt-wifi',
  'name': 'Rede Wi-Fi (OpenWrt)',
  'version': '2.8.0',
  'status': 'active',
  'surfaces': <String>['device', 'fleet'],
  'actions': <Map<String, dynamic>>[
    <String, dynamic>{
      'id': 'status',
      'title': 'Estado',
      'effect': 'read',
      'labels': <String, String>{
        'clients': 'Clientes',
        'roaming': 'Roaming',
        'hidden': 'Oculta',
      },
    },
    <String, dynamic>{
      'id': 'scan',
      'title': 'Varrer vizinhos',
      'effect': 'read',
    },
    <String, dynamic>{
      'id': 'preview_network',
      'title': 'Pré-visualizar rede',
      'effect': 'read',
      'params': _schemaNetwork,
    },
    <String, dynamic>{
      'id': 'set_network',
      'title': 'Adicionar ou alterar rede',
      'effect': 'write',
      'params': _schemaNetwork,
    },
    <String, dynamic>{
      'id': 'remove_network',
      'title': 'Remover rede',
      'effect': 'write',
    },
    <String, dynamic>{
      'id': 'set_radio',
      'title': 'Rádios e canais',
      'effect': 'write',
      'params': _schemaRadio,
    },
    <String, dynamic>{'id': 'set_mesh', 'title': 'Mesh', 'effect': 'write'},
  ],
  'fleet': <String, dynamic>{
    'title': 'Rede Wi-Fi OpenWrt',
    'statusAction': 'status',
    'deviceAction': 'radios',
    'deviceTools': <String>['plan_channels'],
    'tools': <String>['plan_channels', 'mesh'],
    'actions': <Map<String, dynamic>>[
      <String, dynamic>{
        'id': 'network',
        'title': 'Rede',
        'action': 'set_network',
        'preview': 'preview_network',
      },
      <String, dynamic>{
        'id': 'remove_network',
        'title': 'Remover rede',
        'action': 'remove_network',
        'preview': 'preview_remove',
      },
      <String, dynamic>{
        'id': 'radios',
        'title': 'Rádios e canais',
        'action': 'set_radio',
        'current': '_current.radios',
      },
      <String, dynamic>{
        'id': 'mesh',
        'title': 'Mesh entre roteadores',
        'action': 'set_mesh',
      },
      <String, dynamic>{
        'id': 'plan_channels',
        'title': 'Otimizar canais',
        'action': 'scan',
        'reduce': 'plan_channels',
        'description': 'Escuta os vizinhos e sugere o canal mais limpo.',
        'labels': <String, String>{'summary': 'Resultado'},
      },
    ],
    'list': <String, dynamic>{
      'title': 'Redes',
      'itemName': 'rede',
      'field': 'networks',
      'key': 'ssid',
      'state': 'state',
      'detail': 'clients',
      'subtitle': <String>['security', 'bands'],
      'add': 'network',
      'edit': <String, dynamic>{
        'action': 'network',
        'params': <String, String>{
          'ssid': 'ssid',
          'original_ssid': 'ssid',
          'enabled': 'enabled',
          'band_5g': 'band_5g',
        },
      },
      'rowActions': <Map<String, dynamic>>[
        <String, dynamic>{
          'action': 'network',
          'label': 'Desativar rede',
          'params': <String, String>{
            'ssid': 'ssid',
            'original_ssid': 'ssid',
            'band_5g': 'band_5g',
          },
          'values': <String, dynamic>{'enabled': false},
          'showWhen': 'enabled',
        },
      ],
      'remove': <String, dynamic>{
        'action': 'remove_network',
        'params': <String, String>{'ssid': 'ssid'},
      },
    },
  },
});

Map<String, dynamic> _net(String ssid, {int clients = 0}) => <String, dynamic>{
  'ssid': ssid,
  'enabled': true,
  'state': 'ativa',
  'security': 'WPA2/WPA3',
  'bands': '2,4 GHz, 5 GHz',
  'band_5g': true,
  'roaming': true,
  'clients': clients,
};

BatchDevice _device(int id, String name, List<Map<String, dynamic>> nets) =>
    BatchDevice(
      deviceId: id,
      deviceName: name,
      status: 'succeeded',
      output: <String, dynamic>{
        'state': 'no_ar',
        'networks': nets,
        '_current': <String, dynamic>{
          'radios': <String, dynamic>{
            'radio_2g_channel': '6',
            'radio_2g_htmode': 'HE20',
          },
        },
      },
    );

class _FakeApps extends PluginAppsNotifier {
  final List<_Run> runs = <_Run>[];

  /// O que a prévia de cada equipamento diz que muda.
  List<Object> previewChanges = const <Object>['uci set wireless.x.ssid=Casa'];

  static const _writes = <String>{'network', 'remove_network', 'radios'};

  /// Falha das próximas chamadas ao servidor.
  Object? failure;
  int cancels = 0;

  @override
  Future<void> cancelBatch(int batchId) async {
    cancels++;
    final error = failure;
    if (error != null) throw error;
  }

  @override
  PluginAppsState build() => PluginAppsState(
    fleets: <int, FleetView>{
      3: FleetView(
        plugin: _plugin(),
        members: const <FleetMember>[
          FleetMember(deviceId: 1, deviceName: 'Borda', ipAddress: '10.0.0.1'),
          FleetMember(
            deviceId: 2,
            deviceName: 'AP assistencia',
            ipAddress: '10.0.0.2',
          ),
          FleetMember(
            deviceId: 3,
            deviceName: 'AP-terraço',
            ipAddress: '10.0.0.3',
          ),
        ],
        batches: <PluginBatchView>[
          PluginBatchView(
            id: 10,
            pluginId: 3,
            action: 'status',
            title: 'Estado',
            status: 'succeeded',
            finishedAt: DateTime.now().toUtc().toIso8601String(),
            devices: <BatchDevice>[
              _device(1, 'Borda', <Map<String, dynamic>>[
                _net('Master', clients: 1),
              ]),
              _device(2, 'AP assistencia', <Map<String, dynamic>>[
                <String, dynamic>{
                  ..._net('Master', clients: 3),
                  'bands': '2,4 GHz',
                  'band_5g': false,
                },
                _net('Visita'),
              ]),
              _device(3, 'AP-terraço', <Map<String, dynamic>>[_net('Master')]),
            ],
          ),
        ],
      ),
    },
  );

  @override
  Future<void> loadFleet(int pluginId) async {}

  @override
  Future<void> fetchApps() async {}

  @override
  Future<int> runAction({
    required int pluginId,
    required String action,
    required List<int> deviceIds,
    required bool confirmWrite,
    Map<String, dynamic> params = const <String, dynamic>{},
    Map<int, Map<String, dynamic>>? deviceParams,
  }) async {
    final error = failure;
    if (error != null) throw error;
    runs.add((
      action: action,
      deviceIds: deviceIds,
      confirmWrite: confirmWrite,
      params: params,
      deviceParams: deviceParams,
    ));
    final id = 100 + runs.length;
    // O plano de canais termina com a sugestão de aplicar (o `next`); a
    // prévia traz o que muda em cada um; a escrita fica rodando até o SSE.
    final fleet = state.fleets[3]!;
    final preview = action.startsWith('preview');
    final running = _writes.contains(action);
    if (running) debugMarkLaunched(id, pluginId, action);
    state = state.copyWith(
      fleets: <int, FleetView>{
        3: fleet.copyWith(
          batches: <PluginBatchView>[
            PluginBatchView(
              id: id,
              pluginId: 3,
              action: action,
              title: action,
              status: running ? 'running' : 'succeeded',
              finishedAt: running
                  ? null
                  : DateTime.now().toUtc().toIso8601String(),
              devices: <BatchDevice>[
                if (preview)
                  for (final deviceId in deviceIds)
                    BatchDevice(
                      deviceId: deviceId,
                      deviceName: 'd$deviceId',
                      status: 'succeeded',
                      output: <String, dynamic>{'changes': previewChanges},
                    ),
              ],
              result: action == 'plan_channels'
                  ? <String, dynamic>{
                      'summary': '1 rádio muda de canal.',
                      'next': <String, dynamic>{
                        'action': 'radios',
                        'title': 'Aplicar o plano de canais',
                        'devices': <String, dynamic>{
                          '2': <String, dynamic>{'radio_2g_channel': '11'},
                        },
                      },
                    }
                  : null,
            ),
            ...fleet.batches,
          ],
        ),
      },
    );
    return id;
  }
}

Future<_FakeApps> _pump(
  WidgetTester tester, {
  bool admin = true,
  Size size = const Size(1280, 1600),
}) async {
  tester.view.physicalSize = size;
  tester.view.devicePixelRatio = 1;
  addTearDown(tester.view.resetPhysicalSize);
  late _FakeApps apps;
  await tester.pumpWidget(
    ProviderScope(
      overrides: <Override>[
        authProvider.overrideWith(admin ? _AdminAuth.new : _ViewerAuth.new),
        pluginAppsProvider.overrideWith(() => apps = _FakeApps()),
      ],
      child: MaterialApp(
        theme: AppTheme.light(),
        home: const Scaffold(body: PluginAppPage(pluginId: 3)),
      ),
    ),
  );
  await tester.pumpAndSettle();
  return apps;
}

Future<void> _openTab(WidgetTester tester, String label) async {
  await tester.tap(find.textContaining(label).first);
  await tester.pumpAndSettle();
}

void main() {
  testWidgets('cada rede uma vez, com onde está, e sem campos crus', (
    tester,
  ) async {
    await _pump(tester);
    expect(find.text('Master'), findsOneWidget);
    expect(find.text('Em todos (3)'), findsOneWidget);
    expect(find.text('Visita'), findsOneWidget);
    expect(find.text('Em 1 de 3'), findsOneWidget);
    expect(find.text('Parcial'), findsOneWidget);
    expect(
      find.text('Roaming'),
      findsNWidgets(2),
      reason: 'o rótulo do estado',
    );
    expect(find.text('Band 2g'), findsNothing);
    expect(find.text('Nova rede'), findsOneWidget);
    expect(tester.takeException(), isNull);
  });

  testWidgets('editar abre preenchido e revisa pela ação de frota', (
    tester,
  ) async {
    final apps = await _pump(tester);
    await tester.tap(find.text('Editar').first);
    await tester.pumpAndSettle();
    expect(find.text('Editar rede "Master"'), findsOneWidget);
    expect(find.widgetWithText(TextFormField, 'Master'), findsOneWidget);

    await tester.tap(find.text('Revisar alterações'));
    await tester.pumpAndSettle();
    final run = apps.runs.single;
    expect(run.action, 'preview_network');
    expect(run.deviceIds.toSet(), <int>{1, 2, 3});
    expect(run.params['original_ssid'], 'Master');
  });

  testWidgets('desativar vai direto à revisão com o que muda', (tester) async {
    final apps = await _pump(tester);
    await tester.tap(find.text('Mais').first);
    await tester.pumpAndSettle();
    await tester.tap(find.text('Desativar rede').last);
    await tester.pumpAndSettle();
    expect(find.text('Rede ligada'), findsOneWidget);
    expect(find.text('Não'), findsOneWidget);
    expect(find.byType(TextFormField), findsNothing, reason: 'sem formulário');

    await tester.tap(find.text('Revisar alterações'));
    await tester.pumpAndSettle();
    expect(apps.runs.single.action, 'preview_network');
    expect(apps.runs.single.params['enabled'], isFalse);
  });

  testWidgets('avançado só com o que as outras abas não oferecem', (
    tester,
  ) async {
    await _pump(tester);
    await _openTab(tester, 'Avançado');
    expect(find.text('Mesh entre roteadores'), findsOneWidget);
    expect(find.text('Otimizar canais'), findsNothing);
    expect(find.text('Rede'), findsNothing);
    expect(find.text('Remover rede'), findsNothing);
  });

  testWidgets('rádios: como está hoje e ajustar só aquele equipamento', (
    tester,
  ) async {
    final apps = await _pump(tester);
    await _openTab(tester, 'Rádios e canais');
    expect(find.text('Rádio 2,4 GHz'), findsNWidgets(3));
    expect(find.text('20 MHz (Wi-Fi 6)'), findsNWidgets(3));

    await tester.tap(find.byKey(const ValueKey<String>('fleet-device-2')));
    await tester.pumpAndSettle();
    expect(find.text('Rádios e canais — AP assistencia'), findsOneWidget);
    expect(find.text('Como está hoje'), findsOneWidget);
    expect(apps.runs, isEmpty);
  });

  testWidgets('analisar canais termina com "Aplicar o plano" por equipamento', (
    tester,
  ) async {
    final apps = await _pump(tester);
    await _openTab(tester, 'Rádios e canais');
    await tester.tap(
      find.byKey(const ValueKey<String>('fleet-device-tool-plan_channels')),
    );
    await tester.pumpAndSettle();
    await tester.tap(find.text('Executar'));
    await tester.pumpAndSettle();
    expect(apps.runs.single.action, 'plan_channels');
    expect(find.text('1 rádio muda de canal.'), findsOneWidget);

    await tester.tap(find.text('Aplicar o plano de canais').first);
    await tester.pumpAndSettle();
    await tester.tap(find.widgetWithText(FilledButton, 'Aplicar'));
    await tester.pump(const Duration(milliseconds: 300));
    final apply = apps.runs.last;
    expect(apply.action, 'radios');
    expect(apply.deviceIds, <int>[2]);
    expect(apply.confirmWrite, isTrue);
    expect(apply.deviceParams, <int, Map<String, dynamic>>{
      2: <String, dynamic>{'radio_2g_channel': '11'},
    });
  });

  testWidgets('editar, revisar e aplicar roda a ação de frota que escreve', (
    tester,
  ) async {
    final apps = await _pump(tester);
    await tester.tap(find.text('Editar').first);
    await tester.pumpAndSettle();
    expect(
      find.textContaining('diferem em'),
      findsOneWidget,
      reason: 'as bandas da Master não são iguais nos três',
    );
    await tester.tap(find.text('Revisar alterações'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Aplicar agora (3)'));
    await tester.pump(const Duration(milliseconds: 300));
    final apply = apps.runs.last;
    expect(apply.action, 'network', reason: 'o id da ação de frota');
    expect(apply.confirmWrite, isTrue);
    expect(apply.deviceIds.toSet(), <int>{1, 2, 3});
  });

  testWidgets('prévia sem mudança não deixa aplicar', (tester) async {
    final apps = await _pump(tester);
    apps.previewChanges = const <Object>[];
    await tester.tap(find.text('Editar').first);
    await tester.pumpAndSettle();
    await tester.tap(find.text('Revisar alterações'));
    await tester.pumpAndSettle();
    expect(find.textContaining('Nada muda'), findsOneWidget);
    final button = tester.widget<ButtonStyleButton>(
      find.ancestor(
        of: find.text('Nada a aplicar'),
        matching: find.bySubtype<ButtonStyleButton>(),
      ),
    );
    expect(button.onPressed, isNull);
  });

  testWidgets('remover vai direto à revisão, sem nome digitado', (
    tester,
  ) async {
    final apps = await _pump(tester);
    await tester.tap(find.text('Mais').first);
    await tester.pumpAndSettle();
    await tester.tap(find.text('Remover rede').last);
    await tester.pumpAndSettle();
    expect(find.byType(TextFormField), findsNothing);
    expect(find.text('Master'), findsWidgets);
    await tester.tap(find.text('Revisar alterações'));
    await tester.pumpAndSettle();
    expect(apps.runs.single.action, 'preview_remove');
    expect(apps.runs.single.params['ssid'], 'Master');
  });

  testWidgets(
    'quando a escrita termina, a leitura dos equipamentos é refeita',
    (tester) async {
      final apps = await _pump(tester);
      await tester.tap(find.text('Editar').first);
      await tester.pumpAndSettle();
      await tester.tap(find.text('Revisar alterações'));
      await tester.pumpAndSettle();
      await tester.tap(find.text('Aplicar agora (3)'));
      await tester.pump(const Duration(milliseconds: 300));
      final write = apps.runs.last;
      expect(write.action, 'network');

      // O SSE diz que o lote de escrita terminou.
      apps.applyBatchUpdated(<String, dynamic>{
        'batch': <String, dynamic>{
          'id': 100 + apps.runs.length,
          'pluginId': 3,
          'action': 'network',
          'status': 'succeeded',
          'finishedAt': DateTime.now().toUtc().toIso8601String(),
        },
      });
      await tester.pump(const Duration(milliseconds: 300));
      expect(apps.runs.last.action, 'status');
      expect(apps.runs.last.deviceIds.toSet(), <int>{1, 2, 3});
      final reads = apps.runs.where((run) => run.action == 'status').length;

      // O mesmo lote de novo (reconexão do SSE) não relê outra vez.
      apps.applyBatchUpdated(<String, dynamic>{
        'batch': <String, dynamic>{
          'id': 100 + apps.runs.length - 1,
          'pluginId': 3,
          'action': 'network',
          'status': 'succeeded',
          'finishedAt': DateTime.now().toUtc().toIso8601String(),
        },
      });
      await tester.pump(const Duration(milliseconds: 300));
      expect(apps.runs.where((run) => run.action == 'status').length, reads);
    },
  );

  testWidgets('quem só lê vê as redes, sem botões de mudar nem ferramentas', (
    tester,
  ) async {
    await _pump(tester, admin: false);
    expect(find.text('Master'), findsOneWidget);
    expect(find.text('Editar'), findsNothing);
    expect(find.text('Nova rede'), findsNothing);
    expect(find.text('QR Wi-Fi'), findsNothing);
    await _openTab(tester, 'Rádios e canais');
    expect(
      find.byKey(const ValueKey<String>('fleet-device-tool-plan_channels')),
      findsNothing,
    );
    expect(find.text('Ajustar'), findsNothing);
  });

  testWidgets('no celular, o fim do plano de canais cabe na tela', (
    tester,
  ) async {
    await _pump(tester, size: const Size(360, 800));
    await _openTab(tester, 'Rádios e canais');
    await tester.ensureVisible(
      find.byKey(const ValueKey<String>('fleet-device-tool-plan_channels')),
    );
    await tester.tap(
      find.byKey(const ValueKey<String>('fleet-device-tool-plan_channels')),
    );
    await tester.pumpAndSettle();
    await tester.tap(find.text('Executar'));
    await tester.pumpAndSettle();
    expect(find.text('Aplicar o plano de canais'), findsWidgets);
    expect(tester.takeException(), isNull, reason: 'sem estouro de layout');
  });

  testWidgets('o fim de uma escrita que esta aba não lançou não relê', (
    tester,
  ) async {
    final apps = await _pump(tester);
    apps.applyBatchUpdated(<String, dynamic>{
      'batch': <String, dynamic>{
        'id': 999,
        'pluginId': 3,
        'action': 'network',
        'status': 'succeeded',
        'finishedAt': DateTime.now().toUtc().toIso8601String(),
      },
    });
    await tester.pump(const Duration(milliseconds: 300));
    expect(
      apps.runs.where((run) => run.action == 'status'),
      isEmpty,
      reason: 'outra aba (ou outro admin) lançou: ela relê, não esta',
    );
  });

  testWidgets('desativar manda a cada roteador a rede como ele a tem', (
    tester,
  ) async {
    final apps = await _pump(tester);
    await tester.tap(find.text('Mais').first);
    await tester.pumpAndSettle();
    await tester.tap(find.text('Desativar rede').last);
    await tester.pumpAndSettle();
    await tester.tap(find.text('Revisar alterações'));
    await tester.pumpAndSettle();
    final preview = apps.runs.single;
    expect(preview.params['enabled'], isFalse);
    expect(preview.deviceParams?[1]?['band_5g'], isTrue);
    expect(
      preview.deviceParams?[2]?['band_5g'],
      isFalse,
      reason: 'o AP assistencia não tem a Master em 5 GHz e continua sem',
    );
    expect(preview.deviceParams?[2]?['enabled'], isFalse);
  });

  testWidgets('digitar no formulário não o recria', (tester) async {
    await _pump(tester);
    await _openTab(tester, 'Rádios e canais');
    await tester.tap(find.byKey(const ValueKey<String>('fleet-device-2')));
    await tester.pumpAndSettle();
    final before = tester.element(find.byType(PluginSettingsForm));
    // Trocar a seleção de equipamentos reconstrói o fluxo.
    await tester.tap(find.byType(CheckboxListTile).first);
    await tester.pumpAndSettle();
    final after = tester.element(find.byType(PluginSettingsForm));
    expect(identical(before, after), isTrue, reason: 'mesmo formulário');
  });

  testWidgets('falha ao aplicar aparece na própria revisão', (tester) async {
    final apps = await _pump(tester);
    await tester.tap(find.text('Editar').first);
    await tester.pumpAndSettle();
    await tester.tap(find.text('Revisar alterações'));
    await tester.pumpAndSettle();
    apps.failure = const ApiException(
      message: 'O agente remoto não está conectado.',
      statusCode: 400,
    );
    await tester.tap(find.textContaining('Aplicar agora'));
    await tester.pumpAndSettle();
    expect(
      find.textContaining('O agente remoto não está conectado.'),
      findsOneWidget,
    );
  });

  testWidgets('falha ao cancelar o lote é mostrada, sem erro solto', (
    tester,
  ) async {
    final apps = await _pump(tester);
    await tester.tap(find.text('Editar').first);
    await tester.pumpAndSettle();
    await tester.tap(find.text('Revisar alterações'));
    await tester.pumpAndSettle();
    await tester.tap(find.textContaining('Aplicar agora'));
    await tester.pump(const Duration(milliseconds: 400));
    apps.failure = const ApiException(
      message: 'O lote já terminou.',
      statusCode: 404,
    );
    await tester.tap(find.text('Cancelar lote'));
    await tester.pump(const Duration(milliseconds: 400));
    expect(tester.takeException(), isNull);
    expect(find.textContaining('O lote já terminou.'), findsOneWidget);
  });

  testWidgets('falha ao atualizar a frota é mostrada', (tester) async {
    final apps = await _pump(tester);
    apps.failure = const ApiException(
      message: 'O plugin está desativado.',
      statusCode: 400,
    );
    await tester.tap(find.text('Atualizar').first);
    await tester.pumpAndSettle();
    expect(tester.takeException(), isNull);
    expect(find.textContaining('O plugin está desativado.'), findsOneWidget);
  });
}
