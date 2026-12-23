import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/shared/widgets/semantic_chip.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Card clicável de escolha ou atalho (paridade com `<ChoiceCard>` do Vue).
class ChoiceCard extends StatelessWidget {
  const ChoiceCard({
    super.key,
    required this.title,
    required this.onTap,
    this.subtitle,
    this.icon,
    this.tone = SemanticTone.primary,
    this.selected = false,
    this.enabled = true,
    this.badge,
    this.badgeTone = SemanticTone.success,
    this.trailing,
  });

  final String title;
  final String? subtitle;
  final IconData? icon;
  final SemanticTone tone;
  final bool selected;
  final bool enabled;
  final String? badge;
  final SemanticTone badgeTone;
  final Widget? trailing;
  final VoidCallback? onTap;

  @override
  Widget build(BuildContext context) {
    final scheme = context.colorScheme;
    final colors = context.semanticColors.resolve(tone, scheme);

    final card = Material(
      color: selected
          ? colors.container.withValues(alpha: 0.55)
          : scheme.surface,
      shape: RoundedRectangleBorder(
        borderRadius: AppTheme.borderRadius,
        side: BorderSide(
          color: selected ? colors.foreground : scheme.outlineVariant,
          width: selected ? 2 : 1,
        ),
      ),
      clipBehavior: Clip.antiAlias,
      child: InkWell(
        onTap: enabled ? onTap : null,
        child: Opacity(
          opacity: enabled ? 1.0 : 0.55,
          child: Padding(
            padding: const EdgeInsets.all(14),
            child: LayoutBuilder(
              builder: (context, constraints) {
                final stackTrailing =
                    trailing != null && constraints.maxWidth < 400;
                final bodyRow = Row(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: <Widget>[
                    if (icon != null) ...<Widget>[
                      Container(
                        width: 40,
                        height: 40,
                        decoration: BoxDecoration(
                          color: colors.container,
                          borderRadius: BorderRadius.circular(10),
                        ),
                        child: Icon(icon, size: 22, color: colors.onContainer),
                      ),
                      const SizedBox(width: 12),
                    ],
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
                                title,
                                style: context.textTheme.titleSmall?.copyWith(
                                  fontWeight: FontWeight.w700,
                                  color: scheme.onSurface,
                                ),
                              ),
                              if (badge != null)
                                SemanticChip(
                                  label: badge!,
                                  tone: badgeTone,
                                  compact: true,
                                ),
                            ],
                          ),
                          if (subtitle != null &&
                              subtitle!.isNotEmpty) ...<Widget>[
                            const SizedBox(height: 4),
                            Text(
                              subtitle!,
                              style: context.textTheme.bodySmall?.copyWith(
                                color: scheme.onSurfaceVariant,
                                height: 1.35,
                              ),
                            ),
                          ],
                        ],
                      ),
                    ),
                    if (trailing != null && !stackTrailing) ...<Widget>[
                      const SizedBox(width: 8),
                      Flexible(
                        flex: 0,
                        child: ConstrainedBox(
                          constraints: BoxConstraints(
                            maxWidth: constraints.maxWidth * 0.45,
                          ),
                          child: trailing is Wrap
                              ? trailing!
                              : SingleChildScrollView(
                                  scrollDirection: Axis.horizontal,
                                  child: trailing!,
                                ),
                        ),
                      ),
                    ] else if (trailing == null) ...<Widget>[
                      const SizedBox(width: 8),
                      Icon(
                        selected ? Icons.check_circle : Icons.chevron_right,
                        color: selected
                            ? colors.foreground
                            : scheme.onSurfaceVariant,
                      ),
                    ],
                  ],
                );

                if (!stackTrailing) return bodyRow;

                return Column(
                  crossAxisAlignment: CrossAxisAlignment.stretch,
                  mainAxisSize: MainAxisSize.min,
                  children: <Widget>[
                    bodyRow,
                    const SizedBox(height: 10),
                    Align(
                      alignment: AlignmentDirectional.centerStart,
                      child: trailing is Wrap
                          ? trailing!
                          : SingleChildScrollView(
                              scrollDirection: Axis.horizontal,
                              child: trailing!,
                            ),
                    ),
                  ],
                );
              },
            ),
          ),
        ),
      ),
    );

    return Semantics(
      container: true,
      button: true,
      selected: selected,
      enabled: enabled && onTap != null,
      child: card,
    );
  }
}
