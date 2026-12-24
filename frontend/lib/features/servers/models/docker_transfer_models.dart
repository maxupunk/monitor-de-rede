import 'package:flutter/foundation.dart';
import 'package:netmonitor_app/core/utils/json_parsers.dart';

/// Migração de container ou projeto entre servidores (ADR 026): os tipos que
/// `/api/docker/transfers` e o SSE `docker:transfer` entregam.

/// Um volume a copiar.
@immutable
class DockerTransferVolume {
  const DockerTransferVolume({
    required this.key,
    required this.source,
    required this.target,
    this.services = const <String>[],
    this.sizeBytes,
    this.copied,
  });

  final String key;
  final String source;
  final String target;
  final List<String> services;

  /// O tamanho na origem, quando a Engine mediu.
  final int? sizeBytes;

  /// Já está no destino. `null`: migração antiga, sem esse registro.
  final bool? copied;

  factory DockerTransferVolume.fromJson(Map<String, dynamic> json) =>
      DockerTransferVolume(
        key: (json['key'] as String?) ?? '',
        source: (json['source'] as String?) ?? '',
        target: (json['target'] as String?) ?? '',
        services: asStringList(json['services']),
        sizeBytes: parseIntOrNull(json['sizeBytes']),
        copied: json['copied'] as bool?,
      );
}

/// Uma imagem que o destino precisa.
@immutable
class DockerTransferImage {
  const DockerTransferImage({
    required this.reference,
    this.pinned,
    required this.carry,
    this.services = const <String>[],
  });

  final String reference;
  final String? pinned;

  /// Levada da origem pela central (não existe em registry).
  final bool carry;
  final List<String> services;

  factory DockerTransferImage.fromJson(Map<String, dynamic> json) =>
      DockerTransferImage(
        reference: (json['reference'] as String?) ?? '',
        pinned: json['pinned'] as String?,
        carry: parseBool(json['carry']),
        services: asStringList(json['services']),
      );
}

/// Um container da origem.
@immutable
class DockerTransferSourceContainer {
  const DockerTransferSourceContainer({
    required this.id,
    required this.name,
    required this.service,
    required this.restart,
    required this.running,
  });

  final String id;
  final String name;
  final String service;
  final String restart;
  final bool running;

  factory DockerTransferSourceContainer.fromJson(Map<String, dynamic> json) =>
      DockerTransferSourceContainer(
        id: (json['id'] as String?) ?? '',
        name: (json['name'] as String?) ?? '',
        service: (json['service'] as String?) ?? '',
        restart: (json['restart'] as String?) ?? 'no',
        running: parseBool(json['running']),
      );
}

/// O que a migração copia.
@immutable
class DockerTransferSpec {
  const DockerTransferSpec({
    this.services = const <String>[],
    this.containers = const <DockerTransferSourceContainer>[],
    this.volumes = const <DockerTransferVolume>[],
    this.images = const <DockerTransferImage>[],
    this.networks = const <String>[],
    this.pending,
    this.undoing = false,
    this.targetGone = false,
  });

  /// Um "Desfazer" começou e não terminou.
  final bool undoing;

  /// O "Desfazer" já tirou o destino do ar.
  final bool targetGone;

  /// O que a central ainda tenta numa que falhou ou foi cancelada:
  /// `source_return`, `target_cleanup` ou `source_lost`.
  final String? pending;
  final List<String> services;
  final List<DockerTransferSourceContainer> containers;
  final List<DockerTransferVolume> volumes;
  final List<DockerTransferImage> images;
  final List<String> networks;

  int get carriedImages => images.where((image) => image.carry).length;

  /// A soma dos volumes medidos; `null` sem nenhuma medida.
  int? get volumeBytes {
    final sizes = volumes
        .map((volume) => volume.sizeBytes)
        .whereType<int>()
        .toList(growable: false);
    if (sizes.isEmpty) return null;
    return sizes.fold<int>(0, (sum, size) => sum + size);
  }

  factory DockerTransferSpec.fromJson(Map<String, dynamic> json) =>
      DockerTransferSpec(
        services: asStringList(json['services']),
        containers: asJsonList(
          json['containers'],
          DockerTransferSourceContainer.fromJson,
        ),
        volumes: asJsonList(json['volumes'], DockerTransferVolume.fromJson),
        images: asJsonList(json['images'], DockerTransferImage.fromJson),
        networks: asJsonMapList(json['networks'])
            .map((network) => (network['name'] as String?) ?? '')
            .where((name) => name.isNotEmpty)
            .toList(growable: false),
        pending: json['pending'] as String?,
        undoing: json['undoing'] == true,
        targetGone: json['targetGone'] == true,
      );
}

/// Uma migração, para a lista, o andamento e o cartão de decisão.
@immutable
class DockerTransferView {
  const DockerTransferView({
    required this.id,
    required this.kind,
    required this.mode,
    this.copyMethod = 'direct',
    required this.status,
    this.stage,
    required this.sourceHostKey,
    required this.sourceHostName,
    required this.sourceRef,
    required this.targetHostKey,
    required this.targetHostName,
    required this.targetProject,
    this.spec = const DockerTransferSpec(),
    this.error,
    this.retainDays,
    this.retainUntil,
    this.createdBy,
    this.decidedBy,
    this.scheduledFor,
    this.startedAt,
    this.finishedAt,
    required this.createdAt,
  });

  final int id;

  /// `project` ou `container`.
  final String kind;

  /// `move` ou `clone`.
  final String mode;

  /// `direct` (tar com SHA-256) ou `rsync` (duas passadas).
  final String copyMethod;

  /// `scheduled`, `running`, `awaiting_decision`, `source_retired`, `completed`,
  /// `undone`, `failed`, `cancelled`.
  final String status;
  final String? stage;
  final String sourceHostKey;
  final String sourceHostName;
  final String sourceRef;
  final String targetHostKey;
  final String targetHostName;
  final String targetProject;
  final DockerTransferSpec spec;
  final String? error;
  final int? retainDays;
  final String? retainUntil;
  final String? createdBy;
  final String? decidedBy;

  /// Agendada: quando começa.
  final String? scheduledFor;
  final String? startedAt;
  final String? finishedAt;
  final String createdAt;

  bool get isMove => mode == 'move';
  bool get usesRsync => copyMethod == 'rsync';
  bool get isProject => kind == 'project';

  static DockerTransferView? tryFromJson(Map<String, dynamic> json) {
    if (parseIntOrNull(json['id']) == null || json['status'] is! String) {
      return null;
    }
    return DockerTransferView.fromJson(json);
  }

  factory DockerTransferView.fromJson(Map<String, dynamic> json) =>
      DockerTransferView(
        id: parseIntOrNull(json['id']) ?? 0,
        kind: (json['kind'] as String?) ?? 'project',
        mode: (json['mode'] as String?) ?? 'move',
        copyMethod: (json['copyMethod'] as String?) ?? 'direct',
        status: (json['status'] as String?) ?? 'running',
        stage: json['stage'] as String?,
        sourceHostKey: (json['sourceHostKey'] as String?) ?? '',
        sourceHostName: (json['sourceHostName'] as String?) ?? '',
        sourceRef: (json['sourceRef'] as String?) ?? '',
        targetHostKey: (json['targetHostKey'] as String?) ?? '',
        targetHostName: (json['targetHostName'] as String?) ?? '',
        targetProject: (json['targetProject'] as String?) ?? '',
        spec: DockerTransferSpec.fromJson(asJsonMap(json['spec'])),
        error: json['error'] as String?,
        retainDays: parseIntOrNull(json['retainDays']),
        retainUntil: json['retainUntil'] as String?,
        createdBy: json['createdBy'] as String?,
        decidedBy: json['decidedBy'] as String?,
        scheduledFor: json['scheduledFor'] as String?,
        startedAt: json['startedAt'] as String?,
        finishedAt: json['finishedAt'] as String?,
        createdAt: (json['createdAt'] as String?) ?? '',
      );
}

/// Um item da conferência.
@immutable
class DockerTransferCheck {
  const DockerTransferCheck({
    required this.level,
    required this.title,
    this.detail,
  });

  /// `ok`, `warning` ou `blocker`.
  final String level;
  final String title;
  final String? detail;

  factory DockerTransferCheck.fromJson(Map<String, dynamic> json) =>
      DockerTransferCheck(
        level: (json['level'] as String?) ?? 'ok',
        title: (json['title'] as String?) ?? '',
        detail: json['detail'] as String?,
      );
}

/// O resultado da conferência, com o compose e o `.env` propostos.
@immutable
class DockerTransferPlan {
  const DockerTransferPlan({
    required this.kind,
    required this.mode,
    required this.sourceHostName,
    required this.targetHostName,
    required this.targetProject,
    this.checks = const <DockerTransferCheck>[],
    required this.blocked,
    required this.compose,
    required this.env,
    this.spec = const DockerTransferSpec(),
  });

  final String kind;
  final String mode;
  final String sourceHostName;
  final String targetHostName;
  final String targetProject;
  final List<DockerTransferCheck> checks;
  final bool blocked;
  final String compose;
  final String env;
  final DockerTransferSpec spec;

  factory DockerTransferPlan.fromJson(Map<String, dynamic> json) =>
      DockerTransferPlan(
        kind: (json['kind'] as String?) ?? 'project',
        mode: (json['mode'] as String?) ?? 'move',
        sourceHostName: (json['sourceHostName'] as String?) ?? '',
        targetHostName: (json['targetHostName'] as String?) ?? '',
        targetProject: (json['targetProject'] as String?) ?? '',
        checks: asJsonList(json['checks'], DockerTransferCheck.fromJson),
        blocked: parseBool(json['blocked'], fallback: true),
        compose: (json['compose'] as String?) ?? '',
        env: (json['env'] as String?) ?? '',
        spec: DockerTransferSpec.fromJson(asJsonMap(json['spec'])),
      );
}

/// O que o assistente pede para conferir e para começar.
@immutable
class DockerTransferRequest {
  const DockerTransferRequest({
    required this.kind,
    required this.mode,
    required this.sourceHost,
    required this.sourceRef,
    required this.targetHost,
    this.targetProject,
    this.compose,
    this.env,
    this.copyMethod = 'direct',
  });

  final String kind;
  final String mode;

  /// `direct` ou `rsync` (só no modo Mover).
  final String copyMethod;
  final String sourceHost;
  final String sourceRef;
  final String targetHost;
  final String? targetProject;
  final String? compose;
  final String? env;

  DockerTransferRequest copyWith({
    String? mode,
    String? copyMethod,
    String? targetHost,
    String? targetProject,
    String? compose,
    String? env,
    bool clearFiles = false,
  }) => DockerTransferRequest(
    kind: kind,
    mode: mode ?? this.mode,
    copyMethod: copyMethod ?? this.copyMethod,
    sourceHost: sourceHost,
    sourceRef: sourceRef,
    targetHost: targetHost ?? this.targetHost,
    targetProject: targetProject ?? this.targetProject,
    compose: clearFiles ? null : (compose ?? this.compose),
    env: clearFiles ? null : (env ?? this.env),
  );

  Map<String, dynamic> toJson() => <String, dynamic>{
    'kind': kind,
    'mode': mode,
    'copyMethod': copyMethod,
    'sourceHost': sourceHost,
    'sourceRef': sourceRef,
    'targetHost': targetHost,
    if (targetProject != null && targetProject!.trim().isNotEmpty)
      'targetProject': targetProject!.trim(),
    'compose': ?compose,
    'env': ?env,
  };
}

/// Um monitor de container que ainda vigia a origem.
@immutable
class DockerTransferFollowerMonitor {
  const DockerTransferFollowerMonitor({
    required this.id,
    required this.name,
    required this.container,
    required this.targetContainer,
  });

  final int id;
  final String name;
  final String container;
  final String targetContainer;

  factory DockerTransferFollowerMonitor.fromJson(Map<String, dynamic> json) =>
      DockerTransferFollowerMonitor(
        id: parseIntOrNull(json['id']) ?? 0,
        name: (json['name'] as String?) ?? '',
        container: (json['container'] as String?) ?? '',
        targetContainer: (json['targetContainer'] as String?) ?? '',
      );
}

/// Um alvo do deploy contínuo que ainda publica a origem.
@immutable
class DockerTransferFollowerTarget {
  const DockerTransferFollowerTarget({
    required this.id,
    required this.name,
    required this.application,
  });

  final int id;
  final String name;
  final String application;

  factory DockerTransferFollowerTarget.fromJson(Map<String, dynamic> json) =>
      DockerTransferFollowerTarget(
        id: parseIntOrNull(json['id']) ?? 0,
        name: (json['name'] as String?) ?? '',
        application: (json['application'] as String?) ?? '',
      );
}

/// O que ainda aponta para a origem de uma migração.
@immutable
class DockerTransferFollowers {
  const DockerTransferFollowers({
    this.monitors = const <DockerTransferFollowerMonitor>[],
    this.deployTargets = const <DockerTransferFollowerTarget>[],
  });

  final List<DockerTransferFollowerMonitor> monitors;
  final List<DockerTransferFollowerTarget> deployTargets;

  bool get isEmpty => monitors.isEmpty && deployTargets.isEmpty;

  factory DockerTransferFollowers.fromJson(Map<String, dynamic> json) =>
      DockerTransferFollowers(
        monitors: asJsonList(
          json['monitors'],
          DockerTransferFollowerMonitor.fromJson,
        ),
        deployTargets: asJsonList(
          json['deployTargets'],
          DockerTransferFollowerTarget.fromJson,
        ),
      );
}
