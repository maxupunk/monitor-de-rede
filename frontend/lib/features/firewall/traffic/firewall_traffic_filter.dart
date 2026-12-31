import 'package:flutter/foundation.dart';
import 'package:netmonitor_app/features/firewall/models/firewall_models.dart';

/// Filtros ativos sobre a visualização ao vivo de tráfego (Mapa e Tabela).
@immutable
class FirewallTrafficFilter {
  const FirewallTrafficFilter({
    this.query = '',
    this.verdict = 'all',
    this.zone = 'all',
    this.proto = 'all',
  });

  final String query;

  /// `all | allow | nat | blocked`
  final String verdict;
  final String zone;
  final String proto;

  bool get hasSecondaryFilters => zone != 'all' || proto != 'all';

  int get secondaryFilterCount =>
      (zone != 'all' ? 1 : 0) + (proto != 'all' ? 1 : 0);

  bool get isDefault =>
      query.trim().isEmpty &&
      verdict == 'all' &&
      zone == 'all' &&
      proto == 'all';

  FirewallTrafficFilter copyWith({
    String? query,
    String? verdict,
    String? zone,
    String? proto,
  }) {
    return FirewallTrafficFilter(
      query: query ?? this.query,
      verdict: verdict ?? this.verdict,
      zone: zone ?? this.zone,
      proto: proto ?? this.proto,
    );
  }

  static const FirewallTrafficFilter empty = FirewallTrafficFilter();
}

/// Ordenação disponível no modo Tabela.
enum FirewallTrafficSort {
  rateDesc('rate_desc', 'Maior vazão'),
  ppsDesc('pps_desc', 'Mais pacotes/s'),
  blockedFirst('blocked_first', 'Bloqueados primeiro'),
  connsDesc('conns_desc', 'Mais conexões');

  const FirewallTrafficSort(this.id, this.label);

  final String id;
  final String label;

  static FirewallTrafficSort fromId(String value) {
    for (final s in values) {
      if (s.id == value) return s;
    }
    return FirewallTrafficSort.rateDesc;
  }
}

/// Indica se o fluxo é de saída para a WAN/Internet (origem interna → destino externo).
///
/// Fluxos cuja origem já é externa (`internet` ou zona `wan`, como drops de entrada
/// na borda onde `srcZone == wan` e `dstZone == wan`) são sempre `ingress`.
bool isTrafficFlowEgress(FirewallTrafficFlow flow) {
  final srcIsExternal =
      flow.srcNodeId == 'internet' ||
      flow.srcNodeId.startsWith('internet:') ||
      flow.srcZone?.toLowerCase() == 'wan';
  if (srcIsExternal) return false;
  return flow.dstZone?.toLowerCase() == 'wan' || flow.dstNodeId == 'internet';
}

/// Retorna o IP remoto apropriado para bloqueio rápido:
/// em saída (`egress`) bloqueia o destino externo (`dstIp`);
/// em entrada (`ingress`) bloqueia a origem (`srcIp`).
String quickBlockTargetIpForFlow(FirewallTrafficFlow flow) =>
    isTrafficFlowEgress(flow) ? flow.dstIp : flow.srcIp;

/// Resolve o nome amigável de uma regra pelo `ruleId` usando o ruleset em cache.
String? resolveFirewallRuleName(String? ruleId, CanonicalRuleset? ruleset) {
  if (ruleId == null || ruleId.isEmpty || ruleset == null) return null;
  for (final rule in ruleset.rules) {
    if (rule.id == ruleId) return rule.name;
  }
  for (final nat in ruleset.natRules) {
    if (nat.id == ruleId) return nat.name;
  }
  return null;
}

/// Extrai zonas distintas presentes nos nós e fluxos para o sheet de filtros.
List<String> extractTrafficZones(FirewallTrafficSnapshot snapshot) {
  final zones = <String>{};
  for (final node in snapshot.nodes) {
    final z = node.zoneId?.trim();
    if (z != null && z.isNotEmpty) zones.add(z);
  }
  for (final flow in snapshot.flows) {
    final sz = flow.srcZone?.trim();
    final dz = flow.dstZone?.trim();
    if (sz != null && sz.isNotEmpty) zones.add(sz);
    if (dz != null && dz.isNotEmpty) zones.add(dz);
  }
  final list = zones.toList()..sort();
  return List<String>.unmodifiable(list);
}

/// Filtra a lista de fluxos de forma pura e determinística.
List<FirewallTrafficFlow> filterTrafficFlows(
  List<FirewallTrafficFlow> flows,
  FirewallTrafficFilter filter, {
  CanonicalRuleset? ruleset,
}) {
  final q = filter.query.trim().toLowerCase();
  final out = <FirewallTrafficFlow>[];
  for (final flow in flows) {
    if (!_matchesVerdict(flow, filter.verdict)) continue;
    if (filter.zone != 'all') {
      final sz = flow.srcZone?.toLowerCase();
      final dz = flow.dstZone?.toLowerCase();
      final targetZone = filter.zone.toLowerCase();
      if (sz != targetZone && dz != targetZone) continue;
    }
    if (filter.proto != 'all' &&
        flow.proto.toLowerCase() != filter.proto.toLowerCase()) {
      continue;
    }
    if (q.isNotEmpty && !_matchesQuery(flow, q, ruleset)) {
      continue;
    }
    out.add(flow);
  }
  return List<FirewallTrafficFlow>.unmodifiable(out);
}

bool _matchesVerdict(FirewallTrafficFlow flow, String verdict) {
  return switch (verdict) {
    'allow' => flow.verdict == 'allow',
    'nat' => flow.isNat,
    'blocked' => flow.isBlocked,
    _ => true,
  };
}

bool _matchesQuery(
  FirewallTrafficFlow flow,
  String q,
  CanonicalRuleset? ruleset,
) {
  if (flow.srcIp.toLowerCase().contains(q)) return true;
  if (flow.dstIp.toLowerCase().contains(q)) return true;
  if (flow.dstPort != null && flow.dstPort.toString().contains(q)) return true;
  if (flow.proto.toLowerCase().contains(q)) return true;
  if (flow.country != null && flow.country!.toLowerCase().contains(q)) {
    return true;
  }
  if (flow.asn != null && 'as${flow.asn}'.contains(q)) return true;
  if (flow.asnOrg != null && flow.asnOrg!.toLowerCase().contains(q)) {
    return true;
  }
  if (flow.natTarget != null && flow.natTarget!.toLowerCase().contains(q)) {
    return true;
  }
  if (flow.srcZone != null && flow.srcZone!.toLowerCase().contains(q)) {
    return true;
  }
  if (flow.dstZone != null && flow.dstZone!.toLowerCase().contains(q)) {
    return true;
  }
  if (flow.ruleId != null && flow.ruleId!.toLowerCase().contains(q)) {
    return true;
  }
  final ruleName = resolveFirewallRuleName(flow.ruleId, ruleset);
  if (ruleName != null && ruleName.toLowerCase().contains(q)) return true;
  return false;
}

/// Ordena os fluxos para o modo Tabela sem mutar a lista recebida.
List<FirewallTrafficFlow> sortTrafficFlows(
  List<FirewallTrafficFlow> flows,
  FirewallTrafficSort sort,
) {
  final list = List<FirewallTrafficFlow>.of(flows);
  list.sort((a, b) {
    return switch (sort) {
      FirewallTrafficSort.rateDesc => _compareRates(b, a),
      FirewallTrafficSort.ppsDesc => b.pps.compareTo(a.pps),
      FirewallTrafficSort.blockedFirst => () {
        if (a.isBlocked != b.isBlocked) return a.isBlocked ? -1 : 1;
        if (a.isBlocked) {
          final byHits = b.blockedHits.compareTo(a.blockedHits);
          if (byHits != 0) return byHits;
        }
        return _compareRates(b, a);
      }(),
      FirewallTrafficSort.connsDesc => b.conns.compareTo(a.conns),
    };
  });
  return List<FirewallTrafficFlow>.unmodifiable(list);
}

int _compareRates(FirewallTrafficFlow a, FirewallTrafficFlow b) {
  final byBps = a.bps.compareTo(b.bps);
  if (byBps != 0) return byBps;
  final byPps = a.pps.compareTo(b.pps);
  if (byPps != 0) return byPps;
  return a.blockedHits.compareTo(b.blockedHits);
}
