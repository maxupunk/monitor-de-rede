import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/core/utils/plugin_presentation.dart';
import 'package:netmonitor_app/features/plugins/models/plugin_models.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Selo padronizado que identifica de forma imediata o tipo do plugin:
/// - **Geral · Multi-dispositivo** (`SemanticTone.plugin`)
/// - **Por dispositivo** (`SemanticTone.info`)
///
/// Quando o plugin é exclusivo de um dispositivo específico, exibe também o
/// selo `Exclusivo · <dispositivo>` (`SemanticTone.caution`).
class PluginKindChips extends StatelessWidget {
  const PluginKindChips({
    super.key,
    required this.summary,
    this.compact = true,
  });

  final PluginSummary summary;
  final bool compact;

  @override
  Widget build(BuildContext context) {
    final kind = pluginKindOf(isGeneral: summary.isGeneral);
    final pres = pluginKindPresentation(kind);
    return Wrap(
      spacing: 6,
      runSpacing: 6,
      children: <Widget>[
        SemanticChip(
          label: pres.label,
          tone: pres.tone,
          icon: pres.icon,
          compact: compact,
        ),
        if (summary.isExclusiveToDevice)
          SemanticChip(
            label: pluginExclusiveBadgeLabel(
              deviceName: summary.deviceName,
              deviceId: summary.deviceId,
            ),
            tone: SemanticTone.caution,
            icon: Icons.lock_outline,
            compact: compact,
          ),
      ],
    );
  }
}

/// Cabeçalho visual reutilizável (DRY entre `PluginsPage` e
/// `DevicePluginCatalogSection`) que separa e explica em português simples os
/// dois tipos de plugin: **Gerais (Multi-dispositivo)** e **Por dispositivo**.
class PluginKindSectionHeader extends StatelessWidget {
  const PluginKindSectionHeader({
    super.key,
    required this.kind,
    required this.count,
    this.subtitleOverride,
  });

  final PluginKind kind;
  final int count;
  final String? subtitleOverride;

  @override
  Widget build(BuildContext context) {
    final pres = pluginKindPresentation(kind);
    final pair = context.semanticColors.resolve(pres.tone, context.colorScheme);
    return Padding(
      padding: const EdgeInsets.only(bottom: 10),
      child: Row(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: <Widget>[
          Container(
            width: 34,
            height: 34,
            decoration: BoxDecoration(
              color: pair.container,
              borderRadius: BorderRadius.circular(10),
              border: Border.all(color: pair.border),
            ),
            child: Icon(pres.icon, size: 18, color: pair.onContainer),
          ),
          const SizedBox(width: 10),
          Expanded(
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: <Widget>[
                Wrap(
                  spacing: 8,
                  runSpacing: 4,
                  crossAxisAlignment: WrapCrossAlignment.center,
                  children: <Widget>[
                    Text(
                      pres.sectionTitle,
                      style: context.textTheme.titleMedium?.copyWith(
                        fontWeight: FontWeight.w800,
                      ),
                    ),
                    SemanticChip(
                      label: countNoun(count, 'plugin', 'plugins'),
                      tone: pres.tone,
                      compact: true,
                    ),
                  ],
                ),
                const SizedBox(height: 2),
                Text(
                  subtitleOverride ?? pres.sectionSubtitle,
                  style: context.textTheme.bodySmall?.copyWith(
                    color: context.colorScheme.onSurfaceVariant,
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
