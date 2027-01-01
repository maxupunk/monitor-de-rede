import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:go_router/go_router.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/auth/auth_state.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/features/firewall/models/firewall_models.dart';
import 'package:netmonitor_app/features/firewall/providers/firewall_providers.dart';
import 'package:netmonitor_app/features/firewall/widgets/firewall_ruleset_diff_viewer.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Histórico de revisões, inspeção de artefatos e restauração segura (`/firewall/history`).
class FirewallHistoryPage extends ConsumerStatefulWidget {
  const FirewallHistoryPage({super.key});

  @override
  ConsumerState<FirewallHistoryPage> createState() =>
      _FirewallHistoryPageState();
}

class _FirewallHistoryPageState extends ConsumerState<FirewallHistoryPage> {
  int? _loadedTargetId;

  void _ensureLoaded(FirewallTargetSummary target) {
    if (_loadedTargetId == target.id) return;
    _loadedTargetId = target.id;
    Future<void>.microtask(() {
      if (!mounted) return;
      ref.read(firewallRulesetProvider.notifier).fetchRevisions(target.id);
    });
  }

  Future<void> _inspectRevision(
    FirewallTargetSummary target,
    FirewallRevisionSummary rev,
  ) async {
    final detail = await ref
        .read(firewallRulesetProvider.notifier)
        .fetchRevisionDetail(target.id, rev.id);
    if (!mounted) return;
    if (detail == null) {
      final err = ref.read(firewallRulesetProvider).forTarget(target.id).error;
      ScaffoldMessenger.of(context).showSnackBar(
        SnackBar(
          content: Text(
            err != null && err.isNotEmpty
                ? err
                : 'Erro ao carregar detalhes da revisão v${rev.version}.',
          ),
        ),
      );
      return;
    }
    await showAdaptiveFormSheet<void>(
      context: context,
      title: 'Revisão v${rev.version} · ${target.name}',
      subtitle: rev.changeNote ?? 'Status: ${rev.status}',
      maxWidth: 780,
      builder: (_) => FirewallRulesetDiffViewer(
        artifacts: detail.renderedArtifacts,
        maxHeight: 380,
      ),
    );
  }

  Future<void> _restoreRevision(
    FirewallTargetSummary target,
    FirewallRevisionSummary rev,
  ) async {
    final ok = await showConfirmActionDialog(
      context: context,
      title: 'Carregar revisão v${rev.version} como rascunho?',
      message:
          'A revisão v${rev.version} será carregada no rascunho de ${target.name} '
          'para você conferir na prévia e aplicar com commit-confirm.',
      confirmLabel: 'Carregar no rascunho',
      tone: SemanticTone.warning,
    );
    if (!mounted || !ok) return;
    final loaded = await ref
        .read(firewallRulesetProvider.notifier)
        .loadRevisionAsDraft(target.id, rev.id);
    if (!mounted) return;
    if (loaded) {
      context.go('/firewall/rules?target=${target.id}');
    } else {
      final err = ref.read(firewallRulesetProvider).forTarget(target.id).error;
      ScaffoldMessenger.of(context).showSnackBar(
        SnackBar(
          content: Text(
            err != null && err.isNotEmpty
                ? err
                : 'Erro ao carregar revisão v${rev.version} como rascunho.',
          ),
        ),
      );
    }
  }

  SemanticTone _statusTone(String status) {
    return switch (status) {
      'applied' || 'confirmed' => SemanticTone.success,
      'pending_confirm' => SemanticTone.caution,
      'rolled_back' => SemanticTone.warning,
      'failed' => SemanticTone.error,
      _ => SemanticTone.secondary,
    };
  }

  @override
  Widget build(BuildContext context) {
    final target = ref.watch(firewallTargetsProvider).resolveSingleTarget();
    if (target == null) {
      return EmptyStateView(
        icon: Icons.history,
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

    if (rulesetState.loading && rulesetState.revisions.isEmpty) {
      return const LoadingStateView(
        message: 'Carregando histórico de revisões...',
      );
    }

    if (rulesetState.error != null &&
        rulesetState.error!.isNotEmpty &&
        rulesetState.revisions.isEmpty) {
      return ErrorStateView(
        message: rulesetState.error!,
        onRetry: () => ref
            .read(firewallRulesetProvider.notifier)
            .fetchRevisions(target.id),
      );
    }

    if (rulesetState.revisions.isEmpty) {
      return const EmptyStateView(
        icon: Icons.history,
        title: 'Nenhuma revisão registrada neste alvo',
        description:
            'Cada aplicação confirmada ou revertida gera uma revisão auditável aqui.',
      );
    }

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        if (rulesetState.error != null &&
            rulesetState.error!.isNotEmpty) ...<Widget>[
          InlineErrorPanel(
            message: rulesetState.error!,
            onRetry: () => ref
                .read(firewallRulesetProvider.notifier)
                .fetchRevisions(target.id),
          ),
          const SizedBox(height: 12),
        ],
        SectionCard(
          title: 'Revisões de ${target.name}',
          subtitle:
              'Restaurar uma versão anterior sempre passa por prévia, dry-run e commit-confirm.',
          icon: Icons.history,
          child: Column(
            children: <Widget>[
              for (final rev in rulesetState.revisions) ...<Widget>[
                NestedPanel(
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
                                'Revisão v${rev.version}',
                                style: context.textTheme.titleSmall?.copyWith(
                                  fontWeight: FontWeight.w800,
                                ),
                              ),
                              SemanticChip(
                                label: rev.status,
                                tone: _statusTone(rev.status),
                                compact: true,
                              ),
                              if (rev.addedCount > 0 ||
                                  rev.modifiedCount > 0 ||
                                  rev.removedCount > 0)
                                SemanticChip(
                                  label:
                                      '+${rev.addedCount} ~${rev.modifiedCount} -${rev.removedCount}',
                                  tone: SemanticTone.secondary,
                                  compact: true,
                                ),
                            ],
                          ),
                          const SizedBox(height: 4),
                          Text(
                            '${rev.changeNote ?? 'Sem nota'} · '
                            '${rev.appliedByName ?? rev.createdByName ?? 'Sistema'} · '
                            '${formatShortDateTime(rev.appliedAt ?? rev.createdAt)}',
                            style: context.textTheme.bodySmall?.copyWith(
                              color: context.colorScheme.onSurfaceVariant,
                            ),
                          ),
                        ],
                      ),
                      Wrap(
                        spacing: 8,
                        children: <Widget>[
                          OutlinedButton.icon(
                            onPressed: () => _inspectRevision(target, rev),
                            icon: const Icon(Icons.code, size: 16),
                            label: const Text('Ver artefatos'),
                          ),
                          if (isAdmin)
                            FilledButton.tonalIcon(
                              onPressed: () => _restoreRevision(target, rev),
                              icon: const Icon(Icons.restore, size: 16),
                              label: const Text('Restaurar'),
                            ),
                        ],
                      ),
                    ],
                  ),
                ),
                const SizedBox(height: 8),
              ],
            ],
          ),
        ),
      ],
    );
  }
}
