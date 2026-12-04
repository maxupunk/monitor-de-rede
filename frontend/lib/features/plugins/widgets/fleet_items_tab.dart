import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/utils/mdi_icons.dart';
import 'package:netmonitor_app/core/utils/plugin_presentation.dart';
import 'package:netmonitor_app/features/plugins/models/plugin_models.dart';
import 'package:netmonitor_app/features/plugins/utils/fleet_items_logic.dart';
import 'package:netmonitor_app/features/plugins/utils/plugin_settings_logic.dart';
import 'package:netmonitor_app/features/plugins/widgets/fleet_actions.dart';
import 'package:netmonitor_app/features/plugins/widgets/wifi_qr_dialog.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Os itens que os equipamentos têm (as redes Wi-Fi), cada um uma vez, com
/// quem o tem e o que dá para fazer com ele: editar (em todos que o têm),
/// QR, ligar/desligar e remover — tudo pelo mesmo fluxo de revisão.
class PluginAppItemsTab extends StatelessWidget {
  const PluginAppItemsTab({
    super.key,
    required this.fleet,
    required this.listSpec,
    required this.latestStatus,
    required this.isAdmin,
    this.embedded = false,
  });

  final FleetView fleet;
  final PluginItemListSpec listSpec;
  final PluginBatchView? latestStatus;
  final bool isAdmin;
  final bool embedded;

  String get _itemName => listSpec.itemName ?? 'item';

  @override
  Widget build(BuildContext context) {
    final outputs = outputsByDevice(latestStatus);
    final rows = fleetRows(
      batch: latestStatus,
      spec: listSpec,
      members: fleet.members,
    );
    final statusAction = fleet.plugin.actionByName(
      fleet.plugin.fleet?.statusAction ?? '',
    );
    final addAction = listSpec.addAction;
    final canAdd =
        isAdmin &&
        addAction != null &&
        fleetActionOf(fleet.plugin, addAction.action) != null;

    final content = Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        _ItemsHeader(
          summary: rows.isEmpty
              ? null
              : '${rows.length} ${rows.length == 1 ? _itemName : '${_itemName}s'} '
                    'em ${outputs.length} de ${fleet.members.length} equipamento(s)',
          addLabel: canAdd ? (addAction.title ?? 'Nova $_itemName') : null,
          onAdd: canAdd
              ? () => openFleetAction(
                  context: context,
                  fleet: fleet,
                  actionId: addAction.action,
                  title: 'Nova $_itemName',
                )
              : null,
        ),
        const SizedBox(height: 12),
        if (latestStatus == null)
          EmptyStateView(
            title: 'Ainda não há leitura dos equipamentos',
            description: isAdmin
                ? 'Toque em "Atualizar" no topo para ler o que cada equipamento tem agora.'
                : 'A leitura aparece aqui quando um administrador atualizar os equipamentos.',
            icon: Icons.sync_outlined,
            tone: SemanticTone.plugin,
          )
        else if (outputs.isEmpty)
          const EmptyStateView(
            title: 'Nenhum equipamento respondeu à última leitura',
            description:
                'Veja o motivo de cada um na aba Equipamentos (acesso, rede ou firmware).',
            icon: Icons.portable_wifi_off_outlined,
            tone: SemanticTone.warning,
          )
        else if (rows.isEmpty)
          EmptyStateView(
            title: '${listSpec.title}: nada nos equipamentos ainda',
            description: canAdd
                ? 'Crie a primeira com "${addAction.title ?? 'Nova $_itemName'}".'
                : null,
            icon: Icons.view_list_outlined,
            tone: SemanticTone.plugin,
          )
        else
          ResponsiveGrid(
            xs: 1,
            sm: 1,
            md: 2,
            lg: 2,
            xl: 3,
            children: <Widget>[
              for (final row in rows)
                _FleetItemCard(
                  row: row,
                  fleet: fleet,
                  listSpec: listSpec,
                  statusAction: statusAction,
                  itemName: _itemName,
                  isAdmin: isAdmin,
                ),
            ],
          ),
      ],
    );
    return embedded ? content : SingleChildScrollView(child: content);
  }
}

class _ItemsHeader extends StatelessWidget {
  const _ItemsHeader({this.summary, this.addLabel, this.onAdd});

  final String? summary;
  final String? addLabel;
  final VoidCallback? onAdd;

  @override
  Widget build(BuildContext context) {
    final add = addLabel == null
        ? null
        : FilledButton.icon(
            key: const ValueKey<String>('fleet-items-add'),
            style: FilledButton.styleFrom(
              backgroundColor: context.semanticColors.plugin,
              foregroundColor: context.semanticColors.onPlugin,
            ),
            onPressed: onAdd,
            icon: const Icon(Icons.add, size: 18),
            label: Text(
              addLabel!,
              maxLines: 1,
              overflow: TextOverflow.ellipsis,
            ),
          );
    final text = summary == null
        ? null
        : Text(
            summary!,
            style: context.textTheme.bodyMedium?.copyWith(
              fontWeight: FontWeight.w600,
              color: context.colorScheme.onSurface,
            ),
          );
    return LayoutBuilder(
      builder: (context, constraints) {
        if (constraints.maxWidth < 520) {
          return Column(
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: <Widget>[
              ?text,
              if (text != null && add != null) const SizedBox(height: 8),
              if (add != null) SymmetricalActionBar(children: <Widget>[add]),
            ],
          );
        }
        return Row(
          children: <Widget>[
            Expanded(child: text ?? const SizedBox.shrink()),
            ?add,
          ],
        );
      },
    );
  }
}

class _FleetItemCard extends StatelessWidget {
  const _FleetItemCard({
    required this.row,
    required this.fleet,
    required this.listSpec,
    required this.statusAction,
    required this.itemName,
    required this.isAdmin,
  });

  final FleetItemRow row;
  final FleetView fleet;
  final PluginItemListSpec listSpec;
  final PluginAction? statusAction;
  final String itemName;
  final bool isAdmin;

  Map<String, String> get _labels =>
      statusAction?.labels ?? const <String, String>{};

  /// Um botão sobre o item: o formulário vem preenchido por ele e só os
  /// equipamentos que o têm ficam marcados.
  void _open(
    BuildContext context,
    PluginItemAction target, {
    required String title,
    bool direct = false,
  }) {
    final params = paramsFromItem(target, row.item);
    final divergent = divergentParams(target, row);
    final ready = isReadyAction(target);
    final schema = deviceActionOf(
      fleet.plugin,
      fleetActionOf(fleet.plugin, target.action),
    )?.paramsSchema;
    // Direto só se o botão tem tudo o que a ação exige; senão, formulário.
    final skipForm = (direct || ready) && coversRequired(target, schema, row);
    openFleetAction(
      context: context,
      fleet: fleet,
      actionId: target.action,
      title: title,
      params: params,
      devices: row.deviceIds,
      direct: skipForm,
      // Cada equipamento recebe o item como ele o tem: "Desativar" não leva
      // as bandas de um roteador para o outro.
      deviceParams: skipForm ? deviceParamsFromItem(target, row) : null,
      // O botão pronto mostra só o que muda; remover, o que sai.
      summary: !skipForm ? null : (ready ? target.values : params),
      notice: divergent.isEmpty || skipForm
          ? null
          : 'Os equipamentos que têm "${row.key}" diferem em: '
                '${divergent.map(_paramTitle).join(', ')}. O que você salvar '
                'vale igual para todos os marcados.',
    );
  }

  /// Como o formulário chama o parâmetro (o título no esquema).
  String _paramTitle(String param) {
    final action = deviceActionOf(
      fleet.plugin,
      fleetActionOf(fleet.plugin, listSpec.editAction?.action),
    );
    final property = action?.paramsSchema?['properties'];
    final title = property is Map && property[param] is Map
        ? (property[param] as Map)['title']
        : null;
    return title is String && title.isNotEmpty
        ? title
        : humanizePluginFieldKey(param);
  }

  void _openQr(BuildContext context, PluginWifiQrSpec qr) {
    final holders = row.deviceIds.toSet();
    // Quem tem a rede e acesso primeiro: a senha vem do primeiro que responde.
    final target =
        fleet.members
            .where((m) => holders.contains(m.deviceId) && m.credentialsReady)
            .firstOrNull ??
        fleet.members.where((m) => m.credentialsReady).firstOrNull;
    if (target == null) {
      ScaffoldMessenger.of(context).showSnackBar(
        const SnackBar(
          content: Text(
            'Nenhum equipamento com acesso para ler a senha. Cadastre o acesso na aba Equipamentos.',
          ),
        ),
      );
      return;
    }
    showWifiQrRevealDialog(
      context: context,
      deviceId: target.deviceId,
      deviceName: target.deviceName,
      pluginId: fleet.plugin.id,
      ssid: (row.item[qr.ssid] ?? row.key).toString(),
      encryption: (row.item[qr.encryption] ?? '').toString(),
      hidden: qr.hidden != null && row.item[qr.hidden] == true,
      revealAction: qr.revealAction,
      revealParams: <String, dynamic>{
        for (final entry in qr.revealFields.entries)
          if (row.item.containsKey(entry.value))
            entry.key: row.item[entry.value],
      },
      secretField: qr.secretField,
    );
  }

  /// Campos ligados que dizem algo além do nome, do estado e do subtítulo
  /// (ex.: "Roaming", "Oculta", "Isolada").
  List<String> get _flags {
    final shown = <String>{...row.subtitle.map((v) => v.toLowerCase())};
    final skip = <String>{
      ?listSpec.itemKey,
      ?listSpec.stateField,
      ?listSpec.detailField,
      ...listSpec.subtitleFields,
      'enabled',
    };
    return <String>[
      for (final entry in row.item.entries)
        if (entry.value == true &&
            !entry.key.startsWith('_') &&
            !skip.contains(entry.key) &&
            _labels.containsKey(entry.key) &&
            !shown.any(
              (value) => value.contains(_labels[entry.key]!.toLowerCase()),
            ))
          _labels[entry.key]!,
    ];
  }

  @override
  Widget build(BuildContext context) {
    final state = listSpec.stateField != null
        ? (row.entries
              .firstWhere(
                (entry) => pluginStateTone(entry.state) == SemanticTone.success,
                orElse: () => row.entries.first,
              )
              .state)
        : null;
    final total = fleet.members.length;
    final everywhere = row.entries.length >= total;
    final qr = listSpec.wifiQr;
    final edit = listSpec.editAction;
    final remove = listSpec.removeAction;

    final primary = <ActionBarItem>[
      if (isAdmin && edit != null)
        ActionBarItem(
          id: 'edit',
          label: 'Editar',
          icon: Icons.edit_outlined,
          tone: SemanticTone.plugin,
          emphasis: ActionButtonEmphasis.tonal,
          tooltip: row.entries.length > 1
              ? 'Altera em ${row.entries.length} equipamentos'
              : null,
          onPressed: () =>
              _open(context, edit, title: 'Editar $itemName "${row.key}"'),
        ),
      if (isAdmin && qr != null)
        ActionBarItem(
          id: 'qr',
          label: 'QR Wi-Fi',
          icon: Icons.qr_code_2,
          tone: SemanticTone.plugin,
          emphasis: ActionButtonEmphasis.outlined,
          onPressed: () => _openQr(context, qr),
        ),
    ];
    final secondary = <ActionBarItem>[
      if (isAdmin)
        for (final target in listSpec.rowActions)
          if (appliesTo(target, row.item))
            ActionBarItem(
              id: 'row-${target.title}',
              label: target.title ?? target.action,
              icon: iconFromMdiName(target.icon, fallback: Icons.tune),
              tone: SemanticTone.plugin,
              onPressed: () => _open(
                context,
                target,
                title: '${target.title ?? target.action} "${row.key}"',
              ),
            ),
      if (isAdmin && remove != null)
        ActionBarItem(
          id: 'remove',
          label: 'Remover $itemName',
          icon: Icons.delete_outline,
          destructive: true,
          onPressed: () => _open(
            context,
            remove,
            title: 'Remover $itemName "${row.key}"',
            direct: true,
          ),
        ),
    ];

    return SectionCard(
      title: row.key,
      icon: iconFromMdiName(listSpec.icon, fallback: Icons.view_list_outlined),
      iconTone: row.active ? SemanticTone.plugin : SemanticTone.secondary,
      trailing: state == null
          ? null
          : SemanticChip(
              label: pluginStateLabel(state),
              tone: pluginStateTone(state),
              compact: true,
            ),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: <Widget>[
          if (row.subtitle.isNotEmpty || _flags.isNotEmpty)
            Wrap(
              spacing: 6,
              runSpacing: 6,
              children: <Widget>[
                for (final value in row.subtitle)
                  SemanticChip(
                    label: value,
                    tone: SemanticTone.plugin,
                    compact: true,
                  ),
                for (final flag in _flags)
                  SemanticChip(
                    label: flag,
                    tone: SemanticTone.info,
                    compact: true,
                  ),
              ],
            ),
          const SizedBox(height: 10),
          KeyValueRow(
            label: 'Equipamentos',
            value: everywhere
                ? 'Em todos (${row.entries.length})'
                : 'Em ${row.entries.length} de $total',
            trailing: everywhere
                ? null
                : const SemanticChip(
                    label: 'Parcial',
                    tone: SemanticTone.warning,
                    compact: true,
                  ),
          ),
          Padding(
            padding: const EdgeInsets.only(bottom: 4),
            child: Text(
              row.entries.map((entry) => entry.name).join(' · '),
              style: context.textTheme.bodySmall?.copyWith(
                color: context.colorScheme.onSurface,
              ),
            ),
          ),
          if (row.detailTotal != null && listSpec.detailField != null)
            KeyValueRow(
              label: humanizePluginFieldKey(
                listSpec.detailField!,
                labels: _labels,
              ),
              value: '${row.detailTotal}',
            ),
          if (primary.isNotEmpty || secondary.isNotEmpty) ...<Widget>[
            const SizedBox(height: 10),
            AdaptiveActionsBar.symmetrical(
              primaryActions: primary,
              secondaryActions: secondary,
              maxInlineSecondary: 0,
              overflowLabel: 'Mais',
            ),
          ],
        ],
      ),
    );
  }
}
