import 'package:flutter/foundation.dart';
import 'package:netmonitor_app/core/utils/json_parsers.dart';
import 'package:netmonitor_app/features/plugins/models/plugin_models.dart';
import 'package:netmonitor_app/features/plugins/utils/fleet_items_logic.dart';
import 'package:netmonitor_app/features/plugins/utils/plugin_settings_logic.dart';

/// Coluna normalizada de uma lista declarativa de plugin de dispositivo.
@immutable
class DeviceListColumn {
  const DeviceListColumn({required this.key, required this.label});

  final String key;
  final String label;
}

/// Opção de filtro rápido declarada no parâmetro `filter` da ação `source`.
@immutable
class DeviceListFilterOption {
  const DeviceListFilterOption({required this.value, required this.label});

  final String value;
  final String label;
}

/// Resumo calculado a partir das linhas carregadas da lista de itens.
@immutable
class DeviceItemListSummary {
  const DeviceItemListSummary({
    required this.total,
    required this.activeCount,
    required this.fixedCount,
    required this.dynamicCount,
    required this.arpOnlyCount,
    required this.hasFixedDimension,
    required this.hasStateDimension,
  });

  final int total;
  final int activeCount;
  final int fixedCount;
  final int dynamicCount;
  final int arpOnlyCount;
  final bool hasFixedDimension;
  final bool hasStateDimension;
}

/// Extrai os itens da saída de uma execução do `sourceAction` do plugin.
///
/// Suporta saída como lista direta (`[{...}]`) ou objeto contendo `itemsKey`
/// (`{ items: [...] }`), reaproveitando `itemsIn` de `fleet_items_logic.dart`.
List<Map<String, dynamic>> deviceListItemsFromOutput(
  Object? output,
  PluginItemListSpec spec,
) {
  if (output is List) {
    return itemsIn(output, null);
  }
  return itemsIn(output, spec.itemsKey);
}

/// Última execução concluída com sucesso para `(pluginId, actionName)`.
PluginRunView? latestSucceededRunForAction(
  List<PluginRunView> runs, {
  required int pluginId,
  required String actionName,
}) {
  for (final run in runs) {
    if (run.pluginId == pluginId &&
        run.action == actionName &&
        run.status == 'succeeded') {
      return run;
    }
  }
  return null;
}

/// Execução em andamento para `(pluginId, actionName)`, se houver.
PluginRunView? runningRunForAction(
  List<PluginRunView> runs, {
  required int pluginId,
  required String actionName,
}) {
  for (final run in runs) {
    if (run.pluginId == pluginId &&
        run.action == actionName &&
        run.status == 'running') {
      return run;
    }
  }
  return null;
}

/// Resolve as colunas visíveis a partir de `spec.columns` ou das chaves das linhas.
List<DeviceListColumn> resolveDeviceListColumns(
  PluginItemListSpec spec,
  List<Map<String, dynamic>> rows, {
  Map<String, String> labels = const <String, String>{},
}) {
  if (spec.columns.isNotEmpty) {
    return spec.columns
        .map((col) {
          final key = (col['key'] ?? '').toString().trim();
          final rawLabel = (col['label'] ?? '').toString().trim();
          return DeviceListColumn(
            key: key,
            label: rawLabel.isNotEmpty
                ? rawLabel
                : humanizePluginFieldKey(key, labels: labels),
          );
        })
        .where((col) => col.key.isNotEmpty)
        .toList(growable: false);
  }
  if (rows.isEmpty) return const <DeviceListColumn>[];
  return rows.first.keys
      .where((key) => !key.startsWith('_') && key != 'fixed')
      .map(
        (key) => DeviceListColumn(
          key: key,
          label: humanizePluginFieldKey(key, labels: labels),
        ),
      )
      .toList(growable: false);
}

/// Extrai opções de filtro rápido quando `sourceAction` declara um enum `filter`.
List<DeviceListFilterOption> extractQuickFilterOptions(
  PluginAction? sourceAction,
) {
  final fields = parsePluginSchemaFields(sourceAction?.paramsSchema);
  for (final field in fields) {
    if (field.name == 'filter' &&
        field.options != null &&
        field.options!.isNotEmpty) {
      final options = field.options!;
      final titles = field.titles;
      return <DeviceListFilterOption>[
        for (var i = 0; i < options.length; i++)
          DeviceListFilterOption(
            value: '${options[i]}',
            label: titles != null && i < titles.length && titles[i].isNotEmpty
                ? titles[i]
                : '${options[i]}',
          ),
      ];
    }
  }
  return const <DeviceListFilterOption>[];
}

/// Calcula contadores de resumo genéricos a partir das linhas carregadas.
DeviceItemListSummary summarizeDeviceListItems(
  List<Map<String, dynamic>> rows,
) {
  var active = 0;
  var fixed = 0;
  var dynamicCount = 0;
  var arpOnly = 0;
  var hasFixed = false;
  var hasState = false;

  for (final row in rows) {
    if (row.containsKey('fixed')) {
      hasFixed = true;
      if (row['fixed'] == true) {
        fixed++;
      } else {
        final kind = row['kind']?.toString().toLowerCase() ?? '';
        if (kind == 'arp') {
          arpOnly++;
        } else {
          dynamicCount++;
        }
      }
    }
    final stateRaw = row['state']?.toString().toLowerCase();
    if (stateRaw != null && stateRaw.isNotEmpty) {
      hasState = true;
      if (stateRaw == 'ativo' ||
          stateRaw == 'online' ||
          stateRaw == 'up' ||
          stateRaw == 'ok') {
        active++;
      }
    }
  }

  return DeviceItemListSummary(
    total: rows.length,
    activeCount: active,
    fixedCount: fixed,
    dynamicCount: dynamicCount,
    arpOnlyCount: arpOnly,
    hasFixedDimension: hasFixed,
    hasStateDimension: hasState,
  );
}

/// Aplica filtro rápido + busca local instantânea sobre as linhas carregadas.
List<Map<String, dynamic>> filterDeviceListItems(
  List<Map<String, dynamic>> rows, {
  String query = '',
  String filter = 'all',
  List<DeviceListColumn> columns = const <DeviceListColumn>[],
}) {
  final needle = query.trim().toLowerCase();
  final normalizedFilter = filter.trim().toLowerCase();

  return rows
      .where((row) {
        if (normalizedFilter == 'fixed' && row['fixed'] != true) {
          return false;
        }
        if (normalizedFilter == 'dynamic') {
          final kind = row['kind']?.toString().toLowerCase() ?? '';
          if (row['fixed'] == true || kind == 'arp') return false;
        }
        if (normalizedFilter == 'online') {
          final state = row['state']?.toString().toLowerCase() ?? '';
          if (state != 'ativo' && state != 'online' && state != 'up') {
            return false;
          }
        }
        if (needle.isEmpty) return true;
        final keys = columns.isNotEmpty
            ? columns.map((c) => c.key)
            : row.keys.where((k) => !k.startsWith('_'));
        for (final key in keys) {
          final value = row[key];
          if (value != null &&
              value.toString().toLowerCase().contains(needle)) {
            return true;
          }
        }
        return false;
      })
      .toList(growable: false);
}

/// Decide se uma ação de linha deve abrir o formulário pré-preenchido em vez
/// de pedir apenas confirmação direta.
///
/// Ações de criação/edição (ex.: `pin_ip`) abrem o formulário preenchido para o
/// operador revisar ou informar um nome amigável; ações destrutivas/diretas
/// cujos parâmetros obrigatórios já vêm do item (ex.: `unpin_ip`) pedem
/// confirmação direta com 1 clique.
bool shouldOpenFormForRowAction({
  required PluginItemListSpec spec,
  required PluginItemAction itemAction,
  required PluginAction action,
  required Map<String, dynamic> mappedParams,
}) {
  if (itemAction.action == spec.editAction?.action ||
      itemAction.action == spec.addAction?.action) {
    return true;
  }
  final requiredParams = asStringList(action.paramsSchema?['required']);
  for (final req in requiredParams) {
    final val = mappedParams[req];
    if (val == null || (val is String && val.trim().isEmpty)) {
      return true;
    }
  }
  return false;
}

/// Rótulo legível do item para mensagens de confirmação (ex.: `10.0.0.120 (geral-casa)`).
String describeDeviceListItem(
  Map<String, dynamic> item,
  PluginItemListSpec spec,
) {
  final ip = item['ip']?.toString().trim() ?? '';
  final name = item['name']?.toString().trim() ?? '';
  final mac = item['mac']?.toString().trim() ?? '';
  if (ip.isNotEmpty && name.isNotEmpty) return '$ip ($name)';
  if (ip.isNotEmpty && mac.isNotEmpty) return '$ip ($mac)';
  if (name.isNotEmpty) return name;
  final keyField = spec.itemKey ?? 'id';
  final keyVal = item[keyField]?.toString().trim() ?? '';
  return keyVal.isNotEmpty ? keyVal : (spec.itemName ?? 'item');
}

/// Indica se o botão `editAction` se aplica ao item (`showWhen`/`hideWhen`).
bool editAppliesToItem(PluginItemListSpec spec, Map<String, dynamic> item) {
  final edit = spec.editAction;
  if (edit == null) return false;
  if (edit.showWhen != null || edit.hideWhen != null) {
    return appliesTo(edit, item);
  }
  // Quando o item tem dimensão `fixed` e há uma rowAction com `hideWhen: fixed`
  // usando a mesma ação (como `pin_ip`), `edit` aparece apenas nos itens fixos
  // para não duplicar dois botões para a mesma ação na mesma linha.
  if (item.containsKey('fixed') &&
      spec.rowActions.any(
        (ra) => ra.action == edit.action && ra.hideWhen == 'fixed',
      )) {
    return item['fixed'] == true;
  }
  return true;
}
