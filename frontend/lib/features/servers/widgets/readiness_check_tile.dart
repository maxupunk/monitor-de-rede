import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Um item de conferência (runners e deploy): ícone da situação, o que foi
/// visto, como resolver e, quando houver, o botão que resolve.
class ReadinessCheckTile extends StatelessWidget {
  const ReadinessCheckTile({
    super.key,
    required this.level,
    required this.title,
    this.detail,
    this.fix,
    this.action,
  });

  /// `ok`, `warning` ou `error`, como o backend envia.
  final String level;
  final String title;
  final String? detail;
  final String? fix;
  final Widget? action;

  @override
  Widget build(BuildContext context) {
    final (tone, icon) = switch (level) {
      'error' => (SemanticTone.error, Icons.cancel_outlined),
      'warning' => (SemanticTone.warning, Icons.warning_amber_outlined),
      _ => (SemanticTone.success, Icons.check_circle_outline),
    };
    final colors = context.semanticColors.resolve(tone, context.colorScheme);
    final bodyStyle = context.textTheme.bodySmall?.copyWith(
      color: colors.onContainer,
    );
    final detailText = detail?.trim() ?? '';
    final fixText = fix?.trim() ?? '';

    return NestedPanel(
      tone: tone,
      padding: const EdgeInsets.all(12),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: <Widget>[
          Row(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: <Widget>[
              Icon(icon, size: 18, color: colors.foreground),
              const SizedBox(width: 8),
              Expanded(
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: <Widget>[
                    Text(
                      title,
                      style: context.textTheme.titleSmall?.copyWith(
                        fontWeight: FontWeight.w700,
                        color: colors.onContainer,
                      ),
                    ),
                    if (detailText.isNotEmpty) ...<Widget>[
                      const SizedBox(height: 2),
                      Text(detailText, style: bodyStyle),
                    ],
                    if (fixText.isNotEmpty) ...<Widget>[
                      const SizedBox(height: 4),
                      Text(
                        'Como resolver: $fixText',
                        style: bodyStyle?.copyWith(fontWeight: FontWeight.w700),
                      ),
                    ],
                  ],
                ),
              ),
            ],
          ),
          if (action != null) ...<Widget>[
            const SizedBox(height: 8),
            Align(alignment: Alignment.centerRight, child: action),
          ],
        ],
      ),
    );
  }
}
