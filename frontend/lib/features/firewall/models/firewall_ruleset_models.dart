import 'dart:math' as math;

import 'package:flutter/foundation.dart';
import 'package:netmonitor_app/core/utils/json_parsers.dart';

final math.Random _secureRandom = math.Random.secure();

/// Gera um UUID v4 RFC 4122 válido para `FirewallRule.id` e `NatRule.id`
/// (exigido por `uuid::Uuid` no backend Rust).
String generateFirewallUuidV4() {
  final bytes = List<int>.generate(16, (_) => _secureRandom.nextInt(256));
  bytes[6] = (bytes[6] & 0x0f) | 0x40; // versão 4
  bytes[8] = (bytes[8] & 0x3f) | 0x80; // variante RFC 4122
  String hex(int b) => b.toRadixString(16).padLeft(2, '0');
  final h = bytes.map(hex).join();
  return '${h.substring(0, 8)}-${h.substring(8, 12)}-'
      '${h.substring(12, 16)}-${h.substring(16, 20)}-${h.substring(20, 32)}';
}

final RegExp _digitsOnlyRe = RegExp(r'^\d+$');

/// Converte uma string de porta (`"443"` ou `"8000-8010"`) para o JSON `PortSpec` do Rust.
Map<String, dynamic>? portSpecToJson(String raw) {
  final trimmed = raw.trim();
  if (trimmed.isEmpty) return null;
  if (trimmed.contains('-')) {
    final parts = trimmed.split('-');
    if (parts.length == 2) {
      final startRaw = parts[0].trim();
      final endRaw = parts[1].trim();
      if (!_digitsOnlyRe.hasMatch(startRaw) ||
          !_digitsOnlyRe.hasMatch(endRaw)) {
        return null;
      }
      final start = int.tryParse(startRaw);
      final end = int.tryParse(endRaw);
      if (start != null &&
          end != null &&
          start >= 1 &&
          end <= 65535 &&
          start <= end) {
        return <String, dynamic>{'kind': 'range', 'start': start, 'end': end};
      }
    }
    return null;
  }
  if (!_digitsOnlyRe.hasMatch(trimmed)) return null;
  final port = int.tryParse(trimmed);
  if (port == null || port < 1 || port > 65535) return null;
  return <String, dynamic>{'kind': 'single', 'port': port};
}

/// Valida se uma string representa uma porta (`"443"`) ou faixa (`"8000-8010"`) válida.
bool isValidPortSpec(String raw) => portSpecToJson(raw) != null;

/// Quebra uma lista textual de portas/faixas separada por vírgula.
List<String> splitPortSpecList(String raw) => raw
    .split(',')
    .map((p) => p.trim())
    .where((p) => p.isNotEmpty)
    .toList(growable: false);

/// Retorna as especificações de porta inválidas em [specs].
List<String> findInvalidPortSpecs(Iterable<String> specs) =>
    specs.where((p) => !isValidPortSpec(p)).toList(growable: false);

/// Converte um `PortSpec` do Rust (`{kind: single, port}` ou `{kind: range, start, end}`)
/// ou string legada em string legível (`"443"` ou `"8000-8010"`).
String? portSpecFromDynamic(Object? raw) {
  if (raw == null) return null;
  if (raw is String) {
    final t = raw.trim();
    return t.isEmpty ? null : t;
  }
  if (raw is num) return raw.toInt().toString();
  if (raw is Map) {
    final m = asJsonMap(raw);
    final kind = m['kind']?.toString();
    if (kind == 'range') {
      final start = parseIntOrNull(m['start']);
      final end = parseIntOrNull(m['end']);
      if (start != null && end != null) return '$start-$end';
    }
    final port = parseIntOrNull(m['port']);
    if (port != null) return '$port';
  }
  return null;
}

/// Políticas padrão do firewall (`DefaultPolicies` em `crates/firewall/src/model/mod.rs`).
@immutable
class FirewallDefaultPolicies {
  const FirewallDefaultPolicies({
    this.input = 'drop',
    this.output = 'accept',
    this.forward = 'drop',
    this.synFlood = true,
    this.dropInvalid = true,
    this.allowEstablished = true,
    this.allowLoopback = true,
    this.ipv6 = true,
  });

  final String input;
  final String output;
  final String forward;
  final bool synFlood;
  final bool dropInvalid;
  final bool allowEstablished;
  final bool allowLoopback;
  final bool ipv6;

  factory FirewallDefaultPolicies.fromJson(Map<String, dynamic> json) {
    return FirewallDefaultPolicies(
      input: (json['input'] ?? 'drop').toString(),
      output: (json['output'] ?? 'accept').toString(),
      forward: (json['forward'] ?? 'drop').toString(),
      synFlood: parseBool(
        json['synFloodProtection'] ?? json['synFlood'],
        fallback: true,
      ),
      dropInvalid: parseBool(json['dropInvalid'], fallback: true),
      allowEstablished: parseBool(
        json['allowEstablishedRelated'] ?? json['allowEstablished'],
        fallback: true,
      ),
      allowLoopback: parseBool(json['allowLoopback'], fallback: true),
      ipv6: parseBool(json['ipv6Enabled'] ?? json['ipv6'], fallback: true),
    );
  }

  Map<String, dynamic> toJson() => <String, dynamic>{
    'input': input,
    'output': output,
    'forward': forward,
    'synFloodProtection': synFlood,
    'dropInvalid': dropInvalid,
    'allowEstablishedRelated': allowEstablished,
    'allowLoopback': allowLoopback,
    'ipv6Enabled': ipv6,
  };

  FirewallDefaultPolicies copyWith({
    String? input,
    String? output,
    String? forward,
    bool? synFlood,
    bool? dropInvalid,
    bool? allowEstablished,
    bool? allowLoopback,
    bool? ipv6,
  }) {
    return FirewallDefaultPolicies(
      input: input ?? this.input,
      output: output ?? this.output,
      forward: forward ?? this.forward,
      synFlood: synFlood ?? this.synFlood,
      dropInvalid: dropInvalid ?? this.dropInvalid,
      allowEstablished: allowEstablished ?? this.allowEstablished,
      allowLoopback: allowLoopback ?? this.allowLoopback,
      ipv6: ipv6 ?? this.ipv6,
    );
  }
}

/// Zona canônica (`FirewallZone`).
@immutable
class FirewallZone {
  const FirewallZone({
    required this.id,
    required this.name,
    this.role = 'custom',
    this.interfaces = const <String>[],
    this.logicalNetworks = const <String>[],
    this.subnets = const <String>[],
    this.input = 'drop',
    this.output = 'accept',
    this.forward = 'drop',
    this.masquerade = false,
    this.mssClamping = false,
  });

  final String id;
  final String name;
  final String role;
  final List<String> interfaces;
  final List<String> logicalNetworks;
  final List<String> subnets;
  final String input;
  final String output;
  final String forward;
  final bool masquerade;
  final bool mssClamping;

  factory FirewallZone.fromJson(Map<String, dynamic> json) {
    return FirewallZone(
      id: (json['id'] ?? '').toString(),
      name: (json['name'] ?? json['id'] ?? '').toString(),
      role: (json['role'] ?? 'custom').toString(),
      interfaces: asStringList(json['interfaces']),
      logicalNetworks: asStringList(json['logicalNetworks']),
      subnets: asStringList(json['subnets']),
      input: (json['input'] ?? 'drop').toString(),
      output: (json['output'] ?? 'accept').toString(),
      forward: (json['forward'] ?? 'drop').toString(),
      masquerade: parseBool(json['masquerade']),
      mssClamping: parseBool(json['mssClamping']),
    );
  }

  Map<String, dynamic> toJson() => <String, dynamic>{
    'id': id,
    'name': name,
    'role': role,
    'interfaces': interfaces,
    'logicalNetworks': logicalNetworks,
    'subnets': subnets,
    'input': input,
    'output': output,
    'forward': forward,
    'masquerade': masquerade,
    'mssClamping': mssClamping,
  };

  FirewallZone copyWith({
    String? name,
    String? role,
    List<String>? interfaces,
    List<String>? logicalNetworks,
    List<String>? subnets,
    String? input,
    String? output,
    String? forward,
    bool? masquerade,
    bool? mssClamping,
  }) {
    return FirewallZone(
      id: id,
      name: name ?? this.name,
      role: role ?? this.role,
      interfaces: interfaces ?? this.interfaces,
      logicalNetworks: logicalNetworks ?? this.logicalNetworks,
      subnets: subnets ?? this.subnets,
      input: input ?? this.input,
      output: output ?? this.output,
      forward: forward ?? this.forward,
      masquerade: masquerade ?? this.masquerade,
      mssClamping: mssClamping ?? this.mssClamping,
    );
  }
}

/// Encaminhamento permitido entre duas zonas (`ZoneForwarding`).
@immutable
class FirewallZoneForwarding {
  const FirewallZoneForwarding({
    required this.id,
    required this.srcZone,
    required this.destZone,
    this.enabled = true,
    this.family = 'any',
  });

  final String id;
  final String srcZone;
  final String destZone;
  final bool enabled;
  final String family;

  factory FirewallZoneForwarding.fromJson(Map<String, dynamic> json) {
    final src = (json['srcZone'] ?? '').toString();
    final dst = (json['destZone'] ?? '').toString();
    return FirewallZoneForwarding(
      id: (json['id'] ?? 'fwd-$src-$dst').toString(),
      srcZone: src,
      destZone: dst,
      enabled: parseBool(json['enabled'], fallback: true),
      family: _normalizeIpFamily(json['family']),
    );
  }

  Map<String, dynamic> toJson() => <String, dynamic>{
    'id': id,
    'srcZone': srcZone,
    'destZone': destZone,
    'enabled': enabled,
    'family': family,
  };
}

String _normalizeIpFamily(Object? raw) {
  final s = raw?.toString().trim().toLowerCase() ?? 'any';
  if (s == 'ipv4' || s == 'ipv6' || s == 'any') return s;
  return 'any'; // `'dual'` legado vira `'any'`
}

/// Entrada tipada de endereço (`AddressEntry` em Rust com `#[serde(tag = "kind")]`).
@immutable
class FirewallAddressEntry {
  const FirewallAddressEntry({required this.kind, required this.value});

  /// `ip | cidr | range | mac | country | fqdn`
  final String kind;
  final String value;

  factory FirewallAddressEntry.fromJson(Map<String, dynamic> json) {
    final kind = (json['kind'] ?? 'cidr').toString().toLowerCase();
    final value = switch (kind) {
      'ip' => (json['ip'] ?? json['value'] ?? '').toString(),
      'cidr' => (json['cidr'] ?? json['value'] ?? '').toString(),
      'range' =>
        json['start'] != null && json['end'] != null
            ? '${json['start']}-${json['end']}'
            : (json['value'] ?? '').toString(),
      'mac' => (json['mac'] ?? json['value'] ?? '').toString(),
      'country' => (json['code'] ?? json['value'] ?? '').toString(),
      'fqdn' => (json['hostname'] ?? json['value'] ?? '').toString(),
      _ => (json['value'] ?? '').toString(),
    };
    return FirewallAddressEntry(kind: kind, value: value);
  }

  Map<String, dynamic> toJson() {
    switch (kind) {
      case 'ip':
        return <String, dynamic>{'kind': 'ip', 'ip': value};
      case 'cidr':
        return <String, dynamic>{'kind': 'cidr', 'cidr': value};
      case 'range':
        final parts = value.split('-');
        final start = parts.isNotEmpty ? parts.first.trim() : value;
        final end = parts.length > 1 ? parts[1].trim() : start;
        return <String, dynamic>{'kind': 'range', 'start': start, 'end': end};
      case 'mac':
        return <String, dynamic>{'kind': 'mac', 'mac': value};
      case 'country':
        return <String, dynamic>{
          'kind': 'country',
          'code': value.toUpperCase(),
        };
      case 'fqdn':
        return <String, dynamic>{'kind': 'fqdn', 'hostname': value};
      default:
        return <String, dynamic>{'kind': 'cidr', 'cidr': value};
    }
  }
}

/// Faz o parse de uma lista textual (separada por vírgula ou quebra de linha)
/// nos tipos exatos de `AddressEntry` aceitos pelo backend Rust
/// (`mac`, `country`, `cidr`, `range`, `ip`, `fqdn`).
List<FirewallAddressEntry> parseFirewallAddressEntries(String raw) {
  final macRe = RegExp(r'^([0-9a-fA-F]{2}:){5}[0-9a-fA-F]{2}$');
  final countryRe = RegExp(r'^[A-Za-z]{2}$');
  final rangeRe = RegExp(r'^[0-9a-fA-F:.]+-[0-9a-fA-F:.]+$');
  final ipRe = RegExp(r'^[0-9a-fA-F:.]+$');
  final out = <FirewallAddressEntry>[];
  for (final token in raw.split(RegExp(r'[,\n]+'))) {
    final v = token.trim();
    if (v.isEmpty) continue;
    final isMac = macRe.hasMatch(v);
    final isCountry = countryRe.hasMatch(v);
    final kind = isMac
        ? 'mac'
        : isCountry
        ? 'country'
        : v.contains('/')
        ? 'cidr'
        : rangeRe.hasMatch(v)
        ? 'range'
        : ipRe.hasMatch(v)
        ? 'ip'
        : 'fqdn';
    out.add(
      FirewallAddressEntry(kind: kind, value: isCountry ? v.toUpperCase() : v),
    );
  }
  return out;
}

/// Grupo reutilizável de endereços (`AddressGroup`).
@immutable
class FirewallAddressGroup {
  const FirewallAddressGroup({
    required this.id,
    required this.name,
    this.entries = const <FirewallAddressEntry>[],
    this.isDynamicBlocklist = false,
    this.description,
  });

  final String id;
  final String name;
  final List<FirewallAddressEntry> entries;
  final bool isDynamicBlocklist;
  final String? description;

  bool get hasMixedFamilies {
    var hasV4 = false;
    var hasV6 = false;
    for (final e in entries) {
      if (e.kind == 'ip' || e.kind == 'cidr' || e.kind == 'range') {
        if (e.value.contains(':')) {
          hasV6 = true;
        } else if (e.value.contains('.')) {
          hasV4 = true;
        }
      }
    }
    return hasV4 && hasV6;
  }

  factory FirewallAddressGroup.fromJson(Map<String, dynamic> json) {
    return FirewallAddressGroup(
      id: (json['id'] ?? '').toString(),
      name: (json['name'] ?? '').toString(),
      entries: asJsonList(json['entries'], FirewallAddressEntry.fromJson),
      isDynamicBlocklist: parseBool(json['isDynamicBlocklist']),
      description: json['description']?.toString(),
    );
  }

  Map<String, dynamic> toJson() => <String, dynamic>{
    'id': id,
    'name': name,
    'entries': entries.map((e) => e.toJson()).toList(growable: false),
    'isDynamicBlocklist': isDynamicBlocklist,
    'description': ?description,
  };
}

/// Entrada de serviço (`ServiceEntry` em Rust).
@immutable
class FirewallServiceEntry {
  const FirewallServiceEntry({
    this.protocol = 'tcp',
    this.ports = const <String>[],
    this.icmpTypes = const <String>[],
  });

  final String protocol;
  final List<String> ports;
  final List<String> icmpTypes;

  factory FirewallServiceEntry.fromJson(Map<String, dynamic> json) {
    final rawPorts = json['ports'];
    final parsedPorts = <String>[];
    if (rawPorts is List) {
      for (final item in rawPorts) {
        final formatted = portSpecFromDynamic(item);
        if (formatted != null) parsedPorts.add(formatted);
      }
    }
    return FirewallServiceEntry(
      protocol: (json['protocol'] ?? json['proto'] ?? 'any').toString(),
      ports: List<String>.unmodifiable(parsedPorts),
      icmpTypes: asStringList(json['icmpTypes']),
    );
  }

  Map<String, dynamic> toJson() {
    final serializedPorts = <Map<String, dynamic>>[];
    for (final raw in ports) {
      final spec = portSpecToJson(raw);
      if (spec == null) {
        throw FormatException('Especificação de porta inválida: "$raw"');
      }
      serializedPorts.add(spec);
    }
    return <String, dynamic>{
      'protocol': protocol,
      'ports': serializedPorts,
      'icmpTypes': icmpTypes,
    };
  }
}

/// Grupo reutilizável de serviços/portas (`ServiceGroup` em Rust).
@immutable
class FirewallServiceGroup {
  const FirewallServiceGroup({
    required this.id,
    required this.name,
    this.proto = 'tcp',
    this.ports = const <String>[],
    this.entries = const <FirewallServiceEntry>[],
    this.description,
  });

  final String id;
  final String name;
  final String proto;
  final List<String> ports;
  final List<FirewallServiceEntry> entries;
  final String? description;

  List<FirewallServiceEntry> get effectiveEntries {
    if (entries.isNotEmpty) return entries;
    return <FirewallServiceEntry>[
      FirewallServiceEntry(protocol: proto, ports: ports),
    ];
  }

  factory FirewallServiceGroup.fromJson(Map<String, dynamic> json) {
    final parsedEntries = asJsonList(
      json['entries'],
      FirewallServiceEntry.fromJson,
    );
    final first = parsedEntries.isNotEmpty ? parsedEntries.first : null;
    final flatPorts = parsedEntries.isNotEmpty
        ? parsedEntries.expand((e) => e.ports).toList(growable: false)
        : asStringList(json['ports']);
    return FirewallServiceGroup(
      id: (json['id'] ?? '').toString(),
      name: (json['name'] ?? '').toString(),
      proto: (first?.protocol ?? json['proto'] ?? 'tcp').toString(),
      ports: flatPorts,
      entries: parsedEntries,
      description: json['description']?.toString(),
    );
  }

  Map<String, dynamic> toJson() => <String, dynamic>{
    'id': id,
    'name': name,
    'description': ?description,
    'entries': effectiveEntries.map((e) => e.toJson()).toList(growable: false),
  };
}

/// Correspondência de endereços em uma regra (`AddressMatch` flattened no Rust).
@immutable
class FirewallAddressMatch {
  const FirewallAddressMatch({
    this.negate = false,
    this.groupIds = const <String>[],
    this.entries = const <FirewallAddressEntry>[],
  });

  final bool negate;
  final List<String> groupIds;
  final List<FirewallAddressEntry> entries;

  bool get isAny => groupIds.isEmpty && entries.isEmpty;

  factory FirewallAddressMatch.fromJson(Map<String, dynamic> json) {
    final kind = json['kind']?.toString();
    final negate = parseBool(json['negate']);
    if (kind == 'group_ref') {
      final gid = (json['group_id'] ?? json['groupId'] ?? '').toString();
      return FirewallAddressMatch(
        negate: negate,
        groupIds: gid.isEmpty ? const <String>[] : <String>[gid],
      );
    }
    if (kind == 'inline') {
      return FirewallAddressMatch(
        negate: negate,
        entries: asJsonList(json['entries'], FirewallAddressEntry.fromJson),
      );
    }
    if (kind == 'any') {
      return FirewallAddressMatch(negate: negate);
    }
    return FirewallAddressMatch(
      negate: negate,
      groupIds: asStringList(json['groupIds']),
      entries: asJsonList(json['entries'], FirewallAddressEntry.fromJson),
    );
  }

  Map<String, dynamic> toJson() {
    if (groupIds.isNotEmpty) {
      return <String, dynamic>{
        'kind': 'group_ref',
        'group_id': groupIds.first,
        'negate': negate,
      };
    }
    if (entries.isNotEmpty) {
      return <String, dynamic>{
        'kind': 'inline',
        'entries': entries.map((e) => e.toJson()).toList(growable: false),
        'negate': negate,
      };
    }
    return <String, dynamic>{'kind': 'any', 'negate': negate};
  }
}

/// Correspondência de serviço/porta/ICMP em uma regra (`ServiceMatch` flattened no Rust).
@immutable
class FirewallServiceMatch {
  const FirewallServiceMatch({
    this.negate = false,
    this.proto = 'any',
    this.ports = const <String>[],
    this.groupIds = const <String>[],
    this.icmpTypes = const <String>[],
  });

  final bool negate;
  final String proto;
  final List<String> ports;
  final List<String> groupIds;
  final List<String> icmpTypes;

  bool get isAny =>
      groupIds.isEmpty && proto == 'any' && ports.isEmpty && icmpTypes.isEmpty;

  factory FirewallServiceMatch.fromJson(Map<String, dynamic> json) {
    final kind = json['kind']?.toString();
    final negate = parseBool(json['negate']);
    if (kind == 'group_ref') {
      final gid = (json['group_id'] ?? json['groupId'] ?? '').toString();
      return FirewallServiceMatch(
        negate: negate,
        groupIds: gid.isEmpty ? const <String>[] : <String>[gid],
      );
    }
    if (kind == 'inline') {
      final entries = asJsonList(
        json['entries'],
        FirewallServiceEntry.fromJson,
      );
      if (entries.isEmpty) {
        return FirewallServiceMatch(negate: negate);
      }
      final first = entries.first;
      return FirewallServiceMatch(
        negate: negate,
        proto: first.protocol,
        ports: entries.expand((e) => e.ports).toList(growable: false),
        icmpTypes: entries.expand((e) => e.icmpTypes).toList(growable: false),
      );
    }
    if (kind == 'any') {
      return FirewallServiceMatch(negate: negate);
    }
    return FirewallServiceMatch(
      negate: negate,
      proto: (json['proto'] ?? json['protocol'] ?? 'any').toString(),
      ports: asStringList(json['ports']),
      groupIds: asStringList(json['groupIds']),
      icmpTypes: asStringList(json['icmpTypes']),
    );
  }

  Map<String, dynamic> toJson() {
    if (groupIds.isNotEmpty) {
      return <String, dynamic>{
        'kind': 'group_ref',
        'group_id': groupIds.first,
        'negate': negate,
      };
    }
    if (isAny) {
      return <String, dynamic>{'kind': 'any', 'negate': negate};
    }
    return <String, dynamic>{
      'kind': 'inline',
      'entries': <Map<String, dynamic>>[
        FirewallServiceEntry(
          protocol: proto,
          ports: ports,
          icmpTypes: icmpTypes,
        ).toJson(),
      ],
      'negate': negate,
    };
  }
}

/// Configuração de limite de taxa (`RateLimit` em Rust: `{ count, per, burst? }`).
@immutable
class FirewallRateLimit {
  const FirewallRateLimit({
    required this.rate,
    this.unit = 'minute',
    this.burst,
  });

  final int rate;
  final String unit;
  final int? burst;

  factory FirewallRateLimit.fromJson(Map<String, dynamic> json) {
    return FirewallRateLimit(
      rate: parseIntOrNull(json['count'] ?? json['rate']) ?? 30,
      unit: (json['per'] ?? json['unit'] ?? 'minute').toString(),
      burst: parseIntOrNull(json['burst']),
    );
  }

  Map<String, dynamic> toJson() => <String, dynamic>{
    'count': rate,
    'per': unit,
    'burst': ?burst,
  };
}

/// Configuração de log da regra (`LogOptions` em Rust).
@immutable
class FirewallRuleLogConfig {
  const FirewallRuleLogConfig({
    this.enabled = false,
    this.prefix,
    this.rateLimitPerMin = 30,
  });

  final bool enabled;
  final String? prefix;
  final int rateLimitPerMin;

  factory FirewallRuleLogConfig.fromJson(Map<String, dynamic> json) {
    return FirewallRuleLogConfig(
      enabled: parseBool(json['enabled']),
      prefix: json['prefix']?.toString(),
      rateLimitPerMin: parseIntOrNull(json['rateLimitPerMin']) ?? 30,
    );
  }

  Map<String, dynamic> toJson() => <String, dynamic>{
    'enabled': enabled,
    'prefix': ?prefix,
    'rateLimitPerMin': rateLimitPerMin,
  };
}

/// Agendamento opcional da regra (`RuleSchedule` em Rust: `{ startTime, stopTime, weekdays, utc }`).
@immutable
class FirewallRuleSchedule {
  const FirewallRuleSchedule({
    this.days = const <String>[],
    this.startTime = '00:00',
    this.endTime = '23:59',
    this.utc = false,
  });

  final List<String> days;
  final String startTime;
  final String endTime;
  final bool utc;

  factory FirewallRuleSchedule.fromJson(Map<String, dynamic> json) {
    return FirewallRuleSchedule(
      days: asStringList(json['weekdays'] ?? json['days']),
      startTime: (json['startTime'] ?? '00:00').toString(),
      endTime: (json['stopTime'] ?? json['endTime'] ?? '23:59').toString(),
      utc: parseBool(json['utc']),
    );
  }

  Map<String, dynamic> toJson() => <String, dynamic>{
    'startTime': startTime,
    'stopTime': endTime,
    'weekdays': days,
    'utc': utc,
  };
}

/// Regra de filtro canônica (`FirewallRule` em Rust).
@immutable
class FirewallRule {
  const FirewallRule({
    required this.id,
    required this.name,
    this.enabled = true,
    this.priority = 100,
    this.direction = 'input',
    this.family = 'any',
    this.srcZone,
    this.destZone,
    this.src = const FirewallAddressMatch(),
    this.dest = const FirewallAddressMatch(),
    this.service = const FirewallServiceMatch(),
    this.action = 'accept',
    this.rejectWith,
    this.rateLimit,
    this.log = const FirewallRuleLogConfig(),
    this.schedule,
    this.expiresAt,
    this.origin = 'manual',
    this.wizardTemplate,
    this.originAlertId,
    this.counterEnabled = true,
    this.hits = 0,
    this.bytes = 0,
    this.comment,
  });

  final String id;
  final String name;
  final bool enabled;
  final int priority;
  final String direction;

  /// `'any' | 'ipv4' | 'ipv6'`
  final String family;
  final String? srcZone;
  final String? destZone;
  final FirewallAddressMatch src;
  final FirewallAddressMatch dest;
  final FirewallServiceMatch service;

  /// `'accept' | 'drop' | 'reject'` (serializado como `{ "kind": ... }`)
  final String action;
  final String? rejectWith;
  final FirewallRateLimit? rateLimit;
  final FirewallRuleLogConfig log;
  final FirewallRuleSchedule? schedule;
  final String? expiresAt;

  /// `'manual' | 'wizard' | 'threat_response' | 'imported' | 'system_guard'`
  final String origin;
  final String? wizardTemplate;
  final int? originAlertId;
  final bool counterEnabled;
  final int hits;
  final int bytes;
  final String? comment;

  bool get isSystemGuard => origin == 'system_guard';

  factory FirewallRule.fromJson(Map<String, dynamic> json) {
    final rawSrc = json['src'];
    final rawDest = json['dest'];
    final rawService = json['service'];
    final rawRate = json['rateLimit'];
    final rawLog = json['log'];
    final rawSchedule = json['schedule'];

    // RuleAction: aceita `{ kind: ... }` (Rust) ou string legada.
    final rawAction = json['action'];
    final String parsedAction;
    String? parsedRejectWith;
    if (rawAction is Map) {
      final m = asJsonMap(rawAction);
      parsedAction = (m['kind'] ?? 'accept').toString();
      parsedRejectWith = m['with']?.toString();
    } else {
      parsedAction = (rawAction ?? 'accept').toString();
    }

    // RuleOrigin: aceita `{ kind: ... }` (Rust) ou string legada.
    final rawOrigin = json['origin'];
    final String parsedOrigin;
    String? parsedTemplate;
    int? parsedAlertId;
    if (rawOrigin is Map) {
      final m = asJsonMap(rawOrigin);
      parsedOrigin = (m['kind'] ?? 'manual').toString();
      parsedTemplate = m['template']?.toString();
      parsedAlertId = parseIntOrNull(m['alert_id'] ?? m['alertId']);
    } else {
      parsedOrigin = (rawOrigin ?? 'manual').toString();
    }

    return FirewallRule(
      id: (json['id'] ?? generateFirewallUuidV4()).toString(),
      name: (json['name'] ?? 'Regra sem nome').toString(),
      enabled: parseBool(json['enabled'], fallback: true),
      priority: parseIntOrNull(json['priority']) ?? 100,
      direction: (json['direction'] ?? 'input').toString(),
      family: _normalizeIpFamily(json['family']),
      srcZone: json['srcZone']?.toString(),
      destZone: json['destZone']?.toString(),
      src: rawSrc is Map
          ? FirewallAddressMatch.fromJson(asJsonMap(rawSrc))
          : const FirewallAddressMatch(),
      dest: rawDest is Map
          ? FirewallAddressMatch.fromJson(asJsonMap(rawDest))
          : const FirewallAddressMatch(),
      service: rawService is Map
          ? FirewallServiceMatch.fromJson(asJsonMap(rawService))
          : const FirewallServiceMatch(),
      action: parsedAction,
      rejectWith: parsedRejectWith,
      rateLimit: rawRate is Map
          ? FirewallRateLimit.fromJson(asJsonMap(rawRate))
          : null,
      log: rawLog is Map
          ? FirewallRuleLogConfig.fromJson(asJsonMap(rawLog))
          : const FirewallRuleLogConfig(),
      schedule: rawSchedule is Map
          ? FirewallRuleSchedule.fromJson(asJsonMap(rawSchedule))
          : null,
      expiresAt: json['expiresAt']?.toString(),
      origin: parsedOrigin,
      wizardTemplate: parsedTemplate,
      originAlertId: parsedAlertId,
      counterEnabled: parseBool(json['counterEnabled'], fallback: true),
      hits: parseIntOrNull(json['hits']) ?? 0,
      bytes: parseIntOrNull(json['bytes']) ?? 0,
      comment: (json['description'] ?? json['comment'])?.toString(),
    );
  }

  Map<String, dynamic> _actionToJson() {
    if (action == 'reject') {
      return <String, dynamic>{'kind': 'reject', 'with': ?rejectWith};
    }
    return <String, dynamic>{'kind': action == 'drop' ? 'drop' : 'accept'};
  }

  Map<String, dynamic> _originToJson() {
    return switch (origin) {
      'wizard' => <String, dynamic>{
        'kind': 'wizard',
        'template': wizardTemplate ?? 'custom',
      },
      'threat_response' => <String, dynamic>{
        'kind': 'threat_response',
        'alert_id': originAlertId ?? 0,
      },
      'imported' => const <String, dynamic>{'kind': 'imported'},
      'system_guard' => const <String, dynamic>{'kind': 'system_guard'},
      _ => const <String, dynamic>{'kind': 'manual'},
    };
  }

  Map<String, dynamic> toJson() => <String, dynamic>{
    'id': id,
    'name': name,
    'description': ?comment,
    'enabled': enabled,
    'priority': priority,
    'direction': direction,
    'family': _normalizeIpFamily(family),
    'srcZone': ?srcZone,
    'destZone': ?destZone,
    'src': src.toJson(),
    'dest': dest.toJson(),
    'service': service.toJson(),
    'action': _actionToJson(),
    if (rateLimit != null) 'rateLimit': rateLimit!.toJson(),
    'log': log.toJson(),
    if (schedule != null) 'schedule': schedule!.toJson(),
    'expiresAt': ?expiresAt,
    'origin': _originToJson(),
    'counterEnabled': counterEnabled,
  };

  FirewallRule copyWith({
    String? name,
    bool? enabled,
    int? priority,
    String? direction,
    String? family,
    String? srcZone,
    bool clearSrcZone = false,
    String? destZone,
    bool clearDestZone = false,
    FirewallAddressMatch? src,
    FirewallAddressMatch? dest,
    FirewallServiceMatch? service,
    String? action,
    String? rejectWith,
    FirewallRateLimit? rateLimit,
    bool clearRateLimit = false,
    FirewallRuleLogConfig? log,
    FirewallRuleSchedule? schedule,
    bool clearSchedule = false,
    String? expiresAt,
    bool clearExpiresAt = false,
    String? origin,
    String? wizardTemplate,
    int? originAlertId,
    bool? counterEnabled,
    int? hits,
    int? bytes,
    String? comment,
  }) {
    return FirewallRule(
      id: id,
      name: name ?? this.name,
      enabled: enabled ?? this.enabled,
      priority: priority ?? this.priority,
      direction: direction ?? this.direction,
      family: family ?? this.family,
      srcZone: clearSrcZone ? null : (srcZone ?? this.srcZone),
      destZone: clearDestZone ? null : (destZone ?? this.destZone),
      src: src ?? this.src,
      dest: dest ?? this.dest,
      service: service ?? this.service,
      action: action ?? this.action,
      rejectWith: rejectWith ?? this.rejectWith,
      rateLimit: clearRateLimit ? null : (rateLimit ?? this.rateLimit),
      log: log ?? this.log,
      schedule: clearSchedule ? null : (schedule ?? this.schedule),
      expiresAt: clearExpiresAt ? null : (expiresAt ?? this.expiresAt),
      origin: origin ?? this.origin,
      wizardTemplate: wizardTemplate ?? this.wizardTemplate,
      originAlertId: originAlertId ?? this.originAlertId,
      counterEnabled: counterEnabled ?? this.counterEnabled,
      hits: hits ?? this.hits,
      bytes: bytes ?? this.bytes,
      comment: comment ?? this.comment,
    );
  }
}

/// Regra NAT (`NatRule` + `NatKind` em Rust).
@immutable
class FirewallNatRule {
  const FirewallNatRule({
    required this.id,
    required this.name,
    this.kind = 'port_forward',
    this.enabled = true,
    this.priority = 100,
    this.srcZone = 'wan',
    this.destZone = 'lan',
    this.proto = 'tcp',
    this.externalPort,
    this.srcDip,
    this.internalIp,
    this.internalPort,
    this.snatIp,
    this.reflection = false,
    this.log = false,
    this.counterEnabled = true,
    this.allowedSrc = const FirewallAddressMatch(),
  });

  final String id;
  final String name;
  final String kind;
  final bool enabled;
  final int priority;
  final String? srcZone;
  final String? destZone;
  final String proto;
  final String? externalPort;
  final String? srcDip;
  final String? internalIp;
  final String? internalPort;
  final String? snatIp;
  final bool reflection;
  final bool log;
  final bool counterEnabled;
  final FirewallAddressMatch allowedSrc;

  factory FirewallNatRule.fromJson(Map<String, dynamic> json) {
    final natMap = json['nat'] is Map ? asJsonMap(json['nat']) : json;
    final kind = (natMap['kind'] ?? json['kind'] ?? 'port_forward').toString();
    final rawAllowed = natMap['allowedSrc'] ?? natMap['src'];
    return FirewallNatRule(
      id: (json['id'] ?? generateFirewallUuidV4()).toString(),
      name: (json['name'] ?? 'NAT').toString(),
      kind: kind,
      enabled: parseBool(json['enabled'], fallback: true),
      priority: parseIntOrNull(json['priority']) ?? 100,
      srcZone: (natMap['srcZone'] ?? natMap['outZone'])?.toString(),
      destZone: (natMap['destZone'] ?? natMap['outZone'])?.toString(),
      proto: (natMap['proto'] ?? 'tcp').toString(),
      externalPort: portSpecFromDynamic(natMap['externalPort']),
      srcDip: natMap['srcDip']?.toString(),
      internalIp: natMap['internalIp']?.toString(),
      internalPort: portSpecFromDynamic(natMap['internalPort']),
      snatIp: (natMap['toIp'] ?? natMap['snatIp'])?.toString(),
      reflection: parseBool(natMap['reflection']),
      log: parseBool(json['log']),
      counterEnabled: parseBool(json['counterEnabled'], fallback: true),
      allowedSrc: rawAllowed is Map
          ? FirewallAddressMatch.fromJson(asJsonMap(rawAllowed))
          : const FirewallAddressMatch(),
    );
  }

  Map<String, dynamic> _natKindToJson() {
    switch (kind) {
      case 'masquerade':
        return <String, dynamic>{
          'kind': 'masquerade',
          'outZone': destZone ?? srcZone ?? 'wan',
          'src': allowedSrc.toJson(),
        };
      case 'snat':
        return <String, dynamic>{
          'kind': 'snat',
          'outZone': destZone ?? srcZone ?? 'wan',
          'src': allowedSrc.toJson(),
          'toIp': snatIp ?? '0.0.0.0',
        };
      default:
        final rawExt = externalPort?.trim() ?? '';
        final extSpec = portSpecToJson(rawExt);
        if (extSpec == null) {
          throw FormatException(
            'Porta externa inválida no Port Forward: "$rawExt"',
          );
        }
        final rawInt = internalPort?.trim() ?? '';
        Map<String, dynamic>? intSpec;
        if (rawInt.isNotEmpty) {
          intSpec = portSpecToJson(rawInt);
          if (intSpec == null) {
            throw FormatException(
              'Porta interna inválida no Port Forward: "$rawInt"',
            );
          }
        }
        return <String, dynamic>{
          'kind': 'port_forward',
          'srcZone': srcZone ?? 'wan',
          'proto': proto,
          'externalPort': extSpec,
          'internalIp': internalIp ?? '127.0.0.1',
          'internalPort': ?intSpec,
          'destZone': ?destZone,
          'srcDip': ?srcDip,
          'reflection': reflection,
          'allowedSrc': allowedSrc.toJson(),
        };
    }
  }

  Map<String, dynamic> toJson() => <String, dynamic>{
    'id': id,
    'name': name,
    'enabled': enabled,
    'priority': priority,
    'nat': _natKindToJson(),
    'log': log,
    'counterEnabled': counterEnabled,
  };
}

/// Proteção anti-lockout (`ManagementGuard` em `crates/firewall/src/model/mod.rs`).
@immutable
class FirewallManagementGuard {
  const FirewallManagementGuard({
    this.enabled = true,
    this.sshPorts = const <int>[22],
    this.managementCidrs = const <String>[],
    this.preserveAgentEgress = true,
    this.preserveEstablished = true,
  });

  final bool enabled;
  final List<int> sshPorts;
  final List<String> managementCidrs;
  final bool preserveAgentEgress;
  final bool preserveEstablished;

  factory FirewallManagementGuard.fromJson(Map<String, dynamic> json) {
    final parsedPorts = asIntList(json['preserveSshPorts'] ?? json['sshPorts']);
    return FirewallManagementGuard(
      enabled: parseBool(json['enabled'], fallback: true),
      sshPorts: parsedPorts.isEmpty ? const <int>[22] : parsedPorts,
      managementCidrs: asStringList(
        json['preserveManagementCidrs'] ?? json['managementCidrs'],
      ),
      preserveAgentEgress: parseBool(
        json['preserveAgentEgress'],
        fallback: true,
      ),
      preserveEstablished: parseBool(
        json['preserveEstablished'] ?? json['preserveVpnTunnel'],
        fallback: true,
      ),
    );
  }

  Map<String, dynamic> toJson() => <String, dynamic>{
    'enabled': enabled,
    'preserveSshPorts': sshPorts,
    'preserveManagementCidrs': managementCidrs,
    'preserveAgentEgress': preserveAgentEgress,
    'preserveEstablished': preserveEstablished,
  };

  FirewallManagementGuard copyWith({
    bool? enabled,
    List<int>? sshPorts,
    List<String>? managementCidrs,
    bool? preserveAgentEgress,
    bool? preserveEstablished,
  }) {
    return FirewallManagementGuard(
      enabled: enabled ?? this.enabled,
      sshPorts: sshPorts ?? this.sshPorts,
      managementCidrs: managementCidrs ?? this.managementCidrs,
      preserveAgentEgress: preserveAgentEgress ?? this.preserveAgentEgress,
      preserveEstablished: preserveEstablished ?? this.preserveEstablished,
    );
  }
}

/// Modelo canônico completo de firewall (`CanonicalRuleset` em Rust).
@immutable
class CanonicalRuleset {
  const CanonicalRuleset({
    this.schemaVersion = 1,
    this.defaults = const FirewallDefaultPolicies(),
    this.zones = const <FirewallZone>[],
    this.zoneForwardings = const <FirewallZoneForwarding>[],
    this.addressGroups = const <FirewallAddressGroup>[],
    this.serviceGroups = const <FirewallServiceGroup>[],
    this.rules = const <FirewallRule>[],
    this.natRules = const <FirewallNatRule>[],
    this.managementGuard = const FirewallManagementGuard(),
  });

  final int schemaVersion;
  final FirewallDefaultPolicies defaults;
  final List<FirewallZone> zones;
  final List<FirewallZoneForwarding> zoneForwardings;
  final List<FirewallAddressGroup> addressGroups;
  final List<FirewallServiceGroup> serviceGroups;
  final List<FirewallRule> rules;
  final List<FirewallNatRule> natRules;
  final FirewallManagementGuard managementGuard;

  FirewallRule? ruleById(String id) {
    for (final r in rules) {
      if (r.id == id) return r;
    }
    return null;
  }

  factory CanonicalRuleset.fromJson(Map<String, dynamic> json) {
    final rawDefaults = json['defaults'];
    final rawGuard = json['managementGuard'];
    return CanonicalRuleset(
      schemaVersion: parseIntOrNull(json['schemaVersion']) ?? 1,
      defaults: rawDefaults is Map
          ? FirewallDefaultPolicies.fromJson(asJsonMap(rawDefaults))
          : const FirewallDefaultPolicies(),
      zones: asJsonList(json['zones'], FirewallZone.fromJson),
      zoneForwardings: asJsonList(
        json['zoneForwardings'],
        FirewallZoneForwarding.fromJson,
      ),
      addressGroups: asJsonList(
        json['addressGroups'],
        FirewallAddressGroup.fromJson,
      ),
      serviceGroups: asJsonList(
        json['serviceGroups'],
        FirewallServiceGroup.fromJson,
      ),
      rules: asJsonList(json['rules'], FirewallRule.fromJson),
      natRules: asJsonList(json['natRules'], FirewallNatRule.fromJson),
      managementGuard: rawGuard is Map
          ? FirewallManagementGuard.fromJson(asJsonMap(rawGuard))
          : const FirewallManagementGuard(),
    );
  }

  Map<String, dynamic> toJson() => <String, dynamic>{
    'schemaVersion': schemaVersion,
    'defaults': defaults.toJson(),
    'zones': zones.map((z) => z.toJson()).toList(growable: false),
    'zoneForwardings': zoneForwardings
        .map((f) => f.toJson())
        .toList(growable: false),
    'addressGroups': addressGroups
        .map((g) => g.toJson())
        .toList(growable: false),
    'serviceGroups': serviceGroups
        .map((g) => g.toJson())
        .toList(growable: false),
    'rules': rules.map((r) => r.toJson()).toList(growable: false),
    'natRules': natRules.map((n) => n.toJson()).toList(growable: false),
    'managementGuard': managementGuard.toJson(),
  };

  CanonicalRuleset copyWith({
    FirewallDefaultPolicies? defaults,
    List<FirewallZone>? zones,
    List<FirewallZoneForwarding>? zoneForwardings,
    List<FirewallAddressGroup>? addressGroups,
    List<FirewallServiceGroup>? serviceGroups,
    List<FirewallRule>? rules,
    List<FirewallNatRule>? natRules,
    FirewallManagementGuard? managementGuard,
  }) {
    return CanonicalRuleset(
      schemaVersion: schemaVersion,
      defaults: defaults ?? this.defaults,
      zones: zones ?? this.zones,
      zoneForwardings: zoneForwardings ?? this.zoneForwardings,
      addressGroups: addressGroups ?? this.addressGroups,
      serviceGroups: serviceGroups ?? this.serviceGroups,
      rules: rules ?? this.rules,
      natRules: natRules ?? this.natRules,
      managementGuard: managementGuard ?? this.managementGuard,
    );
  }
}

/// Modelo pronto (preset) do modo básico (`GET /api/firewall/presets`).
@immutable
class FirewallPreset {
  const FirewallPreset({
    required this.id,
    required this.title,
    required this.description,
    this.recommendedFor = const <String>[],
    this.rules = const <FirewallRule>[],
    this.defaultsOverride,
  });

  final String id;
  final String title;
  final String description;
  final List<String> recommendedFor;
  final List<FirewallRule> rules;
  final FirewallDefaultPolicies? defaultsOverride;

  factory FirewallPreset.fromJson(Map<String, dynamic> json) {
    final rawDefaults = json['defaultsOverride'];
    return FirewallPreset(
      id: (json['id'] ?? '').toString(),
      title: (json['title'] ?? '').toString(),
      description: (json['description'] ?? '').toString(),
      recommendedFor: asStringList(json['recommendedFor']),
      rules: asJsonList(json['rules'], FirewallRule.fromJson),
      defaultsOverride: rawDefaults is Map
          ? FirewallDefaultPolicies.fromJson(asJsonMap(rawDefaults))
          : null,
    );
  }
}
