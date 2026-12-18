import 'package:flutter/foundation.dart';
import 'package:netmonitor_app/core/utils/json_parsers.dart';

/// Teto absoluto de runners simultâneos por servidor (ADR 029).
const int kMaxRunnersPerHost = 32;

/// Teto padrão de runners simultâneos por servidor quando ainda não configurado.
const int kDefaultHostMaxRunners = 2;

/// Limite de runners simultâneos e recursos por runner de um servidor (ADR 029).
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
  final String? updatedBy;
  final String? updatedAt;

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

/// Pool de self-hosted runners do GitHub provisionado por um agente (ADR 029).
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
    required this.runsOn,
    required this.workflowSnippet,
    required this.fallbackSnippet,
    required this.desiredRunners,
    required this.enabled,
    this.cpus,
    this.memory,
    this.toolCache = false,
    this.publicRepository = false,
    this.publicAcknowledgedBy,
    this.publicAcknowledgedAt,
    required this.status,
    this.lastError,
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
  final String runsOn;
  final String workflowSnippet;
  final String fallbackSnippet;
  final int desiredRunners;
  final bool enabled;
  final double? cpus;
  final String? memory;
  final bool toolCache;
  final bool publicRepository;
  final String? publicAcknowledgedBy;
  final String? publicAcknowledgedAt;
  final String status;
  final String? lastError;
  final RunnerCounts counts;
  final List<RunnerView> runners;
  final String createdAt;
  final String updatedAt;

  /// Rótulos configuráveis pelo operador (sem os obrigatórios `self-hosted` e `netmonitor`).
  List<String> get customLabels => labels
      .where((l) => l != 'self-hosted' && l != 'netmonitor')
      .toList(growable: false);

  String get targetLabel => repository ?? organization ?? name;

  RunnerPoolView copyWith({
    String? status,
    bool? enabled,
    int? desiredRunners,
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
      runsOn: runsOn,
      workflowSnippet: workflowSnippet,
      fallbackSnippet: fallbackSnippet,
      desiredRunners: desiredRunners ?? this.desiredRunners,
      enabled: enabled ?? this.enabled,
      cpus: cpus,
      memory: memory,
      toolCache: toolCache,
      publicRepository: publicRepository,
      publicAcknowledgedBy: publicAcknowledgedBy,
      publicAcknowledgedAt: publicAcknowledgedAt,
      status: status ?? this.status,
      lastError: lastError,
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
    final fallbackRunsOn = '[${labels.join(', ')}]';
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
      runsOn: runsOn,
      workflowSnippet:
          (json['workflowSnippet'] as String?) ?? 'runs-on: $runsOn',
      fallbackSnippet: (json['fallbackSnippet'] as String?) ?? '',
      desiredRunners: parseIntOrNull(json['desiredRunners']) ?? 1,
      enabled: json.containsKey('enabled') ? parseBool(json['enabled']) : true,
      cpus: parseDoubleOrNull(json['cpus']),
      memory: json['memory'] as String?,
      toolCache: parseBool(json['toolCache']),
      publicRepository: parseBool(json['publicRepository']),
      publicAcknowledgedBy: json['publicAcknowledgedBy'] as String?,
      publicAcknowledgedAt: json['publicAcknowledgedAt'] as String?,
      status: (json['status'] as String?) ?? 'starting',
      lastError: json['lastError'] as String?,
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
  });

  final bool canCreate;
  final bool repositoryPublic;
  final List<RunnerReadinessCheck> checks;

  bool get hasErrors => checks.any((c) => c.isError);

  factory RunnerReadinessView.fromJson(Map<String, dynamic> json) {
    return RunnerReadinessView(
      canCreate: parseBool(json['canCreate']),
      repositoryPublic: parseBool(json['repositoryPublic']),
      checks: List<RunnerReadinessCheck>.unmodifiable(
        asJsonList(json['checks'], RunnerReadinessCheck.fromJson),
      ),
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

/// DTO de criação/conferência de pool (`RunnerPoolInput` — §2.7).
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
  };
}

/// DTO de atualização parcial de pool (`RunnerPoolPatch` — §2.7).
@immutable
class RunnerPoolPatch {
  const RunnerPoolPatch({
    this.name,
    this.labels,
    this.desiredRunners,
    this.enabled,
    this.cpus,
    this.memory,
  });

  final String? name;
  final List<String>? labels;
  final int? desiredRunners;
  final bool? enabled;
  final double? cpus;
  final String? memory;

  Map<String, dynamic> toJson() => <String, dynamic>{
    if (name != null && name!.trim().isNotEmpty) 'name': name!.trim(),
    'labels': ?labels,
    'desiredRunners': ?desiredRunners,
    'enabled': ?enabled,
    'cpus': ?cpus,
    if (memory != null && memory!.trim().isNotEmpty) 'memory': memory!.trim(),
  };
}
