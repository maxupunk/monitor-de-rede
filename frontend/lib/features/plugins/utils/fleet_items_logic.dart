import 'package:flutter/foundation.dart';
import 'package:netmonitor_app/core/utils/json_parsers.dart';
import 'package:netmonitor_app/core/utils/plugin_presentation.dart';
import 'package:netmonitor_app/features/plugins/models/plugin_models.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// A lista de itens de uma frota (as redes Wi-Fi de vários roteadores) e as
/// ações que os botões citam. Funções puras: transformam a última leitura
/// (`statusAction`) nas linhas que a tela desenha e resolvem cada botão para a
/// ação de frota que o backend executa (`POST …/run { action: <id> }`).

/// Um equipamento que tem o item.
@immutable
class FleetItemEntry {
  const FleetItemEntry({
    required this.deviceId,
    required this.name,
    this.state,
  });

  final int deviceId;
  final String name;
  final Object? state;
}

/// Um item como a tela o mostra: uma vez só, com quem o tem.
@immutable
class FleetItemRow {
  const FleetItemRow({
    required this.key,
    required this.item,
    required this.entries,
    required this.active,
    this.subtitle = const <String>[],
    this.detailTotal,
    this.divergent = const <String>{},
    this.itemsByDevice = const <int, Map<String, dynamic>>{},
  });

  final String key;

  /// O item como o primeiro equipamento que o tem o mostra.
  final Map<String, dynamic> item;

  /// Os equipamentos que têm o item, na ordem dos membros.
  final List<FleetItemEntry> entries;

  /// Ligado em algum equipamento.
  final bool active;

  /// Os campos de `subtitle`, já sem os vazios.
  final List<String> subtitle;

  /// A soma do campo de detalhe (ex.: clientes); `null` sem detalhe.
  final num? detailTotal;

  /// Campos do item que não são iguais em todos os equipamentos que o têm
  /// (ex.: as bandas da rede num roteador e no outro).
  final Set<String> divergent;

  /// O item como cada equipamento o tem (os valores de um não valem para o
  /// outro: as bandas da rede podem diferir).
  final Map<int, Map<String, dynamic>> itemsByDevice;

  List<int> get deviceIds =>
      entries.map((entry) => entry.deviceId).toList(growable: false);
}

/// A saída de cada equipamento que respondeu à leitura, por id.
Map<int, Map<String, dynamic>> outputsByDevice(PluginBatchView? batch) {
  final outputs = <int, Map<String, dynamic>>{};
  for (final device in batch?.devices ?? const <BatchDevice>[]) {
    final output = device.output;
    if (device.status == 'succeeded' && output is Map) {
      outputs[device.deviceId] = asJsonMap(output);
    }
  }
  return outputs;
}

/// Os itens na saída de uma ação: a própria saída ou a lista em `field`.
List<Map<String, dynamic>> itemsIn(Object? output, String? field) {
  final list = field == null || field.isEmpty
      ? output
      : (output is Map ? output[field] : null);
  return list is List
      ? list.whereType<Map>().map(asJsonMap).toList(growable: false)
      : const <Map<String, dynamic>>[];
}

bool _hasValue(Object? value) =>
    value != null && (value is! String || value.isNotEmpty);

/// As linhas da frota: cada item uma vez, com os equipamentos que o têm —
/// os membros na ordem deles e, depois, quem respondeu à leitura mas já
/// saiu do aplicativo (com o nome do lote).
List<FleetItemRow> fleetRows({
  required PluginBatchView? batch,
  required PluginItemListSpec spec,
  required List<FleetMember> members,
}) {
  final outputs = outputsByDevice(batch);
  final holders = <({int id, String name, bool member})>[
    for (final member in members)
      (id: member.deviceId, name: member.deviceName, member: true),
    for (final device in batch?.devices ?? const <BatchDevice>[])
      if (!members.any((member) => member.deviceId == device.deviceId))
        (id: device.deviceId, name: device.deviceName, member: false),
  ];
  final keyField = spec.itemKey ?? 'id';
  final order = <String>[];
  final items = <String, Map<String, dynamic>>{};
  final entries = <String, List<FleetItemEntry>>{};
  final active = <String, bool>{};
  final details = <String, num>{};
  final divergent = <String, Set<String>>{};
  final byDevice = <String, Map<int, Map<String, dynamic>>>{};
  // A divergência compara só os membros (quem saiu não dá para marcar).
  final firstMemberItem = <String, Map<String, dynamic>>{};
  // O estado e o detalhe variam por natureza (ligada aqui, clientes lá).
  final ignored = <String>{?spec.stateField, ?spec.detailField};
  for (final holder in holders) {
    for (final item in itemsIn(outputs[holder.id], spec.itemsKey)) {
      final rawKey = item[keyField];
      if (!_hasValue(rawKey)) continue;
      final key = rawKey.toString();
      if (!items.containsKey(key)) {
        order.add(key);
        items[key] = item;
        entries[key] = <FleetItemEntry>[];
        active[key] = false;
        divergent[key] = <String>{};
        byDevice[key] = <int, Map<String, dynamic>>{};
      }
      byDevice[key]![holder.id] = item;
      if (holder.member) {
        final first = firstMemberItem[key];
        if (first == null) {
          firstMemberItem[key] = item;
        } else {
          for (final field in <String>{...first.keys, ...item.keys}) {
            if (field.startsWith('_') || ignored.contains(field)) continue;
            if ('${first[field]}' != '${item[field]}') {
              divergent[key]!.add(field);
            }
          }
        }
      }
      final state = spec.stateField != null ? item[spec.stateField] : null;
      entries[key]!.add(
        FleetItemEntry(deviceId: holder.id, name: holder.name, state: state),
      );
      if (pluginStateTone(state) == SemanticTone.success) active[key] = true;
      final detail = spec.detailField != null
          ? num.tryParse('${item[spec.detailField]}')
          : null;
      if (detail != null) details[key] = (details[key] ?? 0) + detail;
    }
  }
  return order
      .map(
        (key) => FleetItemRow(
          key: key,
          item: items[key]!,
          entries: List<FleetItemEntry>.unmodifiable(entries[key]!),
          active: active[key]!,
          subtitle: spec.subtitleFields
              .map((field) => items[key]![field])
              .where(_hasValue)
              .map((value) => value.toString())
              .toList(growable: false),
          detailTotal: spec.detailField == null ? null : details[key] ?? 0,
          divergent: Set<String>.unmodifiable(divergent[key]!),
          itemsByDevice: Map<int, Map<String, dynamic>>.unmodifiable(
            byDevice[key]!,
          ),
        ),
      )
      .toList(growable: false);
}

/// Os parâmetros de um botão a partir do item (parâmetro → campo), com os
/// valores fixos do botão por cima.
Map<String, dynamic> paramsFromItem(
  PluginItemAction target,
  Map<String, dynamic> item,
) {
  return <String, dynamic>{
    for (final entry in target.fields.entries)
      if (item.containsKey(entry.value)) entry.key: item[entry.value],
    ...target.values,
  };
}

/// O botão já traz o que muda (`values`): vai direto à revisão.
bool isReadyAction(PluginItemAction target) => target.values.isNotEmpty;

/// O botão vale para este item (`showWhen`/`hideWhen`)?
bool appliesTo(PluginItemAction target, Map<String, dynamic> item) {
  if (target.showWhen != null && item[target.showWhen] != true) return false;
  if (target.hideWhen != null && item[target.hideWhen] == true) return false;
  return true;
}

/// As ações de frota que a lista já oferece (novo, editar, remover, botões
/// por item, barra): não se repetem na aba "Avançado".
Set<String> actionsUsedBy(PluginItemListSpec? spec) {
  if (spec == null) return const <String>{};
  return <String>{
    ?spec.addAction?.action,
    ?spec.editAction?.action,
    ?spec.removeAction?.action,
    for (final target in spec.rowActions) target.action,
    ...spec.toolbar,
  }..removeWhere((id) => id.isEmpty);
}

/// A ação de frota pelo id; a de estado e as pré-visualizações também valem
/// (o backend as executa como lote).
PluginFleetAction? fleetActionOf(PluginSummary plugin, String? id) {
  if (id == null || id.isEmpty) return null;
  final fleet = plugin.fleet;
  for (final action in fleet?.actions ?? const <PluginFleetAction>[]) {
    if (action.id == id) return action;
  }
  if (fleet?.statusAction == id) {
    return PluginFleetAction(
      id: id,
      title: plugin.actionByName(id)?.title ?? 'Atualizar',
      action: id,
    );
  }
  for (final owner in fleet?.actions ?? const <PluginFleetAction>[]) {
    if (owner.preview == id) {
      return PluginFleetAction(
        id: id,
        title: 'Revisão: ${owner.title}',
        action: id,
      );
    }
  }
  return null;
}

/// A ação de dispositivo que a ação de frota roda (o esquema do formulário).
PluginAction? deviceActionOf(PluginSummary plugin, PluginFleetAction? action) {
  if (action == null) return null;
  return plugin.actionByName(action.action);
}

/// As ações da aba "Avançado": as de `fleet.tools`, na ordem; sem lista, as
/// que nenhuma outra parte da tela usa. As que acompanham a ação do
/// equipamento (`deviceTools`) ficam junto dela, não aqui.
List<PluginFleetAction> toolsOf(PluginFleetSpec? fleet) {
  if (fleet == null) return const <PluginFleetAction>[];
  final besideDevice = fleet.deviceTools.toSet();
  if (fleet.tools.isNotEmpty) {
    return fleet.tools
        .where((id) => !besideDevice.contains(id))
        .expand((id) => fleet.actions.where((action) => action.id == id))
        .toList(growable: false);
  }
  final used = <String>{
    ...actionsUsedBy(fleet.list),
    ?fleet.deviceAction,
    ...besideDevice,
  };
  return fleet.actions
      .where((action) => !used.contains(action.id))
      .toList(growable: false);
}

/// As ferramentas que acompanham a ação do equipamento, na ordem.
List<PluginFleetAction> deviceToolsOf(PluginFleetSpec? fleet) {
  if (fleet == null) return const <PluginFleetAction>[];
  return fleet.deviceTools
      .expand((id) => fleet.actions.where((action) => action.id == id))
      .toList(growable: false);
}

/// O valor num caminho com pontos (`"_current.radios"`).
Object? valueAt(Object? source, String path) {
  Object? value = source;
  for (final key in path.split('.')) {
    if (value is! Map) return null;
    value = value[key];
  }
  return value;
}

/// Os valores atuais (`current` da ação) de cada equipamento que os tem.
Map<int, Map<String, dynamic>> currentByDevice(
  Map<int, Map<String, dynamic>> outputs,
  String path,
) {
  return <int, Map<String, dynamic>>{
    for (final entry in outputs.entries)
      if (valueAt(entry.value, path) is Map)
        entry.key: asJsonMap(valueAt(entry.value, path)! as Map),
  };
}

/// A sugestão que um resultado traz (`next`): a ação a aplicar e os
/// parâmetros de cada equipamento (ex.: o canal de cada rádio no plano).
@immutable
class FleetFollowUp {
  const FleetFollowUp({
    required this.action,
    required this.title,
    required this.devices,
  });

  final String action;
  final String title;
  final Map<int, Map<String, dynamic>> devices;

  List<int> get deviceIds => devices.keys.toList(growable: false);
}

/// A sugestão do resultado, se houver uma aplicável.
FleetFollowUp? followUpOf(Object? result) {
  if (result is! Map) return null;
  final next = result['next'];
  if (next is! Map) return null;
  final action = next['action'];
  final devicesRaw = next['devices'];
  if (action is! String || action.isEmpty || devicesRaw is! Map) return null;
  final devices = <int, Map<String, dynamic>>{};
  devicesRaw.forEach((key, value) {
    final id = int.tryParse('$key');
    if (id != null && value is Map) devices[id] = asJsonMap(value);
  });
  if (devices.isEmpty) return null;
  return FleetFollowUp(
    action: action,
    title: (next['title'] as String?) ?? 'Aplicar',
    devices: devices,
  );
}

/// Os campos que os equipamentos têm, pelos valores atuais (`current`): sem
/// eles o formulário mostraria, por exemplo, o rádio de 6 GHz a quem não tem.
/// `null` sem valores atuais (o formulário inteiro).
Set<String>? onlyFieldsOf(Iterable<Map<String, dynamic>> current) {
  final names = <String>{for (final values in current) ...values.keys};
  return names.isEmpty ? null : names;
}

/// A revisão diz que nada muda em nenhum equipamento (todos responderam e a
/// lista de mudanças de cada um está vazia).
bool nothingToChange(PluginBatchView? preview) {
  final devices = preview?.devices ?? const <BatchDevice>[];
  return devices.isNotEmpty &&
      devices.every((device) {
        final output = device.output;
        return device.status == 'succeeded' &&
            output is Map &&
            output['changes'] is List &&
            (output['changes'] as List).isEmpty;
      });
}

/// Os parâmetros de um botão que saem de campos divergentes do item: o que o
/// operador salvar vai igual para todos os equipamentos marcados.
List<String> divergentParams(PluginItemAction target, FleetItemRow row) =>
    <String>[
      for (final entry in target.fields.entries)
        if (row.divergent.contains(entry.value)) entry.key,
    ];

/// Os parâmetros de cada equipamento a partir do item **como ele o tem**:
/// um botão pronto ("Desativar rede") não leva as bandas de um roteador para
/// o outro.
Map<int, Map<String, dynamic>> deviceParamsFromItem(
  PluginItemAction target,
  FleetItemRow row,
) => <int, Map<String, dynamic>>{
  for (final entry in row.itemsByDevice.entries)
    entry.key: paramsFromItem(target, entry.value),
};

/// O botão tem tudo o que a ação exige — fixo, ou vindo de um campo que o
/// item de **cada** equipamento tem: pode ir direto à revisão, sem formulário.
bool coversRequired(
  PluginItemAction target,
  Map<String, dynamic>? schema,
  FleetItemRow row,
) {
  bool present(Object? value) =>
      value != null && (value is! String || value.isNotEmpty);
  final items = row.itemsByDevice.isEmpty
      ? <Map<String, dynamic>>[row.item]
      : row.itemsByDevice.values;
  return asStringList(schema?['required']).every((param) {
    if (target.values.containsKey(param)) return true;
    final field = target.fields[param];
    return field != null && items.every((item) => present(item[field]));
  });
}
