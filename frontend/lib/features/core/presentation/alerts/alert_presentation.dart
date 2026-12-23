import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/core/utils/json_parsers.dart';
import 'package:netmonitor_app/features/core/models/alert_models.dart';
import 'package:netmonitor_app/features/core/providers/monitors_provider.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Como o alerta e a regra aparecem na tela: rótulos, tons e a condição em
/// português. Uma fonte só para a Central, o dashboard e as abas.

SemanticTone alertSeverityTone(String severity) =>
    switch (severity.toLowerCase()) {
      'critical' || 'error' => SemanticTone.error,
      'warning' => SemanticTone.warning,
      _ => SemanticTone.info,
    };

String alertSeverityLabel(String severity) => switch (severity.toLowerCase()) {
  'critical' || 'error' => 'Crítico',
  'warning' => 'Aviso',
  'info' => 'Informação',
  _ => severity,
};

/// Rótulo e tom do status efetivo do alerta.
(String, SemanticTone) alertStatusPresentation(String status) =>
    switch (status) {
      'acknowledged' => ('Reconhecido', SemanticTone.info),
      'silenced' => ('Silenciado', SemanticTone.caution),
      'recovering' => ('Recuperando', SemanticTone.info),
      'flapping' => ('Oscilando', SemanticTone.warning),
      'resolved' => ('Resolvido', SemanticTone.success),
      _ => ('Em alerta', SemanticTone.error),
    };

/// O que o operador precisa saber de um campo avaliável por regra.
@immutable
class AlertFieldInfo {
  const AlertFieldInfo(this.label, {this.unit, this.values, this.text = false});

  final String label;
  final String? unit;

  /// Valores aceitos, quando o campo é uma lista fechada (valor → rótulo).
  final Map<String, String>? values;

  /// Compara texto (igual, diferente, contém), não número.
  final bool text;

  bool get isNumeric => !text && values == null;
}

const Map<String, String> _interfaceStates = <String, String>{
  'up': 'ativa',
  'down': 'fora do ar',
};

/// Vocabulário de `alerts/fields.rs` oferecido no formulário.
const Map<String, AlertFieldInfo> alertFields = <String, AlertFieldInfo>{
  'status': AlertFieldInfo(
    'Status do monitor',
    values: <String, String>{
      'down': 'fora do ar',
      'warning': 'degradado',
      'up': 'no ar',
      'unknown': 'desconhecido',
    },
  ),
  'latencyMs': AlertFieldInfo('Latência', unit: 'ms'),
  'packetLoss': AlertFieldInfo('Perda de pacotes', unit: '%'),
  'statusCode': AlertFieldInfo('Código HTTP'),
  'durationMs': AlertFieldInfo('Tempo da resposta', unit: 'ms'),
  'connectTimeMs': AlertFieldInfo('Tempo de conexão', unit: 'ms'),
  'resolutionTimeMs': AlertFieldInfo('Tempo de resolução DNS', unit: 'ms'),
  'cpuUsagePercent': AlertFieldInfo('Uso de CPU', unit: '%'),
  'memoryUsedPercent': AlertFieldInfo('Uso de memória', unit: '%'),
  'storageUsedPercent': AlertFieldInfo('Uso de disco', unit: '%'),
  'loadAverage1m': AlertFieldInfo('Carga média (1 min)'),
  'inBps': AlertFieldInfo('Tráfego de entrada', unit: 'bps'),
  'outBps': AlertFieldInfo('Tráfego de saída', unit: 'bps'),
  'snmpUptime': AlertFieldInfo('Tempo ligado (SNMP)'),
  'ifOperStatus': AlertFieldInfo(
    'Estado da porta (monitor SNMP)',
    values: <String, String>{'2': 'fora do ar', '1': 'ativa'},
  ),
  'interfaceName': AlertFieldInfo('Nome da interface', text: true),
  'interfaceOperStatus': AlertFieldInfo(
    'Estado da interface',
    values: _interfaceStates,
  ),
  'interfaceStatusTransition': AlertFieldInfo(
    'Mudança de estado da interface',
    values: <String, String>{'up_to_down': 'caiu', 'down_to_up': 'voltou'},
  ),
  'interfaceSpeedBps': AlertFieldInfo('Velocidade da interface', unit: 'bps'),
  'interfaceSpeedTransition': AlertFieldInfo(
    'Mudança de velocidade da interface',
    values: <String, String>{'downgrade': 'caiu', 'upgrade': 'aumentou'},
  ),
  'interfaceSpeedDropPercent': AlertFieldInfo(
    'Queda de velocidade da interface',
    unit: '%',
  ),
  'vpnPeerName': AlertFieldInfo('Nome do túnel VPN', text: true),
  'vpnPeerStatus': AlertFieldInfo(
    'Estado do túnel VPN',
    values: <String, String>{
      'disconnected': 'desconectado',
      'unstable': 'instável',
      'connected': 'conectado',
    },
  ),
  'vpnStatusTransition': AlertFieldInfo(
    'Mudança do túnel VPN',
    values: <String, String>{
      'connected_to_disconnected': 'caiu',
      'connected_to_unstable': 'ficou instável',
      'reconnected': 'reconectou',
    },
  ),
  'vpnSecondsSinceActivity': AlertFieldInfo(
    'Tempo sem sinal do túnel VPN',
    unit: 's',
  ),
  'wifiClientName': AlertFieldInfo('Nome do cliente Wi-Fi', text: true),
  'wifiClientStatus': AlertFieldInfo(
    'Estado do cliente Wi-Fi',
    values: <String, String>{'offline': 'ausente', 'connected': 'conectado'},
  ),
  'wifiClientOfflineSeconds': AlertFieldInfo(
    'Tempo do cliente Wi-Fi ausente',
    unit: 's',
  ),
  'wifiClientSignalDbm': AlertFieldInfo('Sinal do cliente Wi-Fi', unit: 'dBm'),
  'logMatchCount': AlertFieldInfo('Ocorrências no log'),
  'latencyDeviationPercent': AlertFieldInfo(
    'Latência acima do habitual',
    unit: '%',
  ),
  'latencyZScore': AlertFieldInfo('Latência fora do padrão (desvios)'),
  'packetLossDeviationPercent': AlertFieldInfo(
    'Perda acima do habitual',
    unit: '%',
  ),
  'packetLossZScore': AlertFieldInfo('Perda fora do padrão (desvios)'),
  'uptimeDeviationPercent': AlertFieldInfo(
    'Disponibilidade abaixo do habitual',
    unit: '%',
  ),
  'syslogVolumeZScore': AlertFieldInfo('Volume de logs fora do padrão'),
  'trafficInZScore': AlertFieldInfo('Entrada fora do padrão (desvios)'),
  'trafficOutZScore': AlertFieldInfo('Saída fora do padrão (desvios)'),
  'imageVulnCritical': AlertFieldInfo('Vulnerabilidades críticas da imagem'),
  'imageVulnHigh': AlertFieldInfo('Vulnerabilidades altas da imagem'),
};

/// Campos que a central vê uma vez só, na hora da mudança
/// (`alerts/fields.rs::observed_once`): não há segunda leitura para confirmar
/// uma duração.
bool isTransitionField(String field) =>
    field.endsWith('Transition') ||
    field.startsWith('vpn') ||
    field == 'interfaceSpeedDropPercent';

const Map<String, String> alertOperators = <String, String>{
  'eq': 'igual a',
  'neq': 'diferente de',
  'gt': 'maior que',
  'gte': 'maior ou igual a',
  'lt': 'menor que',
  'lte': 'menor ou igual a',
  'contains': 'contém',
};

/// Os operadores que fazem sentido no campo. Campo desconhecido aceita todos.
List<String> alertOperatorsFor(String field) {
  final info = alertFields[field];
  if (info == null) return alertOperators.keys.toList(growable: false);
  if (info.values != null) return const <String>['eq', 'neq'];
  if (info.text) return const <String>['eq', 'neq', 'contains'];
  return const <String>['gt', 'gte', 'lt', 'lte', 'eq', 'neq'];
}

/// O valor digitado no tipo que o motor compara: `eq` é estrito, então o
/// texto "2" de um campo de estado não pode virar o número 2.
Object alertConditionValue(String field, String text, {Object? original}) {
  final raw = text.trim();
  if (original != null && original.toString() == raw) return original;
  final info = alertFields[field];
  if (info != null ? !info.isNumeric : original is String) return raw;
  final parsed = parseUserDecimal(raw);
  if (parsed == null) return raw;
  return parsed == parsed.truncateToDouble() ? parsed.toInt() : parsed;
}

/// "Latência maior que 200 ms", "Status do monitor: fora do ar".
String describeAlertCondition(AlertRuleCondition condition) {
  final info = alertFields[condition.field];
  final label = info?.label ?? condition.field;
  final named = info?.values?[condition.value.toString()];
  if (named != null) {
    return condition.operator == 'neq'
        ? '$label diferente de $named'
        : '$label: $named';
  }
  final value = condition.value is num
      ? formatDecimal(condition.value as num, maxDigits: 2)
      : condition.value.toString();
  final unit = info?.unit;
  final measured = unit == null
      ? value
      : (unit == '%' ? '$value%' : '$value $unit');
  final text =
      '$label ${alertOperators[condition.operator] ?? condition.operator} $measured';
  final window = condition.windowSeconds;
  return condition.pattern != null && window != null
      ? '$text em ${formatDurationSeconds(window)}'
      : text;
}

/// Regra de log sem a expressão: a central nunca a avalia.
bool isMuteLogRule(AlertRule rule) =>
    rule.type == 'log_pattern' && (rule.condition.pattern ?? '').trim().isEmpty;

/// Onde a regra vale, com o nome quando a referência já foi carregada.
String describeRuleScope(MonitorsState refs, AlertRule rule) => describeScope(
  refs,
  siteId: rule.siteId,
  deviceId: rule.deviceId,
  monitorId: rule.monitorId,
);

String describeScope(
  MonitorsState refs, {
  int? siteId,
  int? deviceId,
  int? monitorId,
}) {
  if (monitorId != null) {
    final name = refs.monitors
        .where((m) => m.id == monitorId)
        .firstOrNull
        ?.name;
    return 'Monitor ${name ?? '#$monitorId'}';
  }
  if (deviceId != null) {
    final name = refs.devices.where((d) => d.id == deviceId).firstOrNull?.name;
    return 'Dispositivo ${name ?? '#$deviceId'}';
  }
  if (siteId != null) {
    final name = refs.sites.where((s) => s.id == siteId).firstOrNull?.name;
    return 'Site ${name ?? '#$siteId'}';
  }
  return 'Global';
}
