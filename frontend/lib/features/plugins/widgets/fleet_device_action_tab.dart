import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/utils/plugin_presentation.dart';
import 'package:netmonitor_app/features/plugins/models/plugin_models.dart';
import 'package:netmonitor_app/features/plugins/utils/fleet_items_logic.dart';
import 'package:netmonitor_app/features/plugins/utils/plugin_settings_logic.dart';
import 'package:netmonitor_app/features/plugins/widgets/fleet_actions.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// A ação de cada equipamento (`fleet.deviceAction`, ex.: "Rádios e canais"):
/// como cada um está hoje, o botão que ajusta só ele e, acima, as
/// ferramentas que a acompanham (`fleet.deviceTools`, ex.: analisar os canais
/// de todos e aplicar o plano).
class PluginAppDeviceActionTab extends StatelessWidget {
  const PluginAppDeviceActionTab({
    super.key,
    required this.fleet,
    required this.latestStatus,
    required this.isAdmin,
    this.embedded = false,
  });

  final FleetView fleet;
  final PluginBatchView? latestStatus;
  final bool isAdmin;
  final bool embedded;

  @override
  Widget build(BuildContext context) {
    final spec = fleet.plugin.fleet;
    final action = fleetActionOf(fleet.plugin, spec?.deviceAction);
    final schema = deviceActionOf(fleet.plugin, action)?.paramsSchema;
    if (action == null) return const SizedBox.shrink();
    final outputs = outputsByDevice(latestStatus);
    final current = action.current == null
        ? const <int, Map<String, dynamic>>{}
        : currentByDevice(outputs, action.current!);
    final tools = deviceToolsOf(spec);

    final content = Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        if (isAdmin)
          for (final tool in tools) ...<Widget>[
            _ToolBanner(tool: tool, fleet: fleet, isAdmin: isAdmin),
            const SizedBox(height: 12),
          ],
        if (fleet.members.isEmpty)
          const EmptyStateView(
            title: 'Nenhum equipamento no aplicativo',
            description: 'Adicione os equipamentos na aba Equipamentos.',
            icon: Icons.router_outlined,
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
              for (final member in fleet.members)
                _DeviceCard(
                  member: member,
                  action: action,
                  schema: schema,
                  state: outputs[member.deviceId]?['state'],
                  answered: outputs.containsKey(member.deviceId),
                  read: latestStatus != null,
                  current: current[member.deviceId],
                  fleet: fleet,
                  isAdmin: isAdmin,
                ),
            ],
          ),
      ],
    );
    return embedded ? content : SingleChildScrollView(child: content);
  }
}

/// Uma ferramenta que olha a frota inteira (ex.: analisar os canais): o que
/// ela faz e o botão. O resultado e o "Aplicar" aparecem no próprio fluxo.
class _ToolBanner extends StatelessWidget {
  const _ToolBanner({
    required this.tool,
    required this.fleet,
    required this.isAdmin,
  });

  final PluginFleetAction tool;
  final FleetView fleet;
  final bool isAdmin;

  @override
  Widget build(BuildContext context) {
    final button = FilledButton.icon(
      key: ValueKey<String>('fleet-device-tool-${tool.id}'),
      style: FilledButton.styleFrom(
        backgroundColor: context.semanticColors.plugin,
        foregroundColor: context.semanticColors.onPlugin,
      ),
      onPressed: isAdmin && fleet.members.isNotEmpty
          ? () => openFleetAction(
              context: context,
              fleet: fleet,
              actionId: tool.id,
            )
          : null,
      icon: const Icon(Icons.insights_outlined, size: 18),
      label: Text(tool.title, maxLines: 1, overflow: TextOverflow.ellipsis),
    );
    return NestedPanel(
      tone: SemanticTone.plugin,
      child: LayoutBuilder(
        builder: (context, constraints) {
          final text = Column(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: <Widget>[
              Text(
                tool.title,
                style: context.textTheme.titleSmall?.copyWith(
                  fontWeight: FontWeight.w700,
                ),
              ),
              if (tool.description != null) ...<Widget>[
                const SizedBox(height: 4),
                Text(
                  tool.description!,
                  style: context.textTheme.bodySmall?.copyWith(
                    color: context.colorScheme.onSurface,
                  ),
                ),
              ],
            ],
          );
          if (constraints.maxWidth < 560) {
            return Column(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: <Widget>[
                text,
                const SizedBox(height: 10),
                SymmetricalActionBar(children: <Widget>[button]),
              ],
            );
          }
          return Row(
            children: <Widget>[
              Expanded(child: text),
              const SizedBox(width: 12),
              button,
            ],
          );
        },
      ),
    );
  }
}

/// Um equipamento: como está hoje (agrupado como o formulário, ex.: um bloco
/// por rádio) e o botão que ajusta só ele.
class _DeviceCard extends StatelessWidget {
  const _DeviceCard({
    required this.member,
    required this.action,
    required this.schema,
    required this.state,
    required this.answered,
    required this.read,
    required this.current,
    required this.fleet,
    required this.isAdmin,
  });

  final FleetMember member;
  final PluginFleetAction action;
  final Map<String, dynamic>? schema;
  final Object? state;
  final bool answered;
  final bool read;
  final Map<String, dynamic>? current;
  final FleetView fleet;
  final bool isAdmin;

  @override
  Widget build(BuildContext context) {
    final lines = current == null
        ? const <PluginValueLine>[]
        : describePluginValues(schema, current!);
    final groups = <String?, List<PluginValueLine>>{};
    for (final line in lines) {
      groups.putIfAbsent(line.group, () => <PluginValueLine>[]).add(line);
    }
    final String? message = !read
        ? (isAdmin
              ? 'Ainda não há leitura: toque em "Atualizar" no topo.'
              : 'A leitura aparece aqui quando um administrador atualizar os equipamentos.')
        : !answered
        ? 'Não respondeu à última leitura — veja o motivo na aba Equipamentos.'
        : lines.isEmpty
        ? 'Nada a mostrar deste equipamento.'
        : null;

    return SectionCard(
      title: member.deviceName,
      subtitle: member.ipAddress,
      icon: Icons.router_outlined,
      iconTone: SemanticTone.plugin,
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
          if (message != null)
            Text(
              message,
              style: context.textTheme.bodySmall?.copyWith(
                color: context.colorScheme.onSurface,
              ),
            ),
          for (final entry in groups.entries) ...<Widget>[
            if (entry.key != null)
              Padding(
                padding: const EdgeInsets.only(top: 6, bottom: 2),
                child: Text(
                  entry.key!,
                  style: context.textTheme.labelLarge?.copyWith(
                    fontWeight: FontWeight.w700,
                    color: context.semanticColors.plugin,
                  ),
                ),
              ),
            for (final line in entry.value)
              KeyValueRow(label: line.label, value: line.value),
          ],
          if (isAdmin) ...<Widget>[
            const SizedBox(height: 10),
            SymmetricalActionBar(
              children: <Widget>[
                FilledButton.tonalIcon(
                  key: ValueKey<String>('fleet-device-${member.deviceId}'),
                  style: FilledButton.styleFrom(
                    backgroundColor: context.semanticColors.pluginContainer,
                    foregroundColor: context.semanticColors.onPluginContainer,
                  ),
                  onPressed: member.credentialsReady
                      ? () => openFleetAction(
                          context: context,
                          fleet: fleet,
                          actionId: action.id,
                          title: '${action.title} — ${member.deviceName}',
                          devices: <int>[member.deviceId],
                        )
                      : null,
                  icon: const Icon(Icons.tune, size: 18),
                  label: Text(
                    member.credentialsReady ? 'Ajustar' : 'Sem acesso',
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                  ),
                ),
              ],
            ),
          ],
        ],
      ),
    );
  }
}
