import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/utils/json_parsers.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

export 'package:netmonitor_app/core/models/pagination.dart';

@immutable
class HistoricalEventRecord {
  const HistoricalEventRecord({
    required this.id,
    required this.type,
    required this.timestamp,
    required this.data,
    this.severity,
    this.title,
    this.message,
  });

  final int id;
  final String type;
  final String timestamp;
  final Map<String, dynamic> data;
  final String? severity;
  final String? title;
  final String? message;

  /// O histórico é o de alertas: a linha é o alerta inteiro, sem `type`. O
  /// tipo sai da situação dele, para a tela não chamar tudo de "evento".
  factory HistoricalEventRecord.fromJson(Map<String, dynamic> json) {
    return HistoricalEventRecord(
      id: parseIntOrNull(json['id']) ?? 0,
      type: switch (json['status']?.toString()) {
        'resolved' => 'alert:resolved',
        'acknowledged' => 'alert:acknowledged',
        'silenced' => 'alert:silenced',
        _ => 'alert:triggered',
      },
      timestamp: (json['createdAt'] ?? '').toString(),
      data: json,
      severity: json['severity'] as String?,
      title: json['title'] as String?,
      message: json['message'] as String?,
    );
  }
}

/// Tipos sem apresentação própria: o nome do que aconteceu.
const Map<String, String> _typeLabels = <String, String>{
  'alert:updated': 'Alerta atualizado',
  'alert:ai_summary': 'Resumo do alerta pela IA',
  'alert:decider_triage': 'Triagem do alerta pela IA',
  'alert_rule:created': 'Regra de alerta criada',
  'alert_rule:updated': 'Regra de alerta alterada',
  'alert_rule:deleted': 'Regra de alerta excluída',
  'interface:status_change': 'Interface mudou de estado',
  'interface:speed_downgrade': 'Interface ficou mais lenta',
  'interface:speed_change': 'Interface mudou de velocidade',
  'interface:traffic': 'Tráfego de interface',
  'device:updated': 'Dispositivo alterado',
  'discovery:started': 'Varredura iniciada',
  'discovery:completed': 'Varredura concluída',
  'discovery:cancelled': 'Varredura cancelada',
  'discovery:failed': 'Varredura falhou',
  'discovery:conflicts_detected': 'Conflito de endereço encontrado',
  'topology:updated': 'Topologia atualizada',
  'topology:layout_updated': 'Mapa da topologia reorganizado',
  'link_test:updated': 'Teste de link',
  'link_test:health': 'Saúde do link',
  'wifi:roamed': 'Cliente trocou de ponto de acesso',
  'wifi:watched': 'Cliente Wi-Fi acompanhado',
  'probe:status': 'Estado de sonda',
  'probe:deleted': 'Sonda excluída',
  'vpn:peer_status_change': 'Conexão VPN mudou de estado',
  'vpn:peers_updated': 'Clientes VPN atualizados',
  'deploys:updated': 'Deploy alterado',
  'deploys:run': 'Execução de deploy',
  'deploys:build': 'Compilação de imagem',
  'docker:operation': 'Operação no Docker',
  'docker:project-prune': 'Limpeza de resíduo de projeto',
  'docker:transfer': 'Migração entre servidores',
  'docker:updates': 'Atualizações de imagem',
  'registry:changed': 'Registry alterado',
  'plugin:run_finished': 'Ação de plugin concluída',
  'plugin:run_started': 'Ação de plugin iniciada',
  'plugin:apps_changed': 'Aplicativos de plugin alterados',
  'plugin:approval_required': 'Plugin aguarda aprovação',
  'plugin:approval_resolved': 'Aprovação de plugin respondida',
  'ai:approval_pending': 'IA aguarda aprovação',
  'ai:approval_resolved': 'Aprovação da IA respondida',
  'storages:updated': 'Destinos de backup alterados',
  'user:menu_updated': 'Menu do usuário alterado',
  'user:access_updated': 'Acesso de usuário alterado',
  'dashboard:layout_updated': 'Layout do Dashboard alterado',
  'stream:resync': 'Tela atualizada depois de uma falha na conexão',
};

const Map<String, String> _statusLabels = <String, String>{
  'up': 'Online',
  'online': 'Online',
  'down': 'Fora do ar',
  'offline': 'Offline',
  'warning': 'Atenção',
  'unknown': 'Sem leitura',
  'busy': 'Ocupada',
  'revoked': 'Revogada',
};

SemanticTone _healthTone(String status) => switch (status) {
  'up' || 'online' => SemanticTone.success,
  'down' || 'offline' || 'revoked' => SemanticTone.error,
  'warning' => SemanticTone.warning,
  _ => SemanticTone.info,
};

bool _isBadNews(String type) =>
    type.endsWith(':failed') ||
    type == 'interface:speed_downgrade' ||
    type == 'discovery:conflicts_detected';

@immutable
class EventPresentation {
  const EventPresentation({
    required this.label,
    required this.category,
    required this.icon,
    required this.tone,
    required this.summary,
  });

  final String label;
  final String category;
  final IconData icon;
  final SemanticTone tone;
  final String summary;

  static EventPresentation describe(String type, Map<String, dynamic> data) {
    final prefix = type.contains(':') ? type.split(':').first : type;
    final status = data['status']?.toString().toLowerCase() ?? '';
    final severity = data['severity']?.toString().toLowerCase() ?? '';

    final (
      String label,
      String category,
      IconData icon,
      SemanticTone tone,
    ) = switch (type) {
      'alert:triggered' => (
        'Alerta disparado',
        'Alertas',
        Icons.notifications_active_outlined,
        severity == 'critical' ? SemanticTone.error : SemanticTone.warning,
      ),
      'alert:resolved' => (
        'Alerta resolvido',
        'Alertas',
        Icons.check_circle_outline,
        SemanticTone.success,
      ),
      'alert:acknowledged' => (
        'Alerta reconhecido',
        'Alertas',
        Icons.done_all,
        SemanticTone.info,
      ),
      'alert:silenced' => (
        'Alerta silenciado',
        'Alertas',
        Icons.notifications_off_outlined,
        SemanticTone.info,
      ),
      'monitor:result' || 'monitor:checked' => (
        'Verificação de monitor',
        'Monitores',
        Icons.monitor_heart_outlined,
        _healthTone(status),
      ),
      'device:status' => (
        'Estado de dispositivo',
        'Dispositivos',
        Icons.devices_outlined,
        _healthTone(status),
      ),
      'backup:failed' => (
        'Falha de backup',
        'Backup',
        Icons.backup_outlined,
        SemanticTone.error,
      ),
      'maintenance_windows:updated' => (
        'Janela de manutenção',
        'Operação',
        Icons.build_circle_outlined,
        SemanticTone.info,
      ),
      'scheduled_task:updated' => (
        'Tarefa agendada',
        'Operação',
        Icons.event_repeat_outlined,
        status == 'failed' ? SemanticTone.error : SemanticTone.info,
      ),
      'areas:updated' => (
        'Áreas do sistema',
        'Sistema',
        Icons.apps,
        SemanticTone.primary,
      ),
      _ => (
        _typeLabels[type] ?? 'Atualização do sistema',
        switch (prefix) {
          'alert' || 'alert_rule' => 'Alertas',
          'monitor' || 'metric' => 'Monitores',
          'device' || 'interface' => 'Dispositivos',
          'discovery' ||
          'topology' ||
          'link_test' ||
          'wifi' ||
          'probe' => 'Rede',
          'docker' || 'deploys' || 'registry' => 'Servidores',
          'backup' || 'storages' => 'Backup',
          'vpn' => 'VPN',
          'plugin' => 'Plugins',
          'ai' || 'decider' => 'IA',
          _ => 'Sistema',
        },
        Icons.bolt_outlined,
        prefix == 'probe'
            ? _healthTone(status)
            : _isBadNews(type)
            ? SemanticTone.warning
            : SemanticTone.primary,
      ),
    };

    String? text(Object? value) {
      final trimmed = value?.toString().trim() ?? '';
      return trimmed.isEmpty ? null : trimmed;
    }

    final name = text(
      data['monitorName'] ?? data['name'] ?? data['deviceName'],
    );
    // Só o nome não diz o que mudou: o estado vai junto.
    final state = _statusLabels[status];
    final summary =
        text(data['message']) ??
        text(data['title']) ??
        (name == null
            ? (state ?? label)
            : (state == null ? name : '$name: $state'));

    return EventPresentation(
      label: label,
      category: category,
      icon: icon,
      tone: tone,
      summary: summary,
    );
  }

  /// Onde ver o que o evento descreve, com o texto do botão.
  static List<({String label, String route})> links(
    String type,
    Map<String, dynamic> data,
  ) {
    final prefix = type.split(':').first;
    final monitorId = parseIntOrNull(data['monitorId']);
    final deviceId = parseIntOrNull(
      data['deviceId'] ?? (prefix == 'device' ? data['id'] : null),
    );
    final page = switch (prefix) {
      'alert' => (label: 'Abrir alertas', route: '/alerts'),
      'alert_rule' => (label: 'Abrir regras', route: '/alerts?tab=rules'),
      'backup' || 'storages' => (label: 'Abrir backup', route: '/backup'),
      'discovery' => (label: 'Abrir descoberta', route: '/discovery'),
      'topology' => (label: 'Abrir topologia', route: '/topology'),
      'link_test' => (label: 'Abrir testes de link', route: '/link-tests'),
      'wifi' => (label: 'Abrir Wi-Fi', route: '/wifi'),
      'probe' => (label: 'Abrir sondas', route: '/probes'),
      'vpn' => (label: 'Abrir VPN', route: '/vpn'),
      'deploys' => (label: 'Abrir deploys', route: '/deploys'),
      'registry' => (label: 'Abrir registry', route: '/registry'),
      'docker' => (label: 'Abrir Docker', route: '/docker'),
      'maintenance_windows' => (
        label: 'Abrir manutenção',
        route: '/maintenance-windows',
      ),
      'scheduled_task' => (label: 'Abrir tarefas', route: '/scheduled-tasks'),
      _ => null,
    };
    return <({String label, String route})>[
      ?page,
      if (monitorId != null)
        (label: 'Abrir monitor', route: '/monitors/$monitorId'),
      if (deviceId != null)
        (label: 'Abrir dispositivo', route: '/devices/$deviceId'),
    ];
  }
}
