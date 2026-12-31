import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/features/core/models/agent_permission_models.dart';
import 'package:netmonitor_app/features/firewall/models/firewall_models.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Banner contextual de estado do alvo: drift, sem permissão `AGENT_ALLOW`,
/// agente somente leitura (`firewall_read`), container bridge isolado
/// (`agent_isolated_netns`), falta de `CAP_NET_ADMIN` ou OpenWrt `fw3` legado.
class FirewallTargetAlertsBanner extends StatefulWidget {
  const FirewallTargetAlertsBanner({
    super.key,
    required this.target,
    required this.canAdmin,
    required this.busy,
    this.onInspect,
    this.onImport,
    this.onReapply,
    this.onProbe,
    this.onOpenDeviceAccess,
  });

  final FirewallTargetSummary target;
  final bool canAdmin;
  final bool busy;
  final VoidCallback? onInspect;
  final VoidCallback? onImport;
  final VoidCallback? onReapply;
  final VoidCallback? onProbe;
  final VoidCallback? onOpenDeviceAccess;

  @override
  State<FirewallTargetAlertsBanner> createState() =>
      _FirewallTargetAlertsBannerState();
}

class _FirewallTargetAlertsBannerState
    extends State<FirewallTargetAlertsBanner> {
  String _desiredAgentPerm = 'firewall';

  @override
  Widget build(BuildContext context) {
    final target = widget.target;
    final warningCode = target.unmanagedWarning?.code;
    final items = <Widget>[];

    if (!target.managementGuardEnabled) {
      items.add(
        NestedPanel(
          tone: SemanticTone.error,
          child: Row(
            children: <Widget>[
              Icon(
                Icons.gpp_bad_outlined,
                color: context.semanticColors.onErrorContainer,
              ),
              const SizedBox(width: 10),
              Expanded(
                child: Text(
                  'Proteção Anti-Lockout desativada neste alvo. Reative em '
                  'Regras → Modo Avançado → Políticas e Proteção.',
                  style: context.textTheme.bodySmall?.copyWith(
                    fontWeight: FontWeight.w700,
                    color: context.semanticColors.onErrorContainer,
                  ),
                ),
              ),
            ],
          ),
        ),
      );
    }

    if (warningCode == 'agent_isolated_netns' ||
        warningCode == 'agent_missing_cap_net_admin') {
      final isIsolated = warningCode == 'agent_isolated_netns';
      items.add(
        NestedPanel(
          tone: SemanticTone.error,
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: <Widget>[
              Row(
                children: <Widget>[
                  Icon(
                    Icons.layers_clear_outlined,
                    color: context.semanticColors.onErrorContainer,
                  ),
                  const SizedBox(width: 8),
                  Expanded(
                    child: Text(
                      isIsolated
                          ? 'Agente em container bridge isolado (agent_isolated_netns)'
                          : 'Agente sem CAP_NET_ADMIN (agent_missing_cap_net_admin)',
                      style: context.textTheme.titleSmall?.copyWith(
                        fontWeight: FontWeight.w800,
                        color: context.semanticColors.onErrorContainer,
                      ),
                    ),
                  ),
                ],
              ),
              const SizedBox(height: 6),
              Text(
                isIsolated
                    ? 'Alterar firewall dentro de um container bridge (como o '
                          'agente local padrão do docker-compose.yml) não protege '
                          'o host. Use o binário nativo systemd com '
                          'AmbientCapabilities=CAP_NET_ADMIN (recomendado) ou '
                          'container opt-in com network_mode: host + CAP_NET_ADMIN.'
                    : 'O agente precisa da capacidade Linux CAP_NET_ADMIN para '
                          'ler/aplicar nftables sem rodar como root pleno.',
                style: context.textTheme.bodySmall?.copyWith(
                  color: context.semanticColors.onErrorContainer,
                ),
              ),
              const SizedBox(height: 8),
              const CodeViewer(
                title: 'Unit systemd recomendada',
                code:
                    '[Service]\nAmbientCapabilities=CAP_NET_ADMIN\nCapabilityBoundingSet=CAP_NET_ADMIN',
                maxHeight: 110,
              ),
              if (widget.canAdmin && widget.onProbe != null) ...<Widget>[
                const SizedBox(height: 8),
                Align(
                  alignment: Alignment.centerRight,
                  child: OutlinedButton.icon(
                    onPressed: widget.busy ? null : widget.onProbe,
                    icon: const Icon(Icons.refresh, size: 16),
                    label: const Text('Verificar novamente'),
                  ),
                ),
              ],
            ],
          ),
        ),
      );
    } else if (warningCode == 'openwrt_legacy_fw3') {
      items.add(
        NestedPanel(
          tone: SemanticTone.error,
          child: Text(
            'OpenWrt fw3 legado detectado. Apenas OpenWrt 22.03+ (fw4/nftables) '
            'é suportado para edição de regras; alertas via syslog continuam disponíveis.',
            style: context.textTheme.bodySmall?.copyWith(
              color: context.semanticColors.onErrorContainer,
            ),
          ),
        ),
      );
    } else if (target.hasNoAgentPermission) {
      final line = buildAgentAllowLine(
        target.currentAgentPolicy,
        _desiredAgentPerm,
        local: target.isLocalAgent,
      );
      items.add(
        NestedPanel(
          tone: SemanticTone.warning,
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: <Widget>[
              Text(
                'Permissão de firewall desabilitada neste agente',
                style: context.textTheme.titleSmall?.copyWith(
                  fontWeight: FontWeight.w800,
                  color: context.semanticColors.onWarningContainer,
                ),
              ),
              const SizedBox(height: 4),
              Text(
                'A política local AGENT_ALLOW no servidor é soberana. Escolha '
                'somente leitura (firewall_read) ou gestão completa (firewall):',
                style: context.textTheme.bodySmall?.copyWith(
                  color: context.semanticColors.onWarningContainer,
                ),
              ),
              const SizedBox(height: 8),
              SegmentedButton<String>(
                showSelectedIcon: false,
                selected: <String>{_desiredAgentPerm},
                onSelectionChanged: (sel) =>
                    setState(() => _desiredAgentPerm = sel.first),
                segments: const <ButtonSegment<String>>[
                  ButtonSegment<String>(
                    value: 'firewall_read',
                    label: Text('Somente leitura (firewall_read)'),
                  ),
                  ButtonSegment<String>(
                    value: 'firewall',
                    label: Text('Gestão completa (firewall)'),
                  ),
                ],
              ),
              const SizedBox(height: 8),
              AgentAllowLine(line: line),
              if (widget.canAdmin && widget.onProbe != null) ...<Widget>[
                const SizedBox(height: 6),
                Align(
                  alignment: Alignment.centerRight,
                  child: OutlinedButton.icon(
                    onPressed: widget.busy ? null : widget.onProbe,
                    icon: const Icon(Icons.refresh, size: 16),
                    label: const Text('Verificar novamente'),
                  ),
                ),
              ],
            ],
          ),
        ),
      );
    } else if (target.isReadOnlyAgent) {
      final line = buildAgentAllowLine(
        target.currentAgentPolicy,
        'firewall',
        local: target.isLocalAgent,
      );
      items.add(
        NestedPanel(
          tone: SemanticTone.info,
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: <Widget>[
              Text(
                'Agente em modo somente leitura (firewall_read)',
                style: context.textTheme.titleSmall?.copyWith(
                  fontWeight: FontWeight.w800,
                  color: context.semanticColors.onInfoContainer,
                ),
              ),
              const SizedBox(height: 4),
              Text(
                'Tráfego ao vivo, detecção de drift e dry-run estão ativos. '
                'Para aplicar regras ou bloqueios 1-clique, habilite firewall:',
                style: context.textTheme.bodySmall?.copyWith(
                  color: context.semanticColors.onInfoContainer,
                ),
              ),
              const SizedBox(height: 6),
              AgentAllowLine(line: line),
            ],
          ),
        ),
      );
    } else if (target.targetKind != FirewallTargetKind.linuxAgent &&
        target.agentPermission == FirewallAgentPermission.none) {
      items.add(
        NestedPanel(
          tone: SemanticTone.warning,
          child: Wrap(
            spacing: 12,
            runSpacing: 8,
            crossAxisAlignment: WrapCrossAlignment.center,
            alignment: WrapAlignment.spaceBetween,
            children: <Widget>[
              Text(
                'Falta acesso SSH dedicado (ADR 016) configurado neste equipamento.',
                style: context.textTheme.bodySmall?.copyWith(
                  fontWeight: FontWeight.w700,
                  color: context.semanticColors.onWarningContainer,
                ),
              ),
              if (widget.onOpenDeviceAccess != null)
                OutlinedButton.icon(
                  onPressed: widget.onOpenDeviceAccess,
                  icon: const Icon(Icons.vpn_key_outlined, size: 16),
                  label: const Text('Configurar acesso no dispositivo'),
                ),
            ],
          ),
        ),
      );
    }

    if (target.status == FirewallTargetStatus.drift) {
      items.add(
        NestedPanel(
          tone: SemanticTone.warning,
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: <Widget>[
              Text(
                'Alterações externas detectadas (drift)',
                style: context.textTheme.titleSmall?.copyWith(
                  fontWeight: FontWeight.w800,
                  color: context.semanticColors.onWarningContainer,
                ),
              ),
              const SizedBox(height: 4),
              Text(
                'As regras em execução no equipamento diferem da última revisão '
                'confirmada no NetMonitor.',
                style: context.textTheme.bodySmall?.copyWith(
                  color: context.semanticColors.onWarningContainer,
                ),
              ),
              const SizedBox(height: 10),
              Wrap(
                spacing: 8,
                runSpacing: 8,
                children: <Widget>[
                  if (widget.canAdmin && widget.onInspect != null)
                    OutlinedButton.icon(
                      onPressed: widget.busy ? null : widget.onInspect,
                      icon: const Icon(Icons.difference_outlined, size: 16),
                      label: const Text('Inspecionar agora'),
                    ),
                  if (widget.canAdmin && widget.onImport != null)
                    FilledButton.tonalIcon(
                      onPressed: widget.busy ? null : widget.onImport,
                      icon: const Icon(Icons.download_outlined, size: 16),
                      label: const Text('Importar do equipamento'),
                    ),
                  if (widget.canAdmin &&
                      target.canApply &&
                      widget.onReapply != null)
                    FilledButton.icon(
                      onPressed: widget.busy ? null : widget.onReapply,
                      icon: const Icon(Icons.publish_outlined, size: 16),
                      label: const Text('Reaplicar do NetMonitor'),
                    ),
                ],
              ),
            ],
          ),
        ),
      );
    }

    if (items.isEmpty) return const SizedBox.shrink();
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        for (var i = 0; i < items.length; i++) ...<Widget>[
          if (i > 0) const SizedBox(height: 10),
          items[i],
        ],
      ],
    );
  }
}
