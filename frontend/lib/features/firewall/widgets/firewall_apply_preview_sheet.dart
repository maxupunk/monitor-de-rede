import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/features/firewall/models/firewall_models.dart';
import 'package:netmonitor_app/features/firewall/widgets/firewall_ruleset_diff_viewer.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Opções escolhidas pelo administrador ao confirmar a aplicação na prévia.
@immutable
class FirewallApplyConfirmation {
  const FirewallApplyConfirmation({
    required this.useCommitConfirm,
    required this.confirmTimeoutSecs,
    this.changeNote,
    this.confirmDisableGuardTargetName,
  });

  final bool useCommitConfirm;
  final int confirmTimeoutSecs;
  final String? changeNote;
  final String? confirmDisableGuardTargetName;
}

/// Abre a sheet de Prévia, Diff, Anti-Lockout e Dry-Run (UX §6.2).
Future<FirewallApplyConfirmation?> showFirewallApplyPreviewSheet({
  required BuildContext context,
  required FirewallTargetSummary target,
  required FirewallApplyPlan plan,
  required bool canAdminApply,
}) {
  return showAdaptiveFormSheet<FirewallApplyConfirmation>(
    context: context,
    title: 'Revisar e aplicar · ${target.name}',
    subtitle: plan.simulationOnly
        ? 'Modo simulação (somente prévia e dry-run — nenhuma alteração será aplicada)'
        : '${target.driverKind.label} · ${plan.changes.length} alteração(ões) planejada(s)',
    maxWidth: 820,
    builder: (_) => _FirewallApplyPreviewBody(
      target: target,
      plan: plan,
      canAdminApply: canAdminApply,
    ),
  );
}

class _FirewallApplyPreviewBody extends StatefulWidget {
  const _FirewallApplyPreviewBody({
    required this.target,
    required this.plan,
    required this.canAdminApply,
  });

  final FirewallTargetSummary target;
  final FirewallApplyPlan plan;
  final bool canAdminApply;

  @override
  State<_FirewallApplyPreviewBody> createState() =>
      _FirewallApplyPreviewBodyState();
}

class _FirewallApplyPreviewBodyState extends State<_FirewallApplyPreviewBody> {
  late bool _useCommitConfirm;
  late int _timeoutSecs;
  bool _ackNoGuardRisk = false;
  final TextEditingController _guardTargetCtrl = TextEditingController();
  final TextEditingController _noteCtrl = TextEditingController();

  @override
  void initState() {
    super.initState();
    _useCommitConfirm = true;
    final defaultSecs = widget.plan.defaultConfirmTimeoutSecs;
    _timeoutSecs = const <int>[30, 60, 120].contains(defaultSecs)
        ? defaultSecs
        : 60;
  }

  @override
  void dispose() {
    _guardTargetCtrl.dispose();
    _noteCtrl.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final plan = widget.plan;
    final guard = plan.managementGuardSummary;
    final scheme = context.colorScheme;
    final guardDisabled = !guard.enabled;
    final guardNameMatches =
        _guardTargetCtrl.text.trim() == widget.target.name.trim();
    final canSubmit =
        widget.canAdminApply &&
        widget.target.canApply &&
        plan.canProceedToApply &&
        (!guardDisabled || (_ackNoGuardRisk && guardNameMatches));

    final added = plan.changes.where((c) => c.kind == 'added').length;
    final modified = plan.changes.where((c) => c.kind == 'modified').length;
    final removed = plan.changes.where((c) => c.kind == 'removed').length;

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      mainAxisSize: MainAxisSize.min,
      children: <Widget>[
        // Bloco 1: Proteção Anti-Lockout
        if (!guardDisabled)
          NestedPanel(
            tone: SemanticTone.success,
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: <Widget>[
                Row(
                  children: <Widget>[
                    Icon(
                      Icons.verified_user_outlined,
                      size: 18,
                      color: context.semanticColors.onSuccessContainer,
                    ),
                    const SizedBox(width: 8),
                    Expanded(
                      child: Text(
                        'Proteção Anti-Lockout ativa',
                        style: context.textTheme.titleSmall?.copyWith(
                          fontWeight: FontWeight.w800,
                          color: context.semanticColors.onSuccessContainer,
                        ),
                      ),
                    ),
                  ],
                ),
                const SizedBox(height: 6),
                Text(
                  'SSH (${guard.sshPorts.isEmpty ? '22' : guard.sshPorts.map((p) => ':$p').join(', ')})'
                  '${guard.managementCidrs.isNotEmpty ? ' · gerência (${guard.managementCidrs.join(', ')})' : ''}'
                  '${guard.agentEgressPreserved ? ' · saída do agente' : ''}'
                  '${guard.establishedPreserved ? ' · conexões estabelecidas' : ''} preservados.',
                  style: context.textTheme.bodySmall?.copyWith(
                    color: context.semanticColors.onSuccessContainer,
                  ),
                ),
              ],
            ),
          )
        else
          NestedPanel(
            tone: SemanticTone.error,
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: <Widget>[
                Row(
                  children: <Widget>[
                    Icon(
                      Icons.gpp_bad_outlined,
                      size: 18,
                      color: context.semanticColors.onErrorContainer,
                    ),
                    const SizedBox(width: 8),
                    Expanded(
                      child: Text(
                        'Proteção Anti-Lockout desativada neste alvo',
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
                  'Risco alto de perda permanente de acesso se a porta SSH, VPN '
                  'ou o canal do agente forem bloqueados.',
                  style: context.textTheme.bodySmall?.copyWith(
                    color: context.semanticColors.onErrorContainer,
                  ),
                ),
                if (widget.canAdminApply && !plan.simulationOnly) ...<Widget>[
                  const SizedBox(height: 8),
                  Material(
                    type: MaterialType.transparency,
                    child: CheckboxListTile(
                      value: _ackNoGuardRisk,
                      onChanged: (v) =>
                          setState(() => _ackNoGuardRisk = v ?? false),
                      contentPadding: EdgeInsets.zero,
                      dense: true,
                      controlAffinity: ListTileControlAffinity.leading,
                      title: const Text(
                        'Estou ciente do risco de lockout sem ManagementGuard',
                      ),
                    ),
                  ),
                  const SizedBox(height: 8),
                  TextField(
                    controller: _guardTargetCtrl,
                    onChanged: (_) => setState(() {}),
                    decoration: InputDecoration(
                      labelText:
                          'Digite "${widget.target.name}" para confirmar aplicação sem Anti-Lockout',
                      hintText: widget.target.name,
                    ),
                  ),
                ],
              ],
            ),
          ),
        const SizedBox(height: 12),

        // Bloco 2: Validação Dry-Run
        NestedPanel(
          tone: !plan.dryRun.ok
              ? SemanticTone.error
              : plan.dryRun.nativeValidated
              ? SemanticTone.success
              : SemanticTone.info,
          child: Row(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: <Widget>[
              Icon(
                !plan.dryRun.ok
                    ? Icons.error_outline
                    : plan.dryRun.nativeValidated
                    ? Icons.task_alt
                    : Icons.fact_check_outlined,
                size: 18,
              ),
              const SizedBox(width: 10),
              Expanded(
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: <Widget>[
                    Text(
                      !plan.dryRun.ok
                          ? 'Falha na validação (dry-run)'
                          : plan.dryRun.nativeValidated
                          ? 'Sintaxe validada no equipamento (dry-run OK)'
                          : 'Pré-requisitos verificados (validação estática — dry-run nativo indisponível neste driver)',
                      style: context.textTheme.labelLarge?.copyWith(
                        fontWeight: FontWeight.w700,
                      ),
                    ),
                    if (plan.dryRun.errors.isNotEmpty) ...<Widget>[
                      const SizedBox(height: 4),
                      Text(
                        plan.dryRun.errors.join('\n'),
                        style: context.textTheme.bodySmall?.copyWith(
                          fontFamily: 'monospace',
                        ),
                      ),
                    ],
                  ],
                ),
              ),
            ],
          ),
        ),
        const SizedBox(height: 12),

        // Bloco 3: Resumo de alterações estruturais
        Wrap(
          spacing: 8,
          runSpacing: 6,
          children: <Widget>[
            SemanticChip(
              label: '+$added adicionada(s)',
              tone: SemanticTone.success,
              compact: true,
            ),
            SemanticChip(
              label: '~$modified alterada(s)',
              tone: SemanticTone.warning,
              compact: true,
            ),
            SemanticChip(
              label: '-$removed removida(s)',
              tone: SemanticTone.error,
              compact: true,
            ),
          ],
        ),
        const SizedBox(height: 8),
        if (plan.changes.isEmpty)
          NestedPanel(
            child: Text(
              'Nenhuma diferença estrutural encontrada em relação ao estado atual.',
              style: context.textTheme.bodySmall?.copyWith(
                color: scheme.onSurfaceVariant,
              ),
            ),
          )
        else
          NestedPanel(
            padding: const EdgeInsets.all(10),
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: <Widget>[
                for (final change in plan.changes) _ChangeRow(change: change),
              ],
            ),
          ),
        const SizedBox(height: 12),

        // Bloco 4: Artefato nativo e diagnósticos
        ExpansionTile(
          tilePadding: EdgeInsets.zero,
          initiallyExpanded:
              plan.blockers.isNotEmpty || plan.warnings.isNotEmpty,
          title: Text(
            'Código nativo gerado e diagnósticos (${plan.warnings.length} aviso(s), ${plan.blockers.length} bloqueio(s))',
            style: context.textTheme.titleSmall?.copyWith(
              fontWeight: FontWeight.w700,
            ),
          ),
          children: <Widget>[
            Padding(
              padding: const EdgeInsets.only(top: 6, bottom: 8),
              child: FirewallRulesetDiffViewer(
                artifacts: plan.renderedArtifacts,
                warnings: plan.warnings,
                blockers: plan.blockers,
                maxHeight: 260,
              ),
            ),
          ],
        ),

        if (!plan.simulationOnly && widget.canAdminApply) ...<Widget>[
          const SizedBox(height: 10),
          TextField(
            controller: _noteCtrl,
            decoration: const InputDecoration(
              labelText: 'Nota da revisão (opcional)',
              hintText: 'Ex.: Liberar HTTPS na DMZ',
            ),
          ),
          const SizedBox(height: 12),
          if (!plan.requiresCommitConfirm)
            SwitchListTile(
              value: _useCommitConfirm,
              onChanged: (v) => setState(() => _useCommitConfirm = v),
              contentPadding: EdgeInsets.zero,
              title: const Text(
                'Aplicação segura com confirmação (recomendado)',
              ),
              subtitle: const Text(
                'Reverte sozinho no equipamento se você não confirmar no prazo.',
              ),
            ),
          if (_useCommitConfirm || plan.requiresCommitConfirm) ...<Widget>[
            Text(
              'Prazo de confirmação anti-lockout',
              style: context.textTheme.labelMedium?.copyWith(
                fontWeight: FontWeight.w700,
                color: scheme.onSurfaceVariant,
              ),
            ),
            const SizedBox(height: 6),
            SegmentedButton<int>(
              showSelectedIcon: false,
              selected: <int>{_timeoutSecs},
              onSelectionChanged: (sel) =>
                  setState(() => _timeoutSecs = sel.first),
              segments: const <ButtonSegment<int>>[
                ButtonSegment<int>(value: 30, label: Text('30 s')),
                ButtonSegment<int>(value: 60, label: Text('60 s (padrão)')),
                ButtonSegment<int>(value: 120, label: Text('120 s')),
              ],
            ),
            const SizedBox(height: 6),
            Text(
              widget.target.capabilities.supportsAtomicCommit
                  ? 'Se a conexão cair após aplicar, o watchdog local no equipamento restaura a revisão anterior automaticamente.'
                  : 'Aplicação ordenada preservando o Anti-Lockout no topo; o rollback local agendado (/system/scheduler) restaura automaticamente se a conexão cair.',
              style: context.textTheme.bodySmall?.copyWith(
                color: scheme.onSurfaceVariant,
              ),
            ),
          ],
        ],
        const SizedBox(height: 16),
        Wrap(
          alignment: WrapAlignment.end,
          spacing: 8,
          runSpacing: 8,
          children: <Widget>[
            TextButton(
              onPressed: () => Navigator.of(context).pop(),
              child: Text(plan.simulationOnly ? 'Fechar' : 'Cancelar'),
            ),
            if (!plan.simulationOnly)
              Tooltip(
                message: !widget.canAdminApply
                    ? 'Requer perfil Administrador'
                    : !widget.target.canApply
                    ? 'O agente não possui permissão de escrita (firewall)'
                    : !plan.canProceedToApply
                    ? 'Corrija os bloqueios ou falhas de dry-run antes de aplicar'
                    : 'Aplicar alterações no equipamento',
                child: FilledButton.icon(
                  onPressed: canSubmit
                      ? () => Navigator.of(context).pop(
                          FirewallApplyConfirmation(
                            useCommitConfirm:
                                _useCommitConfirm || plan.requiresCommitConfirm,
                            confirmTimeoutSecs: _timeoutSecs,
                            changeNote: _noteCtrl.text.trim().isEmpty
                                ? null
                                : _noteCtrl.text.trim(),
                            confirmDisableGuardTargetName: guardDisabled
                                ? _guardTargetCtrl.text.trim()
                                : null,
                          ),
                        )
                      : null,
                  icon: const Icon(Icons.shield_outlined, size: 18),
                  label: Text(
                    (_useCommitConfirm || plan.requiresCommitConfirm)
                        ? 'Aplicar com segurança (${_timeoutSecs}s)'
                        : 'Aplicar agora',
                  ),
                ),
              ),
          ],
        ),
      ],
    );
  }
}

class _ChangeRow extends StatelessWidget {
  const _ChangeRow({required this.change});

  final FirewallPlanChange change;

  @override
  Widget build(BuildContext context) {
    final (prefix, tone) = switch (change.kind) {
      'added' => ('+', SemanticTone.success),
      'removed' => ('-', SemanticTone.error),
      _ => ('~', SemanticTone.warning),
    };
    final colors = context.semanticColors.resolve(tone, context.colorScheme);
    return Padding(
      padding: const EdgeInsets.symmetric(vertical: 4),
      child: Row(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: <Widget>[
          Container(
            width: 22,
            height: 22,
            alignment: Alignment.center,
            decoration: BoxDecoration(
              color: colors.container,
              borderRadius: BorderRadius.circular(6),
            ),
            child: Text(
              prefix,
              style: TextStyle(
                fontWeight: FontWeight.w900,
                color: colors.onContainer,
              ),
            ),
          ),
          const SizedBox(width: 8),
          Expanded(
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: <Widget>[
                Text(
                  change.label,
                  style: context.textTheme.bodyMedium?.copyWith(
                    fontWeight: FontWeight.w600,
                  ),
                ),
                if (change.before != null && change.after != null)
                  Text(
                    '${change.before}  →  ${change.after}',
                    style: context.textTheme.bodySmall?.copyWith(
                      color: context.colorScheme.onSurfaceVariant,
                      fontFamily: 'monospace',
                    ),
                  ),
              ],
            ),
          ),
        ],
      ),
    );
  }
}
