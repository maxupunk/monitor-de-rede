import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/features/network/models/device_models.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';

enum _DeviceActionGroup { diagnostic, snmp, management }

/// Barra de ações unificada de [DeviceDetailPage] (desktop e compacto).
///
/// Consome [AdaptiveActionsBar.responsive] como única fonte de verdade (DRY)
/// para hierarquia visual, acesso direto em 1 toque para **Editar** no modo
/// compacto (quando `canWrite` está ativo) e menu "Mais ações" com divisores
/// por grupo e alto contraste nos temas claro e escuro (AGENTS.md §12).
class DeviceDetailActionsBar extends StatelessWidget {
  const DeviceDetailActionsBar({
    super.key,
    required this.device,
    required this.canWrite,
    required this.canWriteNetwork,
    required this.networkEnabled,
    required this.pollingSnmp,
    required this.isCompact,
    required this.onQuickPing,
    required this.onTraceroute,
    required this.onPlaybook,
    required this.onPortScan,
    required this.onLinkTest,
    required this.onSnmpPoll,
    required this.onSnmpScan,
    required this.onEdit,
    required this.onDelete,
  });

  final DeviceModel device;
  final bool canWrite;

  /// SNMP e varredura de portas são da área Rede, com papel próprio.
  final bool canWriteNetwork;
  final bool networkEnabled;
  final bool pollingSnmp;
  final bool isCompact;

  final VoidCallback onQuickPing;
  final VoidCallback onTraceroute;
  final VoidCallback onPlaybook;
  final VoidCallback onPortScan;
  final VoidCallback onLinkTest;
  final VoidCallback onSnmpPoll;
  final VoidCallback onSnmpScan;
  final VoidCallback onEdit;
  final VoidCallback onDelete;

  List<ActionBarItem> _buildRegularActions() {
    return <ActionBarItem>[
      if (canWrite && !device.isSystem && device.hasIp)
        ActionBarItem(
          id: 'ping',
          label: 'Ping rápido',
          tooltip: 'Executar ping rápido em ${device.ipAddress}',
          icon: Icons.network_ping,
          group: _DeviceActionGroup.diagnostic,
          onPressed: onQuickPing,
        ),
      if (canWrite && device.hasIp)
        ActionBarItem(
          id: 'traceroute',
          label: 'Traceroute',
          tooltip: 'Executar traceroute para ${device.ipAddress}',
          icon: Icons.alt_route,
          group: _DeviceActionGroup.diagnostic,
          onPressed: onTraceroute,
        ),
      if (canWrite)
        ActionBarItem(
          id: 'playbook',
          label: 'Playbook',
          tooltip: 'Executar playbook guiado de diagnóstico',
          icon: Icons.playlist_play,
          group: _DeviceActionGroup.diagnostic,
          onPressed: onPlaybook,
        ),
      if (canWriteNetwork && device.hasIp)
        ActionBarItem(
          id: 'portscan',
          label: 'Port Scan',
          tooltip: 'Varrer portas TCP/UDP abertas em ${device.ipAddress}',
          icon: Icons.radar,
          group: _DeviceActionGroup.diagnostic,
          onPressed: onPortScan,
        ),
      if (networkEnabled)
        ActionBarItem(
          id: 'link_test',
          label: 'Testar enlace',
          tooltip: 'Iniciar teste de velocidade e latência deste equipamento',
          icon: Icons.speed,
          group: _DeviceActionGroup.diagnostic,
          onPressed: onLinkTest,
        ),
      if (canWriteNetwork && device.snmpEnabled) ...<ActionBarItem>[
        ActionBarItem(
          id: 'snmp_poll',
          label: 'Poll SNMP',
          tooltip: pollingSnmp
              ? 'Coleta SNMP em andamento'
              : 'Solicitar coleta SNMP imediata',
          icon: Icons.sync,
          group: _DeviceActionGroup.snmp,
          onPressed: pollingSnmp ? null : onSnmpPoll,
          loading: pollingSnmp,
        ),
        ActionBarItem(
          id: 'snmp_scan',
          label: 'Escanear SNMP',
          tooltip: 'Descobrir interfaces e sensores via SNMP',
          icon: Icons.manage_search,
          group: _DeviceActionGroup.snmp,
          onPressed: onSnmpScan,
        ),
      ],
      if (canWrite)
        ActionBarItem(
          id: 'edit',
          label: 'Editar',
          tooltip: 'Editar cadastro do equipamento',
          icon: Icons.edit_outlined,
          group: _DeviceActionGroup.management,
          emphasis: ActionButtonEmphasis.outlined,
          pinInCompact: true,
          buttonKey: const ValueKey<String>('device-detail-edit-action'),
          onPressed: onEdit,
        ),
    ];
  }

  @override
  Widget build(BuildContext context) {
    final canDelete = canWrite && !device.isSystem;

    return AdaptiveActionsBar.responsive(
      actions: _buildRegularActions(),
      trailingAction: canDelete
          ? ActionBarItem(
              id: 'delete',
              label: 'Excluir',
              tooltip: 'Excluir dispositivo permanentemente',
              icon: Icons.delete_outline,
              destructive: true,
              emphasis: ActionButtonEmphasis.outlined,
              onPressed: onDelete,
            )
          : null,
      isCompact: isCompact,
      desktopKey: const ValueKey<String>('device-detail-actions-desktop'),
      compactKey: const ValueKey<String>('device-detail-actions-compact'),
      overflowMenuKey: const ValueKey<String>('device-detail-more-actions'),
    );
  }
}
