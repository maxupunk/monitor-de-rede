import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:go_router/go_router.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/auth/auth_state.dart';
import 'package:netmonitor_app/features/firewall/models/firewall_models.dart';
import 'package:netmonitor_app/features/firewall/providers/firewall_providers.dart';
import 'package:netmonitor_app/features/firewall/utils/firewall_presentation.dart';
import 'package:netmonitor_app/features/firewall/widgets/firewall_quick_block_popover.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Zonas, Forwardings, Grupos de Endereços/Serviços e Bloqueios Rápidos (`/firewall/objects`).
class FirewallObjectsPage extends ConsumerStatefulWidget {
  const FirewallObjectsPage({super.key});

  @override
  ConsumerState<FirewallObjectsPage> createState() =>
      _FirewallObjectsPageState();
}

class _FirewallObjectsPageState extends ConsumerState<FirewallObjectsPage> {
  int _tabIndex = 0;
  int? _loadedTargetId;

  void _ensureLoaded(FirewallTargetSummary target) {
    if (_loadedTargetId == target.id) return;
    _loadedTargetId = target.id;
    Future<void>.microtask(() async {
      if (!mounted) return;
      await Future.wait<void>(<Future<void>>[
        ref.read(firewallRulesetProvider.notifier).fetchRevisions(target.id),
        ref.read(firewallThreatsProvider.notifier).fetchQuickBlocks(target.id),
      ]);
    });
  }

  Future<void> _addQuickBlock(FirewallTargetSummary target) async {
    final res = await showFirewallQuickBlockSheet(
      context: context,
      targetId: target.id,
      targetName: target.name,
      initialCidr: '',
    );
    if (!mounted || res == null || !res.ok) return;
    ScaffoldMessenger.of(context).showSnackBar(
      SnackBar(content: Text('Bloqueio aplicado em ${target.name}.')),
    );
  }

  Future<void> _revokeBlock(
    FirewallTargetSummary target,
    FirewallQuickBlock block,
  ) async {
    final ok = await showConfirmActionDialog(
      context: context,
      title: 'Desbloquear ${block.cidr}?',
      message:
          'O endereço será removido imediatamente do conjunto dinâmico em ${target.name}.',
      confirmLabel: 'Desbloquear',
      tone: SemanticTone.warning,
    );
    if (!mounted || !ok) return;
    final removed = await ref
        .read(firewallThreatsProvider.notifier)
        .revokeQuickBlock(target.id, block.id);
    if (!mounted) return;
    ScaffoldMessenger.of(context).showSnackBar(
      SnackBar(
        content: Text(
          removed
              ? '${block.cidr} desbloqueado.'
              : ref.read(firewallThreatsProvider).error ??
                    'Erro ao desbloquear.',
        ),
      ),
    );
  }

  Future<void> _addAddressGroup(FirewallTargetSummary target) async {
    final group = await showAdaptiveFormSheet<FirewallAddressGroup>(
      context: context,
      title: 'Novo grupo de endereços',
      subtitle:
          'IPs, CIDRs, MACs ou códigos ISO-2 de país separados por vírgula.',
      builder: (_) => const _AddAddressGroupBody(),
    );
    if (!mounted || group == null) return;
    final cur = ref
        .read(firewallRulesetProvider)
        .forTarget(target.id)
        .effective;
    ref
        .read(firewallRulesetProvider.notifier)
        .updateDraft(
          target.id,
          cur.copyWith(
            addressGroups: <FirewallAddressGroup>[...cur.addressGroups, group],
          ),
        );
  }

  Future<void> _addServiceGroup(FirewallTargetSummary target) async {
    final group = await showAdaptiveFormSheet<FirewallServiceGroup>(
      context: context,
      title: 'Novo grupo de serviços',
      builder: (_) => const _AddServiceGroupBody(),
    );
    if (!mounted || group == null) return;
    final cur = ref
        .read(firewallRulesetProvider)
        .forTarget(target.id)
        .effective;
    ref
        .read(firewallRulesetProvider.notifier)
        .updateDraft(
          target.id,
          cur.copyWith(
            serviceGroups: <FirewallServiceGroup>[...cur.serviceGroups, group],
          ),
        );
  }

  @override
  Widget build(BuildContext context) {
    final target = ref.watch(firewallTargetsProvider).resolveSingleTarget();
    if (target == null) {
      return EmptyStateView(
        icon: Icons.category_outlined,
        title: 'Nenhum alvo selecionado',
        action: FilledButton(
          onPressed: () => context.go('/firewall'),
          child: const Text('Ir para Visão geral'),
        ),
      );
    }
    _ensureLoaded(target);

    final isAdmin = ref.watch(authProvider).isAdmin;
    final rulesetState = ref
        .watch(firewallRulesetProvider)
        .forTarget(target.id);
    final canonical = rulesetState.effective;
    final threatsState = ref.watch(firewallThreatsProvider);
    final blocks = threatsState.quickBlocksFor(target.id);
    final activeBlocks = blocks
        .where((b) => b.isActive)
        .toList(growable: false);

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        AppTabBar(
          selectedIndex: _tabIndex,
          onSelected: (i) => setState(() => _tabIndex = i),
          tabs: <AppTabItem>[
            AppTabItem(
              label: 'Zonas e Forwardings',
              icon: Icons.workspaces_outlined,
              count: canonical.zones.length,
            ),
            AppTabItem(
              label: 'Grupos de Endereços',
              icon: Icons.dns_outlined,
              count: canonical.addressGroups.length,
            ),
            AppTabItem(
              label: 'Grupos de Serviços',
              icon: Icons.settings_ethernet,
              count: canonical.serviceGroups.length,
            ),
            AppTabItem(
              label: 'Bloqueios Rápidos',
              icon: Icons.block,
              count: activeBlocks.length,
              countTone: activeBlocks.isNotEmpty
                  ? SemanticTone.error
                  : SemanticTone.secondary,
            ),
          ],
        ),
        const SizedBox(height: 12),
        if (_tabIndex < 3 &&
            rulesetState.error != null &&
            rulesetState.error!.isNotEmpty) ...<Widget>[
          InlineErrorPanel(
            message: rulesetState.error!,
            onRetry: () => ref
                .read(firewallRulesetProvider.notifier)
                .fetchRevisions(target.id),
          ),
          const SizedBox(height: 12),
        ],
        if (_tabIndex < 3 &&
            rulesetState.loading &&
            canonical.zones.isEmpty &&
            canonical.addressGroups.isEmpty &&
            canonical.serviceGroups.isEmpty)
          const LoadingStateView(message: 'Carregando zonas e objetos...')
        else if (_tabIndex == 0)
          _buildZonesTab(context, target, canonical)
        else if (_tabIndex == 1)
          _buildAddressGroupsTab(context, target, canonical, isAdmin)
        else if (_tabIndex == 2)
          _buildServiceGroupsTab(context, target, canonical, isAdmin)
        else
          _buildQuickBlocksTab(context, target, blocks, threatsState, isAdmin),
      ],
    );
  }

  Widget _buildZonesTab(
    BuildContext context,
    FirewallTargetSummary target,
    CanonicalRuleset canonical,
  ) {
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        if (canonical.zones.isEmpty)
          const EmptyStateView(
            icon: Icons.workspaces_outlined,
            title: 'Nenhuma zona declarada',
            description:
                'Importe o estado do equipamento ou edite o rascunho para definir zonas (WAN, LAN, DMZ, VPN).',
          )
        else
          ResponsiveGrid(
            xs: 1,
            md: 2,
            lg: 3,
            children: canonical.zones
                .map(
                  (z) => SectionCard(
                    title: z.name,
                    subtitle: 'Papel: ${z.role.toUpperCase()}',
                    icon: Icons.workspaces_outlined,
                    trailing: Wrap(
                      spacing: 4,
                      children: <Widget>[
                        if (z.masquerade)
                          const SemanticChip(
                            label: 'Masquerade',
                            tone: SemanticTone.info,
                            compact: true,
                          ),
                        if (z.mssClamping)
                          const SemanticChip(
                            label: 'MSS Clamp',
                            tone: SemanticTone.secondary,
                            compact: true,
                          ),
                      ],
                    ),
                    child: Column(
                      crossAxisAlignment: CrossAxisAlignment.stretch,
                      children: <Widget>[
                        KeyValueRow(
                          label: 'Políticas',
                          value:
                              'IN ${policyLabel(z.input)} · FWD ${policyLabel(z.forward)} · OUT ${policyLabel(z.output)}',
                        ),
                        KeyValueRow(
                          label:
                              target.driverKind ==
                                  FirewallDriverKind.mikrotikRouterOs
                              ? 'Interfaces (/interface/list)'
                              : 'Interfaces',
                          value: z.interfaces.isEmpty
                              ? '—'
                              : z.interfaces.join(', '),
                          monospace: z.interfaces.isNotEmpty,
                        ),
                        if (target.capabilities.supportsLogicalNetworks)
                          KeyValueRow(
                            label: 'Redes lógicas UCI',
                            value: z.logicalNetworks.isEmpty
                                ? '—'
                                : z.logicalNetworks.join(', '),
                            monospace: z.logicalNetworks.isNotEmpty,
                          ),
                      ],
                    ),
                  ),
                )
                .toList(growable: false),
          ),
        if (canonical.zoneForwardings.isNotEmpty) ...<Widget>[
          const SizedBox(height: 14),
          SectionCard(
            title: 'Encaminhamentos entre zonas',
            icon: Icons.compare_arrows,
            child: Wrap(
              spacing: 8,
              runSpacing: 8,
              children: canonical.zoneForwardings
                  .map(
                    (f) => SemanticChip(
                      label:
                          '${f.srcZone.toUpperCase()} → ${f.destZone.toUpperCase()}',
                      tone: f.enabled
                          ? SemanticTone.success
                          : SemanticTone.secondary,
                    ),
                  )
                  .toList(growable: false),
            ),
          ),
        ],
      ],
    );
  }

  Widget _buildAddressGroupsTab(
    BuildContext context,
    FirewallTargetSummary target,
    CanonicalRuleset canonical,
    bool isAdmin,
  ) {
    return SectionCard(
      title: 'Grupos de endereços',
      subtitle:
          'Grupos mistos IPv4+IPv6 são divididos automaticamente em <slug>_v4 e <slug>_v6.',
      icon: Icons.dns_outlined,
      trailing: isAdmin
          ? FilledButton.tonalIcon(
              onPressed: () => _addAddressGroup(target),
              icon: const Icon(Icons.add, size: 18),
              label: const Text('Novo grupo'),
            )
          : null,
      child: canonical.addressGroups.isEmpty
          ? const EmptyStateView(
              icon: Icons.dns_outlined,
              title: 'Nenhum grupo de endereços cadastrado',
            )
          : Column(
              children: <Widget>[
                for (final g in canonical.addressGroups) ...<Widget>[
                  NestedPanel(
                    child: Column(
                      crossAxisAlignment: CrossAxisAlignment.start,
                      children: <Widget>[
                        Wrap(
                          spacing: 8,
                          runSpacing: 4,
                          crossAxisAlignment: WrapCrossAlignment.center,
                          children: <Widget>[
                            Text(
                              g.name,
                              style: context.textTheme.titleSmall?.copyWith(
                                fontWeight: FontWeight.w700,
                              ),
                            ),
                            SemanticChip(
                              label: '${g.entries.length} item(ns)',
                              tone: SemanticTone.primary,
                              compact: true,
                            ),
                            if (g.hasMixedFamilies)
                              const SemanticChip(
                                label: 'Split automático v4/v6',
                                tone: SemanticTone.info,
                                compact: true,
                              ),
                          ],
                        ),
                        const SizedBox(height: 4),
                        Text(
                          g.entries.map((e) => e.value).join(', '),
                          style: context.textTheme.bodySmall?.copyWith(
                            fontFamily: 'monospace',
                          ),
                        ),
                      ],
                    ),
                  ),
                  const SizedBox(height: 8),
                ],
              ],
            ),
    );
  }

  Widget _buildServiceGroupsTab(
    BuildContext context,
    FirewallTargetSummary target,
    CanonicalRuleset canonical,
    bool isAdmin,
  ) {
    return SectionCard(
      title: 'Grupos de serviços',
      icon: Icons.settings_ethernet,
      trailing: isAdmin
          ? FilledButton.tonalIcon(
              onPressed: () => _addServiceGroup(target),
              icon: const Icon(Icons.add, size: 18),
              label: const Text('Novo serviço'),
            )
          : null,
      child: canonical.serviceGroups.isEmpty
          ? const EmptyStateView(
              icon: Icons.settings_ethernet,
              title: 'Nenhum grupo de serviços cadastrado',
            )
          : Column(
              children: <Widget>[
                for (final g in canonical.serviceGroups) ...<Widget>[
                  NestedPanel(
                    child: KeyValueRow(
                      label: g.name,
                      value: '${g.proto.toUpperCase()} · ${g.ports.join(', ')}',
                      monospace: true,
                    ),
                  ),
                  const SizedBox(height: 8),
                ],
              ],
            ),
    );
  }

  Widget _buildQuickBlocksTab(
    BuildContext context,
    FirewallTargetSummary target,
    List<FirewallQuickBlock> blocks,
    FirewallThreatsState threatsState,
    bool isAdmin,
  ) {
    final canMutate = isAdmin && target.canApply && target.isOnline;
    final error = threatsState.error;

    return SectionCard(
      title: 'Bloqueios rápidos (O(1))',
      subtitle:
          'Aplicados diretamente em nm_quick_block_* / nm_qb_* / nm-quick-block sem recompilar regras.',
      icon: Icons.block,
      iconTone: SemanticTone.error,
      trailing: canMutate
          ? FilledButton.icon(
              onPressed: () => _addQuickBlock(target),
              style: FilledButton.styleFrom(
                backgroundColor: context.semanticColors.error,
                foregroundColor: context.semanticColors.onError,
              ),
              icon: const Icon(Icons.add, size: 18),
              label: const Text('Bloquear IP'),
            )
          : null,
      child: error != null && error.isNotEmpty && blocks.isEmpty
          ? InlineErrorPanel(
              message: error,
              onRetry: () => ref
                  .read(firewallThreatsProvider.notifier)
                  .fetchQuickBlocks(target.id),
            )
          : threatsState.loading && blocks.isEmpty
          ? const LoadingStateView(message: 'Carregando bloqueios rápidos...')
          : blocks.isEmpty
          ? const EmptyStateView(
              icon: Icons.verified_user_outlined,
              tone: SemanticTone.success,
              title: 'Nenhum bloqueio rápido ativo neste alvo',
            )
          : Column(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: <Widget>[
                if (error != null && error.isNotEmpty) ...<Widget>[
                  InlineErrorPanel(
                    message: error,
                    onRetry: () => ref
                        .read(firewallThreatsProvider.notifier)
                        .fetchQuickBlocks(target.id),
                  ),
                  const SizedBox(height: 10),
                ],
                for (final b in blocks) ...<Widget>[
                  NestedPanel(
                    tone: b.isActive ? SemanticTone.error : null,
                    child: Wrap(
                      spacing: 12,
                      runSpacing: 8,
                      crossAxisAlignment: WrapCrossAlignment.center,
                      alignment: WrapAlignment.spaceBetween,
                      children: <Widget>[
                        Column(
                          crossAxisAlignment: CrossAxisAlignment.start,
                          children: <Widget>[
                            Wrap(
                              spacing: 6,
                              runSpacing: 4,
                              crossAxisAlignment: WrapCrossAlignment.center,
                              children: <Widget>[
                                Text(
                                  b.cidr,
                                  style: context.textTheme.titleSmall?.copyWith(
                                    fontFamily: 'monospace',
                                    fontWeight: FontWeight.w800,
                                  ),
                                ),
                                SemanticChip(
                                  label: directionLabel(b.direction),
                                  tone: SemanticTone.secondary,
                                  compact: true,
                                ),
                                SemanticChip(
                                  label: b.status,
                                  tone: b.isActive
                                      ? SemanticTone.error
                                      : SemanticTone.secondary,
                                  compact: true,
                                ),
                                if (b.country != null)
                                  SemanticChip(
                                    label: b.asn != null
                                        ? '${b.country} · AS${b.asn}'
                                        : b.country!,
                                    tone: SemanticTone.info,
                                    compact: true,
                                  ),
                              ],
                            ),
                            const SizedBox(height: 4),
                            Text(
                              '${formatExpiryCountdown(b.expiresAt)}'
                              '${b.reason.isNotEmpty ? ' · ${b.reason}' : ''}',
                              style: context.textTheme.bodySmall,
                            ),
                          ],
                        ),
                        if (isAdmin && b.isActive)
                          Tooltip(
                            message: !target.isOnline
                                ? 'Alvo offline — aguarde reconexão para desbloquear'
                                : !target.canApply
                                ? 'Agente sem permissão de escrita (firewall)'
                                : 'Remover bloqueio imediatamente',
                            child: OutlinedButton.icon(
                              onPressed: canMutate
                                  ? () => _revokeBlock(target, b)
                                  : null,
                              icon: const Icon(
                                Icons.lock_open_outlined,
                                size: 16,
                              ),
                              label: const Text('Desbloquear'),
                            ),
                          ),
                      ],
                    ),
                  ),
                  const SizedBox(height: 8),
                ],
              ],
            ),
    );
  }
}

class _AddAddressGroupBody extends StatefulWidget {
  const _AddAddressGroupBody();

  @override
  State<_AddAddressGroupBody> createState() => _AddAddressGroupBodyState();
}

class _AddAddressGroupBodyState extends State<_AddAddressGroupBody> {
  final TextEditingController _nameCtrl = TextEditingController();
  final TextEditingController _entriesCtrl = TextEditingController();

  @override
  void dispose() {
    _nameCtrl.dispose();
    _entriesCtrl.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      mainAxisSize: MainAxisSize.min,
      children: <Widget>[
        TextField(
          controller: _nameCtrl,
          decoration: const InputDecoration(
            labelText: 'Nome do grupo',
            hintText: 'Ex.: Escritórios autorizados',
          ),
        ),
        const SizedBox(height: 10),
        TextField(
          controller: _entriesCtrl,
          maxLines: 3,
          decoration: const InputDecoration(
            labelText: 'Entradas (vírgula ou quebra de linha)',
            hintText: '203.0.113.10, 10.8.0.0/24, 2001:db8::/32',
          ),
        ),
        const SizedBox(height: 14),
        Wrap(
          alignment: WrapAlignment.end,
          spacing: 8,
          children: <Widget>[
            TextButton(
              onPressed: () => Navigator.of(context).pop(),
              child: const Text('Cancelar'),
            ),
            FilledButton(
              onPressed: () {
                final name = _nameCtrl.text.trim();
                if (name.isEmpty) return;
                final entries = parseFirewallAddressEntries(_entriesCtrl.text);
                Navigator.of(context).pop(
                  FirewallAddressGroup(
                    id: 'grp-${DateTime.now().microsecondsSinceEpoch}',
                    name: name,
                    entries: entries,
                  ),
                );
              },
              child: const Text('Adicionar ao rascunho'),
            ),
          ],
        ),
      ],
    );
  }
}

class _AddServiceGroupBody extends StatefulWidget {
  const _AddServiceGroupBody();

  @override
  State<_AddServiceGroupBody> createState() => _AddServiceGroupBodyState();
}

class _AddServiceGroupBodyState extends State<_AddServiceGroupBody> {
  final TextEditingController _nameCtrl = TextEditingController();
  final TextEditingController _portsCtrl = TextEditingController();
  String _proto = 'tcp';

  @override
  void dispose() {
    _nameCtrl.dispose();
    _portsCtrl.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final ports = splitPortSpecList(_portsCtrl.text);
    final invalidPorts = findInvalidPortSpecs(ports);
    final portError = invalidPorts.isNotEmpty
        ? 'Porta inválida: ${invalidPorts.join(', ')}. Use 1–65535 ou faixa.'
        : null;
    final canAdd =
        _nameCtrl.text.trim().isNotEmpty &&
        ports.isNotEmpty &&
        invalidPorts.isEmpty;
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      mainAxisSize: MainAxisSize.min,
      children: <Widget>[
        TextField(
          controller: _nameCtrl,
          onChanged: (_) => setState(() {}),
          decoration: const InputDecoration(
            labelText: 'Nome do grupo',
            hintText: 'Ex.: Web',
          ),
        ),
        const SizedBox(height: 10),
        ResponsiveFieldRow(
          children: <Widget>[
            AppDropdownFormField<String>(
              key: ValueKey<String>(_proto),
              initialValue: _proto,
              decoration: const InputDecoration(labelText: 'Protocolo'),
              items: const <DropdownMenuItem<String>>[
                DropdownMenuItem(value: 'tcp', child: Text('TCP')),
                DropdownMenuItem(value: 'udp', child: Text('UDP')),
                DropdownMenuItem(value: 'tcp_udp', child: Text('TCP + UDP')),
              ],
              onChanged: (v) {
                if (v != null) setState(() => _proto = v);
              },
            ),
            TextField(
              controller: _portsCtrl,
              onChanged: (_) => setState(() {}),
              decoration: InputDecoration(
                labelText: 'Portas (vírgula)',
                hintText: '80, 443',
                errorText: portError,
              ),
            ),
          ],
        ),
        const SizedBox(height: 14),
        Wrap(
          alignment: WrapAlignment.end,
          spacing: 8,
          children: <Widget>[
            TextButton(
              onPressed: () => Navigator.of(context).pop(),
              child: const Text('Cancelar'),
            ),
            FilledButton(
              onPressed: canAdd
                  ? () {
                      Navigator.of(context).pop(
                        FirewallServiceGroup(
                          id: 'svc-${DateTime.now().microsecondsSinceEpoch}',
                          name: _nameCtrl.text.trim(),
                          proto: _proto,
                          ports: ports,
                        ),
                      );
                    }
                  : null,
              child: const Text('Adicionar ao rascunho'),
            ),
          ],
        ),
      ],
    );
  }
}
