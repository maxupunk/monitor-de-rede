import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/features/firewall/models/firewall_models.dart';
import 'package:netmonitor_app/features/firewall/utils/firewall_presentation.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Visualizador de artefatos nativos (`nftables`, `uci_batch`, `nftables_compiled`,
/// `routeros_script`) com alternador Completo / Diff unificado e lista de diagnósticos.
class FirewallRulesetDiffViewer extends StatefulWidget {
  const FirewallRulesetDiffViewer({
    super.key,
    required this.artifacts,
    this.warnings = const <DriverDiagnostic>[],
    this.blockers = const <DriverDiagnostic>[],
    this.onDiagnosticTap,
    this.maxHeight = 360,
  });

  final List<RenderedFirewallArtifact> artifacts;
  final List<DriverDiagnostic> warnings;
  final List<DriverDiagnostic> blockers;
  final ValueChanged<DriverDiagnostic>? onDiagnosticTap;
  final double maxHeight;

  @override
  State<FirewallRulesetDiffViewer> createState() =>
      _FirewallRulesetDiffViewerState();
}

class _FirewallRulesetDiffViewerState extends State<FirewallRulesetDiffViewer> {
  int _selectedArtifactIndex = 0;
  bool _showDiff = true;

  @override
  void didUpdateWidget(covariant FirewallRulesetDiffViewer oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (_selectedArtifactIndex >= widget.artifacts.length) {
      _selectedArtifactIndex = 0;
    }
  }

  @override
  Widget build(BuildContext context) {
    final allDiagnostics = <DriverDiagnostic>[
      ...widget.blockers,
      ...widget.warnings,
    ];

    if (widget.artifacts.isEmpty && allDiagnostics.isEmpty) {
      return const EmptyStateView(
        icon: Icons.code_off_outlined,
        title: 'Nenhum artefato compilado',
        description:
            'Gere uma prévia ou salve uma alteração para inspecionar o ruleset '
            'gerado para este equipamento.',
      );
    }

    final safeIdx = widget.artifacts.isEmpty
        ? 0
        : _selectedArtifactIndex.clamp(0, widget.artifacts.length - 1);
    final selected = widget.artifacts.isEmpty
        ? null
        : widget.artifacts[safeIdx];
    final hasDiff =
        selected?.unifiedDiff != null &&
        selected!.unifiedDiff!.trim().isNotEmpty;
    final effectiveShowDiff = _showDiff && hasDiff;

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      mainAxisSize: MainAxisSize.min,
      children: <Widget>[
        if (allDiagnostics.isNotEmpty) ...<Widget>[
          for (final diag in allDiagnostics) ...<Widget>[
            _DiagnosticTile(
              diagnostic: diag,
              onTap: widget.onDiagnosticTap == null
                  ? null
                  : () => widget.onDiagnosticTap!(diag),
            ),
            const SizedBox(height: 8),
          ],
          const SizedBox(height: 4),
        ],
        if (selected != null) ...<Widget>[
          Wrap(
            spacing: 10,
            runSpacing: 8,
            crossAxisAlignment: WrapCrossAlignment.center,
            alignment: WrapAlignment.spaceBetween,
            children: <Widget>[
              if (widget.artifacts.length > 1)
                SizedBox(
                  width: 280,
                  child: AppDropdownFormField<int>(
                    key: ValueKey<int>(safeIdx),
                    initialValue: safeIdx,
                    decoration: const InputDecoration(
                      labelText: 'Artefato gerado',
                      isDense: true,
                    ),
                    items: <DropdownMenuItem<int>>[
                      for (var i = 0; i < widget.artifacts.length; i++)
                        DropdownMenuItem<int>(
                          value: i,
                          child: Text(
                            '${widget.artifacts[i].filename} (${widget.artifacts[i].format.label})',
                          ),
                        ),
                    ],
                    onChanged: (next) {
                      if (next != null) {
                        setState(() => _selectedArtifactIndex = next);
                      }
                    },
                  ),
                )
              else
                SemanticChip(
                  label: '${selected.filename} · ${selected.format.label}',
                  tone: SemanticTone.secondary,
                  icon: Icons.code,
                  compact: true,
                ),
              if (hasDiff)
                SegmentedButton<bool>(
                  showSelectedIcon: false,
                  selected: <bool>{effectiveShowDiff},
                  onSelectionChanged: (sel) =>
                      setState(() => _showDiff = sel.first),
                  segments: const <ButtonSegment<bool>>[
                    ButtonSegment<bool>(
                      value: true,
                      label: Text('Diff unificado'),
                      icon: Icon(Icons.difference_outlined, size: 16),
                    ),
                    ButtonSegment<bool>(
                      value: false,
                      label: Text('Arquivo completo'),
                      icon: Icon(Icons.description_outlined, size: 16),
                    ),
                  ],
                ),
            ],
          ),
          const SizedBox(height: 10),
          CodeViewer(
            title: effectiveShowDiff
                ? '${selected.filename} · diff unificado'
                : selected.filename,
            code: effectiveShowDiff ? selected.unifiedDiff! : selected.content,
            maxHeight: widget.maxHeight,
          ),
        ],
      ],
    );
  }
}

class _DiagnosticTile extends StatelessWidget {
  const _DiagnosticTile({required this.diagnostic, this.onTap});

  final DriverDiagnostic diagnostic;
  final VoidCallback? onTap;

  @override
  Widget build(BuildContext context) {
    final tone = diagnosticTone(diagnostic.severity);
    final colors = context.semanticColors.resolve(tone, context.colorScheme);
    final icon = switch (tone) {
      SemanticTone.error => Icons.block,
      SemanticTone.warning => Icons.warning_amber_rounded,
      _ => Icons.info_outline,
    };

    final panel = NestedPanel(
      tone: tone,
      padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 10),
      child: Row(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: <Widget>[
          Icon(icon, size: 18, color: colors.onContainer),
          const SizedBox(width: 10),
          Expanded(
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: <Widget>[
                Text(
                  diagnosticTitle(diagnostic.code),
                  style: context.textTheme.labelLarge?.copyWith(
                    fontWeight: FontWeight.w700,
                    color: colors.onContainer,
                  ),
                ),
                if (diagnostic.message.isNotEmpty) ...<Widget>[
                  const SizedBox(height: 2),
                  Text(
                    diagnostic.message,
                    style: context.textTheme.bodySmall?.copyWith(
                      color: colors.onContainer,
                    ),
                  ),
                ],
              ],
            ),
          ),
          if (onTap != null && diagnostic.itemId != null)
            Icon(Icons.chevron_right, size: 18, color: colors.onContainer),
        ],
      ),
    );

    if (onTap == null) return panel;
    return InkWell(
      onTap: onTap,
      borderRadius: AppTheme.borderRadius,
      child: panel,
    );
  }
}
