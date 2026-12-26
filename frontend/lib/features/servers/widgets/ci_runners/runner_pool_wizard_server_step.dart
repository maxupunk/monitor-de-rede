import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/features/servers/models/agent_models.dart';
import 'package:netmonitor_app/features/servers/models/ci_runner_models.dart';
import 'package:netmonitor_app/features/servers/providers/ci_runners_provider.dart';
import 'package:netmonitor_app/features/servers/utils/ci_runner_presentation.dart';
import 'package:netmonitor_app/features/servers/widgets/agent_allow_line.dart';
import 'package:netmonitor_app/features/servers/widgets/ci_runners/runner_tools_wrap.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Passo 1 do assistente de pool: seleção do servidor (Linux/Docker ou Windows
/// nativo), exibindo ferramentas detectadas via [RunnerToolsWrap] e motivos de
/// inelegibilidade.
class RunnerPoolWizardServerStep extends StatelessWidget {
  const RunnerPoolWizardServerStep({
    super.key,
    required this.loading,
    required this.loadError,
    required this.eligible,
    required this.ineligible,
    required this.selectedAgentId,
    required this.runnersState,
    required this.runtimeForAgent,
    required this.onRetryLoad,
    required this.onSelectAgent,
  });

  final bool loading;
  final String? loadError;
  final List<AgentView> eligible;
  final List<AgentView> ineligible;
  final int? selectedAgentId;
  final CiRunnersState runnersState;
  final String Function(AgentView agent) runtimeForAgent;
  final VoidCallback onRetryLoad;
  final ValueChanged<AgentView> onSelectAgent;

  @override
  Widget build(BuildContext context) {
    if (loading) {
      return const LoadingStateView(message: 'Carregando servidores...');
    }
    if (eligible.isEmpty && ineligible.isEmpty && loadError != null) {
      return InlineErrorPanel(message: loadError!, onRetry: onRetryLoad);
    }
    if (eligible.isEmpty && ineligible.isEmpty) {
      return const NestedPanel(
        tone: SemanticTone.warning,
        child: Text(
          'Nenhum servidor Linux com Docker ou Windows nativo foi encontrado. '
          'Cadastre ou conecte um agente em Servidores remotos.',
        ),
      );
    }

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        Text(
          'Escolha em qual servidor os runners vão executar',
          style: context.textTheme.titleSmall?.copyWith(
            fontWeight: FontWeight.w700,
          ),
        ),
        const SizedBox(height: 10),
        for (final agent in eligible) ...<Widget>[
          Builder(
            builder: (context) {
              final runtime = runtimeForAgent(agent);
              final isNative = runtime == 'native';
              final runtimeMeta = runnerRuntimeMeta(
                runtime,
                hostOs: agent.host.os,
              );
              final hostView = runnersState.hostFor(agent.id);
              final hostTools = hostView?.tools ?? const <RunnerToolStatus>[];
              final subtitleParts = <String>[
                agent.host.arch ?? 'x86_64',
                if (isNative)
                  'Execução nativa (sem Docker) · Permissão runner_native ativa'
                else
                  'Docker ${agent.host.docker.version ?? 'disponível'} · Permissão runner ativa',
              ];
              return Column(
                crossAxisAlignment: CrossAxisAlignment.stretch,
                children: <Widget>[
                  ChoiceCard(
                    title: agent.name,
                    subtitle: subtitleParts.join(' · '),
                    icon: runtimeMeta.icon,
                    tone: runtimeMeta.tone,
                    badge: runtimeMeta.label,
                    badgeTone: runtimeMeta.tone,
                    selected: selectedAgentId == agent.id,
                    onTap: () => onSelectAgent(agent),
                  ),
                  if (hostTools.isNotEmpty) ...<Widget>[
                    const SizedBox(height: 6),
                    Padding(
                      padding: const EdgeInsets.only(left: 4),
                      child: RunnerToolsWrap(tools: hostTools),
                    ),
                  ],
                ],
              );
            },
          ),
          const SizedBox(height: 8),
        ],
        if (ineligible.isNotEmpty) ...<Widget>[
          const SizedBox(height: 6),
          Text(
            'Servidores indisponíveis para runners',
            style: context.textTheme.labelLarge?.copyWith(
              fontWeight: FontWeight.w700,
              color: context.colorScheme.onSurfaceVariant,
            ),
          ),
          const SizedBox(height: 8),
          for (final agent in ineligible) ...<Widget>[
            IneligibleRunnerAgentCard(
              agent: agent,
              maxRunners:
                  runnersState.hostFor(agent.id)?.maxRunners ??
                  kDefaultHostMaxRunners,
            ),
            const SizedBox(height: 8),
          ],
        ],
      ],
    );
  }
}

/// Card informativo explicando por que um servidor não está elegível para
/// executar pools de runners (offline, sem permissão ou limite zerado).
class IneligibleRunnerAgentCard extends StatelessWidget {
  const IneligibleRunnerAgentCard({
    super.key,
    required this.agent,
    required this.maxRunners,
  });

  final AgentView agent;
  final int maxRunners;

  @override
  Widget build(BuildContext context) {
    final isWindows = agent.host.isWindows;
    final requiredPerm = isWindows ? 'runner_native' : 'runner';
    final runtimeMeta = runnerRuntimeMeta(
      isWindows ? 'native' : 'docker',
      hostOs: agent.host.os,
    );
    final missingPermission = !agent.host.policy.contains(requiredPerm);
    final zeroLimit = agent.connected && !missingPermission && maxRunners <= 0;
    final reason = !agent.connected
        ? 'Agente offline no momento.'
        : missingPermission
        ? (isWindows
              ? 'A permissão "runner_native" não está liberada em AGENT_ALLOW '
                    'neste servidor Windows. Acrescente a linha abaixo em '
                    r'C:\ProgramData\NetMonitorAgent\agent.env (ou gere um novo '
                    'código de instalação com Runners nativos marcado) e '
                    'reinicie o serviço NetMonitorAgent.'
              : (agent.local
                    ? 'A permissão "runner" não está liberada para o agente local da '
                          'central. Acrescente-a ao LOCAL_AGENT_ALLOW no .env da central '
                          '(a linha abaixo) e recrie o agente: '
                          'docker compose up -d netmonitor-agent. A política é local '
                          'ao servidor — a central não a amplia sozinha.'
                    : 'A permissão "runner" não está liberada em AGENT_ALLOW neste '
                          'servidor. Acrescente a linha abaixo à configuração do agente e '
                          'reinicie-o.'))
        : zeroLimit
        ? 'Limite de runners zerado neste servidor (0). Ajuste em Limites por servidor.'
        : 'Servidor indisponível para runners.';
    final envLine = isWindows
        ? buildAgentAllowRunnerNativeLine(agent.host.policy, local: agent.local)
        : buildAgentAllowRunnerLine(agent.host.policy, local: agent.local);
    final badgeLabel = !agent.connected
        ? 'Offline'
        : (missingPermission
              ? 'Sem permissão $requiredPerm'
              : 'Limite zerado (0)');

    return NestedPanel(
      tone: SemanticTone.warning,
      padding: const EdgeInsets.all(12),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: <Widget>[
          Wrap(
            alignment: WrapAlignment.spaceBetween,
            crossAxisAlignment: WrapCrossAlignment.center,
            spacing: 8,
            runSpacing: 6,
            children: <Widget>[
              Row(
                mainAxisSize: MainAxisSize.min,
                children: <Widget>[
                  Icon(runtimeMeta.icon, size: 18),
                  const SizedBox(width: 8),
                  Flexible(
                    child: Text(
                      agent.name,
                      style: context.textTheme.titleSmall?.copyWith(
                        fontWeight: FontWeight.w700,
                      ),
                    ),
                  ),
                ],
              ),
              Wrap(
                spacing: 6,
                runSpacing: 4,
                children: <Widget>[
                  SemanticChip(
                    compact: true,
                    tone: runtimeMeta.tone,
                    icon: runtimeMeta.icon,
                    label: runtimeMeta.label,
                  ),
                  SemanticChip(
                    compact: true,
                    tone: !agent.connected
                        ? SemanticTone.error
                        : SemanticTone.warning,
                    label: badgeLabel,
                  ),
                ],
              ),
            ],
          ),
          const SizedBox(height: 6),
          Text(reason, style: context.textTheme.bodySmall),
          if (missingPermission) ...<Widget>[
            const SizedBox(height: 8),
            AgentAllowLine(line: envLine),
          ],
        ],
      ),
    );
  }
}
