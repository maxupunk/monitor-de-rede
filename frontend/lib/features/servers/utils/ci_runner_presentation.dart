import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/features/core/models/agent_permission_models.dart';
import 'package:netmonitor_app/features/servers/models/agent_models.dart';
import 'package:netmonitor_app/features/servers/models/ci_runner_models.dart';
import 'package:netmonitor_app/features/servers/utils/status_visual.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Linha padrão recomendada de `runs-on` para rotear jobs para qualquer runner Linux do NetMonitor.
const String kRecommendedRunnerRunsOn = 'runs-on: [self-hosted, netmonitor]';

/// Linha padrão recomendada de `runs-on` para pools nativos Windows (ADR 034).
const String kRecommendedWindowsRunnerRunsOn =
    'runs-on: [self-hosted, windows, netmonitor]';

/// Rótulos rápidos sugeridos para pools nativos Windows (ADR 034).
const List<String> kWindowsQuickRunnerLabels = <String>[
  'flutter',
  'x64',
  'msvc',
];

/// Visual semântico do modo de execução (`native` Windows vs `docker` Linux).
StatusVisual runnerRuntimeMeta(String runtime, {String? hostOs}) {
  final isNative =
      runtime.trim().toLowerCase() == 'native' ||
      (runtime.isEmpty && (hostOs ?? '').trim().toLowerCase() == 'windows');
  if (isNative) {
    return const StatusVisual(
      label: 'Windows · Nativo',
      tone: SemanticTone.info,
      icon: Icons.window_outlined,
    );
  }
  return const StatusVisual(
    label: 'Linux · Docker',
    tone: SemanticTone.primary,
    icon: Icons.view_in_ar_outlined,
  );
}

/// Visual semântico do modo de escala (`on_demand` vs `fixed`).
StatusVisual runnerScalingModeMeta(String scalingMode) {
  if (scalingMode.trim().toLowerCase() == 'on_demand') {
    return const StatusVisual(
      label: 'Sob demanda',
      tone: SemanticTone.success,
      icon: Icons.bolt_outlined,
    );
  }
  return const StatusVisual(
    label: 'Fixo',
    tone: SemanticTone.primary,
    icon: Icons.layers_outlined,
  );
}

/// Nome amigável de uma ferramenta detectada no host Windows (ADR 034).
String runnerToolDisplayName(String name) {
  return switch (name.trim().toLowerCase()) {
    'git' => 'Git',
    'flutter' => 'Flutter',
    'vs_build_tools' || 'msvc' || 'vswhere' => 'VS Build Tools / MSVC',
    'cmake' => 'CMake',
    'dotnet' => '.NET',
    _ => name.trim().isNotEmpty ? name.trim() : 'Ferramenta',
  };
}

/// Ícone semântico para uma ferramenta detectada no host Windows (ADR 034).
IconData runnerToolIcon(String name) {
  return switch (name.trim().toLowerCase()) {
    'git' => Icons.merge_type_outlined,
    'flutter' => Icons.widgets_outlined,
    'vs_build_tools' || 'msvc' || 'vswhere' => Icons.build_outlined,
    'cmake' => Icons.architecture_outlined,
    'dotnet' => Icons.developer_board_outlined,
    _ => Icons.extension_outlined,
  };
}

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
String formatRunnerCountsSummary(
  RunnerCounts counts, {
  int queuedJobs = 0,
  bool isOnDemand = false,
}) {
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
  if (queuedJobs > 0) {
    parts.add('$queuedJobs na fila');
  }
  if (parts.isEmpty) {
    return isOnDemand ? '0 ativos · escala sob demanda' : 'Nenhum runner ativo';
  }
  return parts.join(' · ');
}

/// Retorna a mensagem de erro para um rótulo customizado de runner, ou `null`
/// quando o rótulo é válido.
String? validateRunnerLabel(String raw, {bool native = false}) {
  final label = raw.trim();
  final lower = label.toLowerCase();
  if (lower == 'self-hosted' ||
      lower == 'netmonitor' ||
      (native && lower == 'windows')) {
    return native
        ? 'O rótulo "$label" é reservado: self-hosted, netmonitor e windows já são aplicados automaticamente.'
        : 'O rótulo "$label" é reservado: self-hosted e netmonitor já são aplicados automaticamente.';
  }
  if (!_validRunnerLabelPattern.hasMatch(label)) {
    return native
        ? 'Use apenas letras, números, ".", "_" ou "-" (até 50 caracteres; self-hosted, netmonitor e windows já são aplicados automaticamente).'
        : 'Use apenas letras, números, ".", "_" ou "-" (até 50 caracteres, sem self-hosted ou netmonitor).';
  }
  return null;
}

/// Valida rótulo customizado (`^[A-Za-z0-9._-]{1,50}$`, sem os reservados).
bool isValidRunnerLabel(String raw, {bool native = false}) =>
    validateRunnerLabel(raw, native: native) == null;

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

/// Monta a linha `AGENT_ALLOW=...` acrescentando `runner_native` às permissões atuais.
String buildAgentAllowRunnerNativeLine(
  List<String> currentPolicy, {
  bool local = false,
}) => buildAgentAllowLine(currentPolicy, 'runner_native', local: local);

/// Prévia do array `runs-on` incluindo `self-hosted`, `netmonitor` (e `windows` no modo nativo).
List<String> effectiveRunnerLabels(
  List<String> customLabels, {
  bool native = false,
}) {
  final result = native
      ? <String>['self-hosted', 'windows', 'netmonitor']
      : <String>['self-hosted', 'netmonitor'];
  final seen = result.map((e) => e.toLowerCase()).toSet();
  for (final label in customLabels) {
    final trimmed = label.trim();
    if (trimmed.isNotEmpty && seen.add(trimmed.toLowerCase())) {
      result.add(trimmed);
    }
  }
  return result;
}

/// A linha `runs-on` recomendada: os rótulos base mais os escolhidos pelo
/// operador; o de arquitetura Linux fica de fora, como na central.
String recommendedRunnerRunsOn(
  List<String> customLabels, {
  bool native = false,
}) {
  const archLabels = <String>{'linux-x64', 'linux-arm64'};
  final labels = effectiveRunnerLabels(
    customLabels,
    native: native,
  ).where((label) => native || !archLabels.contains(label.toLowerCase()));
  return 'runs-on: [${labels.join(', ')}]';
}

/// Prévia do snippet direto (`runs-on: [self-hosted, netmonitor, ...]`).
String buildPreviewWorkflowSnippet(
  List<String> customLabels, {
  bool native = false,
}) {
  final labels = effectiveRunnerLabels(customLabels, native: native);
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
      os: existing.os ?? agent?.host.os,
      supportsDocker:
          existing.supportsDocker ||
          (agent?.host.supportsDockerRunners ?? false),
      supportsNative:
          existing.supportsNative ||
          (agent?.host.supportsNativeRunners ?? false),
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
  final resolvedOs = agent?.host.os ?? agentPools.firstOrNull?.hostOs;
  final resolvedNative =
      (agent?.host.supportsNativeRunners ?? false) ||
      agentPools.any((p) => p.isNative);
  final resolvedDocker = agent != null
      ? agent.host.supportsDockerRunners
      : !resolvedNative;

  return RunnerHostView(
    agentId: agentId,
    agentName: fallbackName,
    agentOnline: fallbackOnline,
    maxRunners: kDefaultHostMaxRunners,
    liveRunners: liveRunners,
    desiredRunners: desiredRunners,
    os: resolvedOs,
    supportsDocker: resolvedDocker,
    supportsNative: resolvedNative,
  );
}

/// Mescla servidores elegíveis (`policy` com `runner` ou `runner_native`),
/// servidores com pools e entradas já carregadas em `hosts`, ordenados por nome.
List<RunnerHostView> mergeRunnerHosts({
  required List<RunnerHostView> hosts,
  required List<AgentView> agents,
  required List<RunnerPoolView> pools,
}) {
  final ids = <int>{
    for (final host in hosts) host.agentId,
    for (final pool in pools) pool.agentId,
    for (final agent in agents)
      if (agent.host.policy.contains('runner') ||
          agent.host.policy.contains('runner_native'))
        agent.id,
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
