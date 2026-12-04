import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/shared/widgets/symmetrical_action_bar.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Ênfase visual de um botão de ação segundo a hierarquia Material Design 3.
enum ActionButtonEmphasis {
  /// Ação principal de maior frequência (`FilledButton`).
  primary,

  /// Ação secundária com destaque suave (`FilledButton.tonal`).
  tonal,

  /// Ação complementar ou destrutiva com borda nítida (`OutlinedButton`).
  outlined;

  /// Resolve a hierarquia padrão pela posição numa barra ordenada por frequência.
  static ActionButtonEmphasis forIndex(int index) {
    if (index == 0) return ActionButtonEmphasis.primary;
    if (index == 1) return ActionButtonEmphasis.tonal;
    return ActionButtonEmphasis.outlined;
  }
}

/// Especificação declarativa de uma ação renderizável como botão direto
/// ([AdaptiveActionButton]) ou item agrupado no menu "Mais ações"
/// ([OverflowActionsMenuButton]).
@immutable
class ActionBarItem {
  const ActionBarItem({
    required this.id,
    required this.label,
    required this.icon,
    required this.onPressed,
    this.tooltip,
    this.subtitle,
    this.group,
    this.tone,
    this.emphasis,
    this.loading = false,
    this.loadingLabel,
    this.destructive = false,
    this.pinInCompact = false,
    this.buttonKey,
  });

  final String id;
  final String label;
  final IconData icon;
  final VoidCallback? onPressed;
  final String? tooltip;
  final String? subtitle;
  final Object? group;
  final SemanticTone? tone;
  final ActionButtonEmphasis? emphasis;
  final bool loading;
  final String? loadingLabel;
  final bool destructive;
  final bool pinInCompact;
  final Key? buttonKey;

  bool get isEnabled => onPressed != null && !loading;

  SemanticTone? get effectiveTone => destructive ? SemanticTone.error : tone;

  String get effectiveTooltip => tooltip ?? subtitle ?? label;

  String get menuTitle =>
      loading ? (loadingLabel ?? '$label (em andamento...)') : label;
}

/// Botão de ação padronizado com espaçamento, ênfase visual, indicador de
/// carregamento e alto contraste em temas claro e escuro (AGENTS.md §12).
class AdaptiveActionButton extends StatelessWidget {
  const AdaptiveActionButton({
    super.key,
    required this.item,
    this.emphasis = ActionButtonEmphasis.outlined,
    this.dense = false,
  });

  final ActionBarItem item;
  final ActionButtonEmphasis emphasis;
  final bool dense;

  static const EdgeInsets compactPadding = EdgeInsets.symmetric(
    horizontal: 10,
    vertical: 8,
  );

  static const Size compactMinSize = Size(0, 38);

  @override
  Widget build(BuildContext context) {
    final scheme = context.colorScheme;
    final resolvedEmphasis = item.emphasis ?? emphasis;
    final effectiveTone = item.effectiveTone;
    final toneColors = effectiveTone != null
        ? context.semanticColors.resolve(effectiveTone, scheme)
        : null;
    final effectiveOnPressed = item.isEnabled ? item.onPressed : null;

    final iconSize = dense ? 16.0 : 18.0;
    final spinnerSize = dense ? 14.0 : 15.0;
    final iconWidget = item.loading
        ? SizedBox(
            width: spinnerSize,
            height: spinnerSize,
            child: const CircularProgressIndicator(strokeWidth: 2),
          )
        : Icon(item.icon, size: iconSize);
    final labelWidget = Text(
      item.label,
      maxLines: 1,
      overflow: TextOverflow.ellipsis,
    );

    final Widget button;
    switch (resolvedEmphasis) {
      case ActionButtonEmphasis.primary:
        final style = (dense || toneColors != null)
            ? FilledButton.styleFrom(
                minimumSize: dense ? compactMinSize : null,
                padding: dense ? compactPadding : null,
                tapTargetSize: dense ? MaterialTapTargetSize.shrinkWrap : null,
                visualDensity: dense ? VisualDensity.compact : null,
                backgroundColor: toneColors?.foreground,
                foregroundColor: toneColors?.onForeground,
              )
            : null;
        button = FilledButton.icon(
          key: item.buttonKey,
          style: style,
          onPressed: effectiveOnPressed,
          icon: iconWidget,
          label: labelWidget,
        );
      case ActionButtonEmphasis.tonal:
        final style = (dense || toneColors != null)
            ? FilledButton.styleFrom(
                minimumSize: dense ? compactMinSize : null,
                padding: dense ? compactPadding : null,
                tapTargetSize: dense ? MaterialTapTargetSize.shrinkWrap : null,
                visualDensity: dense ? VisualDensity.compact : null,
                backgroundColor: toneColors?.container,
                foregroundColor: toneColors?.onContainer,
                side: toneColors != null
                    ? BorderSide(color: toneColors.border)
                    : null,
              )
            : null;
        button = FilledButton.tonalIcon(
          key: item.buttonKey,
          style: style,
          onPressed: effectiveOnPressed,
          icon: iconWidget,
          label: labelWidget,
        );
      case ActionButtonEmphasis.outlined:
        final style = (dense || toneColors != null)
            ? OutlinedButton.styleFrom(
                minimumSize: dense ? compactMinSize : null,
                padding: dense ? compactPadding : null,
                tapTargetSize: dense ? MaterialTapTargetSize.shrinkWrap : null,
                visualDensity: dense ? VisualDensity.compact : null,
                foregroundColor: toneColors?.foreground,
                side: toneColors != null
                    ? BorderSide(color: toneColors.foreground)
                    : null,
              )
            : null;
        button = OutlinedButton.icon(
          key: item.buttonKey,
          style: style,
          onPressed: effectiveOnPressed,
          icon: iconWidget,
          label: labelWidget,
        );
    }

    return Tooltip(message: item.effectiveTooltip, child: button);
  }
}

/// Botão/menu contrastado "Mais ações" com contador semântico
/// (`primaryContainer`/`onPrimaryContainer`), divisores automáticos por grupo
/// e ícones coloridos de alto contraste (AGENTS.md §12).
class OverflowActionsMenuButton extends StatelessWidget {
  const OverflowActionsMenuButton({
    super.key,
    required this.actions,
    this.menuKey,
    this.label = 'Mais ações',
    this.tooltip,
    this.icon = Icons.more_horiz,
    this.compact = false,
    this.showCount = true,
    this.tone = SemanticTone.primary,
  });

  final List<ActionBarItem> actions;
  final Key? menuKey;
  final String label;
  final String? tooltip;
  final IconData icon;
  final bool compact;
  final bool showCount;
  final SemanticTone tone;

  List<PopupMenuEntry<String>> _buildMenuEntries(BuildContext context) {
    final scheme = context.colorScheme;
    final entries = <PopupMenuEntry<String>>[];
    Object? previousGroup;
    var previousDestructive = false;

    for (var i = 0; i < actions.length; i++) {
      final action = actions[i];
      if (i > 0 &&
          (action.group != previousGroup ||
              (action.destructive && !previousDestructive))) {
        entries.add(const PopupMenuDivider());
      }
      previousGroup = action.group;
      previousDestructive = action.destructive;

      final effectiveTone = action.effectiveTone;
      final toneColors = effectiveTone != null
          ? context.semanticColors.resolve(effectiveTone, scheme)
          : null;
      final iconColor = action.isEnabled
          ? (toneColors?.foreground ?? scheme.primary)
          : scheme.onSurfaceVariant;
      final titleColor = action.isEnabled
          ? (toneColors?.foreground ?? scheme.onSurface)
          : scheme.onSurfaceVariant;
      final hasSubtitle =
          action.subtitle != null && action.subtitle!.trim().isNotEmpty;

      entries.add(
        PopupMenuItem<String>(
          value: action.id,
          enabled: action.isEnabled,
          child: ListTile(
            dense: true,
            contentPadding: EdgeInsets.zero,
            leading: action.loading
                ? const SizedBox(
                    width: 18,
                    height: 18,
                    child: CircularProgressIndicator(strokeWidth: 2),
                  )
                : Icon(action.icon, size: 18, color: iconColor),
            title: Text(
              action.menuTitle,
              style: TextStyle(
                fontWeight: (hasSubtitle || action.destructive)
                    ? FontWeight.w700
                    : FontWeight.w600,
                color: titleColor,
              ),
            ),
            subtitle: hasSubtitle
                ? Text(
                    action.subtitle!,
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                    style: TextStyle(
                      fontSize: 12,
                      color: scheme.onSurfaceVariant,
                    ),
                  )
                : null,
          ),
        ),
      );
    }

    return entries;
  }

  @override
  Widget build(BuildContext context) {
    if (actions.isEmpty) {
      return const SizedBox.shrink();
    }

    final scheme = context.colorScheme;
    final colors = context.semanticColors.resolve(tone, scheme);
    final byId = <String, ActionBarItem>{for (final a in actions) a.id: a};

    return Material(
      color: colors.container.withValues(alpha: 0.28),
      shape: RoundedRectangleBorder(
        borderRadius: AppTheme.borderRadius,
        side: BorderSide(color: colors.foreground),
      ),
      clipBehavior: Clip.antiAlias,
      child: PopupMenuButton<String>(
        key: menuKey,
        tooltip: tooltip ?? label,
        position: PopupMenuPosition.under,
        onSelected: (id) {
          final selected = byId[id];
          if (selected != null && selected.isEnabled) {
            selected.onPressed?.call();
          }
        },
        itemBuilder: _buildMenuEntries,
        child: ConstrainedBox(
          constraints: BoxConstraints(
            minHeight: AdaptiveActionButton.compactMinSize.height,
          ),
          child: Padding(
            padding: EdgeInsets.symmetric(
              horizontal: compact ? 10 : 12,
              vertical: 8,
            ),
            child: Row(
              children: <Widget>[
                Icon(icon, size: compact ? 16 : 17, color: colors.foreground),
                SizedBox(width: compact ? 6 : 8),
                Expanded(
                  child: Text(
                    label,
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                    style: context.textTheme.labelLarge?.copyWith(
                      color: colors.foreground,
                      fontWeight: FontWeight.w700,
                    ),
                  ),
                ),
                if (showCount) ...<Widget>[
                  const SizedBox(width: 4),
                  Container(
                    padding: const EdgeInsets.symmetric(
                      horizontal: 7,
                      vertical: 2,
                    ),
                    decoration: BoxDecoration(
                      color: colors.container,
                      borderRadius: BorderRadius.circular(999),
                    ),
                    child: Text(
                      '${actions.length}',
                      style: TextStyle(
                        fontSize: 11,
                        fontWeight: FontWeight.w800,
                        color: colors.onContainer,
                      ),
                    ),
                  ),
                ],
                if (!compact) ...<Widget>[
                  const SizedBox(width: 4),
                  Icon(Icons.expand_more, size: 18, color: colors.foreground),
                ],
              ],
            ),
          ),
        ),
      ),
    );
  }
}

enum _AdaptiveActionsLayout { symmetrical, responsive }

/// Barra de ações adaptativa compartilhada (DRY) com dois modos:
/// - [AdaptiveActionsBar.symmetrical]: grade simétrica de ações primárias +
///   ações secundárias inline (até [maxInlineSecondary]) ou colapsadas em
///   [OverflowActionsMenuButton] (ex.: inspetor de nó da topologia).
/// - [AdaptiveActionsBar.responsive]: `Wrap` no desktop com ação final
///   destacada à direita ([trailingAction]) e grade compacta no mobile com
///   promoção garantida de itens marcados com `pinInCompact: true` +
///   [OverflowActionsMenuButton] sem duplicação (ex.: `DeviceDetailActionsBar`).
class AdaptiveActionsBar extends StatelessWidget {
  const AdaptiveActionsBar.symmetrical({
    super.key,
    required this.primaryActions,
    this.secondaryActions = const <ActionBarItem>[],
    this.maxInlineSecondary = 2,
    this.primaryFullWidthWhenOdd = true,
    this.dense = true,
    this.spacing = 8,
    this.runSpacing = 8,
    this.overflowLabel = 'Mais ações',
    this.overflowTooltip,
    this.primaryGroupKey,
    this.secondaryInlineGroupKey,
    this.overflowMenuKey,
  }) : _layout = _AdaptiveActionsLayout.symmetrical,
       trailingAction = null,
       isCompact = true,
       compactDirectCount = 2,
       compactNarrowDirectCount = 1,
       compactNarrowBreakpoint = 260,
       desktopKey = null,
       compactKey = null;

  const AdaptiveActionsBar.responsive({
    super.key,
    required List<ActionBarItem> actions,
    this.trailingAction,
    required this.isCompact,
    this.compactDirectCount = 2,
    this.compactNarrowDirectCount = 1,
    this.compactNarrowBreakpoint = 260,
    this.spacing = 8,
    this.runSpacing = 8,
    this.overflowLabel = 'Mais ações',
    this.overflowTooltip,
    this.desktopKey,
    this.compactKey,
    this.overflowMenuKey,
  }) : _layout = _AdaptiveActionsLayout.responsive,
       primaryActions = actions,
       secondaryActions = const <ActionBarItem>[],
       maxInlineSecondary = 0,
       primaryFullWidthWhenOdd = false,
       dense = false,
       primaryGroupKey = null,
       secondaryInlineGroupKey = null;

  final _AdaptiveActionsLayout _layout;
  final List<ActionBarItem> primaryActions;
  final List<ActionBarItem> secondaryActions;
  final ActionBarItem? trailingAction;
  final bool isCompact;

  final int maxInlineSecondary;
  final bool primaryFullWidthWhenOdd;
  final bool dense;
  final int compactDirectCount;
  final int compactNarrowDirectCount;
  final double compactNarrowBreakpoint;
  final double spacing;
  final double runSpacing;
  final String overflowLabel;
  final String? overflowTooltip;
  final Key? primaryGroupKey;
  final Key? secondaryInlineGroupKey;
  final Key? desktopKey;
  final Key? compactKey;
  final Key? overflowMenuKey;

  Widget _buildSymmetrical() {
    final primaryButtons = <Widget>[
      for (var i = 0; i < primaryActions.length; i++)
        AdaptiveActionButton(
          item: primaryActions[i],
          emphasis: ActionButtonEmphasis.forIndex(i),
          dense: dense,
        ),
    ];

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      mainAxisSize: MainAxisSize.min,
      children: <Widget>[
        SymmetricalActionBar(
          key: primaryGroupKey,
          spacing: spacing,
          runSpacing: runSpacing,
          primaryFullWidthWhenOdd: primaryFullWidthWhenOdd,
          children: primaryButtons,
        ),
        if (secondaryActions.isNotEmpty) ...<Widget>[
          SizedBox(height: runSpacing),
          if (secondaryActions.length <= maxInlineSecondary)
            SymmetricalActionBar(
              key: secondaryInlineGroupKey,
              spacing: spacing,
              runSpacing: runSpacing,
              children: <Widget>[
                for (final action in secondaryActions)
                  AdaptiveActionButton(
                    item: action,
                    emphasis: ActionButtonEmphasis.outlined,
                    dense: dense,
                  ),
              ],
            )
          else
            OverflowActionsMenuButton(
              menuKey: overflowMenuKey,
              actions: secondaryActions,
              label: overflowLabel,
              tooltip: overflowTooltip ?? overflowLabel,
            ),
        ],
      ],
    );
  }

  Widget _buildResponsive() {
    final trailing = trailingAction;
    if (!isCompact) {
      return Row(
        key: desktopKey,
        crossAxisAlignment: CrossAxisAlignment.start,
        children: <Widget>[
          Expanded(
            child: Wrap(
              spacing: spacing,
              runSpacing: runSpacing,
              children: <Widget>[
                for (var i = 0; i < primaryActions.length; i++)
                  AdaptiveActionButton(
                    item: primaryActions[i],
                    emphasis: ActionButtonEmphasis.forIndex(i),
                  ),
              ],
            ),
          ),
          if (trailing != null) ...<Widget>[
            const SizedBox(width: 12),
            AdaptiveActionButton(item: trailing),
          ],
        ],
      );
    }

    return LayoutBuilder(
      key: compactKey,
      builder: (context, constraints) {
        final isUltraNarrow = constraints.maxWidth < compactNarrowBreakpoint;
        final nonPinnedLimit = isUltraNarrow
            ? compactNarrowDirectCount
            : compactDirectCount;
        final pinned = primaryActions
            .where((a) => a.pinInCompact)
            .toList(growable: false);
        final nonPinned = primaryActions
            .where((a) => !a.pinInCompact)
            .toList(growable: false);
        final directNonPinned = nonPinned
            .take(nonPinnedLimit)
            .toList(growable: false);
        final direct = <ActionBarItem>[...directNonPinned, ...pinned];
        final overflow = <ActionBarItem>[
          ...nonPinned.skip(directNonPinned.length),
          ?trailing,
        ];

        final totalCells = direct.length + (overflow.isNotEmpty ? 1 : 0);
        final children = <Widget>[
          for (var i = 0; i < direct.length; i++)
            AdaptiveActionButton(
              item: direct[i],
              emphasis: ActionButtonEmphasis.forIndex(i),
              dense: true,
            ),
          if (overflow.isNotEmpty)
            OverflowActionsMenuButton(
              menuKey: overflowMenuKey,
              actions: overflow,
              label: overflowLabel,
              tooltip: overflowTooltip ?? overflowLabel,
              compact: !isUltraNarrow && totalCells.isEven,
            ),
        ];

        return SymmetricalActionBar(
          spacing: spacing,
          runSpacing: runSpacing,
          children: children,
        );
      },
    );
  }

  @override
  Widget build(BuildContext context) {
    return switch (_layout) {
      _AdaptiveActionsLayout.symmetrical => _buildSymmetrical(),
      _AdaptiveActionsLayout.responsive => _buildResponsive(),
    };
  }
}
