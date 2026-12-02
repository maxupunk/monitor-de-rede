import 'package:flutter_test/flutter_test.dart';
import 'package:netmonitor_app/features/plugins/models/plugin_models.dart';
import 'package:netmonitor_app/features/plugins/utils/fleet_items_logic.dart';
import 'package:netmonitor_app/features/plugins/utils/plugin_settings_logic.dart';

/// O manifesto do Wi-Fi OpenWrt, no essencial: a lista de redes e as ações
/// que os botões citam.
PluginItemListSpec _networks() => PluginItemListSpec.fromJson(<String, dynamic>{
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
    },
  },
  'rowActions': <Map<String, dynamic>>[
    <String, dynamic>{
      'action': 'network',
      'label': 'Desativar rede',
      'params': <String, String>{'ssid': 'ssid', 'original_ssid': 'ssid'},
      'values': <String, dynamic>{'enabled': false},
      'showWhen': 'enabled',
    },
    <String, dynamic>{
      'action': 'network',
      'label': 'Ativar rede',
      'params': <String, String>{'ssid': 'ssid', 'original_ssid': 'ssid'},
      'values': <String, dynamic>{'enabled': true},
      'hideWhen': 'enabled',
    },
  ],
  'remove': <String, dynamic>{
    'action': 'remove_network',
    'params': <String, String>{'ssid': 'ssid'},
  },
  'wifiQr': <String, dynamic>{
    'ssid': 'ssid',
    'encryption': 'encryption',
    'secret': 'key',
    'reveal': <String, dynamic>{
      'action': 'reveal_key',
      'params': <String, String>{'ssid': 'ssid'},
    },
  },
});

PluginFleetSpec _fleet({List<String> tools = const <String>[]}) =>
    PluginFleetSpec.fromJson(<String, dynamic>{
      'title': 'Rede Wi-Fi',
      'statusAction': 'status',
      'deviceAction': 'radios',
      'deviceTools': <String>['plan_channels'],
      'tools': tools,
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
        <String, dynamic>{'id': 'mesh', 'title': 'Mesh', 'action': 'set_mesh'},
        <String, dynamic>{
          'id': 'plan_channels',
          'title': 'Otimizar canais',
          'action': 'scan',
          'reduce': 'plan_channels',
        },
      ],
      'list': _networks().toJsonForTest(),
    });

extension on PluginItemListSpec {
  // A lista volta pelo `fromJson` da frota: basta o mesmo mapa.
  Map<String, dynamic> toJsonForTest() => <String, dynamic>{
    'title': title,
    'field': itemsKey,
    'key': itemKey,
    'add': addAction?.action,
    'edit': <String, dynamic>{'action': editAction?.action},
    'remove': <String, dynamic>{'action': removeAction?.action},
  };
}

PluginSummary _plugin(PluginFleetSpec fleet) => PluginSummary(
  id: 3,
  slug: 'openwrt-wifi',
  name: 'Rede Wi-Fi (OpenWrt)',
  version: '2.8.0',
  fleet: fleet,
  actions: const <PluginAction>[
    PluginAction(
      name: 'status',
      title: 'Estado',
      labels: <String, String>{'band_2g': '2,4 GHz', 'clients': 'Clientes'},
    ),
    PluginAction(name: 'set_network', title: 'Rede', effect: 'write'),
    PluginAction(name: 'set_radio', title: 'Rádios', effect: 'write'),
  ],
);

const _members = <FleetMember>[
  FleetMember(deviceId: 1, deviceName: 'Borda', ipAddress: '10.0.0.1'),
  FleetMember(deviceId: 2, deviceName: 'AP assistencia', ipAddress: '10.0.0.2'),
  FleetMember(deviceId: 3, deviceName: 'AP-terraço', ipAddress: '10.0.0.3'),
];

Map<String, dynamic> _net(
  String ssid, {
  bool enabled = true,
  int clients = 0,
  String bands = '2,4 GHz',
}) => <String, dynamic>{
  'ssid': ssid,
  'enabled': enabled,
  'state': enabled ? 'ativa' : 'desativada',
  'security': 'WPA2/WPA3',
  'bands': bands,
  'clients': clients,
};

PluginBatchView _status(Map<int, List<Map<String, dynamic>>> byDevice) =>
    PluginBatchView(
      id: 10,
      pluginId: 3,
      action: 'status',
      title: 'Estado',
      status: 'succeeded',
      devices: <BatchDevice>[
        for (final entry in byDevice.entries)
          BatchDevice(
            deviceId: entry.key,
            deviceName: 'd${entry.key}',
            status: 'succeeded',
            output: <String, dynamic>{
              'networks': entry.value,
              '_current': <String, dynamic>{
                'radios': <String, dynamic>{'radio_2g_channel': '6'},
              },
            },
          ),
        const BatchDevice(
          deviceId: 9,
          deviceName: 'fora',
          status: 'failed',
          error: 'sem acesso',
        ),
      ],
    );

void main() {
  group('fleetRows', () {
    test('cada rede uma vez, com quem a tem e a soma dos clientes', () {
      final rows = fleetRows(
        batch: _status(<int, List<Map<String, dynamic>>>{
          1: <Map<String, dynamic>>[_net('Master', clients: 1)],
          2: <Map<String, dynamic>>[
            _net('Master', clients: 3),
            _net('Visita', enabled: false),
          ],
          3: <Map<String, dynamic>>[_net('Master')],
        }),
        spec: _networks(),
        members: _members,
      );

      expect(rows.map((row) => row.key), <String>['Master', 'Visita']);
      final master = rows.first;
      expect(master.deviceIds, <int>[1, 2, 3]);
      expect(master.entries.map((e) => e.name), <String>[
        'Borda',
        'AP assistencia',
        'AP-terraço',
      ]);
      expect(master.detailTotal, 4);
      expect(master.active, isTrue);
      expect(master.subtitle, <String>['WPA2/WPA3', '2,4 GHz']);
      final visita = rows.last;
      expect(visita.deviceIds, <int>[2]);
      expect(visita.active, isFalse, reason: 'desativada em todos');
    });

    test('equipamento que falhou não entra e item sem chave é ignorado', () {
      final batch = _status(<int, List<Map<String, dynamic>>>{
        1: <Map<String, dynamic>>[
          <String, dynamic>{'ssid': ''},
          _net('Master'),
        ],
      });
      expect(outputsByDevice(batch).keys, <int>[1], reason: 'o 9 falhou');
      final rows = fleetRows(
        batch: batch,
        spec: _networks(),
        members: _members,
      );
      expect(rows.single.key, 'Master');
    });

    test(
      'quem respondeu e já saiu do aplicativo aparece com o nome do lote',
      () {
        final rows = fleetRows(
          batch: _status(<int, List<Map<String, dynamic>>>{
            7: <Map<String, dynamic>>[_net('Master')],
          }),
          spec: _networks(),
          members: _members,
        );
        expect(rows.single.entries.single.name, 'd7');
      },
    );
  });

  group('botões sobre um item', () {
    final spec = _networks();

    test('editar parte do item: o nome atual vai em original_ssid', () {
      final params = paramsFromItem(spec.editAction!, _net('Master'));
      expect(params, <String, dynamic>{
        'ssid': 'Master',
        'original_ssid': 'Master',
        'enabled': true,
      });
      expect(isReadyAction(spec.editAction!), isFalse);
    });

    test('desativar já diz o que muda e só vale para a rede ligada', () {
      final disable = spec.rowActions.first;
      final enable = spec.rowActions.last;
      expect(isReadyAction(disable), isTrue);
      expect(paramsFromItem(disable, _net('Master'))['enabled'], isFalse);
      expect(appliesTo(disable, _net('Master')), isTrue);
      expect(appliesTo(disable, _net('Master', enabled: false)), isFalse);
      expect(appliesTo(enable, _net('Master')), isFalse);
      expect(appliesTo(enable, _net('Master', enabled: false)), isTrue);
    });

    test('o QR lê a senha pelos params do reveal', () {
      expect(spec.wifiQr!.revealAction, 'reveal_key');
      expect(spec.wifiQr!.revealFields, <String, String>{'ssid': 'ssid'});
    });
  });

  group('ações de frota', () {
    test('o botão resolve para a ação de frota que o backend executa', () {
      final plugin = _plugin(_fleet());
      final network = fleetActionOf(plugin, 'network')!;
      expect(network.id, 'network', reason: 'é o id que vai no run');
      expect(network.preview, 'preview_network');
      expect(deviceActionOf(plugin, network)!.name, 'set_network');
      expect(fleetActionOf(plugin, 'status')!.title, 'Estado');
      expect(fleetActionOf(plugin, 'preview_network')!.title, 'Revisão: Rede');
      expect(fleetActionOf(plugin, 'set_network'), isNull);
    });

    test('avançado sem o que a lista e os rádios já oferecem', () {
      expect(
        toolsOf(_fleet()).map((action) => action.id),
        <String>['mesh'],
        reason:
            'rede e remover estão na lista; rádios e canais junto dos rádios',
      );
      expect(
        toolsOf(
          _fleet(tools: <String>['plan_channels', 'mesh']),
        ).map((action) => action.id),
        <String>['mesh'],
      );
      expect(deviceToolsOf(_fleet()).map((action) => action.id), <String>[
        'plan_channels',
      ]);
    });

    test('valores atuais dos rádios por equipamento', () {
      final outputs = outputsByDevice(
        _status(<int, List<Map<String, dynamic>>>{
          1: <Map<String, dynamic>>[],
          2: <Map<String, dynamic>>[],
        }),
      );
      final current = currentByDevice(outputs, '_current.radios');
      expect(current.keys, <int>[1, 2]);
      expect(current[1]!['radio_2g_channel'], '6');
      expect(valueAt(outputs[1], '_current.nada'), isNull);
    });

    test('a sugestão do plano vira a aplicação por equipamento', () {
      final followUp = followUpOf(<String, dynamic>{
        'summary': '1 rádio muda',
        'next': <String, dynamic>{
          'action': 'radios',
          'title': 'Aplicar o plano de canais',
          'devices': <String, dynamic>{
            '2': <String, dynamic>{'radio_2g_channel': '11'},
          },
        },
      })!;
      expect(followUp.action, 'radios');
      expect(followUp.deviceIds, <int>[2]);
      expect(followUp.devices[2], <String, dynamic>{'radio_2g_channel': '11'});
      expect(followUpOf(<String, dynamic>{'summary': 'nada a mudar'}), isNull);
      expect(
        followUpOf(<String, dynamic>{
          'next': <String, dynamic>{
            'action': 'radios',
            'devices': <String, dynamic>{},
          },
        }),
        isNull,
        reason: 'sem equipamento não há o que aplicar',
      );
    });
  });

  group('o que o formulário mostra e a revisão diz', () {
    test('campo diferente entre os equipamentos vira aviso no editar', () {
      final rows = fleetRows(
        batch: _status(<int, List<Map<String, dynamic>>>{
          1: <Map<String, dynamic>>[_net('Master', clients: 1)],
          2: <Map<String, dynamic>>[_net('Master', bands: '5 GHz')],
        }),
        spec: _networks(),
        members: _members,
      );
      final master = rows.single;
      expect(master.divergent, <String>{'bands'}, reason: 'clientes não conta');
      final edit = PluginItemAction(
        action: 'network',
        fields: const <String, String>{'ssid': 'ssid', 'bandas': 'bands'},
      );
      expect(divergentParams(edit, master), <String>['bandas']);
    });

    test('só os campos que os equipamentos têm', () {
      expect(onlyFieldsOf(const <Map<String, dynamic>>[]), isNull);
      expect(
        onlyFieldsOf(<Map<String, dynamic>>[
          <String, dynamic>{'radio_2g_channel': '6'},
          <String, dynamic>{'radio_5g_channel': '36'},
        ]),
        <String>{'radio_2g_channel', 'radio_5g_channel'},
      );
      final schema = <String, dynamic>{
        'type': 'object',
        'properties': <String, dynamic>{
          'radio_2g_channel': <String, dynamic>{'group': 'Rádio 2,4 GHz'},
          'radio_2g_txpower': <String, dynamic>{'group': 'Rádio 2,4 GHz'},
          'radio_6g_channel': <String, dynamic>{'group': 'Rádio 6 GHz'},
          'mesh_id': <String, dynamic>{'type': 'string'},
        },
        'required': <String>['radio_6g_channel', 'mesh_id'],
      };
      final shown = pluginSchemaForPresentGroups(schema, <String>{
        'radio_2g_channel',
      })!;
      expect((shown['properties'] as Map).keys, <String>[
        'radio_2g_channel',
        'radio_2g_txpower',
        'mesh_id',
      ], reason: 'o grupo presente vem inteiro; sem grupo nunca some');
      expect(shown['required'], <String>['mesh_id']);
      expect(pluginSchemaForPresentGroups(schema, null), same(schema));
      expect(
        pluginSchemaForPresentGroups(schema, <String>{'enabled'}),
        isNot(same(schema)),
        reason: 'mesh desligado: os rádios somem, o mesh fica',
      );
    });

    test('prévia sem mudança em nenhum equipamento', () {
      PluginBatchView preview(List<Object?> outputs) => PluginBatchView(
        id: 1,
        pluginId: 3,
        action: 'preview_network',
        title: 'Prévia',
        status: 'succeeded',
        devices: <BatchDevice>[
          for (var i = 0; i < outputs.length; i++)
            BatchDevice(
              deviceId: i + 1,
              deviceName: 'd$i',
              status: 'succeeded',
              output: outputs[i],
            ),
        ],
      );
      expect(nothingToChange(null), isFalse);
      expect(
        nothingToChange(
          preview(<Object?>[
            <String, dynamic>{'changes': <Object>[]},
            <String, dynamic>{'changes': <Object>[]},
          ]),
        ),
        isTrue,
      );
      expect(
        nothingToChange(
          preview(<Object?>[
            <String, dynamic>{'changes': <Object>[]},
            <String, dynamic>{
              'changes': <Object>['uci set'],
            },
          ]),
        ),
        isFalse,
      );
      expect(
        nothingToChange(preview(<Object?>['texto livre'])),
        isFalse,
        reason: 'sem lista de mudanças não dá para afirmar',
      );
    });
  });

  test('pular o formulário exige o campo no item de cada equipamento', () {
    final rows = fleetRows(
      batch: _status(<int, List<Map<String, dynamic>>>{
        1: <Map<String, dynamic>>[_net('Master')],
        2: <Map<String, dynamic>>[
          <String, dynamic>{..._net('Master'), 'security': ''},
        ],
      }),
      spec: _networks(),
      members: _members,
    );
    const schema = <String, dynamic>{
      'required': <String>['ssid', 'encryption'],
    };
    const byItem = PluginItemAction(
      action: 'network',
      fields: <String, String>{'ssid': 'ssid', 'encryption': 'security'},
    );
    expect(
      coversRequired(byItem, schema, rows.single),
      isFalse,
      reason: 'no equipamento 2 o campo está vazio',
    );
    const fixed = PluginItemAction(
      action: 'network',
      fields: <String, String>{'ssid': 'ssid'},
      values: <String, dynamic>{'encryption': 'psk2'},
    );
    expect(coversRequired(fixed, schema, rows.single), isTrue);
  });

  test('o vazio de um equipamento chega a ele (não vem do primeiro)', () {
    const schema = <String, dynamic>{
      'type': 'object',
      'properties': <String, dynamic>{
        'network': <String, dynamic>{'type': 'string'},
        'enabled': <String, dynamic>{'type': 'boolean'},
      },
    };
    final own = normalizePluginFormParams(schema, <String, dynamic>{
      'network': '',
      'enabled': false,
    }, omitEmpty: false);
    expect(own, <String, dynamic>{'network': '', 'enabled': false});
  });
}
