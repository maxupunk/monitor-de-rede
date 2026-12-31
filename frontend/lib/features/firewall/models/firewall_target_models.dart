import 'package:flutter/foundation.dart';
import 'package:netmonitor_app/core/utils/json_parsers.dart';

/// Tipo de alvo gerenciado pelo módulo de Firewall (ADR 036).
enum FirewallTargetKind {
  linuxAgent('linux_agent', 'Servidor Linux'),
  openwrtDevice('openwrt_device', 'Roteador OpenWrt'),
  mikrotikDevice('mikrotik_device', 'Roteador MikroTik');

  const FirewallTargetKind(this.id, this.label);

  final String id;
  final String label;

  static FirewallTargetKind fromWire(Object? raw) {
    final s = raw?.toString().trim().toLowerCase() ?? '';
    for (final v in values) {
      if (v.id == s) return v;
    }
    return FirewallTargetKind.linuxAgent;
  }
}

/// Driver canônico associado ao alvo (`DriverKind` no backend).
enum FirewallDriverKind {
  debianNftables('debian_nftables', 'Debian nftables', 'nftables'),
  openwrtFw4('openwrt_fw4', 'OpenWrt fw4', 'fw4'),
  mikrotikRouterOs('mikrotik_routeros', 'MikroTik RouterOS', 'RouterOS');

  const FirewallDriverKind(this.id, this.label, this.shortLabel);

  final String id;
  final String label;
  final String shortLabel;

  static FirewallDriverKind fromWire(Object? raw) {
    final s = raw?.toString().trim().toLowerCase() ?? '';
    for (final v in values) {
      if (v.id == s) return v;
    }
    return FirewallDriverKind.debianNftables;
  }
}

/// Formato de artefato renderizado por cada driver (`ArtifactFormat`).
enum FirewallArtifactFormat {
  nftables('nftables', 'nftables (.nft)'),
  uciBatch('uci_batch', 'UCI batch (OpenWrt)'),
  nftablesCompiled('nftables_compiled', 'nftables compilado (fw4 print)'),
  routerosScript('routeros_script', 'RouterOS Script (.rsc)');

  const FirewallArtifactFormat(this.id, this.label);

  final String id;
  final String label;

  static FirewallArtifactFormat fromWire(Object? raw) {
    final s = raw?.toString().trim().toLowerCase() ?? '';
    for (final v in values) {
      if (v.id == s) return v;
    }
    return FirewallArtifactFormat.nftables;
  }
}

/// Estado consolidado de um alvo de firewall (`FirewallTargetSummary.status`).
enum FirewallTargetStatus {
  synced('synced', 'Sincronizado'),
  drift('drift', 'Em drift'),
  pendingConfirm('pending_confirm', 'Aguardando confirmação'),
  applying('applying', 'Aplicando'),
  error('error', 'Erro'),
  offline('offline', 'Offline'),
  noPermission('no_permission', 'Sem permissão no agente'),
  unmanaged('unmanaged', 'Não importado');

  const FirewallTargetStatus(this.id, this.label);

  final String id;
  final String label;

  static FirewallTargetStatus fromWire(Object? raw) {
    final s = raw?.toString().trim().toLowerCase() ?? '';
    for (final v in values) {
      if (v.id == s) return v;
    }
    return FirewallTargetStatus.unmanaged;
  }
}

/// Permissão concedida no agente remoto ou credencial do alvo.
enum FirewallAgentPermission {
  none('none'),
  read('read'),
  write('write');

  const FirewallAgentPermission(this.id);

  final String id;

  bool get canRead => this == read || this == write;
  bool get canWrite => this == write;

  static FirewallAgentPermission fromWire(Object? raw) {
    final s = raw?.toString().trim().toLowerCase() ?? '';
    for (final v in values) {
      if (v.id == s) return v;
    }
    return FirewallAgentPermission.none;
  }
}

/// Modo de coexistência para hosts Linux com gerenciadores pré-existentes.
enum FirewallCoexistenceMode {
  observeOnly('observe_only', 'Somente observar'),
  coexistIsolatedTable('coexist_isolated_table', 'Tabela isolada (coexistir)'),
  takeoverAfterImport('takeover_after_import', 'Assumir gestão após importar');

  const FirewallCoexistenceMode(this.id, this.label);

  final String id;
  final String label;

  static FirewallCoexistenceMode fromWire(Object? raw) {
    final s = raw?.toString().trim().toLowerCase() ?? '';
    for (final v in values) {
      if (v.id == s) return v;
    }
    return FirewallCoexistenceMode.coexistIsolatedTable;
  }
}

/// Capacidades declaradas do driver (`DriverCapabilities` — zero `if driver`).
@immutable
class DriverCapabilities {
  const DriverCapabilities({
    this.supportsIpv6 = true,
    this.supportsZones = true,
    this.supportsLogicalNetworks = false,
    this.supportsNatPortForward = true,
    this.supportsNatReflection = false,
    this.supportsSnatMasquerade = true,
    this.supportsRateLimit = true,
    this.supportsSchedule = true,
    this.supportsScheduleCustomTz = false,
    this.supportsMacMatch = true,
    this.supportsGeoipCountry = true,
    this.supportsDynamicQuickBlock = true,
    this.supportsCommitConfirm = true,
    this.supportsDryRunNative = true,
    this.supportsAtomicCommit = true,
    this.supportsPartialManagedScope = true,
    this.supportsRuleCounters = true,
    this.supportsConntrackStream = true,
    this.supportsCoexistenceModes = false,
    this.supportsTrafficFlowExport = false,
    this.artifactFormat = FirewallArtifactFormat.nftables,
  });

  final bool supportsIpv6;
  final bool supportsZones;
  final bool supportsLogicalNetworks;
  final bool supportsNatPortForward;
  final bool supportsNatReflection;
  final bool supportsSnatMasquerade;
  final bool supportsRateLimit;
  final bool supportsSchedule;
  final bool supportsScheduleCustomTz;
  final bool supportsMacMatch;
  final bool supportsGeoipCountry;
  final bool supportsDynamicQuickBlock;
  final bool supportsCommitConfirm;
  final bool supportsDryRunNative;
  final bool supportsAtomicCommit;
  final bool supportsPartialManagedScope;
  final bool supportsRuleCounters;
  final bool supportsConntrackStream;
  final bool supportsCoexistenceModes;
  final bool supportsTrafficFlowExport;
  final FirewallArtifactFormat artifactFormat;

  factory DriverCapabilities.fromJson(Map<String, dynamic> json) {
    return DriverCapabilities(
      supportsIpv6: parseBool(json['supportsIpv6'], fallback: true),
      supportsZones: parseBool(json['supportsZones'], fallback: true),
      supportsLogicalNetworks: parseBool(json['supportsLogicalNetworks']),
      supportsNatPortForward: parseBool(
        json['supportsNatPortForward'],
        fallback: true,
      ),
      supportsNatReflection: parseBool(json['supportsNatReflection']),
      supportsSnatMasquerade: parseBool(
        json['supportsSnatMasquerade'],
        fallback: true,
      ),
      supportsRateLimit: parseBool(json['supportsRateLimit'], fallback: true),
      supportsSchedule: parseBool(json['supportsSchedule'], fallback: true),
      supportsScheduleCustomTz: parseBool(json['supportsScheduleCustomTz']),
      supportsMacMatch: parseBool(json['supportsMacMatch'], fallback: true),
      supportsGeoipCountry: parseBool(
        json['supportsGeoipCountry'],
        fallback: true,
      ),
      supportsDynamicQuickBlock: parseBool(
        json['supportsDynamicQuickBlock'],
        fallback: true,
      ),
      supportsCommitConfirm: parseBool(
        json['supportsCommitConfirm'],
        fallback: true,
      ),
      supportsDryRunNative: parseBool(
        json['supportsDryRunNative'],
        fallback: true,
      ),
      supportsAtomicCommit: parseBool(
        json['supportsAtomicCommit'],
        fallback: true,
      ),
      supportsPartialManagedScope: parseBool(
        json['supportsPartialManagedScope'],
        fallback: true,
      ),
      supportsRuleCounters: parseBool(
        json['supportsRuleCounters'],
        fallback: true,
      ),
      supportsConntrackStream: parseBool(
        json['supportsConntrackStream'],
        fallback: true,
      ),
      supportsCoexistenceModes: parseBool(json['supportsCoexistenceModes']),
      supportsTrafficFlowExport: parseBool(json['supportsTrafficFlowExport']),
      artifactFormat: FirewallArtifactFormat.fromWire(json['artifactFormat']),
    );
  }
}

/// Transação de `commit-confirm` pendente em um alvo.
@immutable
class FirewallPendingTx {
  const FirewallPendingTx({
    required this.transactionId,
    required this.revisionId,
    this.appliedAt,
    required this.confirmDeadline,
    required this.remainingSecs,
    this.serverNow,
    this.previousRevisionVersion,
    this.targetRevisionVersion,
  });

  final String transactionId;
  final int revisionId;
  final String? appliedAt;
  final String confirmDeadline;

  /// Segundos restantes segundo o relógio do servidor (imune a clock skew).
  final int remainingSecs;
  final String? serverNow;
  final int? previousRevisionVersion;
  final int? targetRevisionVersion;

  factory FirewallPendingTx.fromJson(Map<String, dynamic> json) {
    return FirewallPendingTx(
      transactionId: (json['transactionId'] ?? '').toString(),
      revisionId: parseIntOrNull(json['revisionId']) ?? 0,
      appliedAt: json['appliedAt']?.toString(),
      confirmDeadline: (json['confirmDeadline'] ?? '').toString(),
      remainingSecs: parseIntOrNull(json['remainingSecs']) ?? 0,
      serverNow: json['serverNow']?.toString(),
      previousRevisionVersion: parseIntOrNull(json['previousRevisionVersion']),
      targetRevisionVersion: parseIntOrNull(json['targetRevisionVersion']),
    );
  }
}

/// Aviso de coexistência ou estado não gerenciado no alvo.
@immutable
class FirewallUnmanagedWarning {
  const FirewallUnmanagedWarning({
    required this.code,
    required this.message,
    this.manager,
    this.severity = 'warning',
  });

  final String code;
  final String message;
  final String? manager;
  final String severity;

  factory FirewallUnmanagedWarning.fromJson(Map<String, dynamic> json) {
    return FirewallUnmanagedWarning(
      code: (json['code'] ?? 'unmanaged').toString(),
      message: (json['message'] ?? '').toString(),
      manager: json['manager']?.toString(),
      severity: (json['severity'] ?? 'warning').toString(),
    );
  }
}

/// Resumo de um alvo gerenciado (retornado em `GET /api/firewall/targets` e SSE `firewall:snapshot`).
@immutable
class FirewallTargetSummary {
  const FirewallTargetSummary({
    required this.id,
    required this.name,
    required this.targetKind,
    required this.driverKind,
    this.probeId,
    this.deviceId,
    this.siteId,
    this.siteName,
    this.status = FirewallTargetStatus.unmanaged,
    this.agentPermission = FirewallAgentPermission.none,
    this.canApply = false,
    this.capabilities = const DriverCapabilities(),
    this.managementGuardEnabled = true,
    this.activeRevisionId,
    this.activeRevisionVersion,
    this.draftRevisionId,
    this.pendingTx,
    this.unmanagedWarning,
    this.activeBlocksCount = 0,
    this.openThreatsCount = 0,
    this.rulesCount = 0,
    this.defaultInputPolicy = 'drop',
    this.defaultForwardPolicy = 'drop',
    this.defaultOutputPolicy = 'accept',
    this.lastInspectedAt,
    this.coexistenceMode = FirewallCoexistenceMode.coexistIsolatedTable,
    this.currentAgentPolicy = const <String>[],
    this.isLocalAgent = false,
    this.observedStateHash,
    this.lastError,
  });

  final int id;
  final String name;
  final FirewallTargetKind targetKind;
  final FirewallDriverKind driverKind;
  final int? probeId;
  final int? deviceId;
  final int? siteId;
  final String? siteName;
  final FirewallTargetStatus status;
  final FirewallAgentPermission agentPermission;
  final bool canApply;
  final DriverCapabilities capabilities;
  final bool managementGuardEnabled;
  final int? activeRevisionId;
  final int? activeRevisionVersion;
  final int? draftRevisionId;
  final FirewallPendingTx? pendingTx;
  final FirewallUnmanagedWarning? unmanagedWarning;
  final int activeBlocksCount;
  final int openThreatsCount;
  final int rulesCount;
  final String defaultInputPolicy;
  final String defaultForwardPolicy;
  final String defaultOutputPolicy;
  final String? lastInspectedAt;
  final FirewallCoexistenceMode coexistenceMode;
  final List<String> currentAgentPolicy;
  final bool isLocalAgent;
  final String? observedStateHash;
  final String? lastError;

  bool get isOnline =>
      status != FirewallTargetStatus.offline &&
      status != FirewallTargetStatus.error;

  bool get hasAttention =>
      status == FirewallTargetStatus.drift ||
      status == FirewallTargetStatus.pendingConfirm ||
      status == FirewallTargetStatus.noPermission ||
      status == FirewallTargetStatus.error ||
      !managementGuardEnabled;

  bool get isReadOnlyAgent =>
      targetKind == FirewallTargetKind.linuxAgent &&
      agentPermission == FirewallAgentPermission.read;

  bool get hasNoAgentPermission =>
      targetKind == FirewallTargetKind.linuxAgent &&
      (status == FirewallTargetStatus.noPermission ||
          agentPermission == FirewallAgentPermission.none);

  factory FirewallTargetSummary.fromJson(Map<String, dynamic> json) {
    final rawCaps = json['capabilities'];
    final rawPending = json['pendingTx'];
    final rawWarning = json['unmanagedWarning'];
    return FirewallTargetSummary(
      id: parseIntOrNull(json['id']) ?? 0,
      name: (json['name'] ?? 'Alvo').toString(),
      targetKind: FirewallTargetKind.fromWire(json['targetKind']),
      driverKind: FirewallDriverKind.fromWire(json['driverKind']),
      probeId: parseIntOrNull(json['probeId']),
      deviceId: parseIntOrNull(json['deviceId']),
      siteId: parseIntOrNull(json['siteId']),
      siteName: json['siteName']?.toString(),
      status: FirewallTargetStatus.fromWire(json['status']),
      agentPermission: FirewallAgentPermission.fromWire(
        json['agentPermission'],
      ),
      canApply: parseBool(json['canApply']),
      capabilities: rawCaps is Map
          ? DriverCapabilities.fromJson(asJsonMap(rawCaps))
          : const DriverCapabilities(),
      managementGuardEnabled: parseBool(
        json['managementGuardEnabled'],
        fallback: true,
      ),
      activeRevisionId: parseIntOrNull(json['activeRevisionId']),
      activeRevisionVersion: parseIntOrNull(json['activeRevisionVersion']),
      draftRevisionId: parseIntOrNull(json['draftRevisionId']),
      pendingTx: rawPending is Map
          ? FirewallPendingTx.fromJson(asJsonMap(rawPending))
          : null,
      unmanagedWarning: rawWarning is Map
          ? FirewallUnmanagedWarning.fromJson(asJsonMap(rawWarning))
          : null,
      activeBlocksCount: parseIntOrNull(json['activeBlocksCount']) ?? 0,
      openThreatsCount: parseIntOrNull(json['openThreatsCount']) ?? 0,
      rulesCount: parseIntOrNull(json['rulesCount']) ?? 0,
      defaultInputPolicy: (json['defaultInputPolicy'] ?? 'drop').toString(),
      defaultForwardPolicy: (json['defaultForwardPolicy'] ?? 'drop').toString(),
      defaultOutputPolicy: (json['defaultOutputPolicy'] ?? 'accept').toString(),
      lastInspectedAt: json['lastInspectedAt']?.toString(),
      coexistenceMode: FirewallCoexistenceMode.fromWire(
        json['coexistenceMode'],
      ),
      currentAgentPolicy: asStringList(json['currentAgentPolicy']),
      isLocalAgent: parseBool(json['isLocalAgent']),
      observedStateHash: json['observedStateHash']?.toString(),
      lastError: json['lastError']?.toString(),
    );
  }

  FirewallTargetSummary copyWith({
    String? name,
    FirewallTargetStatus? status,
    FirewallAgentPermission? agentPermission,
    bool? canApply,
    DriverCapabilities? capabilities,
    bool? managementGuardEnabled,
    int? activeRevisionId,
    int? activeRevisionVersion,
    int? draftRevisionId,
    FirewallPendingTx? pendingTx,
    bool clearPendingTx = false,
    FirewallUnmanagedWarning? unmanagedWarning,
    bool clearUnmanagedWarning = false,
    int? activeBlocksCount,
    int? openThreatsCount,
    int? rulesCount,
    String? defaultInputPolicy,
    String? defaultForwardPolicy,
    String? defaultOutputPolicy,
    String? lastInspectedAt,
    FirewallCoexistenceMode? coexistenceMode,
    String? observedStateHash,
    String? lastError,
    bool clearLastError = false,
  }) {
    return FirewallTargetSummary(
      id: id,
      name: name ?? this.name,
      targetKind: targetKind,
      driverKind: driverKind,
      probeId: probeId,
      deviceId: deviceId,
      siteId: siteId,
      siteName: siteName,
      status: status ?? this.status,
      agentPermission: agentPermission ?? this.agentPermission,
      canApply: canApply ?? this.canApply,
      capabilities: capabilities ?? this.capabilities,
      managementGuardEnabled:
          managementGuardEnabled ?? this.managementGuardEnabled,
      activeRevisionId: activeRevisionId ?? this.activeRevisionId,
      activeRevisionVersion:
          activeRevisionVersion ?? this.activeRevisionVersion,
      draftRevisionId: draftRevisionId ?? this.draftRevisionId,
      pendingTx: clearPendingTx ? null : (pendingTx ?? this.pendingTx),
      unmanagedWarning: clearUnmanagedWarning
          ? null
          : (unmanagedWarning ?? this.unmanagedWarning),
      activeBlocksCount: activeBlocksCount ?? this.activeBlocksCount,
      openThreatsCount: openThreatsCount ?? this.openThreatsCount,
      rulesCount: rulesCount ?? this.rulesCount,
      defaultInputPolicy: defaultInputPolicy ?? this.defaultInputPolicy,
      defaultForwardPolicy: defaultForwardPolicy ?? this.defaultForwardPolicy,
      defaultOutputPolicy: defaultOutputPolicy ?? this.defaultOutputPolicy,
      lastInspectedAt: lastInspectedAt ?? this.lastInspectedAt,
      coexistenceMode: coexistenceMode ?? this.coexistenceMode,
      currentAgentPolicy: currentAgentPolicy,
      isLocalAgent: isLocalAgent,
      observedStateHash: observedStateHash ?? this.observedStateHash,
      lastError: clearLastError ? null : (lastError ?? this.lastError),
    );
  }
}

/// Resultado da verificação de ambiente (`POST /api/firewall/targets/{id}/probe`).
@immutable
class FirewallProbeReport {
  const FirewallProbeReport({
    required this.ready,
    required this.capabilities,
    this.detectedManagers = const <String>[],
    this.interfaces = const <String>[],
    this.diagnostics = const <String>[],
    this.inContainerIsolatedNetns = false,
    this.missingCapNetAdmin = false,
    this.message,
  });

  final bool ready;
  final DriverCapabilities capabilities;
  final List<String> detectedManagers;
  final List<String> interfaces;
  final List<String> diagnostics;
  final bool inContainerIsolatedNetns;
  final bool missingCapNetAdmin;
  final String? message;

  factory FirewallProbeReport.fromJson(Map<String, dynamic> json) {
    final rawCaps = json['capabilities'];
    return FirewallProbeReport(
      ready: parseBool(json['ready']),
      capabilities: rawCaps is Map
          ? DriverCapabilities.fromJson(asJsonMap(rawCaps))
          : const DriverCapabilities(),
      detectedManagers: asStringList(json['detectedManagers']),
      interfaces: asStringList(json['interfaces']),
      diagnostics: asStringList(json['diagnostics']),
      inContainerIsolatedNetns: parseBool(json['inContainerIsolatedNetns']),
      missingCapNetAdmin: parseBool(json['missingCapNetAdmin']),
      message: json['message']?.toString(),
    );
  }
}
