import 'package:flutter/foundation.dart';
import 'package:netmonitor_app/core/utils/json_parsers.dart';

/// Capacidade anunciada por um agente (Docker ou Compose).
@immutable
class AgentCapabilityView {
  const AgentCapabilityView({
    required this.available,
    this.version,
    this.reason,
  });

  final bool available;
  final String? version;
  final String? reason;

  factory AgentCapabilityView.fromJson(Map<String, dynamic> json) {
    return AgentCapabilityView(
      available: parseBool(json['available']),
      version: json['version'] as String?,
      reason: json['reason'] as String?,
    );
  }
}

/// Informações do host enviadas pelo agente ao conectar.
@immutable
class AgentHostInfo {
  const AgentHostInfo({
    this.hostname,
    this.os,
    this.arch,
    this.inContainer = false,
    this.policy = const <String>[],
    this.docker = const AgentCapabilityView(available: false),
    this.compose = const AgentCapabilityView(available: false),
  });

  final String? hostname;
  final String? os;
  final String? arch;
  final bool inContainer;
  final List<String> policy;
  final AgentCapabilityView docker;
  final AgentCapabilityView compose;

  bool get isWindows => (os ?? '').trim().toLowerCase() == 'windows';
  bool get isLinux => (os ?? '').trim().toLowerCase() == 'linux';
  bool get supportsNativeRunners =>
      isWindows && policy.contains('runner_native');
  bool get supportsDockerRunners =>
      docker.available && policy.contains('runner');

  factory AgentHostInfo.fromJson(Map<String, dynamic> json) {
    return AgentHostInfo(
      hostname: json['hostname'] as String?,
      os: json['os'] as String?,
      arch: json['arch'] as String?,
      inContainer: parseBool(json['inContainer']),
      policy: List<String>.unmodifiable(asStringList(json['policy'])),
      docker: json['docker'] is Map
          ? AgentCapabilityView.fromJson(asJsonMap(json['docker']))
          : const AgentCapabilityView(available: false),
      compose: json['compose'] is Map
          ? AgentCapabilityView.fromJson(asJsonMap(json['compose']))
          : const AgentCapabilityView(available: false),
    );
  }

  static AgentHostInfo? tryFromDynamic(Object? raw) {
    if (raw is! Map) return null;
    final map = asJsonMap(raw);
    if (map['policy'] is! List || map['docker'] is! Map) return null;
    return AgentHostInfo.fromJson(map);
  }
}

/// A central recusa o agente por versão de protocolo (ADR 031).
@immutable
class AgentRefusalView {
  const AgentRefusalView({
    required this.agentProtocol,
    required this.centralProtocol,
    required this.agentOlder,
    this.at,
  });

  final int agentProtocol;
  final int centralProtocol;

  /// O agente é o lado mais antigo (ele se atualiza sozinho); senão, quem
  /// precisa de atualização é a central.
  final bool agentOlder;
  final String? at;

  static AgentRefusalView? tryFromDynamic(Object? raw) {
    if (raw is! Map) return null;
    final json = asJsonMap(raw);
    final agent = parseIntOrNull(json['agentProtocol']);
    final central = parseIntOrNull(json['centralProtocol']);
    if (agent == null || central == null) return null;
    return AgentRefusalView(
      agentProtocol: agent,
      centralProtocol: central,
      agentOlder: parseBool(json['agentOlder']),
      at: json['at'] as String?,
    );
  }
}

/// Servidor remoto / agente conectado à central (ADR 011 / ADR 014).
@immutable
class AgentView {
  const AgentView({
    required this.id,
    required this.name,
    required this.hostKey,
    this.siteId,
    this.deviceId,
    this.deviceName,
    this.deviceIp,
    required this.status,
    required this.connected,
    this.version,
    this.centralVersion = '',
    this.updateAvailable = false,
    this.lastSeenAt,
    this.registeredAt,
    this.enforceTunnelIp = false,
    this.local = false,
    this.host = const AgentHostInfo(),
    this.refusal,
    this.createdAt,
  });

  final int id;
  final String name;
  final String hostKey;
  final int? siteId;
  final int? deviceId;
  final String? deviceName;
  final String? deviceIp;
  final String status;
  final bool connected;
  final String? version;
  final String centralVersion;
  final bool updateAvailable;
  final String? lastSeenAt;
  final String? registeredAt;
  final bool enforceTunnelIp;
  final bool local;
  final AgentHostInfo host;
  final AgentRefusalView? refusal;
  final String? createdAt;

  AgentView copyWith({
    String? name,
    int? siteId,
    int? deviceId,
    String? deviceName,
    String? deviceIp,
    String? status,
    bool? connected,
    String? version,
    String? centralVersion,
    bool? updateAvailable,
    String? lastSeenAt,
    String? registeredAt,
    bool? enforceTunnelIp,
    bool? local,
    AgentHostInfo? host,
    AgentRefusalView? refusal,
    bool clearRefusal = false,
  }) {
    return AgentView(
      id: id,
      name: name ?? this.name,
      hostKey: hostKey,
      siteId: siteId ?? this.siteId,
      deviceId: deviceId ?? this.deviceId,
      deviceName: deviceName ?? this.deviceName,
      deviceIp: deviceIp ?? this.deviceIp,
      status: status ?? this.status,
      connected: connected ?? this.connected,
      version: version ?? this.version,
      centralVersion: centralVersion ?? this.centralVersion,
      updateAvailable: updateAvailable ?? this.updateAvailable,
      lastSeenAt: lastSeenAt ?? this.lastSeenAt,
      registeredAt: registeredAt ?? this.registeredAt,
      enforceTunnelIp: enforceTunnelIp ?? this.enforceTunnelIp,
      local: local ?? this.local,
      host: host ?? this.host,
      refusal: clearRefusal ? null : (refusal ?? this.refusal),
      createdAt: createdAt,
    );
  }

  factory AgentView.fromJson(Map<String, dynamic> json) {
    final id = parseIntOrNull(json['id']) ?? 0;
    return AgentView(
      id: id,
      name: (json['name'] as String?) ?? '',
      hostKey: (json['hostKey'] as String?) ?? 'agent-$id',
      siteId: parseIntOrNull(json['siteId']),
      deviceId: parseIntOrNull(json['deviceId']),
      deviceName: json['deviceName'] as String?,
      deviceIp: json['deviceIp'] as String?,
      status: (json['status'] as String?) ?? 'offline',
      connected: parseBool(json['connected']),
      version: json['version'] as String?,
      centralVersion: (json['centralVersion'] as String?) ?? '',
      updateAvailable: parseBool(json['updateAvailable']),
      lastSeenAt: json['lastSeenAt'] as String?,
      registeredAt: json['registeredAt'] as String?,
      enforceTunnelIp: parseBool(json['enforceTunnelIp']),
      local: parseBool(json['local']),
      host: json['host'] is Map
          ? AgentHostInfo.fromJson(asJsonMap(json['host']))
          : const AgentHostInfo(),
      refusal: AgentRefusalView.tryFromDynamic(json['refusal']),
      createdAt: json['createdAt'] as String?,
    );
  }
}

/// Estado individual de um servidor dentro de um lote de atualização de agentes.
@immutable
class AgentUpdateItemView {
  const AgentUpdateItemView({
    required this.agentId,
    required this.name,
    required this.fromVersion,
    required this.toVersion,
    required this.status,
    this.message,
  });

  final int agentId;
  final String name;
  final String fromVersion;
  final String toVersion;
  final String status;
  final String? message;

  bool get isPending => status == 'pending';
  bool get isUpdating => status == 'updating';
  bool get isDone => status == 'done';
  bool get isFailed => status == 'failed';
  bool get isSkipped => status == 'skipped';
  bool get isActive => isPending || isUpdating;

  factory AgentUpdateItemView.fromJson(Map<String, dynamic> json) {
    return AgentUpdateItemView(
      agentId: parseIntOrNull(json['agentId']) ?? 0,
      name: (json['name'] as String?) ?? '',
      fromVersion: (json['fromVersion'] as String?) ?? '',
      toVersion: (json['toVersion'] as String?) ?? '',
      status: (json['status'] as String?) ?? 'pending',
      message: json['message'] as String?,
    );
  }
}

/// Lote sequencial de atualização de binário de agentes (`POST /agents/.../update*` e SSE `agents:update`).
@immutable
class AgentUpdateBatchView {
  const AgentUpdateBatchView({
    required this.id,
    required this.running,
    this.cancelRequested = false,
    this.items = const <AgentUpdateItemView>[],
  });

  final String id;
  final bool running;
  final bool cancelRequested;
  final List<AgentUpdateItemView> items;

  AgentUpdateItemView? itemFor(int agentId) {
    for (final item in items) {
      if (item.agentId == agentId) return item;
    }
    return null;
  }

  bool get hasPendingOrRunning => running || items.any((i) => i.isActive);
  int get doneCount => items.where((i) => i.isDone).length;
  int get failedCount => items.where((i) => i.isFailed).length;

  factory AgentUpdateBatchView.fromJson(Map<String, dynamic> json) {
    return AgentUpdateBatchView(
      id: (json['id'] as String?) ?? '',
      running: parseBool(json['running']),
      cancelRequested: parseBool(json['cancelRequested']),
      items: List<AgentUpdateItemView>.unmodifiable(
        asJsonList(json['items'], AgentUpdateItemView.fromJson),
      ),
    );
  }
}

/// Política de permissões sugerida/configurada para instalação do agente (`AGENT_ALLOW`).
@immutable
class InstallPolicyView {
  const InstallPolicyView({required this.allow, required this.databaseTargets});

  final List<String> allow;
  final String databaseTargets;

  InstallPolicyView copyWith({List<String>? allow, String? databaseTargets}) {
    return InstallPolicyView(
      allow: allow ?? this.allow,
      databaseTargets: databaseTargets ?? this.databaseTargets,
    );
  }

  Map<String, dynamic> toJson() => <String, dynamic>{
    'allow': allow,
    'databaseTargets': databaseTargets,
  };

  factory InstallPolicyView.fromJson(Map<String, dynamic> json) {
    final parsedAllow = asStringList(json['allow']);
    return InstallPolicyView(
      allow: parsedAllow.isNotEmpty
          ? List<String>.unmodifiable(parsedAllow)
          : const <String>['read'],
      databaseTargets: (json['databaseTargets'] as String?) ?? '',
    );
  }
}

/// Comandos de instalação gerados pelo servidor (systemd, Docker e PowerShell).
@immutable
class AgentInstallCommands {
  const AgentInstallCommands({
    this.addressId,
    required this.serverUrl,
    required this.dockerCommand,
    required this.systemdCommand,
    this.powershell = '',
    required this.policy,
  });

  final String? addressId;
  final String serverUrl;
  final String dockerCommand;
  final String systemdCommand;
  final String powershell;
  final InstallPolicyView policy;

  factory AgentInstallCommands.fromJson(Map<String, dynamic> json) {
    return AgentInstallCommands(
      addressId: json['addressId'] as String?,
      serverUrl: (json['serverUrl'] as String?) ?? '',
      dockerCommand:
          ((json['dockerCommand'] ?? json['docker']) as String?) ?? '',
      systemdCommand:
          ((json['systemdCommand'] ?? json['systemd']) as String?) ?? '',
      powershell:
          ((json['powershell'] ?? json['powershellCommand']) as String?) ?? '',
      policy: json['policy'] is Map
          ? InstallPolicyView.fromJson(asJsonMap(json['policy']))
          : const InstallPolicyView(
              allow: <String>['read'],
              databaseTargets: '',
            ),
    );
  }
}

/// Código de enrollment único retornado ao criar ou reemitir credencial do agente.
@immutable
class AgentEnrollmentView {
  const AgentEnrollmentView({
    required this.code,
    required this.expiresInSeconds,
    required this.commands,
  });

  final String code;
  final int expiresInSeconds;
  final AgentInstallCommands commands;

  factory AgentEnrollmentView.fromJson(Map<String, dynamic> json) {
    return AgentEnrollmentView(
      code: (json['code'] as String?) ?? '',
      expiresInSeconds: parseIntOrNull(json['expiresInSeconds']) ?? 1800,
      commands: json['commands'] is Map
          ? AgentInstallCommands.fromJson(asJsonMap(json['commands']))
          : const AgentInstallCommands(
              serverUrl: '',
              dockerCommand: '',
              systemdCommand: '',
              policy: InstallPolicyView(
                allow: <String>['read'],
                databaseTargets: '',
              ),
            ),
    );
  }
}

@immutable
class AgentWithEnrollment {
  const AgentWithEnrollment({required this.agent, required this.enrollment});

  final AgentView agent;
  final AgentEnrollmentView enrollment;

  factory AgentWithEnrollment.fromJson(Map<String, dynamic> json) {
    return AgentWithEnrollment(
      agent: AgentView.fromJson(asJsonMap(json['agent'])),
      enrollment: AgentEnrollmentView.fromJson(asJsonMap(json['enrollment'])),
    );
  }
}

@immutable
class AgentCreateInput {
  const AgentCreateInput({
    required this.name,
    this.siteId,
    this.deviceId,
    this.enforceTunnelIp,
  });

  final String name;
  final int? siteId;
  final int? deviceId;
  final bool? enforceTunnelIp;

  Map<String, dynamic> toJson() => <String, dynamic>{
    'name': name,
    'siteId': siteId,
    'deviceId': deviceId,
    'enforceTunnelIp': enforceTunnelIp,
  };
}

@immutable
class AgentUpdateInput {
  const AgentUpdateInput({this.name, this.deviceId, this.enforceTunnelIp});

  final String? name;
  final int? deviceId;
  final bool? enforceTunnelIp;

  Map<String, dynamic> toJson() => <String, dynamic>{
    'name': name,
    'deviceId': deviceId,
    'enforceTunnelIp': enforceTunnelIp,
  };
}

/// Endereço de acesso da central lido de `GET /api/server-addresses` para comandos do agente.
@immutable
class ServerAddressOption {
  const ServerAddressOption({
    required this.id,
    required this.label,
    required this.kind,
    required this.host,
    this.url,
    this.isDefault = false,
  });

  final String id;
  final String label;
  final String kind;
  final String host;
  final String? url;
  final bool isDefault;

  factory ServerAddressOption.fromJson(Map<String, dynamic> json) {
    final host = ((json['value'] ?? json['host']) as String?) ?? '';
    return ServerAddressOption(
      id: (json['id'] ?? '').toString(),
      label: (json['label'] as String?) ?? host,
      kind: (json['kind'] as String?) ?? 'lan',
      host: host,
      url: json['url'] as String?,
      isDefault: parseBool(json['isDefault']) || parseBool(json['default']),
    );
  }
}
