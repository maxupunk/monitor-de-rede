import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/features/firewall/models/firewall_models.dart';
import 'package:netmonitor_app/features/firewall/providers/firewall_providers.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

const List<(int?, String)> kQuickBlockTtlOptions = <(int?, String)>[
  (3600, '1 hora'),
  (86400, '24 horas'),
  (604800, '7 dias'),
  (null, 'Permanente'),
];

/// Abre o fluxo de bloqueio rápido 1-clique com seleção de TTL, suporte a
/// `allowFleetApply` e exibição clara da trava anti-lockout (HTTP 422).
Future<QuickBlockActionResult?> showFirewallQuickBlockSheet({
  required BuildContext context,
  required int targetId,
  required String targetName,
  required String initialCidr,
  String initialDirection = 'ingress',
  int? defaultTtlSecs = 86400,
  String initialReason = '',
  int? sourceAlertId,
  bool allowFleetApply = false,
}) {
  return showAdaptiveFormSheet<QuickBlockActionResult>(
    context: context,
    title: 'Bloqueio rápido · $initialCidr',
    subtitle: 'Alvo: $targetName · aplicado em O(1) sem recompilar o ruleset',
    maxWidth: 540,
    builder: (_) => _QuickBlockSheetBody(
      targetId: targetId,
      initialCidr: initialCidr,
      initialDirection: initialDirection,
      defaultTtlSecs: defaultTtlSecs,
      initialReason: initialReason,
      sourceAlertId: sourceAlertId,
      allowFleetApply: allowFleetApply,
    ),
  );
}

class _QuickBlockSheetBody extends ConsumerStatefulWidget {
  const _QuickBlockSheetBody({
    required this.targetId,
    required this.initialCidr,
    required this.initialDirection,
    required this.defaultTtlSecs,
    required this.initialReason,
    this.sourceAlertId,
    required this.allowFleetApply,
  });

  final int targetId;
  final String initialCidr;
  final String initialDirection;
  final int? defaultTtlSecs;
  final String initialReason;
  final int? sourceAlertId;
  final bool allowFleetApply;

  @override
  ConsumerState<_QuickBlockSheetBody> createState() =>
      _QuickBlockSheetBodyState();
}

class _QuickBlockSheetBodyState extends ConsumerState<_QuickBlockSheetBody> {
  late final TextEditingController _cidrCtrl;
  late final TextEditingController _reasonCtrl;
  late String _direction;
  int? _selectedTtlSecs;
  bool _applyToFleet = false;
  bool _busy = false;
  String? _error;
  bool _antiLockoutError = false;

  @override
  void initState() {
    super.initState();
    _cidrCtrl = TextEditingController(text: widget.initialCidr);
    _reasonCtrl = TextEditingController(text: widget.initialReason);
    _direction = widget.initialDirection;
    _selectedTtlSecs = widget.defaultTtlSecs;
    if (widget.allowFleetApply) {
      Future<void>.microtask(() {
        if (!mounted) return;
        final st = ref.read(firewallTargetsProvider);
        if (!st.loaded && !st.loading) {
          ref.read(firewallTargetsProvider.notifier).fetchTargets();
        }
      });
    }
  }

  @override
  void dispose() {
    _cidrCtrl.dispose();
    _reasonCtrl.dispose();
    super.dispose();
  }

  Future<void> _submit(List<FirewallTargetSummary> eligibleTargets) async {
    final cidr = _cidrCtrl.text.trim();
    if (cidr.isEmpty) {
      setState(() => _error = 'Informe um IP ou faixa CIDR válido.');
      return;
    }
    setState(() {
      _busy = true;
      _error = null;
      _antiLockoutError = false;
    });
    final fleetIds = _applyToFleet
        ? eligibleTargets.map((t) => t.id).toList(growable: false)
        : null;
    final res = await ref
        .read(firewallThreatsProvider.notifier)
        .createQuickBlock(
          targetId: widget.targetId,
          cidr: cidr,
          direction: _direction,
          ttlSecs: _selectedTtlSecs,
          reason: _reasonCtrl.text.trim(),
          sourceAlertId: widget.sourceAlertId,
          fleetTargetIds: fleetIds,
        );
    if (!mounted) return;
    if (res.ok) {
      Navigator.of(context).pop(res);
    } else {
      setState(() {
        _busy = false;
        _antiLockoutError = res.isAntiLockoutRejected;
        _error = res.errorMessage ?? 'Não foi possível aplicar o bloqueio.';
      });
    }
  }

  @override
  Widget build(BuildContext context) {
    final targets = ref.watch(firewallTargetsProvider).targets;
    final eligible = targets
        .where((t) => t.isOnline && t.canApply)
        .toList(growable: false);
    final skippedCount = targets.length - eligible.length;

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      mainAxisSize: MainAxisSize.min,
      children: <Widget>[
        if (_error != null) ...<Widget>[
          NestedPanel(
            tone: SemanticTone.error,
            child: Row(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: <Widget>[
                Icon(
                  _antiLockoutError
                      ? Icons.gpp_good_outlined
                      : Icons.error_outline,
                  size: 18,
                  color: context.semanticColors.onErrorContainer,
                ),
                const SizedBox(width: 8),
                Expanded(
                  child: Column(
                    crossAxisAlignment: CrossAxisAlignment.start,
                    children: <Widget>[
                      if (_antiLockoutError)
                        Text(
                          'Bloqueio recusado pela trava anti-lockout (HTTP 422)',
                          style: context.textTheme.labelLarge?.copyWith(
                            fontWeight: FontWeight.w800,
                            color: context.semanticColors.onErrorContainer,
                          ),
                        ),
                      Text(
                        _error!,
                        style: context.textTheme.bodySmall?.copyWith(
                          color: context.semanticColors.onErrorContainer,
                        ),
                      ),
                    ],
                  ),
                ),
              ],
            ),
          ),
          const SizedBox(height: 12),
        ],
        TextField(
          controller: _cidrCtrl,
          decoration: const InputDecoration(
            labelText: 'IP ou faixa CIDR',
            hintText: 'Ex.: 185.220.101.4 ou 185.220.101.0/24',
          ),
        ),
        const SizedBox(height: 12),
        Text(
          'Direção do bloqueio',
          style: context.textTheme.labelMedium?.copyWith(
            fontWeight: FontWeight.w700,
            color: context.colorScheme.onSurfaceVariant,
          ),
        ),
        const SizedBox(height: 6),
        SegmentedButton<String>(
          showSelectedIcon: false,
          selected: <String>{_direction},
          onSelectionChanged: (sel) => setState(() => _direction = sel.first),
          segments: const <ButtonSegment<String>>[
            ButtonSegment<String>(
              value: 'ingress',
              label: Text('Entrada (Ingress)'),
              icon: Icon(Icons.login, size: 16),
            ),
            ButtonSegment<String>(
              value: 'egress',
              label: Text('Saída (Egress)'),
              icon: Icon(Icons.logout, size: 16),
            ),
          ],
        ),
        const SizedBox(height: 12),
        Text(
          'Duração do bloqueio',
          style: context.textTheme.labelMedium?.copyWith(
            fontWeight: FontWeight.w700,
            color: context.colorScheme.onSurfaceVariant,
          ),
        ),
        const SizedBox(height: 6),
        Wrap(
          spacing: 8,
          runSpacing: 8,
          children: <Widget>[
            for (final (secs, label) in kQuickBlockTtlOptions)
              ChoiceChip(
                label: Text(label),
                selected: _selectedTtlSecs == secs,
                onSelected: (_) => setState(() => _selectedTtlSecs = secs),
              ),
          ],
        ),
        const SizedBox(height: 12),
        TextField(
          controller: _reasonCtrl,
          decoration: const InputDecoration(
            labelText: 'Motivo (opcional)',
            hintText: 'Ex.: Força bruta SSH detectada',
          ),
        ),
        if (widget.allowFleetApply && eligible.length > 1) ...<Widget>[
          const SizedBox(height: 10),
          NestedPanel(
            tone: SemanticTone.info,
            padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 6),
            child: Material(
              type: MaterialType.transparency,
              child: CheckboxListTile(
                value: _applyToFleet,
                onChanged: (v) => setState(() => _applyToFleet = v ?? false),
                dense: true,
                contentPadding: EdgeInsets.zero,
                controlAffinity: ListTileControlAffinity.leading,
                title: Text(
                  'Aplicar em todos os alvos elegíveis (${eligible.length})',
                  style: context.textTheme.labelLarge?.copyWith(
                    fontWeight: FontWeight.w700,
                  ),
                ),
                subtitle: skippedCount > 0
                    ? Text(
                        '$skippedCount alvo(s) serão ignorados por estarem offline ou sem permissão de escrita.',
                      )
                    : const Text(
                        'Ideal para bloquear varredura horizontal em toda a frota.',
                      ),
              ),
            ),
          ),
        ],
        const SizedBox(height: 16),
        Wrap(
          alignment: WrapAlignment.end,
          spacing: 8,
          runSpacing: 8,
          children: <Widget>[
            TextButton(
              onPressed: _busy ? null : () => Navigator.of(context).pop(),
              child: const Text('Cancelar'),
            ),
            FilledButton.icon(
              onPressed: _busy ? null : () => _submit(eligible),
              style: FilledButton.styleFrom(
                backgroundColor: context.semanticColors.error,
                foregroundColor: context.semanticColors.onError,
              ),
              icon: _busy
                  ? SizedBox(
                      width: 16,
                      height: 16,
                      child: CircularProgressIndicator(
                        strokeWidth: 2,
                        color: context.semanticColors.onError,
                      ),
                    )
                  : const Icon(Icons.block, size: 18),
              label: Text(
                _applyToFleet
                    ? 'Bloquear em ${eligible.length} alvos'
                    : 'Bloquear agora',
              ),
            ),
          ],
        ),
      ],
    );
  }
}
