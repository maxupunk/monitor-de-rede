import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/features/core/models/agent_permission_models.dart';
import 'package:netmonitor_app/features/servers/models/agent_models.dart';
import 'package:netmonitor_app/features/servers/models/ci_runner_models.dart';
import 'package:netmonitor_app/features/servers/utils/status_visual.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Linha padrão recomendada de `runs-on` para rotear jobs para qualquer runner do NetMonitor.
const String kRecommendedRunnerRunsOn = 'runs-on: [self-hosted, netmonitor]';

/// Texto discreto informando quando o supervisor fará a próxima tentativa
/// automática de recuperação de um pool em erro/degradado.
String formatRunnerAutoRetryHint(String? backoffUntil, {DateTime? now}) {
  final target = parseDateOrNull(backoffUntil);
  final refNow = (now ?? DateTime.now()).toLocal();
  if (target != null && target.isAfter(refNow)) {
    final hh = target.hour.toString().padLeft(2, '0');
    final mm = target.minute.toString().padLeft(2, '0');
    return 'Nova tentativa automática prevista às $hh:$mm.';
  }
  return 'O NetMonitor tenta recuperar o pool automaticamente assim que a causa for resolvida.';
}

final RegExp _validRunnerLabelPattern = RegExp(r'^[A-Za-z0-9._-]{1,50}$');

/// Mapeamento de status do pool de runners para rótulo, cor semântica e ícone.
StatusVisual runnerPoolStatusMeta(String status) {
  return switch (status) {
    'healthy' => const StatusVisual(
      label: 'Saudável',
      tone: SemanticTone.success,
      icon: Icons.check_circle_outline,
    ),
    'degraded' => const StatusVisual(
      label: 'Degradado',
      tone: SemanticTone.warning,
      icon: Icons.warning_amber_outlined,
    ),
    'starting' => const StatusVisual(
      label: 'Iniciando',
      tone: SemanticTone.info,
      icon: Icons.hourglass_top,
      live: true,
    ),
    'offline' => const StatusVisual(
      label: 'Servidor offline',
      tone: SemanticTone.error,
      icon: Icons.cloud_off_outlined,
    ),
    'disabled' => const StatusVisual(
      label: 'Pausado',
      tone: SemanticTone.secondary,
      icon: Icons.pause_circle_outline,
    ),
    'error' => const StatusVisual(
      label: 'Erro',
      tone: SemanticTone.error,
      icon: Icons.error_outline,
    ),
    'removing' => const StatusVisual(
      label: 'Removendo',
      tone: SemanticTone.warning,
      icon: Icons.delete_outline,
      live: true,
    ),
    _ => StatusVisual(
      label: status,
      tone: SemanticTone.secondary,
      icon: Icons.help_outline,
    ),
  };
}

/// Mapeamento de status de uma instância efêmera de runner.
StatusVisual runnerInstanceStatusMeta(String status) {
  return switch (status) {
    'starting' => const StatusVisual(
      label: 'Iniciando',
      tone: SemanticTone.info,
      icon: Icons.hourglass_top,
      live: true,
    ),
    'idle' => const StatusVisual(
      label: 'Aguardando jobs',
      tone: SemanticTone.success,
      icon: Icons.radio_button_checked,
      live: true,
    ),
    'busy' => const StatusVisual(
      label: 'Em job',
      tone: SemanticTone.primary,
      icon: Icons.play_circle_outline,
      live: true,
    ),
    'finished' => const StatusVisual(
      label: 'Concluído',
      tone: SemanticTone.success,
      icon: Icons.task_alt,
    ),
    'failed' => const StatusVisual(
      label: 'Falhou',
      tone: SemanticTone.error,
      icon: Icons.error_outline,
    ),
    'stopped' => const StatusVisual(
      label: 'Parado',
      tone: SemanticTone.secondary,
      icon: Icons.stop_circle_outlined,
    ),
    'lost' => const StatusVisual(
      label: 'Perdido',
      tone: SemanticTone.warning,
      icon: Icons.link_off,
    ),
    _ => StatusVisual(
      label: status,
      tone: SemanticTone.secondary,
      icon: Icons.help_outline,
    ),
  };
}

/// Mapeamento de severidade do diagnóstico consolidado do pool (`ok` | `warning` | `info`).
StatusVisual runnerDiagnosisSeverityMeta(String severity) {
  return switch (severity) {
    'ok' => const StatusVisual(
      label: 'Saudável',
      tone: SemanticTone.success,
      icon: Icons.check_circle_outline,
    ),
    'warning' => const StatusVisual(
      label: 'Atenção',
      tone: SemanticTone.warning,
      icon: Icons.warning_amber_outlined,
    ),
    'info' => const StatusVisual(
      label: 'Informativo',
      tone: SemanticTone.info,
      icon: Icons.info_outline,
    ),
    _ => const StatusVisual(
      label: 'Informativo',
      tone: SemanticTone.info,
      icon: Icons.info_outline,
    ),
  };
}

/// Mapeamento da classificação somente leitura de um job em `.github/workflows/*.yml`.
StatusVisual runnerWorkflowJobClassificationMeta(String classification) {
  return switch (classification) {
    'uses_runner' => const StatusVisual(
      label: 'Usa o runner',
      tone: SemanticTone.success,
      icon: Icons.check_circle_outline,
    ),
    'ready_to_migrate' => const StatusVisual(
      label: 'Pronto para migrar',
      tone: SemanticTone.info,
      icon: Icons.upgrade_outlined,
    ),
    'github_hosted_only' => const StatusVisual(
      label: 'Fica no GitHub',
      tone: SemanticTone.secondary,
      icon: Icons.cloud_outlined,
    ),
    _ => StatusVisual(
      label: classification,
      tone: SemanticTone.secondary,
      icon: Icons.help_outline,
    ),
  };
}

/// Mapeamento de status/conclusão de uma execução recente do GitHub Actions.
StatusVisual runnerRecentRunStatusMeta(String status, String? conclusion) {
  final normalizedConclusion = conclusion?.trim().toLowerCase();
  if (normalizedConclusion != null && normalizedConclusion.isNotEmpty) {
    return switch (normalizedConclusion) {
      'success' => const StatusVisual(
        label: 'Sucesso',
        tone: SemanticTone.success,
        icon: Icons.check_circle_outline,
      ),
      'failure' => const StatusVisual(
        label: 'Falhou',
        tone: SemanticTone.error,
        icon: Icons.error_outline,
      ),
      'cancelled' => const StatusVisual(
        label: 'Cancelado',
        tone: SemanticTone.secondary,
        icon: Icons.cancel_outlined,
      ),
      'skipped' => const StatusVisual(
        label: 'Ignorado',
        tone: SemanticTone.secondary,
        icon: Icons.skip_next_outlined,
      ),
      _ => StatusVisual(
        label: normalizedConclusion,
        tone: SemanticTone.secondary,
        icon: Icons.help_outline,
      ),
    };
  }
  return switch (status.trim().toLowerCase()) {
    'in_progress' => const StatusVisual(
      label: 'Em andamento',
      tone: SemanticTone.primary,
      icon: Icons.play_circle_outline,
      live: true,
    ),
    'queued' || 'waiting' || 'pending' => const StatusVisual(
      label: 'Na fila',
      tone: SemanticTone.info,
      icon: Icons.hourglass_top,
      live: true,
    ),
    'completed' => const StatusVisual(
      label: 'Concluído',
      tone: SemanticTone.success,
      icon: Icons.task_alt,
    ),
    _ => StatusVisual(
      label: status.isNotEmpty ? status : 'Desconhecido',
      tone: SemanticTone.secondary,
      icon: Icons.help_outline,
    ),
  };
}

/// Resumo legível dos contadores do pool: ex. `"1 ocioso · 1 em job"`.
String formatRunnerCountsSummary(RunnerCounts counts) {
  final parts = <String>[];
  if (counts.idle > 0) {
    parts.add('${counts.idle} ${counts.idle == 1 ? 'ocioso' : 'ociosos'}');
  }
  if (counts.busy > 0) {
    parts.add('${counts.busy} em job');
  }
  if (counts.starting > 0) {
    parts.add('${counts.starting} iniciando');
  }
  return parts.isEmpty ? 'Nenhum runner ativo' : parts.join(' · ');
}

/// Valida rótulo customizado (`^[A-Za-z0-9._-]{1,50}$`, sem os reservados).
bool isValidRunnerLabel(String raw) {
  final label = raw.trim();
  if (!_validRunnerLabelPattern.hasMatch(label)) return false;
  final lower = label.toLowerCase();
  return lower != 'self-hosted' && lower != 'netmonitor';
}

/// Sugere o rótulo de arquitetura a partir de `host.arch` do agente.
String suggestRunnerArchLabel(String? arch) {
  final normalized = (arch ?? '').trim().toLowerCase();
  if (normalized == 'aarch64' || normalized == 'arm64') {
    return 'linux-arm64';
  }
  return 'linux-x64';
}

/// Sugere um nome curto e único para o pool combinando repositório e servidor.
String suggestRunnerPoolName(String repository, String agentName) {
  final repoLeaf = repository.contains('/')
      ? repository.split('/').last
      : repository;
  final raw = '$repoLeaf-$agentName';
  final slug = sanitizeFileSlug(raw, fallback: 'runner-pool')
      .toLowerCase()
      .replaceAll(RegExp(r'[^a-z0-9-]+'), '-')
      .replaceAll(RegExp(r'-{2,}'), '-')
      .replaceAll(RegExp(r'^-+|-+$'), '');
  if (slug.isEmpty) return 'runner-pool';
  return slug.length > 60 ? slug.substring(0, 60) : slug;
}

/// Monta a linha `AGENT_ALLOW=...` acrescentando `runner` às permissões atuais.
String buildAgentAllowRunnerLine(
  List<String> currentPolicy, {
  bool local = false,
}) => buildAgentAllowLine(currentPolicy, 'runner', local: local);

/// Prévia do array `runs-on` incluindo `self-hosted` e `netmonitor`.
List<String> effectiveRunnerLabels(List<String> customLabels) {
  final result = <String>['self-hosted', 'netmonitor'];
  for (final label in customLabels) {
    final trimmed = label.trim();
    if (trimmed.isNotEmpty && !result.contains(trimmed)) {
      result.add(trimmed);
    }
  }
  return result;
}

/// A linha `runs-on` recomendada: os rótulos base mais os escolhidos pelo
/// operador; o de arquitetura fica de fora, como na central.
String recommendedRunnerRunsOn(List<String> customLabels) {
  const archLabels = <String>{'linux-x64', 'linux-arm64'};
  final labels = effectiveRunnerLabels(
    customLabels,
  ).where((label) => !archLabels.contains(label.toLowerCase()));
  return 'runs-on: [${labels.join(', ')}]';
}

/// Prévia do snippet direto (`runs-on: [self-hosted, netmonitor, ...]`).
String buildPreviewWorkflowSnippet(List<String> customLabels) {
  final labels = effectiveRunnerLabels(customLabels);
  return 'runs-on: [${labels.join(', ')}]';
}

/// Resumo dos tetos de CPU e memória por runner em um servidor.
String formatRunnerHostResourceSummary(double? cpus, String? memory) {
  final trimmedMem = memory?.trim() ?? '';
  final parts = <String>[
    if (cpus != null) '${formatDecimal(cpus, maxDigits: 2)} vCPU',
    if (trimmedMem.isNotEmpty) trimmedMem,
  ];
  if (parts.isEmpty) return 'sem teto por runner';
  return 'até ${parts.join(' · ')} por runner';
}

/// Resolve os limites efetivos de um servidor, aplicando o padrão quando ainda
/// não houver entrada vinda da API.
RunnerHostView effectiveRunnerHostLimits(
  int agentId, {
  required List<RunnerHostView> hosts,
  List<AgentView> agents = const <AgentView>[],
  List<RunnerPoolView> pools = const <RunnerPoolView>[],
}) {
  RunnerHostView? existing;
  for (final host in hosts) {
    if (host.agentId == agentId) {
      existing = host;
      break;
    }
  }
  AgentView? agent;
  for (final item in agents) {
    if (item.id == agentId) {
      agent = item;
      break;
    }
  }
  final agentPools = pools.where((p) => p.agentId == agentId).toList();

  if (existing != null) {
    return existing.copyWith(
      agentName: agent?.name.isNotEmpty == true ? agent!.name : null,
      agentOnline: agent?.connected,
    );
  }

  final fallbackName =
      agent?.name ?? agentPools.firstOrNull?.agentName ?? 'Servidor #$agentId';
  final fallbackOnline =
      agent?.connected ?? agentPools.firstOrNull?.agentOnline ?? false;
  final liveRunners = agentPools.fold<int>(
    0,
    (acc, p) => acc + p.counts.totalLive,
  );
  final desiredRunners = agentPools
      .where((p) => p.enabled)
      .fold<int>(0, (acc, p) => acc + p.desiredRunners);

  return RunnerHostView(
    agentId: agentId,
    agentName: fallbackName,
    agentOnline: fallbackOnline,
    maxRunners: kDefaultHostMaxRunners,
    liveRunners: liveRunners,
    desiredRunners: desiredRunners,
  );
}

/// Mescla servidores elegíveis (`policy` com `runner`), servidores com pools e
/// entradas já carregadas em `hosts`, ordenados por nome (case-insensitive).
List<RunnerHostView> mergeRunnerHosts({
  required List<RunnerHostView> hosts,
  required List<AgentView> agents,
  required List<RunnerPoolView> pools,
}) {
  final ids = <int>{
    for (final host in hosts) host.agentId,
    for (final pool in pools) pool.agentId,
    for (final agent in agents)
      if (agent.host.policy.contains('runner')) agent.id,
  };
  final merged =
      <RunnerHostView>[
        for (final id in ids)
          effectiveRunnerHostLimits(
            id,
            hosts: hosts,
            agents: agents,
            pools: pools,
          ),
      ]..sort((a, b) {
        final byName = a.agentName.toLowerCase().compareTo(
          b.agentName.toLowerCase(),
        );
        return byName != 0 ? byName : a.agentId.compareTo(b.agentId);
      });
  return List<RunnerHostView>.unmodifiable(merged);
}
