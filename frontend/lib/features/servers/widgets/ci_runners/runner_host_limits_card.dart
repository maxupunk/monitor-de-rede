import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/areas/area_models.dart';
import 'package:netmonitor_app/core/auth/area_access.dart';
import 'package:netmonitor_app/core/auth/auth_state.dart';
import 'package:netmonitor_app/features/servers/models/ci_runner_models.dart';
import 'package:netmonitor_app/features/servers/providers/agents_provider.dart';
import 'package:netmonitor_app/features/servers/providers/ci_runners_provider.dart';
import 'package:netmonitor_app/features/servers/utils/agent_presentation.dart';
import 'package:netmonitor_app/features/servers/utils/ci_runner_presentation.dart';
import 'package:netmonitor_app/features/servers/widgets/ci_runners/runner_host_limits_sheet.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Card de limites de runners simultâneos e recursos por servidor (ADR 029).
///
/// Reutilizado no topo de `/deploys/runners` e em Configurações › Servidores.
class RunnerHostLimitsCard extends ConsumerStatefulWidget {
  const RunnerHostLimitsCard({super.key});

  @override
  ConsumerState<RunnerHostLimitsCard> createState() =>
      _RunnerHostLimitsCardState();
}

class _RunnerHostLimitsCardState extends ConsumerState<RunnerHostLimitsCard> {
  @override
  void initState() {
    super.initState();
    WidgetsBinding.instance.addPostFrameCallback((_) async {
      if (!mounted) return;
      final runners = ref.read(ciRunnersProvider);
      final agents = ref.read(agentsProvider);
      final tasks = <Future<void>>[];
      if (!runners.loaded && !runners.loading) {
        tasks.add(ref.read(ciRunnersProvider.notifier).fetchPools());
      }
      if (!agents.loaded && !agents.loading) {
        tasks.add(ref.read(agentsProvider.notifier).fetchAgents());
      }
      if (tasks.isNotEmpty) {
        await Future.wait<void>(tasks);
      }
    });
  }

  @override
  Widget build(BuildContext context) {
    final runnersState = ref.watch(ciRunnersProvider);
    final agentsState = ref.watch(agentsProvider);
    final canAdmin =
        ref.watch(authProvider).roleIn(ProductArea.servers) == UserRole.admin;

    final hosts = mergeRunnerHosts(
      hosts: runnersState.hosts,
      agents: agentsState.agents,
      pools: runnersState.pools,
    );

    return SectionCard(
      title: 'Limites por servidor',
      subtitle:
          'Define o teto de runners simultâneos e de recursos por runner em cada servidor.',
      icon: Icons.tune,
      child: hosts.isEmpty && !runnersState.loaded
          ? (runnersState.error != null
                ? InlineErrorPanel(
                    message: runnersState.error!,
                    onRetry: ref.read(ciRunnersProvider.notifier).fetchPools,
                  )
                : const LoadingStateView(message: 'Carregando os limites...'))
          : hosts.isEmpty
          ? const EmptyStateView(
              icon: Icons.tune,
              title: 'Nenhum servidor liberado para runners',
              description:
                  'Libere a permissão runner (Linux/Docker) ou runner_native '
                  '(Windows nativo) em AGENT_ALLOW no servidor para configurar '
                  'os limites de execução.',
            )
          : Column(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: <Widget>[
                for (var i = 0; i < hosts.length; i++) ...<Widget>[
                  if (i > 0) const SizedBox(height: 10),
                  _RunnerHostRow(host: hosts[i], canAdmin: canAdmin),
                ],
              ],
            ),
    );
  }
}

class _RunnerHostRow extends StatelessWidget {
  const _RunnerHostRow({required this.host, required this.canAdmin});

  final RunnerHostView host;
  final bool canAdmin;

  @override
  Widget build(BuildContext context) {
    final scheme = context.colorScheme;
    final warningColors = context.semanticColors.resolve(
      SemanticTone.warning,
      scheme,
    );
    final isAtLimit =
        host.maxRunners == 0 || host.liveRunners >= host.maxRunners;
    final exceedsLimit = host.desiredRunners > host.maxRunners;
    final displayName = host.agentName.isNotEmpty
        ? host.agentName
        : 'Servidor #${host.agentId}';
    final osVisual = agentOsVisual(host.os);
    final modeLabel = host.supportsNative && host.supportsDocker
        ? 'Nativo + Docker'
        : (host.supportsNative ? 'Modo nativo' : 'Docker');
    final modeTone = host.supportsNative
        ? SemanticTone.info
        : SemanticTone.primary;
    final modeIcon = host.supportsNative
        ? Icons.window_outlined
        : Icons.view_in_ar_outlined;

    return NestedPanel(
      padding: const EdgeInsets.all(12),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: <Widget>[
          Wrap(
            alignment: WrapAlignment.spaceBetween,
            crossAxisAlignment: WrapCrossAlignment.center,
            spacing: 10,
            runSpacing: 8,
            children: <Widget>[
              Wrap(
                crossAxisAlignment: WrapCrossAlignment.center,
                spacing: 8,
                runSpacing: 6,
                children: <Widget>[
                  Text(
                    displayName,
                    style: context.textTheme.titleSmall?.copyWith(
                      fontWeight: FontWeight.w700,
                    ),
                  ),
                  StatusIndicator.fromStatus(
                    host.agentOnline ? 'online' : 'offline',
                    compact: true,
                  ),
                  if (osVisual != null)
                    SemanticChip(
                      compact: true,
                      label: osVisual.label,
                      tone: osVisual.tone,
                      icon: osVisual.icon,
                    ),
                  SemanticChip(
                    compact: true,
                    label: modeLabel,
                    tone: modeTone,
                    icon: modeIcon,
                  ),
                  SemanticChip(
                    compact: true,
                    label: '${host.liveRunners}/${host.maxRunners} em uso',
                    tone: isAtLimit ? SemanticTone.warning : SemanticTone.info,
                  ),
                ],
              ),
              if (canAdmin)
                OutlinedButton.icon(
                  onPressed: () =>
                      showRunnerHostLimitsSheet(context, host: host),
                  icon: const Icon(Icons.tune, size: 16),
                  label: const Text('Ajustar'),
                ),
            ],
          ),
          const SizedBox(height: 6),
          Text(
            formatRunnerHostResourceSummary(host.cpus, host.memory),
            style: context.textTheme.bodySmall?.copyWith(
              color: scheme.onSurfaceVariant,
            ),
          ),
          if (host.tools.isNotEmpty) ...<Widget>[
            const SizedBox(height: 8),
            Wrap(
              spacing: 6,
              runSpacing: 6,
              children: host.tools
                  .map((tool) {
                    final label = runnerToolDisplayName(tool.name);
                    return SemanticChip(
                      compact: true,
                      tone: tool.available
                          ? SemanticTone.success
                          : SemanticTone.warning,
                      icon: tool.available
                          ? runnerToolIcon(tool.name)
                          : Icons.warning_amber_outlined,
                      label: tool.available
                          ? (tool.version != null
                                ? '$label ${tool.version}'
                                : label)
                          : '$label · ausente',
                    );
                  })
                  .toList(growable: false),
            ),
          ],
          if (exceedsLimit) ...<Widget>[
            const SizedBox(height: 8),
            NestedPanel(
              tone: SemanticTone.warning,
              padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 8),
              child: Row(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: <Widget>[
                  Icon(
                    Icons.warning_amber_outlined,
                    size: 18,
                    color: warningColors.foreground,
                  ),
                  const SizedBox(width: 8),
                  Expanded(
                    child: Text(
                      'Os pools pedem ${host.desiredRunners}; o limite é ${host.maxRunners}.',
                      style: context.textTheme.bodySmall?.copyWith(
                        color: warningColors.onContainer,
                        fontWeight: FontWeight.w600,
                      ),
                    ),
                  ),
                ],
              ),
            ),
          ],
        ],
      ),
    );
  }
}
