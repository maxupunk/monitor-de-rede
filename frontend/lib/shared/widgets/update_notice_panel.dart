import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/shared/widgets/nested_panel.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Faixa do topo do `AdaptiveAppShell` que avisa de uma versão nova: o texto, a
/// ação e, quando dá para adiar, o "Depois". Serve ao APK e à PWA.
class UpdateNoticePanel extends StatelessWidget {
  const UpdateNoticePanel({
    super.key,
    required this.icon,
    required this.message,
    required this.actionLabel,
    required this.onAction,
    this.onLater,
    this.padding = const EdgeInsets.fromLTRB(16, 12, 16, 0),
  });

  final IconData icon;
  final String message;
  final String actionLabel;
  final VoidCallback? onAction;
  final VoidCallback? onLater;
  final EdgeInsetsGeometry padding;

  @override
  Widget build(BuildContext context) {
    final colors = context.semanticColors.resolve(
      SemanticTone.primary,
      context.colorScheme,
    );
    return Padding(
      padding: padding,
      child: SizedBox(
        width: double.infinity,
        child: NestedPanel(
          tone: SemanticTone.primary,
          padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 10),
          child: Wrap(
            alignment: WrapAlignment.spaceBetween,
            crossAxisAlignment: WrapCrossAlignment.center,
            spacing: 10,
            runSpacing: 8,
            children: <Widget>[
              Row(
                mainAxisSize: MainAxisSize.min,
                children: <Widget>[
                  Icon(icon, size: 18, color: colors.onContainer),
                  const SizedBox(width: 10),
                  Flexible(
                    child: Text(
                      message,
                      style: context.textTheme.bodySmall?.copyWith(
                        fontWeight: FontWeight.w700,
                        color: colors.onContainer,
                      ),
                    ),
                  ),
                ],
              ),
              Wrap(
                spacing: 6,
                runSpacing: 6,
                crossAxisAlignment: WrapCrossAlignment.center,
                children: <Widget>[
                  FilledButton(
                    onPressed: onAction,
                    style: FilledButton.styleFrom(
                      visualDensity: VisualDensity.compact,
                      padding: const EdgeInsets.symmetric(horizontal: 12),
                    ),
                    child: Text(actionLabel),
                  ),
                  if (onLater != null)
                    TextButton(
                      onPressed: onLater,
                      style: TextButton.styleFrom(
                        foregroundColor: colors.onContainer,
                        visualDensity: VisualDensity.compact,
                        padding: const EdgeInsets.symmetric(horizontal: 8),
                      ),
                      child: const Text('Depois'),
                    ),
                ],
              ),
            ],
          ),
        ),
      ),
    );
  }
}
