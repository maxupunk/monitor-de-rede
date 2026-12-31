import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/utils/json_parsers.dart';
import 'package:netmonitor_app/features/core/models/agent_permission_models.dart';
import 'package:netmonitor_app/features/firewall/models/firewall_models.dart';
import 'package:netmonitor_app/features/firewall/providers/firewall_providers.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Abre o assistente para cadastrar um novo alvo (Debian, OpenWrt ou MikroTik).
Future<FirewallTargetSummary?> showFirewallAddTargetSheet(
  BuildContext context, {
  FirewallTargetKind? initialKind,
}) {
  return showAdaptiveFormSheet<FirewallTargetSummary>(
    context: context,
    title: 'Adicionar alvo ao Firewall',
    subtitle:
        'Escolha o tipo de servidor ou roteador gerenciado pelo modelo canônico.',
    maxWidth: 620,
    builder: (_) => _FirewallAddTargetBody(initialKind: initialKind),
  );
}

class _FirewallAddTargetBody extends ConsumerStatefulWidget {
  const _FirewallAddTargetBody({this.initialKind});

  final FirewallTargetKind? initialKind;

  @override
  ConsumerState<_FirewallAddTargetBody> createState() =>
      _FirewallAddTargetBodyState();
}

class _FirewallAddTargetBodyState
    extends ConsumerState<_FirewallAddTargetBody> {
  late FirewallTargetKind _kind;
  FirewallCoexistenceMode _coexistence =
      FirewallCoexistenceMode.coexistIsolatedTable;
  final TextEditingController _nameCtrl = TextEditingController();
  final TextEditingController _refIdCtrl = TextEditingController();
  bool _saving = false;
  String? _error;

  @override
  void initState() {
    super.initState();
    _kind = widget.initialKind ?? FirewallTargetKind.linuxAgent;
  }

  @override
  void dispose() {
    _nameCtrl.dispose();
    _refIdCtrl.dispose();
    super.dispose();
  }

  FirewallDriverKind get _driverForKind {
    return switch (_kind) {
      FirewallTargetKind.linuxAgent => FirewallDriverKind.debianNftables,
      FirewallTargetKind.openwrtDevice => FirewallDriverKind.openwrtFw4,
      FirewallTargetKind.mikrotikDevice => FirewallDriverKind.mikrotikRouterOs,
    };
  }

  Future<void> _submit() async {
    final name = _nameCtrl.text.trim();
    final refId = parseIntOrNull(_refIdCtrl.text);
    if (name.isEmpty) {
      setState(() => _error = 'Informe um nome amigável para o alvo.');
      return;
    }
    if (refId == null || refId <= 0) {
      setState(
        () => _error = _kind == FirewallTargetKind.linuxAgent
            ? 'Informe o ID da sonda/agente Linux.'
            : 'Informe o ID do equipamento cadastrado em Dispositivos.',
      );
      return;
    }
    setState(() {
      _saving = true;
      _error = null;
    });
    final created = await ref
        .read(firewallTargetsProvider.notifier)
        .createTarget(
          name: name,
          targetKind: _kind,
          driverKind: _driverForKind,
          probeId: _kind == FirewallTargetKind.linuxAgent ? refId : null,
          deviceId: _kind != FirewallTargetKind.linuxAgent ? refId : null,
          coexistenceMode: _kind == FirewallTargetKind.linuxAgent
              ? _coexistence
              : null,
        );
    if (!mounted) return;
    if (created != null) {
      Navigator.of(context).pop(created);
    } else {
      setState(() {
        _saving = false;
        _error =
            ref.read(firewallTargetsProvider).error ??
            'Não foi possível cadastrar o alvo.';
      });
    }
  }

  @override
  Widget build(BuildContext context) {
    final allowExample = buildAgentAllowLine(
      defaultAgentPermissions,
      'firewall',
    );
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      mainAxisSize: MainAxisSize.min,
      children: <Widget>[
        if (_error != null) ...<Widget>[
          NestedPanel(tone: SemanticTone.error, child: Text(_error!)),
          const SizedBox(height: 12),
        ],
        ChoiceCard(
          title: 'Servidor Debian / Linux (nftables)',
          subtitle:
              'Via netmonitor-agent (tabela isolada inet netmonitor_fw, preserva Docker e WireGuard).',
          icon: Icons.dns_outlined,
          selected: _kind == FirewallTargetKind.linuxAgent,
          onTap: () => setState(() => _kind = FirewallTargetKind.linuxAgent),
        ),
        const SizedBox(height: 8),
        ChoiceCard(
          title: 'Roteador OpenWrt (fw4 / UCI)',
          subtitle:
              'Via chave SSH dedicada Dropbear (ADR 016, OpenWrt 22.03+ com fw4).',
          icon: Icons.router_outlined,
          selected: _kind == FirewallTargetKind.openwrtDevice,
          onTap: () => setState(() => _kind = FirewallTargetKind.openwrtDevice),
        ),
        const SizedBox(height: 8),
        ChoiceCard(
          title: 'Roteador MikroTik (RouterOS)',
          subtitle:
              'Via chave SSH ed25519 dedicada (RouterOS 7.12+ — ADR 016) preservando regras manuais do Winbox.',
          icon: Icons.router_outlined,
          selected: _kind == FirewallTargetKind.mikrotikDevice,
          onTap: () =>
              setState(() => _kind = FirewallTargetKind.mikrotikDevice),
        ),
        const SizedBox(height: 14),
        ResponsiveFieldRow(
          children: <Widget>[
            TextField(
              controller: _nameCtrl,
              decoration: const InputDecoration(
                labelText: 'Nome do alvo',
                hintText: 'Ex.: Borda Matriz ou app-prod-01',
              ),
            ),
            TextField(
              controller: _refIdCtrl,
              keyboardType: TextInputType.number,
              decoration: InputDecoration(
                labelText: _kind == FirewallTargetKind.linuxAgent
                    ? 'ID do Agente (probeId)'
                    : 'ID do Equipamento (deviceId)',
                hintText: 'Ex.: 12',
              ),
            ),
          ],
        ),
        const SizedBox(height: 12),
        if (_kind == FirewallTargetKind.linuxAgent) ...<Widget>[
          AppDropdownFormField<FirewallCoexistenceMode>(
            key: ValueKey<FirewallCoexistenceMode>(_coexistence),
            initialValue: _coexistence,
            decoration: const InputDecoration(
              labelText: 'Modo de coexistência (ufw / firewalld / Docker)',
            ),
            items: FirewallCoexistenceMode.values
                .map(
                  (m) => DropdownMenuItem<FirewallCoexistenceMode>(
                    value: m,
                    child: Text(m.label),
                  ),
                )
                .toList(growable: false),
            onChanged: (next) {
              if (next != null) setState(() => _coexistence = next);
            },
          ),
          const SizedBox(height: 10),
          NestedPanel(
            tone: SemanticTone.info,
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: <Widget>[
                Text(
                  'Pré-requisito no host Linux (AGENTS.md §7):',
                  style: context.textTheme.labelLarge?.copyWith(
                    fontWeight: FontWeight.w700,
                    color: context.semanticColors.onInfoContainer,
                  ),
                ),
                const SizedBox(height: 4),
                Text(
                  'Use o agente nativo systemd com AmbientCapabilities=CAP_NET_ADMIN '
                  '(não container bridge isolado) e habilite firewall ou firewall_read:',
                  style: context.textTheme.bodySmall?.copyWith(
                    color: context.semanticColors.onInfoContainer,
                  ),
                ),
                const SizedBox(height: 6),
                AgentAllowLine(line: allowExample),
              ],
            ),
          ),
        ] else
          NestedPanel(
            tone: SemanticTone.info,
            child: Text(
              _kind == FirewallTargetKind.openwrtDevice
                  ? 'Certifique-se de que o roteador OpenWrt já possui acesso SSH dedicado configurado na ficha do Dispositivo (ADR 016).'
                  : 'RouterOS ≥ 7.12 usa a chave SSH ed25519 dedicada (ADR 016). RouterOS 6.x opera sob demanda via credencial de sessão.',
              style: context.textTheme.bodySmall?.copyWith(
                color: context.semanticColors.onInfoContainer,
              ),
            ),
          ),
        const SizedBox(height: 16),
        Wrap(
          alignment: WrapAlignment.end,
          spacing: 8,
          children: <Widget>[
            TextButton(
              onPressed: _saving ? null : () => Navigator.of(context).pop(),
              child: const Text('Cancelar'),
            ),
            FilledButton.icon(
              onPressed: _saving ? null : _submit,
              icon: _saving
                  ? const SizedBox(
                      width: 16,
                      height: 16,
                      child: CircularProgressIndicator(strokeWidth: 2),
                    )
                  : const Icon(Icons.add_moderator_outlined, size: 18),
              label: const Text('Cadastrar alvo'),
            ),
          ],
        ),
      ],
    );
  }
}
