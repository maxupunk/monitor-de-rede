import 'package:flutter/foundation.dart';
import 'package:netmonitor_app/core/utils/json_parsers.dart';

/// Contadores de atualização de imagens em um host Docker (ADR 030).
@immutable
class ImageUpdatesCounts {
  const ImageUpdatesCounts({
    this.updateAvailable = 0,
    this.upToDate = 0,
    this.attention = 0,
  });

  final int updateAvailable;
  final int upToDate;
  final int attention;

  factory ImageUpdatesCounts.fromJson(Map<String, dynamic> json) {
    return ImageUpdatesCounts(
      updateAvailable: parseIntOrNull(json['updateAvailable']) ?? 0,
      upToDate: parseIntOrNull(json['upToDate']) ?? 0,
      attention: parseIntOrNull(json['attention']) ?? 0,
    );
  }
}

/// Estado de atualização de um container verificado pela central (ADR 030).
@immutable
class ImageUpdateContainerView {
  const ImageUpdateContainerView({
    required this.name,
    required this.containerId,
    this.project,
    this.service,
    required this.image,
    required this.registry,
    required this.status,
    this.localDigest,
    this.remoteDigest,
    this.remoteChangedAt,
    this.error,
    this.mode = 'notify',
    this.modeSource = 'default',
    this.actionable = false,
    this.blockedReason,
    this.previousImageId,
  });

  final String name;
  final String containerId;
  final String? project;
  final String? service;
  final String image;
  final String registry;

  /// `up_to_date` | `update_available` | `local_only` | `pinned` | `excluded` |
  /// `protected` | `managed_by_deploy` | `unauthorized` | `not_found` |
  /// `unreachable` | `rate_limited` | `pending`
  final String status;
  final String? localDigest;
  final String? remoteDigest;
  final String? remoteChangedAt;
  final String? error;

  /// `off` | `notify` | `auto_ci` | `auto`
  final String mode;

  /// `host` | `project` | `container` | `label` | `default`
  final String modeSource;

  /// Fonte única de "pode atualizar agora", decidida no backend
  /// (`CheckStatus::is_actionable`): só há versão nova para aplicar, com o
  /// servidor online e a permissão `update`. Botão, seleção e lote leem daqui.
  final bool actionable;
  final String? blockedReason;
  final String? previousImageId;

  bool get hasUpdate => status == 'update_available';

  /// "Atualizar" existe só onde o selo diz "Atualização disponível" **e** o
  /// backend a libera agora. Selo e botão saem do mesmo [hasUpdate]: uma
  /// imagem "Atualizada" nunca ganha o botão, mesmo que [actionable] venha
  /// errado.
  bool get canApply => hasUpdate && actionable;

  /// Há versão nova que não pode ser aplicada agora — e o porquê, para a
  /// tela nunca mostrar "Atualização disponível" sem ação nem explicação.
  String? get pendingBlockedReason {
    if (!hasUpdate || actionable) return null;
    final reason = blockedReason?.trim();
    return reason == null || reason.isEmpty
        ? 'Não pode ser aplicada agora'
        : reason;
  }

  bool get hasPreviousImage =>
      previousImageId != null && previousImageId!.trim().isNotEmpty;

  factory ImageUpdateContainerView.fromJson(Map<String, dynamic> json) {
    return ImageUpdateContainerView(
      name: (json['name'] as String?) ?? '',
      containerId: (json['containerId'] as String?) ?? '',
      project: json['project'] as String?,
      service: json['service'] as String?,
      image: (json['image'] as String?) ?? '',
      registry: (json['registry'] as String?) ?? '',
      status: (json['status'] as String?) ?? 'pending',
      localDigest: json['localDigest'] as String?,
      remoteDigest: json['remoteDigest'] as String?,
      remoteChangedAt: json['remoteChangedAt'] as String?,
      error: json['error'] as String?,
      mode: (json['mode'] as String?) ?? 'notify',
      modeSource: (json['modeSource'] as String?) ?? 'default',
      actionable: parseBool(json['actionable']),
      blockedReason: json['blockedReason'] as String?,
      previousImageId: json['previousImageId'] as String?,
    );
  }
}

/// Uma execução de atualização (manual, CI, agendada, registry interno ou reversão).
@immutable
class ImageUpdateRunView {
  const ImageUpdateRunView({
    required this.id,
    required this.hostKey,
    required this.containerName,
    this.project,
    required this.image,
    required this.trigger,
    required this.status,
    this.batchId,
    this.position = 0,
    this.fromDigest,
    this.toDigest,
    this.operationId,
    this.requestedBy,
    this.githubRepository,
    this.githubRef,
    this.commitSha,
    this.notBefore,
    this.error,
    this.log,
    this.startedAt,
    this.finishedAt,
    this.createdAt = '',
  });

  final int id;
  final String hostKey;
  final String containerName;
  final String? project;
  final String image;

  /// `manual` | `ci` | `schedule` | `registry` | `revert`
  final String trigger;

  /// `queued` | `awaiting_approval` | `scheduled` | `running` | `succeeded` |
  /// `unchanged` | `failed` | `rolled_back` | `cancelled` | `superseded`
  final String status;
  final String? batchId;
  final int position;
  final String? fromDigest;
  final String? toDigest;
  final String? operationId;
  final String? requestedBy;
  final String? githubRepository;
  final String? githubRef;
  final String? commitSha;
  final String? notBefore;
  final String? error;
  final String? log;
  final String? startedAt;
  final String? finishedAt;
  final String createdAt;

  bool get isLive =>
      status == 'queued' ||
      status == 'awaiting_approval' ||
      status == 'scheduled' ||
      status == 'running';

  factory ImageUpdateRunView.fromJson(Map<String, dynamic> json) {
    return ImageUpdateRunView(
      id: parseIntOrNull(json['id']) ?? 0,
      hostKey: (json['hostKey'] as String?) ?? '',
      containerName: (json['containerName'] as String?) ?? '',
      project: json['project'] as String?,
      image: (json['image'] as String?) ?? '',
      trigger: (json['trigger'] as String?) ?? 'manual',
      status: (json['status'] as String?) ?? 'queued',
      batchId: json['batchId'] as String?,
      position: parseIntOrNull(json['position']) ?? 0,
      fromDigest: json['fromDigest'] as String?,
      toDigest: json['toDigest'] as String?,
      operationId: json['operationId'] as String?,
      requestedBy: json['requestedBy'] as String?,
      githubRepository: json['githubRepository'] as String?,
      githubRef: json['githubRef'] as String?,
      commitSha: json['commitSha'] as String?,
      notBefore: json['notBefore'] as String?,
      error: json['error'] as String?,
      log: json['log'] as String?,
      startedAt: json['startedAt'] as String?,
      finishedAt: json['finishedAt'] as String?,
      createdAt: (json['createdAt'] as String?) ?? '',
    );
  }
}

/// Snapshot por host Docker (também é o payload do evento SSE `docker:updates`).
@immutable
class ImageUpdatesHostView {
  const ImageUpdatesHostView({
    required this.hostKey,
    required this.hostName,
    required this.online,
    required this.canUpdate,
    this.checkedAt,
    this.nextCheckAt,
    this.checking = false,
    this.counts = const ImageUpdatesCounts(),
    this.containers = const <ImageUpdateContainerView>[],
    this.activeRuns = const <ImageUpdateRunView>[],
  });

  final String hostKey;
  final String hostName;
  final bool online;
  final bool canUpdate;
  final String? checkedAt;
  final String? nextCheckAt;
  final bool checking;
  final ImageUpdatesCounts counts;
  final List<ImageUpdateContainerView> containers;
  final List<ImageUpdateRunView> activeRuns;

  int? get agentId {
    if (!hostKey.startsWith('agent-')) return null;
    return int.tryParse(hostKey.substring('agent-'.length));
  }

  ImageUpdateContainerView? findContainer({String? containerId, String? name}) {
    final normalizedName = name?.replaceFirst(RegExp(r'^/'), '');
    for (final c in containers) {
      if (containerId != null &&
          containerId.isNotEmpty &&
          c.containerId == containerId) {
        return c;
      }
      if (normalizedName != null &&
          normalizedName.isNotEmpty &&
          c.name.replaceFirst(RegExp(r'^/'), '') == normalizedName) {
        return c;
      }
    }
    return null;
  }

  ImageUpdateRunView? activeRunFor(String containerName) {
    for (final run in activeRuns) {
      if (run.containerName == containerName) return run;
    }
    return null;
  }

  ImageUpdatesHostView copyWith({bool? checking}) {
    return ImageUpdatesHostView(
      hostKey: hostKey,
      hostName: hostName,
      online: online,
      canUpdate: canUpdate,
      checkedAt: checkedAt,
      nextCheckAt: nextCheckAt,
      checking: checking ?? this.checking,
      counts: counts,
      containers: containers,
      activeRuns: activeRuns,
    );
  }

  static ImageUpdatesHostView? tryFromJson(Map<String, dynamic> json) {
    final hostKey = (json['hostKey'] as String?)?.trim() ?? '';
    if (hostKey.isEmpty) return null;
    return ImageUpdatesHostView.fromJson(json);
  }

  factory ImageUpdatesHostView.fromJson(Map<String, dynamic> json) {
    return ImageUpdatesHostView(
      hostKey: (json['hostKey'] as String?) ?? '',
      hostName: (json['hostName'] as String?) ?? '',
      online: parseBool(json['online']),
      canUpdate: parseBool(json['canUpdate']),
      checkedAt: json['checkedAt'] as String?,
      nextCheckAt: json['nextCheckAt'] as String?,
      checking: parseBool(json['checking']),
      counts: json['counts'] is Map
          ? ImageUpdatesCounts.fromJson(asJsonMap(json['counts']))
          : const ImageUpdatesCounts(),
      containers: List<ImageUpdateContainerView>.unmodifiable(
        asJsonList(json['containers'], ImageUpdateContainerView.fromJson),
      ),
      activeRuns: List<ImageUpdateRunView>.unmodifiable(
        asJsonList(json['activeRuns'], ImageUpdateRunView.fromJson),
      ),
    );
  }
}

/// Política de atualização de imagens por servidor, projeto ou container.
@immutable
class ImageUpdatePolicyView {
  const ImageUpdatePolicyView({
    required this.id,
    required this.agentId,
    required this.scope,
    required this.target,
    required this.mode,
    this.githubRepository,
    this.githubRef,
    this.credentialId,
    this.windowStart,
    this.windowEnd,
    this.requiresApproval = false,
    this.createdBy,
    this.createdAt = '',
    this.updatedAt = '',
  });

  final int id;
  final int agentId;

  /// `host` | `project` | `container`
  final String scope;
  final String target;

  /// `off` | `notify` | `auto_ci` | `auto`
  final String mode;
  final String? githubRepository;
  final String? githubRef;
  final int? credentialId;
  final String? windowStart;
  final String? windowEnd;
  final bool requiresApproval;
  final String? createdBy;
  final String createdAt;
  final String updatedAt;

  factory ImageUpdatePolicyView.fromJson(Map<String, dynamic> json) {
    return ImageUpdatePolicyView(
      id: parseIntOrNull(json['id']) ?? 0,
      agentId:
          parseIntOrNull(json['agentId']) ??
          parseIntOrNull(json['probeId']) ??
          0,
      scope: (json['scope'] as String?) ?? 'host',
      target: (json['target'] as String?) ?? '',
      mode: (json['mode'] as String?) ?? 'notify',
      githubRepository: json['githubRepository'] as String?,
      githubRef: json['githubRef'] as String?,
      credentialId: parseIntOrNull(json['credentialId']),
      windowStart: json['windowStart'] as String?,
      windowEnd: json['windowEnd'] as String?,
      requiresApproval: parseBool(json['requiresApproval']),
      createdBy: json['createdBy'] as String?,
      createdAt: (json['createdAt'] as String?) ?? '',
      updatedAt: (json['updatedAt'] as String?) ?? '',
    );
  }
}

/// Configurações globais do verificador de imagens (`system_settings.image_updates`).
@immutable
class ImageUpdateSettings {
  const ImageUpdateSettings({
    this.enabled = true,
    this.intervalHours = 6,
    this.defaultMode = 'notify',
    this.notifyChannels = true,
    this.notifyAutoSuccess = false,
    this.internalRegistryHosts = const <String>[],
    this.insecureRegistries = const <String>[],
    this.dockerHubBudget = 100,
  });

  final bool enabled;
  final int intervalHours;
  final String defaultMode;
  final bool notifyChannels;
  final bool notifyAutoSuccess;
  final List<String> internalRegistryHosts;
  final List<String> insecureRegistries;
  final int dockerHubBudget;

  ImageUpdateSettings copyWith({
    bool? enabled,
    int? intervalHours,
    String? defaultMode,
    bool? notifyChannels,
    bool? notifyAutoSuccess,
    List<String>? internalRegistryHosts,
    List<String>? insecureRegistries,
    int? dockerHubBudget,
  }) {
    return ImageUpdateSettings(
      enabled: enabled ?? this.enabled,
      intervalHours: intervalHours ?? this.intervalHours,
      defaultMode: defaultMode ?? this.defaultMode,
      notifyChannels: notifyChannels ?? this.notifyChannels,
      notifyAutoSuccess: notifyAutoSuccess ?? this.notifyAutoSuccess,
      internalRegistryHosts:
          internalRegistryHosts ?? this.internalRegistryHosts,
      insecureRegistries: insecureRegistries ?? this.insecureRegistries,
      dockerHubBudget: dockerHubBudget ?? this.dockerHubBudget,
    );
  }

  Map<String, dynamic> toJson() => <String, dynamic>{
    'enabled': enabled,
    'intervalHours': intervalHours,
    'defaultMode': defaultMode,
    'notifyChannels': notifyChannels,
    'notifyAutoSuccess': notifyAutoSuccess,
    'internalRegistryHosts': internalRegistryHosts,
    'insecureRegistries': insecureRegistries,
    'dockerHubBudget': dockerHubBudget,
  };

  factory ImageUpdateSettings.fromJson(Map<String, dynamic> json) {
    return ImageUpdateSettings(
      enabled: json.containsKey('enabled') ? parseBool(json['enabled']) : true,
      intervalHours: parseIntOrNull(json['intervalHours']) ?? 6,
      defaultMode: (json['defaultMode'] as String?) ?? 'notify',
      notifyChannels: json.containsKey('notifyChannels')
          ? parseBool(json['notifyChannels'])
          : true,
      notifyAutoSuccess: parseBool(json['notifyAutoSuccess']),
      internalRegistryHosts: List<String>.unmodifiable(
        asStringList(json['internalRegistryHosts']),
      ),
      insecureRegistries: List<String>.unmodifiable(
        asStringList(json['insecureRegistries']),
      ),
      dockerHubBudget: parseIntOrNull(json['dockerHubBudget']) ?? 100,
    );
  }
}

/// DTO `ApplyInput` (§4) — exatamente um dos três: `containers`, `project` ou `all`.
@immutable
class ApplyImageUpdatesInput {
  const ApplyImageUpdatesInput._({this.containers, this.project, this.all});

  const ApplyImageUpdatesInput.containers(List<String> names)
    : this._(containers: names);

  const ApplyImageUpdatesInput.project(String projectName)
    : this._(project: projectName);

  const ApplyImageUpdatesInput.all() : this._(all: true);

  final List<String>? containers;
  final String? project;
  final bool? all;

  Map<String, dynamic> toJson() {
    if (containers != null) {
      return <String, dynamic>{'containers': containers};
    }
    if (project != null) {
      return <String, dynamic>{'project': project};
    }
    return const <String, dynamic>{'all': true};
  }
}

/// Resposta de `POST /api/docker/{host}/updates/apply`.
@immutable
class ApplyImageUpdatesResult {
  const ApplyImageUpdatesResult({this.batchId, required this.runs});

  final String? batchId;
  final List<ImageUpdateRunView> runs;

  factory ApplyImageUpdatesResult.fromJson(Map<String, dynamic> json) {
    return ApplyImageUpdatesResult(
      batchId: json['batchId'] as String?,
      runs: List<ImageUpdateRunView>.unmodifiable(
        asJsonList(json['runs'], ImageUpdateRunView.fromJson),
      ),
    );
  }
}

/// DTO `PolicyInput` (§4) para criar/editar políticas de atualização.
@immutable
class ImageUpdatePolicyInput {
  const ImageUpdatePolicyInput({
    required this.agentId,
    required this.scope,
    required this.target,
    required this.mode,
    this.githubRepository,
    this.githubRef,
    this.credentialId,
    this.windowStart,
    this.windowEnd,
    this.requiresApproval = false,
  });

  final int agentId;
  final String scope;
  final String target;
  final String mode;
  final String? githubRepository;
  final String? githubRef;
  final int? credentialId;
  final String? windowStart;
  final String? windowEnd;
  final bool requiresApproval;

  Map<String, dynamic> toJson() => <String, dynamic>{
    'agentId': agentId,
    'scope': scope,
    'target': target,
    'mode': mode,
    'githubRepository':
        (githubRepository != null && githubRepository!.trim().isNotEmpty)
        ? githubRepository!.trim()
        : null,
    'githubRef': (githubRef != null && githubRef!.trim().isNotEmpty)
        ? githubRef!.trim()
        : null,
    'credentialId': credentialId,
    'windowStart': (windowStart != null && windowStart!.trim().isNotEmpty)
        ? windowStart!.trim()
        : null,
    'windowEnd': (windowEnd != null && windowEnd!.trim().isNotEmpty)
        ? windowEnd!.trim()
        : null,
    'requiresApproval': requiresApproval,
  };
}

/// Página de histórico de atualizações (`GET /api/docker/updates/runs`).
@immutable
class ImageUpdateHistoryPage {
  const ImageUpdateHistoryPage({required this.items, required this.total});

  final List<ImageUpdateRunView> items;
  final int total;

  factory ImageUpdateHistoryPage.fromJson(Map<String, dynamic> json) {
    return ImageUpdateHistoryPage(
      items: List<ImageUpdateRunView>.unmodifiable(
        asJsonList(json['items'], ImageUpdateRunView.fromJson),
      ),
      total: parseIntOrNull(json['total']) ?? 0,
    );
  }
}
