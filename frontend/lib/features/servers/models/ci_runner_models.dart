import 'package:flutter/foundation.dart';
import 'package:netmonitor_app/core/utils/json_parsers.dart';

/// Teto absoluto de runners simultâneos por servidor (ADR 029).
const int kMaxRunnersPerHost = 32;

/// Teto padrão de runners simultâneos por servidor quando ainda não configurado.
const int kDefaultHostMaxRunners = 2;

/// Estado de uma ferramenta detectada no host para runners nativos (ADR 034).
@immutable
class RunnerToolStatus {
  const RunnerToolStatus({
    required this.name,
    required this.available,
    this.version,
    this.path,
  });

  final String name;
  final bool available;
  final String? version;
  final String? path;

  factory RunnerToolStatus.fromJson(Map<String, dynamic> json) {
    final rawVersion = (json['version'] as String?)?.trim();
    final rawPath = (json['path'] as String?)?.trim();
    return RunnerToolStatus(
      name: (json['name'] as String?) ?? '',
      available: parseBool(json['available']),
      version: (rawVersion != null && rawVersion.isNotEmpty)
          ? rawVersion
          : null,
      path: (rawPath != null && rawPath.isNotEmpty) ? rawPath : null,
    );
  }
}

/// Limite de runners simultâneos e recursos por runner de um servidor (ADR 029 / ADR 034).
/// Também é o payload do evento SSE `deploys:runner-host`.
@immutable
class RunnerHostView {
  const RunnerHostView({
    required this.agentId,
    required this.agentName,
    required this.agentOnline,
    this.maxRunners = kDefaultHostMaxRunners,
    this.cpus,
    this.memory,
    this.liveRunners = 0,
    this.desiredRunners = 0,
    this.os,
    this.supportsDocker = true,
    this.supportsNative = false,
    this.tools = const <RunnerToolStatus>[],
    this.updatedBy,
    this.updatedAt,
  });

  final int agentId;
  final String agentName;
  final bool agentOnline;
  final int maxRunners;
  final double? cpus;
  final String? memory;
  final int liveRunners;
  final int desiredRunners;
  final String? os;
  final bool supportsDocker;
  final bool supportsNative;
  final List<RunnerToolStatus> tools;
  final String? updatedBy;
  final String? updatedAt;

  bool get isWindows => (os ?? '').trim().toLowerCase() == 'windows';

  RunnerHostView copyWith({
    String? agentName,
    bool? agentOnline,
    int? maxRunners,
    double? cpus,
    bool clearCpus = false,
    String? memory,
    bool clearMemory = false,
    int? liveRunners,
    int? desiredRunners,
    String? os,
    bool? supportsDocker,
    bool? supportsNative,
    List<RunnerToolStatus>? tools,
    String? updatedBy,
    String? updatedAt,
  }) {
    return RunnerHostView(
      agentId: agentId,
      agentName: agentName ?? this.agentName,
      agentOnline: agentOnline ?? this.agentOnline,
      maxRunners: maxRunners ?? this.maxRunners,
      cpus: clearCpus ? null : (cpus ?? this.cpus),
      memory: clearMemory ? null : (memory ?? this.memory),
      liveRunners: liveRunners ?? this.liveRunners,
      desiredRunners: desiredRunners ?? this.desiredRunners,
      os: os ?? this.os,
      supportsDocker: supportsDocker ?? this.supportsDocker,
      supportsNative: supportsNative ?? this.supportsNative,
      tools: tools ?? this.tools,
      updatedBy: updatedBy ?? this.updatedBy,
      updatedAt: updatedAt ?? this.updatedAt,
    );
  }

  static RunnerHostView? tryFromJson(Map<String, dynamic> json) {
    final agentId = parseIntOrNull(json['agentId']);
    if (agentId == null || agentId <= 0) return null;
    return RunnerHostView.fromJson(json);
  }

  factory RunnerHostView.fromJson(Map<String, dynamic> json) {
    final rawMemory = json['memory'] as String?;
    final trimmedMemory = rawMemory?.trim();
    final rawOs = (json['os'] as String?)?.trim();
    return RunnerHostView(
      agentId: parseIntOrNull(json['agentId']) ?? 0,
      agentName: (json['agentName'] as String?) ?? '',
      agentOnline: parseBool(json['agentOnline']),
      maxRunners: (parseIntOrNull(json['maxRunners']) ?? kDefaultHostMaxRunners)
          .clamp(0, kMaxRunnersPerHost),
      cpus: parseDoubleOrNull(json['cpus']),
      memory: (trimmedMemory != null && trimmedMemory.isNotEmpty)
          ? trimmedMemory
          : null,
      liveRunners: parseIntOrNull(json['liveRunners']) ?? 0,
      desiredRunners: parseIntOrNull(json['desiredRunners']) ?? 0,
      os: (rawOs != null && rawOs.isNotEmpty) ? rawOs : null,
      supportsDocker: json.containsKey('supportsDocker')
          ? parseBool(json['supportsDocker'], fallback: true)
          : true,
      supportsNative: parseBool(json['supportsNative']),
      tools: List<RunnerToolStatus>.unmodifiable(
        asJsonList(json['tools'], RunnerToolStatus.fromJson),
      ),
      updatedBy: json['updatedBy'] as String?,
      updatedAt: json['updatedAt'] as String?,
    );
  }
}

/// DTO de atualização dos limites de runners de um servidor (`PUT /deploys/runners/github/hosts/{agentId}`).
@immutable
class RunnerHostLimitsInput {
  const RunnerHostLimitsInput({
    required this.maxRunners,
    this.cpus,
    this.memory,
  });

  final int maxRunners;
  final double? cpus;
  final String? memory;

  Map<String, dynamic> toJson() {
    final trimmedMemory = memory?.trim();
    return <String, dynamic>{
      'maxRunners': maxRunners,
      'cpus': cpus,
      'memory': (trimmedMemory != null && trimmedMemory.isNotEmpty)
          ? trimmedMemory
          : null,
    };
  }
}

/// Contadores ao vivo de runners efêmeros de um pool (ADR 029).
@immutable
class RunnerCounts {
  const RunnerCounts({this.starting = 0, this.idle = 0, this.busy = 0});

  final int starting;
  final int idle;
  final int busy;

  int get totalLive => starting + idle + busy;

  factory RunnerCounts.fromJson(Map<String, dynamic> json) {
    return RunnerCounts(
      starting: parseIntOrNull(json['starting']) ?? 0,
      idle: parseIntOrNull(json['idle']) ?? 0,
      busy: parseIntOrNull(json['busy']) ?? 0,
    );
  }
}

/// Uma instância efêmera de runner (ativa ou histórica).
@immutable
class RunnerView {
  const RunnerView({
    required this.id,
    required this.name,
    required this.status,
    this.jobName,
    this.jobResult,
    this.startedAt,
    this.jobStartedAt,
    this.finishedAt,
    this.error,
  });

  final int id;
  final String name;
  final String status;
  final String? jobName;
  final String? jobResult;
  final String? startedAt;
  final String? jobStartedAt;
  final String? finishedAt;
  final String? error;

  bool get isLive =>
      status == 'starting' || status == 'idle' || status == 'busy';

  factory RunnerView.fromJson(Map<String, dynamic> json) {
    return RunnerView(
      id: parseIntOrNull(json['id']) ?? 0,
      name: (json['name'] as String?) ?? '',
      status: (json['status'] as String?) ?? 'starting',
      jobName: json['jobName'] as String?,
      jobResult: json['jobResult'] as String?,
      startedAt: json['startedAt'] as String?,
      jobStartedAt: json['jobStartedAt'] as String?,
      finishedAt: json['finishedAt'] as String?,
      error: json['error'] as String?,
    );
  }
}

/// Pool de self-hosted runners do GitHub provisionado por um agente (ADR 029 / ADR 034).
/// Também é o payload do evento SSE `deploys:runner-pool`.
@immutable
class RunnerPoolView {
  const RunnerPoolView({
    required this.id,
    required this.name,
    required this.agentId,
    required this.agentName,
    required this.agentOnline,
    required this.connectionId,
    required this.scope,
    this.repository,
    this.organization,
    required this.labels,
    this.fullLabels = const <String>[],
    required this.runsOn,
    required this.workflowSnippet,
    required this.fallbackSnippet,
    required this.desiredRunners,
    required this.enabled,
    this.runtime = 'docker',
    this.scalingMode = 'fixed',
    this.queuedJobs = 0,
    this.hostOs,
    this.cpus,
    this.memory,
    this.toolCache = false,
    this.publicRepository = false,
    this.publicAcknowledgedBy,
    this.publicAcknowledgedAt,
    required this.status,
    this.lastError,
    this.backoffUntil,
    this.counts = const RunnerCounts(),
    this.runners = const <RunnerView>[],
    this.createdAt = '',
    this.updatedAt = '',
  });

  final int id;
  final String name;
  final int agentId;
  final String agentName;
  final bool agentOnline;
  final int connectionId;
  final String scope;
  final String? repository;
  final String? organization;
  final List<String> labels;
  final List<String> fullLabels;
  final String runsOn;
  final String workflowSnippet;
  final String fallbackSnippet;
  final int desiredRunners;
  final bool enabled;
  final String runtime;
  final String scalingMode;
  final int queuedJobs;
  final String? hostOs;
  final double? cpus;
  final String? memory;
  final bool toolCache;
  final bool publicRepository;
  final String? publicAcknowledgedBy;
  final String? publicAcknowledgedAt;
  final String status;
  final String? lastError;
  final String? backoffUntil;
  final RunnerCounts counts;
  final List<RunnerView> runners;
  final String createdAt;
  final String updatedAt;

  bool get isNative => runtime == 'native';
  bool get isOnDemand => scalingMode == 'on_demand';
  bool get isWindows =>
      isNative || (hostOs ?? '').trim().toLowerCase() == 'windows';

  /// Lista completa de rótulos efetivos do pool (priorizando `fullLabels`).
  List<String> get effectiveLabels =>
      fullLabels.isNotEmpty ? fullLabels : labels;

  /// Rótulos configuráveis pelo operador (sem os obrigatórios `self-hosted`,
  /// `netmonitor` e, no modo nativo Windows, `windows`).
  List<String> get customLabels => effectiveLabels
      .where((l) {
        final lower = l.toLowerCase();
        if (lower == 'self-hosted' || lower == 'netmonitor') return false;
        if (isNative && lower == 'windows') return false;
        return true;
      })
      .toList(growable: false);

  String get targetLabel => repository ?? organization ?? name;

  RunnerPoolView copyWith({
    String? status,
    bool? enabled,
    int? desiredRunners,
    String? scalingMode,
    int? queuedJobs,
  }) {
    return RunnerPoolView(
      id: id,
      name: name,
      agentId: agentId,
      agentName: agentName,
      agentOnline: agentOnline,
      connectionId: connectionId,
      scope: scope,
      repository: repository,
      organization: organization,
      labels: labels,
      fullLabels: fullLabels,
      runsOn: runsOn,
      workflowSnippet: workflowSnippet,
      fallbackSnippet: fallbackSnippet,
      desiredRunners: desiredRunners ?? this.desiredRunners,
      enabled: enabled ?? this.enabled,
      runtime: runtime,
      scalingMode: scalingMode ?? this.scalingMode,
      queuedJobs: queuedJobs ?? this.queuedJobs,
      hostOs: hostOs,
      cpus: cpus,
      memory: memory,
      toolCache: toolCache,
      publicRepository: publicRepository,
      publicAcknowledgedBy: publicAcknowledgedBy,
      publicAcknowledgedAt: publicAcknowledgedAt,
      status: status ?? this.status,
      lastError: lastError,
      backoffUntil: backoffUntil,
      counts: counts,
      runners: runners,
      createdAt: createdAt,
      updatedAt: updatedAt,
    );
  }

  static RunnerPoolView? tryFromJson(Map<String, dynamic> json) {
    final id = parseIntOrNull(json['id']);
    final name = json['name'];
    if (id == null || id <= 0 || name is! String || name.trim().isEmpty) {
      return null;
    }
    return RunnerPoolView.fromJson(json);
  }

  factory RunnerPoolView.fromJson(Map<String, dynamic> json) {
    final labels = List<String>.unmodifiable(asStringList(json['labels']));
    final parsedFullLabels = List<String>.unmodifiable(
      asStringList(json['fullLabels']),
    );
    final effectiveFull = parsedFullLabels.isNotEmpty
        ? parsedFullLabels
        : labels;
    final rawRuntime = (json['runtime'] as String?)?.trim().toLowerCase();
    final runtime = rawRuntime == 'native' ? 'native' : 'docker';
    final rawScaling = (json['scalingMode'] as String?)?.trim().toLowerCase();
    final scalingMode = rawScaling == 'on_demand' ? 'on_demand' : 'fixed';
    final rawHostOs = (json['hostOs'] as String?)?.trim();
    final fallbackRunsOn = '[${effectiveFull.join(', ')}]';
    final runsOn = (json['runsOn'] as String?) ?? fallbackRunsOn;
    return RunnerPoolView(
      id: parseIntOrNull(json['id']) ?? 0,
      name: (json['name'] as String?) ?? '',
      agentId: parseIntOrNull(json['agentId']) ?? 0,
      agentName: (json['agentName'] as String?) ?? '',
      agentOnline: parseBool(json['agentOnline']),
      connectionId: parseIntOrNull(json['connectionId']) ?? 0,
      scope: (json['scope'] as String?) ?? 'repository',
      repository: json['repository'] as String?,
      organization: json['organization'] as String?,
      labels: labels,
      fullLabels: effectiveFull,
      runsOn: runsOn,
      workflowSnippet:
          (json['workflowSnippet'] as String?) ?? 'runs-on: $runsOn',
      fallbackSnippet: (json['fallbackSnippet'] as String?) ?? '',
      desiredRunners: parseIntOrNull(json['desiredRunners']) ?? 1,
      enabled: json.containsKey('enabled') ? parseBool(json['enabled']) : true,
      runtime: runtime,
      scalingMode: scalingMode,
      queuedJobs: parseIntOrNull(json['queuedJobs']) ?? 0,
      hostOs: (rawHostOs != null && rawHostOs.isNotEmpty) ? rawHostOs : null,
      cpus: parseDoubleOrNull(json['cpus']),
      memory: json['memory'] as String?,
      toolCache: parseBool(json['toolCache']),
      publicRepository: parseBool(json['publicRepository']),
      publicAcknowledgedBy: json['publicAcknowledgedBy'] as String?,
      publicAcknowledgedAt: json['publicAcknowledgedAt'] as String?,
      status: (json['status'] as String?) ?? 'starting',
      lastError: json['lastError'] as String?,
      backoffUntil: json['backoffUntil'] as String?,
      counts: json['counts'] is Map
          ? RunnerCounts.fromJson(asJsonMap(json['counts']))
          : const RunnerCounts(),
      runners: List<RunnerView>.unmodifiable(
        asJsonList(json['runners'], RunnerView.fromJson),
      ),
      createdAt: (json['createdAt'] as String?) ?? '',
      updatedAt: (json['updatedAt'] as String?) ?? '',
    );
  }
}

/// Ação sugerida em um item de conferência de prontidão.
@immutable
class RunnerReadinessAction {
  const RunnerReadinessAction({
    required this.kind,
    required this.label,
    required this.value,
  });

  /// `copy` | `open_url` | `fork_approval` | `refresh_connection`
  final String kind;
  final String label;
  final String value;

  factory RunnerReadinessAction.fromJson(Map<String, dynamic> json) {
    return RunnerReadinessAction(
      kind: (json['kind'] as String?) ?? 'copy',
      label: (json['label'] as String?) ?? '',
      value: (json['value'] as String?) ?? '',
    );
  }
}

/// Um item da conferência de prontidão (`POST /api/deploys/runners/github/readiness`).
@immutable
class RunnerReadinessCheck {
  const RunnerReadinessCheck({
    required this.key,
    required this.status,
    required this.title,
    this.detail = '',
    this.action,
  });

  final String key;

  /// `ok` | `warning` | `error`
  final String status;
  final String title;
  final String detail;
  final RunnerReadinessAction? action;

  bool get isOk => status == 'ok';
  bool get isWarning => status == 'warning';
  bool get isError => status == 'error';

  factory RunnerReadinessCheck.fromJson(Map<String, dynamic> json) {
    return RunnerReadinessCheck(
      key: (json['key'] as String?) ?? '',
      status: (json['status'] as String?) ?? 'ok',
      title: (json['title'] as String?) ?? '',
      detail: (json['detail'] as String?) ?? '',
      action: json['action'] is Map
          ? RunnerReadinessAction.fromJson(asJsonMap(json['action']))
          : null,
    );
  }
}

/// Resultado da conferência ao vivo de prontidão de um pool.
@immutable
class RunnerReadinessView {
  const RunnerReadinessView({
    required this.canCreate,
    required this.repositoryPublic,
    required this.checks,
    this.runtime = 'docker',
    this.hostOs,
    this.tools = const <RunnerToolStatus>[],
    this.isElevated,
    this.webhookActive = false,
    this.webhookSettingsUrl,
  });

  final bool canCreate;
  final bool repositoryPublic;
  final List<RunnerReadinessCheck> checks;
  final String runtime;
  final String? hostOs;
  final List<RunnerToolStatus> tools;
  final bool? isElevated;
  final bool webhookActive;
  final String? webhookSettingsUrl;

  bool get hasErrors => checks.any((c) => c.isError);
  bool get isNative => runtime == 'native';

  factory RunnerReadinessView.fromJson(Map<String, dynamic> json) {
    final rawRuntime = (json['runtime'] as String?)?.trim().toLowerCase();
    final rawHostOs = (json['hostOs'] as String?)?.trim();
    final rawWebhookUrl = (json['webhookSettingsUrl'] as String?)?.trim();
    return RunnerReadinessView(
      canCreate: parseBool(json['canCreate']),
      repositoryPublic: parseBool(json['repositoryPublic']),
      checks: List<RunnerReadinessCheck>.unmodifiable(
        asJsonList(json['checks'], RunnerReadinessCheck.fromJson),
      ),
      runtime: rawRuntime == 'native' ? 'native' : 'docker',
      hostOs: (rawHostOs != null && rawHostOs.isNotEmpty) ? rawHostOs : null,
      tools: List<RunnerToolStatus>.unmodifiable(
        asJsonList(json['tools'], RunnerToolStatus.fromJson),
      ),
      isElevated: json['isElevated'] is bool
          ? json['isElevated'] as bool
          : null,
      webhookActive: parseBool(json['webhookActive']),
      webhookSettingsUrl: (rawWebhookUrl != null && rawWebhookUrl.isNotEmpty)
          ? rawWebhookUrl
          : null,
    );
  }
}

/// Página de histórico de runners executados em um pool.
@immutable
class RunnerHistoryPage {
  const RunnerHistoryPage({required this.items, required this.total});

  final List<RunnerView> items;
  final int total;

  factory RunnerHistoryPage.fromJson(Map<String, dynamic> json) {
    return RunnerHistoryPage(
      items: List<RunnerView>.unmodifiable(
        asJsonList(json['items'], RunnerView.fromJson),
      ),
      total: parseIntOrNull(json['total']) ?? 0,
    );
  }
}

/// DTO de criação/conferência de pool (`RunnerPoolInput` — ADR 029 / ADR 034).
@immutable
class RunnerPoolInput {
  const RunnerPoolInput({
    required this.name,
    required this.agentId,
    required this.connectionId,
    this.scope = 'repository',
    required this.repository,
    this.labels = const <String>[],
    this.desiredRunners = 1,
    this.cpus,
    this.memory,
    this.toolCache = false,
    this.acknowledgePublic = false,
    this.runtime = 'docker',
    this.scalingMode = 'fixed',
  });

  final String name;
  final int agentId;
  final int connectionId;
  final String scope;
  final String repository;
  final List<String> labels;
  final int desiredRunners;
  final double? cpus;
  final String? memory;
  final bool toolCache;
  final bool acknowledgePublic;
  final String runtime;
  final String scalingMode;

  Map<String, dynamic> toJson() => <String, dynamic>{
    'name': name,
    'agentId': agentId,
    'connectionId': connectionId,
    'scope': scope,
    'repository': repository,
    'labels': labels,
    'desiredRunners': desiredRunners,
    'cpus': ?cpus,
    if (memory != null && memory!.trim().isNotEmpty) 'memory': memory!.trim(),
    'toolCache': toolCache,
    'acknowledgePublic': acknowledgePublic,
    'runtime': runtime,
    'scalingMode': scalingMode,
  };
}

/// DTO de atualização parcial de pool (`RunnerPoolPatch` — ADR 029 / ADR 034).
@immutable
class RunnerPoolPatch {
  const RunnerPoolPatch({
    this.name,
    this.labels,
    this.desiredRunners,
    this.enabled,
    this.cpus,
    this.memory,
    this.scalingMode,
  });

  final String? name;
  final List<String>? labels;
  final int? desiredRunners;
  final bool? enabled;
  final double? cpus;
  final String? memory;
  final String? scalingMode;

  Map<String, dynamic> toJson() => <String, dynamic>{
    if (name != null && name!.trim().isNotEmpty) 'name': name!.trim(),
    'labels': ?labels,
    'desiredRunners': ?desiredRunners,
    'enabled': ?enabled,
    'cpus': ?cpus,
    if (memory != null && memory!.trim().isNotEmpty) 'memory': memory!.trim(),
    'scalingMode': ?scalingMode,
  };
}

/// Um job inspecionado em `.github/workflows/*.yml` no diagnóstico somente leitura.
@immutable
class RunnerWorkflowJob {
  const RunnerWorkflowJob({
    required this.jobId,
    required this.name,
    this.currentRunsOn,
    required this.classification,
    required this.reason,
    this.hint,
  });

  final String jobId;
  final String name;
  final String? currentRunsOn;

  /// `uses_runner` | `ready_to_migrate` | `github_hosted_only`
  final String classification;
  final String reason;
  final String? hint;

  bool get usesRunner => classification == 'uses_runner';
  bool get isReadyToMigrate => classification == 'ready_to_migrate';
  bool get isGithubHostedOnly => classification == 'github_hosted_only';

  factory RunnerWorkflowJob.fromJson(Map<String, dynamic> json) {
    final jobId = (json['jobId'] as String?) ?? '';
    final rawName = (json['name'] as String?)?.trim();
    final rawRunsOn = (json['currentRunsOn'] as String?)?.trim();
    final rawHint = (json['hint'] as String?)?.trim();
    return RunnerWorkflowJob(
      jobId: jobId,
      name: (rawName != null && rawName.isNotEmpty) ? rawName : jobId,
      currentRunsOn: (rawRunsOn != null && rawRunsOn.isNotEmpty)
          ? rawRunsOn
          : null,
      classification:
          (json['classification'] as String?) ?? 'github_hosted_only',
      reason: (json['reason'] as String?) ?? '',
      hint: (rawHint != null && rawHint.isNotEmpty) ? rawHint : null,
    );
  }
}

/// Um arquivo de workflow em `.github/workflows/` com os jobs classificados.
@immutable
class RunnerWorkflowFile {
  const RunnerWorkflowFile({required this.path, required this.jobs});

  final String path;
  final List<RunnerWorkflowJob> jobs;

  factory RunnerWorkflowFile.fromJson(Map<String, dynamic> json) {
    return RunnerWorkflowFile(
      path: (json['path'] as String?) ?? '',
      jobs: List<RunnerWorkflowJob>.unmodifiable(
        asJsonList(json['jobs'], RunnerWorkflowJob.fromJson),
      ),
    );
  }
}

/// Uma execução recente no GitHub Actions inspecionada no diagnóstico do pool.
@immutable
class RunnerRecentRun {
  const RunnerRecentRun({
    required this.id,
    required this.workflowName,
    required this.event,
    required this.status,
    this.conclusion,
    required this.headSha,
    required this.createdAt,
    required this.htmlUrl,
    this.jobsTotal = 0,
    this.jobsOnSelfHosted = 0,
    this.jobsOnGithubHosted = 0,
    this.unmatchedLabels = const <String>[],
  });

  final int id;
  final String workflowName;
  final String event;
  final String status;
  final String? conclusion;
  final String headSha;
  final String createdAt;
  final String htmlUrl;
  final int jobsTotal;
  final int jobsOnSelfHosted;
  final int jobsOnGithubHosted;
  final List<String> unmatchedLabels;

  factory RunnerRecentRun.fromJson(Map<String, dynamic> json) {
    final rawConclusion = (json['conclusion'] as String?)?.trim();
    return RunnerRecentRun(
      id: parseIntOrNull(json['id']) ?? 0,
      workflowName: (json['workflowName'] as String?) ?? '',
      event: (json['event'] as String?) ?? '',
      status: (json['status'] as String?) ?? '',
      conclusion: (rawConclusion != null && rawConclusion.isNotEmpty)
          ? rawConclusion
          : null,
      headSha: (json['headSha'] as String?) ?? '',
      createdAt: (json['createdAt'] as String?) ?? '',
      htmlUrl: (json['htmlUrl'] as String?) ?? '',
      jobsTotal: parseIntOrNull(json['jobsTotal']) ?? 0,
      jobsOnSelfHosted: parseIntOrNull(json['jobsOnSelfHosted']) ?? 0,
      jobsOnGithubHosted: parseIntOrNull(json['jobsOnGithubHosted']) ?? 0,
      unmatchedLabels: List<String>.unmodifiable(
        asStringList(json['unmatchedLabels']),
      ),
    );
  }
}

/// Diagnóstico somente leitura de um pool (`GET /api/deploys/runners/pools/{id}/diagnostics`).
@immutable
class RunnerPoolDiagnostics {
  const RunnerPoolDiagnostics({
    required this.repository,
    required this.poolName,
    this.poolLabels = const <String>[],
    this.recommendedRunsOn = 'runs-on: [self-hosted, netmonitor]',
    required this.diagnosisSeverity,
    required this.diagnosisTitle,
    required this.diagnosisDetail,
    this.workflowsError,
    this.runsError,
    this.recentRuns = const <RunnerRecentRun>[],
    this.workflows = const <RunnerWorkflowFile>[],
  });

  final String repository;
  final String poolName;
  final List<String> poolLabels;
  final String recommendedRunsOn;

  /// `ok` | `warning` | `info`
  final String diagnosisSeverity;
  final String diagnosisTitle;
  final String diagnosisDetail;
  final String? workflowsError;
  final String? runsError;
  final List<RunnerRecentRun> recentRuns;
  final List<RunnerWorkflowFile> workflows;

  factory RunnerPoolDiagnostics.fromJson(Map<String, dynamic> json) {
    final rawRecommended = (json['recommendedRunsOn'] as String?)?.trim();
    final rawWfError = (json['workflowsError'] as String?)?.trim();
    final rawRunsError = (json['runsError'] as String?)?.trim();
    return RunnerPoolDiagnostics(
      repository: (json['repository'] as String?) ?? '',
      poolName: (json['poolName'] as String?) ?? '',
      poolLabels: List<String>.unmodifiable(asStringList(json['poolLabels'])),
      recommendedRunsOn: (rawRecommended != null && rawRecommended.isNotEmpty)
          ? rawRecommended
          : 'runs-on: [self-hosted, netmonitor]',
      diagnosisSeverity: (json['diagnosisSeverity'] as String?) ?? 'info',
      diagnosisTitle: (json['diagnosisTitle'] as String?) ?? '',
      diagnosisDetail: (json['diagnosisDetail'] as String?) ?? '',
      workflowsError: (rawWfError != null && rawWfError.isNotEmpty)
          ? rawWfError
          : null,
      runsError: (rawRunsError != null && rawRunsError.isNotEmpty)
          ? rawRunsError
          : null,
      recentRuns: List<RunnerRecentRun>.unmodifiable(
        asJsonList(json['recentRuns'], RunnerRecentRun.fromJson),
      ),
      workflows: List<RunnerWorkflowFile>.unmodifiable(
        asJsonList(json['workflows'], RunnerWorkflowFile.fromJson),
      ),
    );
  }
}
